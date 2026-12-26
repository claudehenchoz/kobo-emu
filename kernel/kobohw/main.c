// SPDX-License-Identifier: GPL-2.0
/*
 * Fake Kobo hardware on top of an ivshmem PCI device: e-ink framebuffer
 * (mxcfb flavour), touch, keys, front light, battery and /dev/ntx_io.
 */
#include <linux/backlight.h>
#include <linux/fb.h>
#include <linux/fs.h>
#include <linux/input.h>
#include <linux/input/mt.h>
#include <linux/kobject.h>
#include <linux/kthread.h>
#include <linux/leds.h>
#include <linux/delay.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/pci.h>
#include <linux/platform_device.h>
#include <linux/power_supply.h>
#include <linux/cpuhotplug.h>
#include <linux/suspend.h>
#include <linux/uaccess.h>
#include "shm.h"
#include "sunxi.h"

static int width = 1264, height = 1680;
module_param(width, int, 0444);
module_param(height, int, 0444);
static int boot_rotate;
module_param(boot_rotate, int, 0444);
/* What each fb rotation shows: 0 upright, 1 clockwise, 2 upside down, 3 counter-clockwise */
static char *rotations = "0123";
module_param(rotations, charp, 0444);
/*
 * Some NTX kernels turn the rotation userspace asks for by 180 degrees and
 * report the result: 1 = odd ones only, 2 = all. Nickel relies on it.
 */
static int rota_quirk;
module_param(rota_quirk, int, 0444);
/* MediaTek's display driver instead of Freescale's */
static bool hwtcon;
module_param(hwtcon, bool, 0444);
/* AllWinner's display driver, see sunxi.c */
static bool sunxi;
module_param(sunxi, bool, 0444);
int sunxi_width, sunxi_height;
bool sunxi_trace;
static bool pen;
module_param(pen, bool, 0444);
static char *touch_protocol = "snow";
module_param(touch_protocol, charp, 0444);
static char *battery_name = "mc13892_bat";
module_param(battery_name, charp, 0444);
/* How the colour of the front light is set; "none", or "off" without any light */
static char *mixer = "lm3630a_led";
module_param(mixer, charp, 0444);
static int color_max = 10;
module_param(color_max, int, 0444);
static bool trace;
module_param(trace, bool, 0644);

#define tr(fmt, ...) do { if (trace) pr_info("kobohw: " fmt, ##__VA_ARGS__); } while (0)

static void *shm;			/* write-combined, i.e. normal memory */
static phys_addr_t shm_phys;
static size_t shm_len;
static struct kobohw_hdr *hdr;
static struct task_struct *poller;
static struct fb_info *fbi;
static struct input_dev *keys, *touch;
static struct power_supply *battery;
static struct platform_device *pd_soc, *pd_bus, *pd_epdc, *pd_bat, *pd_light;

/* ---- framebuffer ------------------------------------------------------- */

struct mxc_rect { u32 top, left, width, height; };
/* The leading fields are the same in every mxcfb_update_data variant. */
struct mxc_upd {
	struct mxc_rect r;
	u32 waveform, mode, marker;
	s32 temp;
	u32 flags;
	s32 dither, quant;	/* v2 only */
	u8 alt[28];
};
/* The same without a temperature, and with other waveform numbers and flags */
struct hwtcon_upd {
	struct mxc_rect r;
	u32 waveform, mode, marker, flags;
	s32 dither;
};
#define MXC_UPD_V1	64
#define MXC_UPD_V1_NTX	68
#define MXC_UPD_V2	72
struct mxc_marker { u32 marker, collision; };

static DEFINE_MUTEX(upd_lock);
static u32 last_marker, last_marker_seq;
static struct { u32 marker, seq; } markers[64];
static unsigned int marker_pos;
static u32 pseudo_palette[16];

static bool host_done(u32 seq)
{
	return (s32)(READ_ONCE(hdr->upd_tail) - seq) >= 0;
}

/* The host advances upd_tail once it has shown the update. */
static void wait_for_seq(u32 seq, unsigned int ms)
{
	unsigned long end = jiffies + msecs_to_jiffies(ms);

	while (!host_done(seq) && time_before(jiffies, end))
		usleep_range(1000, 2000);
}

static void publish_var(struct fb_info *info)
{
	hdr->xres = info->var.xres;
	hdr->yres = info->var.yres;
	hdr->line_length = info->fix.line_length;
	hdr->bpp = info->var.bits_per_pixel;
	hdr->rotate = info->var.rotate;
	hdr->grayscale = info->var.grayscale;
	hdr->yoffset = info->var.yoffset;
}

