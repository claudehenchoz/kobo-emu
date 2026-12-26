// SPDX-License-Identifier: GPL-2.0
/*
 * Everything we run inside the guest, as one static binary built on the
 * kernel's nolibc. The name it is started under selects the role:
 *   init     initramfs: load the driver, mount the Kobo rootfs, hand over
 *   udevd    stand-in for the udevd that Kobo's update archives lack
 *   udevadm  "trigger" replays uevents, everything else succeeds
 *   agent    runs commands for the host over a virtio port
 */
#include "nolibc.h"
#include <linux/netlink.h>
#include "division.h"

/* What nolibc does not have. */
#define AF_NETLINK 16
#define SOCK_DGRAM 2
#define _exit(code) sys_exit(code)

/* Supports %s and %d only. */
static int fmt(char *out, int cap, const char *f, ...)
{
	va_list ap;
	int n = 0;

	va_start(ap, f);
	for (; *f && n < cap - 1; f++) {
		const char *s;

		if (*f != '%') {
			out[n++] = *f;
			continue;
		}
		s = *++f == 's' ? va_arg(ap, const char *) : itoa(va_arg(ap, int));
		while (*s && n < cap - 1)
			out[n++] = *s++;
	}
	va_end(ap);
	out[n] = 0;
	return n;
}

#define ROOT "/newroot"
#define AGENT_PORT_NAME "kobo-emu.agent"

static int str_eq(const char *a, const char *b) { return !strcmp(a, b); }

static int kmsg = -1;
static void say(const char *a, const char *b)
{
	char buf[256];
	int n = 0;

	if (kmsg < 0)
		kmsg = open("/dev/kmsg", O_WRONLY);
	n = fmt(buf, sizeof(buf), "<5>kobo-guest: %s%s\n", a, b ? b : "");
	write(kmsg, buf, n);
}

static void msleep_(int ms) { poll(0, 0, ms); }

static int read_file(const char *path, char *buf, int cap)
{
	int fd = open(path, O_RDONLY), n = 0, r;

	if (fd < 0)
		return -1;
	while (n < cap - 1 && (r = read(fd, buf + n, cap - 1 - n)) > 0)
		n += r;
	close(fd);
	buf[n] = 0;
	return n;
}

static void write_file(const char *path, const char *s)
{
	int fd = open(path, O_WRONLY);

	if (fd >= 0) {
		write(fd, s, strlen(s));
		close(fd);
	}
}

/* ---- init --------------------------------------------------------------- */

static char cmdline[2048];

/* Copies the value of "key=value" from the kernel command line. */
static int cmd_arg(const char *key, char *out, int cap)
{
	int kl = strlen(key);
	char *p = cmdline;

	while (*p) {
		while (*p == ' ' || *p == '\n')
			p++;
		if (!strncmp(p, key, kl) && p[kl] == '=') {
			int i = 0;

			p += kl + 1;
			while (*p && *p != ' ' && *p != '\n' && i < cap - 1)
				out[i++] = *p++;
			out[i] = 0;
			return 1;
		}
		while (*p && *p != ' ' && *p != '\n')
			p++;
	}
	return 0;
}

static void load_module(const char *path, const char *params)
{
	int fd = open(path, O_RDONLY);
	long r = my_syscall3(__NR_finit_module, fd, params, 0);

	if (r < 0)
		say("cannot load ", path);
	close(fd);
}

static void spawn_agent(void)
{
	char *argv[] = { "agent", 0 };
	/* The environment rcS gives Nickel, so tools behave the same. */
	char *envp[] = { "PATH=/sbin:/bin:/usr/sbin:/usr/bin:/usr/lib", "HOME=/root",
			 "TERM=vt100", "LD_LIBRARY_PATH=/usr/local/Kobo", 0 };

	if (fork() == 0) {
		setsid();
		execve("/sbin/kobo-guest", argv, envp);
		_exit(127);
	}
}

/*
 * Firmware 6 offers a factory reset after four starts in a row that did not
 * get far enough. Stopping the emulator early is no reason for that.
 */