static void queue_update(struct kobohw_upd *u)
{
	u32 seq;

	if (!strcmp(current->group_leader->comm, "nickel"))
		u->flags |= KOBOHW_FLAG_NICKEL;
	mutex_lock(&upd_lock);
	seq = hdr->upd_head;
	if (seq - READ_ONCE(hdr->upd_tail) >= KOBOHW_UPD_SLOTS) {
		wait_for_seq(seq - KOBOHW_UPD_SLOTS + 1, 1000);
		if (seq - READ_ONCE(hdr->upd_tail) >= KOBOHW_UPD_SLOTS)
			hdr->upd_tail = seq - KOBOHW_UPD_SLOTS + 1;
	}
	((struct kobohw_upd *)(shm + KOBOHW_OFF_UPD))[seq % KOBOHW_UPD_SLOTS] = *u;
	markers[marker_pos % ARRAY_SIZE(markers)].marker = u->marker;
	markers[marker_pos % ARRAY_SIZE(markers)].seq = seq + 1;
	marker_pos++;
	last_marker = u->marker;
	last_marker_seq = seq + 1;
	smp_wmb();
	WRITE_ONCE(hdr->upd_head, seq + 1);
	mutex_unlock(&upd_lock);
}

static int send_update(struct fb_info *info, const struct mxc_upd *u)
{
	struct kobohw_upd out = {
		.top = u->r.top, .left = u->r.left, .width = u->r.width, .height = u->r.height,
		.waveform = u->waveform, .mode = u->mode, .marker = u->marker,
		.flags = u->flags & ~KOBOHW_FLAG_OFFSET,
		.bpp = info->var.bits_per_pixel, .rotate = info->var.rotate,
		.line_length = info->fix.line_length,
		.xres = info->var.xres, .yres = info->var.yres, .yoffset = info->var.yoffset,
		.grayscale = info->var.grayscale, .dither = u->dither,
	};

	if (!u->r.width || !u->r.height ||
	    u->r.left + u->r.width > info->var.xres ||
	    u->r.top + u->r.height > info->var.yres) {
		pr_warn("kobohw: bad update %ux%u+%u+%u on %ux%u\n", u->r.width,
			u->r.height, u->r.left, u->r.top, info->var.xres, info->var.yres);
		return -EINVAL;
	}
	queue_update(&out);
	return 0;
}

int sunxi_send_update(const struct sunxi_update *u)
{
	struct kobohw_upd out = {
		.top = u->top, .left = u->left, .width = u->width, .height = u->height,
		.waveform = u->waveform, .mode = u->full, .marker = u->marker,
		.flags = u->flags | KOBOHW_FLAG_OFFSET,
		.bpp = u->bpp, .rotate = u->rotate, .line_length = u->line_length,
		.xres = u->width_total, .yres = u->height_total, .dither = u->offset,
	};

	queue_update(&out);
	return 0;
}

static void wait_marker(u32 marker)
{
	u32 seq = 0;
	bool found = false;
	int i;

	mutex_lock(&upd_lock);
	for (i = 0; i < ARRAY_SIZE(markers); i++)
		if (markers[i].marker == marker && markers[i].seq &&
		    (!found || (s32)(markers[i].seq - seq) > 0)) {
			seq = markers[i].seq;
			found = true;
		}
	mutex_unlock(&upd_lock);
	if (found)
		wait_for_seq(seq, 2000);
}

static int fix_var(struct fb_var_screeninfo *var)
{
	bool side;

	if (var->rotate > 3)
		var->rotate = 0;
	side = (rotations[var->rotate] - '0') & 1;
	var->xres = side ? height : width;
	var->yres = side ? width : height;
	var->xres_virtual = ALIGN(var->xres, 32);
	var->yres_virtual = ALIGN(var->yres, 128);
	if (var->yoffset + var->yres > var->yres_virtual)
		var->yoffset = 0;
	var->xoffset = 0;
	memset(&var->red, 0, sizeof(var->red) * 4);
	switch (var->bits_per_pixel) {
	case 8:
		var->red.length = var->green.length = var->blue.length = 8;
		break;
	case 16:
		var->red.offset = 11;
		var->red.length = 5;
		var->green.offset = 5;
		var->green.length = 6;
		var->blue.length = 5;
		var->grayscale = 0;
		break;
	case 32:
		var->red.offset = 16;
		var->red.length = 8;
		var->green.offset = 8;
		var->green.length = 8;
		var->blue.length = 8;
		var->transp.offset = 24;
		var->transp.length = 8;
		var->grayscale = 0;
		break;
	default:
		return -EINVAL;
	}
	return 0;
}

void sunxi_wait_marker(u32 marker)
{
	wait_marker(marker);
}

static int khw_check_var(struct fb_var_screeninfo *var, struct fb_info *info)
{
	if (rota_quirk == 2 || (rota_quirk == 1 && (var->rotate & 1)))
		var->rotate ^= 2;
	return fix_var(var);
}

static int khw_set_par(struct fb_info *info)
{
	info->fix.line_length = info->var.xres_virtual * info->var.bits_per_pixel / 8;
	info->fix.visual = info->var.bits_per_pixel == 8 ? FB_VISUAL_STATIC_PSEUDOCOLOR
							 : FB_VISUAL_TRUECOLOR;
	publish_var(info);
	tr("mode %ux%u bpp %u rotate %u\n", info->var.xres, info->var.yres,
	   info->var.bits_per_pixel, info->var.rotate);
	return 0;
}

static int khw_pan(struct fb_var_screeninfo *var, struct fb_info *info)
{
	info->var.yoffset = var->yoffset;
	publish_var(info);
	return 0;
}

static int khw_blank(int blank, struct fb_info *info)
{
	return 0;
}

static ssize_t khw_read(struct fb_info *info, char __user *buf, size_t n, loff_t *pos)
{
	return simple_read_from_buffer(buf, n, pos, info->screen_buffer, info->fix.smem_len);
}

static ssize_t khw_write(struct fb_info *info, const char __user *buf, size_t n, loff_t *pos)
{
	return simple_write_to_buffer(info->screen_buffer, info->fix.smem_len, pos, buf, n);
}

static int khw_mmap(struct fb_info *info, struct vm_area_struct *vma)
{
	vma->vm_page_prot = pgprot_writecombine(vma->vm_page_prot);
	return vm_iomap_memory(vma, info->fix.smem_start, info->fix.smem_len);
}

static int hwtcon_ioctl(struct fb_info *info, unsigned int cmd, unsigned long arg)
{
	/* INIT, DU, GC16, GL16, REAGL, 5, A2 as Freescale numbers them; others are GC16-like */
	static const u8 waveforms[] = { 0, 1, 2, 3, 3, 2, 4 };
	void __user *p = (void __user *)arg;
	struct mxc_upd u = {};
	struct hwtcon_upd h;
	u32 v;
	int ret;

	/* GET_PANEL_INFO; its number spills over into the magic */
	if (_IOC_TYPE(cmd) == ('F' | 1) && _IOC_NR(cmd) == 0x30)
		return clear_user(p, _IOC_SIZE(cmd)) ? -EFAULT : 0;
	if (_IOC_TYPE(cmd) != 'F')
		return -ENOTTY;
	switch (_IOC_NR(cmd)) {
	case 0x2E: /* SEND_UPDATE */
		if (_IOC_SIZE(cmd) != sizeof(h))
			return -EINVAL;
		if (copy_from_user(&h, p, sizeof(h)))
			return -EFAULT;
		u.r = h.r;
		u.waveform = h.waveform < ARRAY_SIZE(waveforms) ? waveforms[h.waveform] : 2;
		u.mode = h.mode;
		u.marker = h.marker;
		/* Tells the host to leave out the colour filter */
		u.flags = h.flags & 0x8000 ? KOBOHW_FLAG_NO_CFA : 0;
		ret = send_update(info, &u);
		tr("hwtcon update %ux%u+%u+%u wfm %u mode %u marker %u flags %x = %d (%s)\n",
		   h.r.width, h.r.height, h.r.left, h.r.top, h.waveform, h.mode,
		   h.marker, h.flags, ret, current->comm);
		return ret;
	case 0x2F: /* WAIT_FOR_UPDATE_COMPLETE */
		if (get_user(v, (u32 __user *)p))
			return -EFAULT;
		wait_marker(v);
		return 0;
	case 0x38: /* temperature */
		return put_user(25, (u32 __user *)p);
	case 0x31: /* power down delay */
	case 0x34: /* paused */
	case 0x51: /* colour filter mode */
		return put_user(0, (u32 __user *)p);
	case 0x20: /* WAITFORVSYNC */
	case 0x26: /* night mode */
	case 0x2B: /* waveform modes */
	case 0x2C: /* temperature */
	case 0x2D: /* auto update mode */
	case 0x30: /* power down delay */
	case 0x33: /* pause */
	case 0x35: /* resume */
	case 0x37: /* WAIT_FOR_UPDATE_SUBMISSION */
	case 0x50: /* colour filter mode */
		return 0;
	}
	pr_info("kobohw: hwtcon ioctl %08x from %s not handled\n", cmd, current->comm);
	return -EINVAL;
}