static void reset_boot_counter(void)
{
	char *argv[] = { "bootcount-ctl", "reset", 0 }, *envp[] = { 0 };
	int pid = fork();

	if (!pid) {
		execve("/usr/bin/bootcount-ctl", argv, envp);
		_exit(127);
	}
	waitpid(pid, 0, 0);
}

/* The pid of a process whose name starts with one of `names`, or 0 */
static int find_process(char **names)
{
	char path[64], comm[32];
	int fd = open("/proc", O_RDONLY | O_DIRECTORY), found = 0, n, at, i;
	static char buf[4096];

	while (!found && (n = getdents64(fd, (void *)buf, sizeof(buf))) > 0)
		for (at = 0; !found && at < n; at += ((struct linux_dirent64 *)(buf + at))->d_reclen) {
			struct linux_dirent64 *d = (void *)(buf + at);

			if (d->d_name[0] < '1' || d->d_name[0] > '9')
				continue;
			fmt(path, sizeof(path), "/proc/%s/comm", d->d_name);
			if (read_file(path, comm, sizeof(comm)) <= 0)
				continue;
			for (i = 0; names[i]; i++)
				if (!strncmp(comm, names[i], strlen(names[i])))
					found = atoi(d->d_name);
		}
	close(fd);
	return found;
}

/*
 * Nickel ends the boot animation by killing its script, and the picture being
 * unpacked still gets drawn. That is over at once on a Kobo; here it can take
 * seconds and land on top of Nickel's first page. So stop that picture too.
 */
static void end_splash(void)
{
	char *script[] = { "on-animator.sh", "animator.sh", 0 };
	char *picture[] = { "pickel", "zcat", "on-animator.sh", "animator.sh", 0 };
	char path[64], stat[256], *state;
	int pid, tries;

	if (fork())
		return;
	setsid();
	for (tries = 0; !(pid = find_process(script)); tries++) {
		if (tries > 600)
			_exit(0);
		msleep_(200);
	}
	fmt(path, sizeof(path), "/proc/%d/stat", pid);
	while (read_file(path, stat, sizeof(stat)) > 0 && (state = strrchr(stat, ')')) && state[2] != 'Z')
		msleep_(20);
	for (tries = 0; tries < 20 && (pid = find_process(picture)); tries++) {
		kill(pid, 9);
		msleep_(5);
	}
	_exit(0);
}

/* The link to the host stays hidden behind the simulated Wi-Fi chip. */
static void setup_link(void)
{
	struct { char name[16]; union { char newname[16]; short flags; } u; } r;
	int fd = my_syscall3(__NR_socket, 2 /* AF_INET */, SOCK_DGRAM, 0);

	memset(&r, 0, sizeof(r));
	memcpy(r.name, "eth0", 5);
	memcpy(r.u.newname, "host0", 6);
	if (my_syscall3(__NR_ioctl, fd, 0x8923 /* SIOCSIFNAME */, &r) < 0)
		say("no network link", 0);
	memset(&r, 0, sizeof(r));
	memcpy(r.name, "host0", 6);
	r.u.flags = 1; /* IFF_UP */
	my_syscall3(__NR_ioctl, fd, 0x8914 /* SIOCSIFFLAGS */, &r);
	close(fd);
}

/* Changes the file itself, once; a firmware update brings the original back. */
static void fast_division(const char *path)
{
	static unsigned int lib[65536];
	int fd = open(path, O_RDWR), n = 0, got;
	unsigned int d, i;

	if (fd < 0)
		return;
	while (n < (int)sizeof(lib) && (got = read(fd, (char *)lib + n, sizeof(lib) - n)) > 0)
		n += got;
	for (d = 0; d < sizeof(divisions) / sizeof(*divisions); d++) {
		const struct division *f = &divisions[d];
		int len = f->len * 4;

		for (i = 0; i + 8 <= n / 4u; i++)
			if (!memcmp(&lib[i], f->old, sizeof(f->old)))
				break;
		if (i + 8 > n / 4u)
			continue;
		if (lseek(fd, (i + f->at) * 4, SEEK_SET) < 0 || write(fd, f->new, len) != len)
			say("cannot patch ", f->name);
	}
	close(fd);
}