static int khw_ioctl(struct fb_info *info, unsigned int cmd, unsigned long arg)
{
	void __user *p = (void __user *)arg;
	struct mxc_marker m;
	struct mxc_upd u;
	u32 v;
	int ret;

	if (hwtcon)
		return hwtcon_ioctl(info, cmd, arg);
	if (_IOC_TYPE(cmd) != 'F')
		return -ENOTTY;
	switch (_IOC_NR(cmd)) {
	case 0x2E: /* SEND_UPDATE */
		if (_IOC_SIZE(cmd) != MXC_UPD_V1 && _IOC_SIZE(cmd) != MXC_UPD_V1_NTX &&
		    _IOC_SIZE(cmd) != MXC_UPD_V2)
			return -EINVAL;
		if (copy_from_user(&u, p, _IOC_SIZE(cmd)))
			return -EFAULT;
		if (_IOC_SIZE(cmd) != MXC_UPD_V2)
			u.dither = 0;
		ret = send_update(info, &u);
		tr("update %ux%u+%u+%u wfm %u mode %u marker %u flags %x = %d (%s)\n",
		   u.r.width, u.r.height, u.r.left, u.r.top, u.waveform, u.mode,
		   u.marker, u.flags, ret, current->comm);
		return ret;
	case 0x2F: /* WAIT_FOR_UPDATE_COMPLETE */
	case 0x35:
		if (_IOC_NR(cmd) == 0x35 && _IOC_DIR(cmd) == _IOC_NONE)
			return 0; /* DISABLE_EPDC_ACCESS */
		if (get_user(v, (u32 __user *)p))
			return -EFAULT;
		wait_marker(v);
		if (_IOC_SIZE(cmd) == sizeof(m)) {
			m.marker = v;
			m.collision = 0;
			if (copy_to_user(p, &m, sizeof(m)))
				return -EFAULT;
		}
		return 0;
	case 0x37:
		if (_IOC_DIR(cmd) == _IOC_NONE)
			return 0;
		fallthrough;
	case 0x2B: /* waveform modes */
	case 0x2C: /* temperature */
	case 0x2D: /* auto update mode */
	case 0x30: /* powerdown delay */
	case 0x32: /* update scheme */
	case 0x36:
		return 0;
	case 0x31:
		return put_user(0, (u32 __user *)p);
	case 0x20: /* WAITFORVSYNC, both FBIO and MXCFB flavours */
		return 0;
	}
	pr_info("kobohw: fb ioctl %08x from %s not handled\n", cmd, current->comm);
	return -EINVAL;
}

static const struct fb_ops khw_fb_ops = {
	.owner = THIS_MODULE,
	.fb_check_var = khw_check_var,
	.fb_set_par = khw_set_par,
	.fb_pan_display = khw_pan,
	.fb_blank = khw_blank,
	.fb_read = khw_read,
	.fb_write = khw_write,
	.fb_mmap = khw_mmap,
	.fb_ioctl = khw_ioctl,
};

static int fb_setup(struct device *parent)
{
	struct fb_videomode mode = {
		.refresh = 85, .xres = width, .yres = height, .pixclock = 5000,
	};
	int ret;

	fbi = framebuffer_alloc(0, parent);
	if (!fbi)
		return -ENOMEM;
	fbi->fbops = &khw_fb_ops;
	fbi->pseudo_palette = pseudo_palette;
	strscpy(fbi->fix.id, hwtcon ? "hwtcon" : "mxc_epdc_fb", sizeof(fbi->fix.id));
	fbi->fix.type = FB_TYPE_PACKED_PIXELS;
	fbi->fix.ypanstep = 1;
	fbi->fix.smem_start = shm_phys + KOBOHW_OFF_FB;
	fbi->fix.smem_len = shm_len - KOBOHW_OFF_FB;
	fbi->screen_buffer = shm + KOBOHW_OFF_FB;
	fbi->var.bits_per_pixel = hwtcon ? 8 : 16;
	fbi->var.rotate = boot_rotate;
	fbi->var.activate = FB_ACTIVATE_NOW;
	fix_var(&fbi->var);
	INIT_LIST_HEAD(&fbi->modelist);
	fb_add_videomode(&mode, &fbi->modelist);
	khw_set_par(fbi);
	ret = fb_alloc_cmap(&fbi->cmap, 256, 0);
	if (ret)
		return ret;
	if (sunxi) {
		size_t used = PAGE_ALIGN((size_t)ALIGN(width, 128) * ALIGN(height, 128) * 4);

		sunxi_width = width;
		sunxi_height = height;
		sunxi_trace = trace;
		ret = sunxi_setup(fbi->fix.smem_start, used, fbi->fix.smem_len - used, boot_rotate);
		if (ret)
			return ret;
		fbi->fix.smem_len = used;
	}
	return register_framebuffer(fbi);
}

/* ---- input -------------------------------------------------------------- */

static int input_setup(void)
{
	static const int codes[] = {
		KEY_POWER, KEY_F1 /* sleep cover */, KEY_HOME, 90 /* light */, 193, 194,
	};
	int i, ret;

	keys = input_allocate_device();
	touch = input_allocate_device();
	if (!keys || !touch)
		return -ENOMEM;
	keys->name = "gpio-keys";
	keys->id.bustype = BUS_HOST;
	for (i = 0; i < ARRAY_SIZE(codes); i++)
		input_set_capability(keys, EV_KEY, codes[i]);
	__set_bit(EV_REP, keys->evbit);
	input_set_capability(keys, EV_MSC, MSC_RAW);
	ret = input_register_device(keys);
	if (ret)
		return ret;

	/* The panel reports in landscape: X runs along the long side. */
	touch->name = "cyttsp5_mt";
	touch->id.bustype = BUS_I2C;
	input_set_capability(touch, EV_KEY, BTN_TOUCH);
	input_set_abs_params(touch, ABS_X, 0, height - 1, 0, 0);
	input_set_abs_params(touch, ABS_Y, 0, width - 1, 0, 0);
	input_set_abs_params(touch, ABS_PRESSURE, 0, 255, 0, 0);
	if (strcmp(touch_protocol, "single")) {
		input_set_abs_params(touch, ABS_MT_POSITION_X, 0, height - 1, 0, 0);
		input_set_abs_params(touch, ABS_MT_POSITION_Y, 0, width - 1, 0, 0);
		input_set_abs_params(touch, ABS_MT_TOUCH_MAJOR, 0, 255, 0, 0);
		input_set_abs_params(touch, ABS_MT_WIDTH_MAJOR, 0, 255, 0, 0);
		input_set_abs_params(touch, ABS_MT_PRESSURE, 0, 255, 0, 0);
		input_set_abs_params(touch, ABS_MT_TRACKING_ID, 0, 65535, 0, 0);
	}
	if (!strcmp(touch_protocol, "slots")) {
		if (pen) {
			/* Finger or pen; hovering is a distance above 0. */
			input_set_abs_params(touch, ABS_MT_TOOL_TYPE, 0, MT_TOOL_MAX, 0, 0);
			input_set_abs_params(touch, ABS_MT_DISTANCE, 0, 255, 0, 0);
			input_set_capability(touch, EV_KEY, BTN_STYLUS);
			input_set_capability(touch, EV_KEY, BTN_STYLUS2);
		}
		ret = input_mt_init_slots(touch, 5, 0);
		if (ret)
			return ret;
	}
	return input_register_device(touch);
}

/* ---- light, battery, LED ------------------------------------------------ */

static struct backlight_device *bl_white, *bl_color;

static int white_update(struct backlight_device *bl)
{
	hdr->fl_white = backlight_get_brightness(bl);
	return 0;
}
static const struct backlight_ops white_ops = { .update_status = white_update };
static const struct backlight_ops color_ops = { };

/* The brightest channel counts as the front light level. */
static int rgb_update(struct backlight_device *bl)
{
	static u32 level[4];
	uintptr_t i = (uintptr_t)bl_get_data(bl);

	level[i] = backlight_get_brightness(bl);
	hdr->fl_white = max3(level[1], level[2], level[3]) * 100 / 255;
	return 0;
}
static const struct backlight_ops rgb_ops = { .update_status = rgb_update };

static ssize_t color_show(struct device *d, struct device_attribute *a, char *buf)
{
	return sysfs_emit(buf, "%u\n", hdr->fl_color);
}
static ssize_t color_store(struct device *d, struct device_attribute *a, const char *buf, size_t n)
{
	u32 v;

	if (kstrtou32(buf, 0, &v))
		return -EINVAL;
	hdr->fl_color = min_t(u32, v, color_max);
	return n;
}
static DEVICE_ATTR_RW(color);
static ssize_t max_color_show(struct device *d, struct device_attribute *a, char *buf)
{
	return sysfs_emit(buf, "%d\n", color_max);
}
static DEVICE_ATTR_RO(max_color);

static ssize_t lit_show(struct device *d, struct device_attribute *a, char *buf)
{
	return sysfs_emit(buf, "%u\n", hdr->led);
}
static ssize_t lit_store(struct device *d, struct device_attribute *a, const char *buf, size_t n)
{
	tr("lit <- %.*s\n", (int)n, buf);
	return n;
}
static DEVICE_ATTR_RW(lit);

static const enum power_supply_property bat_props[] = {
	POWER_SUPPLY_PROP_STATUS, POWER_SUPPLY_PROP_CAPACITY,
	POWER_SUPPLY_PROP_VOLTAGE_NOW, POWER_SUPPLY_PROP_TIME_TO_FULL_NOW,
};
static int bat_get(struct power_supply *psy, enum power_supply_property p,
		   union power_supply_propval *v)
{
	switch (p) {
	case POWER_SUPPLY_PROP_STATUS:
		v->intval = !READ_ONCE(hdr->usb_plugged) ? POWER_SUPPLY_STATUS_DISCHARGING :
			READ_ONCE(hdr->bat_capacity) >= 100 ? POWER_SUPPLY_STATUS_FULL :
			POWER_SUPPLY_STATUS_CHARGING;
		return 0;
	case POWER_SUPPLY_PROP_CAPACITY:
		v->intval = clamp_t(u32, READ_ONCE(hdr->bat_capacity), 0, 100);
		return 0;
	case POWER_SUPPLY_PROP_VOLTAGE_NOW:
		v->intval = 3900000;
		return 0;
	case POWER_SUPPLY_PROP_TIME_TO_FULL_NOW:
		v->intval = 3600;
		return 0;
	default:
		return -EINVAL;
	}
}
/* Files that Kobo's kernels add */
static ssize_t charging_show(struct device *d, struct device_attribute *a, char *buf)
{
	return sysfs_emit(buf, "%d\n", !!READ_ONCE(hdr->usb_plugged));
}
static DEVICE_ATTR_RO(charging);
/* Firmware 6 suspends only if this is exactly "NONE". */
static ssize_t charger_type_show(struct device *d, struct device_attribute *a, char *buf)
{
	return sysfs_emit(buf, "%s\n", READ_ONCE(hdr->usb_plugged) ? "SDP" : "NONE");
}
static DEVICE_ATTR_RO(charger_type);