static int do_init(void)
{
	char params[512], root[32], *argv[] = { "/sbin/init", 0 };
	char *envp[] = { "PATH=/sbin:/bin:/usr/sbin:/usr/bin", "HOME=/", "TERM=linux", 0 };
	int i;

	mkdir("/proc", 0755);
	mkdir("/sys", 0755);
	mkdir("/dev", 0755);
	mkdir(ROOT, 0755);
	mount("proc", "/proc", "proc", 0, 0);
	mount("sysfs", "/sys", "sysfs", 0, 0);
	mount("devtmpfs", "/dev", "devtmpfs", 0, 0);
	read_file("/proc/cmdline", cmdline, sizeof(cmdline));

	fmt(root, sizeof(root), "/dev/mmcblk0p1");
	cmd_arg("kobo_root", root, sizeof(root));
	params[0] = 0;
	cmd_arg("kobohw", params, sizeof(params));
	for (i = 0; params[i]; i++) /* kobohw=width:1264,height:1680 */
		params[i] = params[i] == ',' ? ' ' : params[i] == ':' ? '=' : params[i];
	load_module("/kobohw.ko", params);
	setup_link();

	for (i = 0; i < 100; i++) {
		if (!mount(root, ROOT, "ext4", MS_NOATIME, 0))
			break;
		msleep_(100);
	}
	if (i == 100) {
		say("cannot mount the Kobo rootfs", 0);
		for (;;)
			msleep_(1000);
	}
	mount("devtmpfs", ROOT "/dev", "devtmpfs", 0, 0);
	/* rcS mounts sysfs with an option that only Kobo's kernels accept. */
	mkdir(ROOT "/sys", 0755);
	mount("sysfs", ROOT "/sys", "sysfs", 0, 0);
	umount2("/proc", 0);
	umount2("/sys", 0);
	chdir(ROOT);
	mount(".", "/", 0, MS_MOVE, 0);
	chroot(".");
	chdir("/");
	reset_boot_counter();
	fast_division("/lib/libgcc_s.so.1");
	spawn_agent();
	end_splash();
	say("starting Kobo init", 0);
	execve(argv[0], argv, envp);
	say("no /sbin/init", 0);
	for (;;)
		msleep_(1000);
}

/* ---- udevd -------------------------------------------------------------- */

static const char *ev_get(char **env, const char *key)
{
	int kl = strlen(key);

	for (; *env; env++)
		if (!strncmp(*env, key, kl) && (*env)[kl] == '=')
			return *env + kl + 1;
	return "";
}

static void run_hook(const char *script, char **env)
{
	char *argv[] = { (char *)script, 0 };

	if (fork() == 0) {
		execve(script, argv, env);
		_exit(127);
	}
}

/* The rules in Kobo's lib/udev/rules.d/kobo.rules. */
static void apply_rules(char **env)
{
	const char *path = ev_get(env, "DEVPATH"), *k = strrchr(path, '/');
	const char *action = ev_get(env, "ACTION");

	k = k ? k + 1 : path;
	if (!strncmp(k, "mmcblk", 6) && k[6] >= '1' && k[6] <= '9' && k[7] == 'p')
		run_hook("/usr/local/Kobo/udev/sd", env);
	else if (str_eq(k, "usb_host") ||
		 (str_eq(k, "ci_hdrc.0") && str_eq(action, "offline")))
		run_hook("/usr/local/Kobo/udev/plug", env);
	else if (str_eq(k, "usb_plug"))
		run_hook("/usr/local/Kobo/udev/ac", env);
	else if (!strncmp(k, "input", 5) && !str_eq(ev_get(env, "SUBSYSTEM"), "leds"))
		run_hook("/usr/local/Kobo/udev/input", env);
	else if (str_eq(k, "bd71827_bat"))
		run_hook("/usr/local/Kobo/udev/bat", env);
}

/* /dev/disk/by-partlabel, which MediaTek models use */
static void link_partitions(void)
{
	char path[64], data[256], *name;
	int i;

	mkdir("/dev/disk", 0755);
	mkdir("/dev/disk/by-partlabel", 0755);
	for (i = 1; i <= 16; i++) {
		fmt(path, sizeof(path), "/sys/class/block/mmcblk0p%d/uevent", i);
		if (read_file(path, data, sizeof(data)) <= 0)
			continue;
		for (name = data; *name && strncmp(name, "PARTNAME=", 9); name++)
			;
		if (!*name)
			continue;
		name += 9;
		if (strchr(name, '\n'))
			*strchr(name, '\n') = 0;
		fmt(path, sizeof(path), "/dev/disk/by-partlabel/%s", name);
		fmt(data, sizeof(data), "/dev/mmcblk0p%d", i);
		symlink(data, path);
	}
}

static int do_udevd(int argc, char **argv, char **envp)
{
	static char msg[8192];
	struct sockaddr_nl a = { .nl_family = AF_NETLINK, .nl_groups = 1 };
	int fd, n, i, ne;

	/* rcS has just put an empty tmpfs on /dev and expects us to fill it. */
	mount("devtmpfs", "/dev", "devtmpfs", 0, 0);
	mkdir("/dev/pts", 0755);
	mkdir("/dev/shm", 01777);
	mount("devpts", "/dev/pts", "devpts", 0, 0);
	mount("tmpfs", "/dev/shm", "tmpfs", 0, 0);
	symlink("/proc/self/fd", "/dev/fd");
	link_partitions();
	fd = my_syscall3(__NR_socket, AF_NETLINK, SOCK_DGRAM, NETLINK_KOBJECT_UEVENT);
	if (fd < 0 || my_syscall3(__NR_bind, fd, &a, sizeof(a)) < 0) {
		say("udevd: no uevent socket", 0);
		return 1;
	}
	if (argc > 1 && fork())
		return 0;
	setsid();
	while ((n = read(fd, msg, sizeof(msg) - 1)) > 0 || n < 0) {
		char *env[72];

		while (waitpid(-1, 0, WNOHANG) > 0)
			;
		if (n < 0)
			continue;
		msg[n] = 0;
		for (i = strlen(msg) + 1, ne = 0; i < n && ne < 68; i += strlen(msg + i) + 1)
			env[ne++] = msg + i;
		env[ne++] = "PATH=/sbin:/bin:/usr/sbin:/usr/bin";
		env[ne] = 0;
		apply_rules(env);
	}
	return 0;
}

static int do_udevadm(int argc, char **argv)
{
	/* devtmpfs already holds every node, so only Kobo's hooks need a replay. */
	if (argc > 1 && str_eq(argv[1], "trigger")) {
		write_file("/sys/class/input/input0/uevent", "add");
		write_file("/sys/class/input/input1/uevent", "add");
	}
	return 0;
}

/* ---- agent -------------------------------------------------------------- */
/*
 * Frames both ways: u32 type, u32 request, u32 len, payload. The request
 * number keeps a new client from seeing the output of an abandoned command.
 * Host: 1 = run (shell command), 2 = stdin data, 3 = stdin EOF, 4 = kill
 * Guest: 1 = output, 2 = exit (u32 status), 3 = hello
 */
struct frame { unsigned int type, req, len; };

static int read_full(int fd, void *p, int n)
{
	int got = 0, r;

	while (got < n) {
		r = read(fd, (char *)p + got, n - got);
		if (r <= 0) { /* host not connected */
			if (got == 0)
				return -1;
			msleep_(20);
			continue;
		}
		got += r;
	}
	return 0;
}

static int write_full(int fd, const void *p, int n)
{
	int r;

	while (n > 0) {
		r = write(fd, p, n);
		if (r <= 0)
			return -1;
		p = (const char *)p + r;
		n -= r;
	}
	return 0;
}

static void send_frame(int fd, unsigned int type, unsigned int req, const void *p, unsigned int len)
{
	struct frame f = { type, req, len };

	write_full(fd, &f, sizeof(f));
	write_full(fd, p, len);
}

static char abuf[65536];

static void set_sigpipe(long handler) /* 0 = default, 1 = ignore */
{
	struct { long handler; unsigned long flags, restorer, mask[2]; } sa = { handler, 0, 0, { 0, 0 } };

	my_syscall4(__NR_rt_sigaction, 13, &sa, 0, 8);
}