static struct power_supply_desc bat_desc = {
	.type = POWER_SUPPLY_TYPE_BATTERY,
	.properties = bat_props, .num_properties = ARRAY_SIZE(bat_props),
	.get_property = bat_get,
};

static int led_set(struct led_classdev *c, enum led_brightness b)
{
	hdr->led = b;
	return 0;
}
static int no_led_set(struct led_classdev *c, enum led_brightness b)
{
	return 0;
}
static struct led_classdev mixer_led = { .max_brightness = 255, .brightness_set_blocking = no_led_set };
static struct led_classdev led = { .name = "LED", .max_brightness = 1, .brightness_set_blocking = led_set };

static int misc_setup(void)
{
	struct backlight_properties bp = { .type = BACKLIGHT_RAW, .max_brightness = 100 };
	struct device *d;
	int ret;

	ret = device_create_file(&pd_light->dev, &dev_attr_lit);
	ret = ret ?: led_classdev_register(&pd_light->dev, &led);
	if (ret)
		return ret;
	if (strcmp(mixer, "off")) {
		bl_white = backlight_device_register("mxc_msp430.0", &pd_light->dev, NULL, &white_ops, &bp);
		if (IS_ERR(bl_white))
			return PTR_ERR(bl_white);
	}
	d = NULL;
	if (!strcmp(mixer, "rgb") || !strcmp(mixer, "rgb1")) {
		/* One LED driver channel per colour, up to 255 each */
		static const char * const names[][3] = {
			{ "lm3630a_led", "lm3630a_leda", "lm3630a_ledb" },
			{ "lm3630a_led1a", "lm3630a_led1b", "lm3630a_ledb" },
		};
		int i;

		bp.max_brightness = 255;
		for (i = 0; i < 3; i++)
			backlight_device_register(names[!strcmp(mixer, "rgb1")][i], &pd_light->dev,
						  (void *)(uintptr_t)(i + 1), &rgb_ops, &bp);
	} else if (strstarts(mixer, "aw99703") || strstarts(mixer, "lm36922")) {
		mixer_led.name = mixer;
		ret = led_classdev_register(&pd_light->dev, &mixer_led);
		d = mixer_led.dev;
	} else if (strcmp(mixer, "none") && strcmp(mixer, "off")) {
		bl_color = backlight_device_register(mixer, &pd_light->dev, NULL, &color_ops, &bp);
		if (IS_ERR(bl_color))
			return PTR_ERR(bl_color);
		d = &bl_color->dev;
	}
	if (d) {
		ret = ret ?: device_create_file(d, &dev_attr_color);
		ret = ret ?: device_create_file(d, &dev_attr_max_color);
	}
	if (ret)
		return ret;
	bat_desc.name = battery_name;
	battery = power_supply_register(&pd_bat->dev, &bat_desc, NULL);
	if (IS_ERR(battery))
		return PTR_ERR(battery);
	return device_create_file(&battery->dev, &dev_attr_charging) ?:
	       device_create_file(&battery->dev, &dev_attr_charger_type);
}

/* ---- /dev/ntx_io -------------------------------------------------------- */

static long ntx_ioctl(struct file *f, unsigned int cmd, unsigned long arg)
{
	u32 __user *p = (u32 __user *)arg;

	switch (cmd) {
	case 108: /* CM_USB_Plug_IN */
		return put_user(hdr->usb_plugged, p);
	case 204: /* CM_CHARGE_STATUS */
		return put_user(hdr->usb_plugged, p);
	case 242: /* CM_FRONT_LIGHT_AVAILABLE */
		return put_user(bl_white != NULL, p);
	case 241: /* front light, value passed directly */
		if (!bl_white)
			return -ENODEV;
		hdr->fl_white = min_t(u32, arg, 100);
		bl_white->props.brightness = hdr->fl_white;
		return 0;
	}
	pr_info("kobohw: ntx_io ioctl %u (0x%x) arg %lx from %s\n", cmd, cmd, arg, current->comm);
	return 0;
}
static const struct file_operations ntx_fops = {
	.owner = THIS_MODULE, .unlocked_ioctl = ntx_ioctl, .llseek = noop_llseek,
};
static struct miscdevice ntx_misc = { .minor = MISC_DYNAMIC_MINOR, .name = "ntx_io", .fops = &ntx_fops };

/* ---- /sys/power/state-extended ------------------------------------------ */

static u32 state_extended;
static ssize_t state_extended_show(struct kobject *k, struct kobj_attribute *a, char *buf)
{
	return sysfs_emit(buf, "%u\n", state_extended);
}
static ssize_t state_extended_store(struct kobject *k, struct kobj_attribute *a,
				    const char *buf, size_t n)
{
	if (kstrtou32(buf, 0, &state_extended))
		return -EINVAL;
	hdr->power_state = state_extended;
	return n;
}
static struct kobj_attribute state_ext_attr =
	__ATTR(state-extended, 0644, state_extended_show, state_extended_store);

/* ---- used by the stand-in storage module --------------------------------- */

void kobohw_export_storage(bool on);
void kobohw_export_storage(bool on)
{
	WRITE_ONCE(hdr->usb_exported, on);
}
EXPORT_SYMBOL_GPL(kobohw_export_storage);

/* ---- suspend to RAM ------------------------------------------------------ */

/*
 * With state-extended set the touch controller is off: Nickel's real sleep.
 * Without it Nickel only naps between touches.
 */
static bool input_pending(void)
{
	u32 tail = hdr->inp_tail, head = READ_ONCE(hdr->inp_head);

	smp_rmb();
	while (state_extended && tail != head) {
		struct kobohw_inp *e = shm + KOBOHW_OFF_INP;

		if (e[tail % KOBOHW_INP_SLOTS].dev != 1)
			break;
		WRITE_ONCE(hdr->inp_tail, ++tail);
	}
	return tail != head;
}

/* Sleeps for about 20 ms with interrupts masked; the pending timer ends WFI. */
static void nap(void)
{
	u32 freq;

	asm volatile("mrc p15, 0, %0, c14, c0, 0" : "=r" (freq));
	asm volatile("mcr p15, 0, %0, c14, c3, 0" : : "r" (freq / 50)); /* CNTV_TVAL */
	asm volatile("mcr p15, 0, %0, c14, c3, 1" : : "r" (1));		/* CNTV_CTL */
	isb();
	dsb(sy);
	wfi();
	asm volatile("mcr p15, 0, %0, c14, c3, 1" : : "r" (0));
	isb();
}

static int khw_pm_valid(suspend_state_t state)
{
	return state == PM_SUSPEND_MEM || state == PM_SUSPEND_STANDBY;
}

/* From the decision to sleep until everything runs again */
static bool suspending;
/* The part of it in which processor cores are turned off */
static bool sleeping;

/*
 * Runs before anything is suspended. The host may only talk to us while
 * "suspended" is clear, since the virtio devices are reset during a suspend.
 */
static int khw_pm_begin(suspend_state_t state)
{
	sleeping = true;
	WRITE_ONCE(hdr->suspended, 1);
	smp_mb(); /* pairs with the host setting stay_awake, then reading suspended */
	if (!READ_ONCE(hdr->stay_awake))
		return 0;
	WRITE_ONCE(hdr->suspended, 0);
	return -EBUSY;
}

/*
 * Refuses to sleep during a command before all processes are frozen, which can
 * take long. Firmware 6 tries again and again.
 */
static int khw_pm_notify(struct notifier_block *nb, unsigned long event, void *data)
{
	if (event == PM_SUSPEND_PREPARE) {
		if (READ_ONCE(hdr->stay_awake))
			return NOTIFY_BAD;
		WRITE_ONCE(suspending, true);
	} else if (event == PM_POST_SUSPEND) {
		WRITE_ONCE(suspending, false);
	}
	return NOTIFY_DONE;
}

static struct notifier_block khw_pm_nb = { .notifier_call = khw_pm_notify };

/*
 * Firmware 6 turns processor cores off to save power, which would only make
 * the emulator slower. Sleep still has to turn them off.
 */
static int keep_core(unsigned int cpu)
{
	return READ_ONCE(sleeping) ? 0 : -EBUSY;
}

static int khw_pm_enter(suspend_state_t state)
{
	u32 plugged = READ_ONCE(hdr->usb_plugged);

	if (state_extended)
		WRITE_ONCE(hdr->suspended, 2);
	while (!input_pending() && !READ_ONCE(hdr->stay_awake) &&
	       READ_ONCE(hdr->usb_plugged) == plugged)
		nap();
	return 0;
}

static void khw_pm_end(void)
{
	sleeping = false;
	WRITE_ONCE(hdr->suspended, 0);
}