static void agent_run(int port, unsigned int req, char *cmd, char **envp)
{
	int in[2], out[2], pid, status = 0, in_open = 1;
	char *argv[] = { "sh", "-c", cmd, 0 };

	pipe(in);
	pipe(out);
	pid = fork();
	if (pid == 0) {
		setsid();
		dup2(in[0], 0);
		dup2(out[1], 1);
		dup2(out[1], 2);
		close(in[0]); close(in[1]); close(out[0]); close(out[1]); close(port);
		set_sigpipe(0);
		execve("/bin/sh", argv, envp);
		_exit(127);
	}
	close(in[0]);
	close(out[1]);
	for (;;) {
		struct pollfd p[2] = { { out[0], POLLIN, 0 }, { port, POLLIN, 0 } };
		int n;

		/* A background child may keep the pipe open; stop when sh is gone. */
		poll(p, 2, 200);
		if (p[0].revents) {
			n = read(out[0], abuf, sizeof(abuf));
			if (n <= 0)
				break;
			send_frame(port, 1, req, abuf, n);
			continue;
		}
		if (p[1].revents & POLLIN) {
			struct frame f;

			if (read_full(port, &f, sizeof(f)) < 0 || f.len > sizeof(abuf))
				continue;
			read_full(port, abuf, f.len);
			if (f.type == 4) {
				/* Stop reading: the next frame belongs to a new command. */
				kill(-pid, 9);
				break;
			} else if (f.req != req) {
				continue;
			} else if (f.type == 2 && in_open) {
				if (write_full(in[1], abuf, f.len) < 0) {
					close(in[1]);
					in_open = 0;
				}
			} else if (f.type == 3 && in_open) {
				close(in[1]);
				in_open = 0;
			}
			continue;
		}
		if (pid && waitpid(pid, &status, WNOHANG) == pid) {
			pid = 0;
			break;
		}
	}
	if (in_open)
		close(in[1]);
	close(out[0]);
	if (pid)
		waitpid(pid, &status, 0);
	status = (status & 0x7f) ? 128 + (status & 0x7f) : (status >> 8) & 0xff;
	send_frame(port, 2, req, &status, 4);
}

static int open_port(void)
{
	char path[96], name[64];
	int i, n;

	for (;;) {
		/* vport<virtio device>p<port> */
		for (i = 0; i < 64; i++) {
			fmt(path, sizeof(path), "/sys/class/virtio-ports/vport%dp%d/name", i / 8, i % 8);
			n = read_file(path, name, sizeof(name));
			if (n <= 0 || strncmp(name, AGENT_PORT_NAME, strlen(AGENT_PORT_NAME)))
				continue;
			path[strlen(path) - 5] = 0;
			fmt(name, sizeof(name), "/dev/%s", strrchr(path, '/') + 1);
			n = open(name, O_RDWR);
			if (n >= 0)
				return n;
		}
		msleep_(200);
	}
}

static int do_agent(char **envp)
{
	int port;

	set_sigpipe(1);
	port = open_port();
	my_syscall3(__NR_fcntl64, port, F_SETFD, FD_CLOEXEC);
	send_frame(port, 3, 0, "2", 1);
	for (;;) {
		struct frame f;

		if (read_full(port, &f, sizeof(f)) < 0) {
			msleep_(50);
			continue;
		}
		if (f.len >= sizeof(abuf))
			continue;
		read_full(port, abuf, f.len);
		abuf[f.len] = 0;
		if (f.type == 1) {
			char *cmd = malloc(f.len + 1);

			memcpy(cmd, abuf, f.len + 1);
			agent_run(port, f.req, cmd, envp);
			free(cmd);
		}
	}
}

int main(int argc, char **argv, char **envp)
{
	const char *me = strrchr(argv[0], '/');

	me = me ? me + 1 : argv[0];
	if (getpid() == 1)
		return do_init();
	if (str_eq(me, "udevd"))
		return do_udevd(argc, argv, envp);
	if (str_eq(me, "udevadm"))
		return do_udevadm(argc, argv);
	if (str_eq(me, "agent"))
		return do_agent(envp);
	return 1;
}