static const struct platform_suspend_ops khw_pm_ops = {
	.valid = khw_pm_valid, .begin = khw_pm_begin,
	.enter = khw_pm_enter, .end = khw_pm_end,
};

/* ---- host polling ------------------------------------------------------- */

static int poll_fn(void *unused)
{
	u32 plugged = hdr->usb_plugged, cap = hdr->bat_capacity;

	while (!kthread_should_stop()) {
		u32 tail = hdr->inp_tail;

		/*
		 * On the way into sleep nobody reads events any more. They
		 * stay in the queue and end the sleep as soon as it begins:
		 * Nickel ignores a button after a sleep that failed. Commands
		 * cannot wait for that.
		 */
		if (READ_ONCE(suspending)) {
			if (READ_ONCE(hdr->stay_awake))
				pm_system_wakeup();
			usleep_range(5000, 8000);
			continue;
		}
		while (tail != READ_ONCE(hdr->inp_head)) {
			struct kobohw_inp *e = shm + KOBOHW_OFF_INP;

			smp_rmb();
			e += tail % KOBOHW_INP_SLOTS;
			if (e->dev == 1 && e->type == EV_SYN && e->code == SYN_MT_REPORT)
				input_mt_sync(touch);
			else
				input_event(e->dev ? touch : keys, e->type, e->code, e->value);
			WRITE_ONCE(hdr->inp_tail, ++tail);
		}
		if (plugged != READ_ONCE(hdr->usb_plugged) || cap != READ_ONCE(hdr->bat_capacity)) {
			plugged = hdr->usb_plugged;
			cap = hdr->bat_capacity;
			power_supply_changed(battery);
		}
		usleep_range(5000, 8000);
	}
	return 0;
}

/* ---- PCI glue ----------------------------------------------------------- */

static struct platform_device *mkdev_child(const char *name, int id, struct device *parent)
{
	struct platform_device_info pi = { .name = name, .id = id, .parent = parent };

	return platform_device_register_full(&pi);
}

static int khw_probe(struct pci_dev *pdev, const struct pci_device_id *id)
{
	int ret = pci_enable_device(pdev);

	if (ret)
		return ret;
	shm_phys = pci_resource_start(pdev, 2);
	shm_len = pci_resource_len(pdev, 2);
	shm = memremap(shm_phys, shm_len, MEMREMAP_WC);
	if (!shm)
		return -ENOMEM;
	hdr = shm;
	hdr->version = KOBOHW_VERSION;
	if (!hdr->bat_capacity)
		hdr->bat_capacity = 80;

	/* Same sysfs paths as the NXP kernels, which the firmware hardcodes. */
	pd_soc = mkdev_child("soc", PLATFORM_DEVID_NONE, NULL);
	pd_bus = mkdev_child("2000000.aips-bus", PLATFORM_DEVID_NONE, &pd_soc->dev);
	pd_epdc = mkdev_child("20f4000.epdc", PLATFORM_DEVID_NONE, &pd_bus->dev);
	pd_bat = mkdev_child("pmic_battery", 1, NULL);
	pd_light = mkdev_child("pmic_light", 1, NULL);
	if (IS_ERR(pd_soc) || IS_ERR(pd_bus) || IS_ERR(pd_epdc) || IS_ERR(pd_bat) || IS_ERR(pd_light))
		return -ENODEV;

	ret = fb_setup(&pd_epdc->dev);
	ret = ret ?: input_setup();
	ret = ret ?: misc_setup();
	ret = ret ?: misc_register(&ntx_misc);
	ret = ret ?: sysfs_create_file(power_kobj, &state_ext_attr.attr);
	if (ret) {
		dev_err(&pdev->dev, "setup failed: %d\n", ret);
		return ret;
	}
	ret = cpuhp_setup_state_nocalls(CPUHP_AP_ONLINE_DYN, "kobohw", NULL, keep_core);
	if (ret < 0)
		return ret;
	suspend_set_ops(&khw_pm_ops);
	ret = register_pm_notifier(&khw_pm_nb);
	if (ret)
		return ret;
	poller = kthread_run(poll_fn, NULL, "kobohw");
	smp_wmb();
	hdr->splash = 1;
	hdr->magic = KOBOHW_MAGIC;
	dev_info(&pdev->dev, "%dx%d panel, %zu MiB shared\n", width, height, shm_len >> 20);
	return PTR_ERR_OR_ZERO(poller);
}

static const struct pci_device_id khw_ids[] = { { PCI_DEVICE(0x1af4, 0x1110) }, { } };
MODULE_DEVICE_TABLE(pci, khw_ids);

/* No remove: the hardware does not go away while the guest runs. */
static struct pci_driver khw_driver = { .name = "kobohw", .id_table = khw_ids, .probe = khw_probe };
builtin_pci_driver(khw_driver);

MODULE_DESCRIPTION("Fake Kobo e-reader hardware");
MODULE_LICENSE("GPL");
