mod agent;
mod device;
mod firmware;
mod image;
mod panel;
mod paths;
mod qmp;
mod session;
mod shm;
mod tools;
mod viewer;

use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};

use agent::{Agent, Awake};
use device::{Device, Protocol};
use paths::Paths;
use session::Session;
use shm::{Hdr, InputEvent, Shm};

/// Runs real Kobo firmware in QEMU.
///
/// Quick start: `doctor`, `start`, `screenshot page.png`, `tap X Y`, `poweroff`.
/// AGENTS.md next to this program explains how to test and measure apps.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Device profile, see devices/
    #[arg(short, long, global = true, default_value = "libra-h2o")]
    device: String,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Download the latest firmware and build the device's storage
    Setup {
        /// Same as --device
        model: Option<String>,
        /// Rebuild even if it exists; this erases the emulated device
        #[arg(long)]
        force: bool,
        /// Use this update package instead of the latest one
        #[arg(long)]
        firmware: Option<PathBuf>,
    },
    /// Check whether this computer has what the emulator needs
    Doctor,
    /// Start the device in the background and wait until it is ready; sets it up if needed
    Start {
        /// Same as --device
        model: Option<String>,
        /// Continue from a snapshot instead of booting
        #[arg(long)]
        snapshot: Option<String>,
        /// Start from the state right after setup; erases everything on the device
        #[arg(long, conflicts_with = "snapshot")]
        fresh: bool,
        /// Open a window
        #[arg(long)]
        window: bool,
        /// Log every screen update and unknown hardware access
        #[arg(long)]
        trace: bool,
    },
    /// Show whether the device runs, its firmware and its screen size
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Time how fast the screen reacts: measure key next, measure tap 600 800
    Measure {
        /// How often to repeat the action
        #[arg(short = 'n', long, default_value_t = 1)]
        count: u32,
        /// The reaction is over when the screen rests this long, in milliseconds
        #[arg(long, default_value_t = 700)]
        quiet: u64,
        /// Seconds to wait for a first screen update
        #[arg(long, default_value_t = 5)]
        limit: u64,
        #[arg(long)]
        json: bool,
        /// tap, swipe, key, pen or exec, with its arguments
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        action: Vec<String>,
    },
    /// Boot the device in the foreground, with a window
    Run {
        /// Same as --device
        model: Option<String>,
        /// Log every screen update and unknown hardware access
        #[arg(long)]
        trace: bool,
        /// Do not open a window
        #[arg(long)]
        headless: bool,
        /// Continue from a snapshot instead of booting
        #[arg(long)]
        snapshot: Option<String>,
    },
    /// Save or restore the running device, including what is on its screen
    Snapshot {
        #[command(subcommand)]
        action: SnapshotCmd,
    },
    /// Go back to the state right after setup; erases everything on the device
    Reset,
    /// Show the system log
    Logs {
        /// Keep printing new lines
        #[arg(short, long)]
        follow: bool,
    },
    /// Type commands to run in the guest
    Shell,
    /// Run a shell command in the guest
    Exec {
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Copy a file into the guest
    Push { from: PathBuf, to: String },
    /// Copy a file out of the guest
    Pull { from: String, to: PathBuf },
    /// Drag from one panel position to another
    Swipe {
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        /// Milliseconds
        #[arg(long, default_value_t = 200)]
        duration: u64,
    },
    /// Draw a line with the pen: X1 Y1 X2 Y2 ...
    Pen {
        #[arg(required = true)]
        points: Vec<u32>,
        #[arg(long, value_enum, default_value = "write")]
        tool: Pen,
    },
    /// List the supported models
    Devices,
    /// Touch the screen at a pixel position
    Tap {
        x: u32,
        y: u32,
        /// How long to hold, in milliseconds
        #[arg(long, default_value_t = 80)]
        hold: u64,
    },
    /// Press a button: power, cover, home, light, prev or next
    Key {
        name: String,
        #[arg(long, default_value_t = 80)]
        hold: u64,
    },
    /// Join the emulated network and keep Wi-Fi on, or forget it; restarts the device
    Wifi { state: Switch },
    /// Plug the USB cable in or out: computer, charger or unplug
    Usb { what: String },
    /// Wait until Nickel shows its first page
    Wait {
        /// Wait until the device has gone to sleep instead
        #[arg(long)]
        asleep: bool,
        /// Wait until the screen has stopped changing instead
        #[arg(long, conflicts_with = "asleep")]
        still: bool,
        /// Give up after this many seconds
        #[arg(long, default_value_t = 180)]
        limit: u64,
    },
    /// Install KoboRoot.tgz packages with the firmware's own updater. The names
    /// nickelmenu and nickeldbus download these mods
    Install {
        #[arg(required = true)]
        packages: Vec<PathBuf>,
    },
    /// Restart the device and wait for Nickel
    Reboot,
    #[command(hide = true)]
    SetClock,
    /// Shut the device down cleanly
    Poweroff {
        /// Stop the emulator at once, e.g. when the device hangs
        #[arg(long)]
        force: bool,
    },
    /// Save what the panel shows as a PNG
    Screenshot { file: PathBuf },
}

#[derive(Clone, Copy, PartialEq, clap::ValueEnum)]
enum Switch {
    On,
    Off,
}

#[derive(Subcommand)]
enum SnapshotCmd {
    Save { name: String },
    Load { name: String },
    Delete { name: String },
    List,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let name = match &cli.command {
        Cmd::Setup { model: Some(model), .. } | Cmd::Run { model: Some(model), .. } | Cmd::Start { model: Some(model), .. } => model,
        _ => &cli.device,
    };
    let paths = Paths::new(name)?;
    if matches!(cli.command, Cmd::Doctor) {
        return tools::doctor(&paths);
    }
    let device = Device::load(&paths.profiles, name)?;
    paths.create()?;
    match cli.command {
        Cmd::Doctor => unreachable!(),
        Cmd::Start { trace, window, snapshot, fresh, .. } => {
            let snapshot = if fresh { Some(session::FACTORY) } else { snapshot.as_deref() };
            tools::start(&paths, &device, trace, window, snapshot)
        }
        Cmd::Status { json } => tools::status(&paths, &device, json),
        Cmd::Measure { count, quiet, limit, json, action } => {
            let words = ["kobo-emu".to_owned()].into_iter().chain(action);
            let command = Cli::try_parse_from(words).unwrap_or_else(|e| e.exit()).command;
            let mut act = || match &command {
                Cmd::Tap { x, y, hold } => tap(&paths, &device, *x, *y, *hold),
                Cmd::Swipe { x1, y1, x2, y2, duration } => swipe(&paths, &device, (*x1, *y1), (*x2, *y2), *duration),
                Cmd::Pen { points, tool } => draw(&paths, &device, *tool, points),
                Cmd::Key { name, hold } => key(&paths, name, *hold),
                Cmd::Exec { command } => guest(&paths, &command.join(" ")).map(drop),
                _ => bail!("can only measure tap, swipe, key, pen and exec"),
            };
            tools::measure(&paths, count, Duration::from_millis(quiet), Duration::from_secs(limit), json, &mut act)
        }
        Cmd::Setup { force, firmware, .. } => setup(&paths, &device, force, firmware),
        Cmd::Run { trace, headless, snapshot, .. } => run(&paths, &device, trace, headless, snapshot.as_deref()),
        Cmd::Snapshot { action } => match action {
            SnapshotCmd::Save { name } => session::save(&paths, &name),
            SnapshotCmd::Load { name } => session::load(&paths, &name),
            SnapshotCmd::Delete { name } => session::delete(&paths, &name),
            SnapshotCmd::List => {
                session::list(&paths)?.iter().for_each(|name| println!("{name}"));
                Ok(())
            }
        },
        Cmd::Reset => {
            session::load(&paths, session::FACTORY)?;
            wait_for_nickel(&paths, START_LIMIT)
        }
        Cmd::Logs { follow } => logs(&paths, follow),
        Cmd::Shell => shell(&paths),
        Cmd::Exec { command } => {
            let mut agent = Agent::connect(&paths.run)?;
            let status = agent.run(
                &command.join(" "),
                &mut io::empty(),
                &mut io::stdout(),
                Duration::from_secs(600),
            )?;
            drop(agent);
            std::process::exit(status);
        }
        Cmd::Devices => {
            for name in Device::names(&paths.profiles)? {
                let device = Device::load(&paths.profiles, &name)?;
                let panel = format!("{} x {}, {} dpi", device.panel.width, device.panel.height, device.panel.dpi);
                println!("{name:<16} {panel:<22} {}", device.name);
                if device.has_firmware_6 {
                    println!("{:<16} {panel:<22} {}, firmware 6", format!("{name}-6"), device.name);
                }
            }
            Ok(())
        }
        Cmd::Push { from, to } => push(&paths, &from, &to),
        Cmd::Pull { from, to } => pull(&paths, &from, &to),
        Cmd::Swipe { x1, y1, x2, y2, duration } => swipe(&paths, &device, (x1, y1), (x2, y2), duration),
        Cmd::Pen { points, tool } => draw(&paths, &device, tool, &points),
        Cmd::Tap { x, y, hold } => tap(&paths, &device, x, y, hold),
        Cmd::Key { name, hold } => key(&paths, &name, hold),
        Cmd::Wifi { state } => wifi(&paths, &device, state),
        Cmd::Usb { what } => usb(&paths, &device, &what),
        Cmd::Wait { asleep: true, limit, .. } => wait_for_sleep(&paths, Duration::from_secs(limit)),
        Cmd::Wait { still: true, limit, .. } => tools::wait_until_still(&paths, Duration::from_millis(700), Duration::from_secs(limit)),
        Cmd::Wait { limit, .. } => wait_for_nickel(&paths, Duration::from_secs(limit)),
        Cmd::Install { packages } => install(&paths, &packages),
        Cmd::SetClock => session::set_clock(&paths),
        Cmd::Reboot => reboot(&paths),
        Cmd::Poweroff { force: true } => kill(&paths),
        Cmd::Poweroff { .. } => poweroff(&paths),
        Cmd::Screenshot { file } => screenshot(&paths, &device, &file),
    }
}

fn setup(paths: &Paths, device: &Device, force: bool, firmware: Option<PathBuf>) -> Result<()> {
    tools::check(paths)?;
    build_disk(paths, device, force, firmware.clone())?;
    println!("First boot, to create the local account");
    if let Err(e) = first_boot(paths, device) {
        // Seen once on firmware 6: the guest stopped answering.
        eprintln!("The first boot failed ({e:#}), trying again");
        build_disk(paths, device, true, firmware)?;
        first_boot(paths, device)?;
    }
    session::save_factory(paths)?;
    Ok(fs::remove_file(unfinished(paths))?)
}

/// Exists while `setup` has not come to its end. The device would start with
/// Kobo's sign-in.
fn unfinished(paths: &Paths) -> PathBuf {
    paths.state.join("setup-unfinished")
}

/// Set for the emulator that `setup` itself starts.
const IN_SETUP: &str = "KOBO_EMU_SETUP";

/// Firmware 6 needs more than a minute, on a busy PC several.
const START_LIMIT: Duration = Duration::from_secs(300);
const DATABASE: &str = "/mnt/onboard/.kobo/KoboReader.sqlite";

/// Nickel creates its database on the first start. Adding a user to it skips
/// the sign-in, which needs Kobo's servers and a real serial number.
fn first_boot(paths: &Paths, device: &Device) -> Result<()> {
    let _ = fs::remove_file(paths.shm());
    let log_file = paths.state.join("first-boot.log");
    let log = File::create(&log_file)?;
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--device", &paths.name, "run", "--headless"])
        .env(IN_SETUP, "1")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    let started = wait_for_nickel_while(paths, START_LIMIT, &mut || {
        if let Some(status) = child.try_wait()? {
            bail!("the emulator stopped ({status}):\n{}", fs::read_to_string(&log_file)?.trim());
        }
        Ok(())
    });
    let result = started.and_then(|()| add_account(paths, device));
    let stopped = result.is_ok() && poweroff(paths).is_ok();
    if !stopped {
        let _ = child.kill();
    }
    child.wait()?;
    if result.is_ok() && !stopped {
        bail!("the device did not shut down after its first boot");
    }
    result
}

/// Sets whether Nickel knows our network and so joins it. Nickel must not run.
fn set_network(paths: &Paths, device: &Device, known: Switch) -> Result<()> {
    let file = if device.firmware_6 { "/mnt/onboard/.kobo/wpa_supplicant.conf" } else { "/etc/wpa_supplicant/wpa_supplicant.conf" };
    let mut text = String::from("ctrl_interface=/var/run/wpa_supplicant\nupdate_config=1\n");
    if known == Switch::On {
        text += "\nnetwork={\n\tssid=\"Kobo Emulator\"\n\tkey_mgmt=NONE\n}\n";
    }
    guest(paths, &format!("printf %s {} > {file}; sync", shell_quote(&text))).map(drop)
}

fn wifi(paths: &Paths, device: &Device, state: Switch) -> Result<()> {
    const CONF: &str = "'/mnt/onboard/.kobo/Kobo/Kobo eReader.conf'";
    guest(paths, "killall sickel nickel; sleep 1")?;
    set_network(paths, device, state)?;
    // Nickel's own setting for developers
    let on = "^ForceWifiOn=";
    guest(paths, &format!("sed -i '/{on}/d' {CONF}"))?;
    if state == Switch::On {
        guest(paths, &format!(
            "grep -q '^.DeveloperSettings' {CONF} || printf '\n[DeveloperSettings]\n' >> {CONF}; \
             sed -i 's/^.DeveloperSettings.*/&\\nForceWifiOn=true/' {CONF}"
        ))?;
    }
    reboot(paths)?;
    if state == Switch::Off {
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while guest(paths, "ifconfig | grep -q 'inet addr:10.0.2'").is_err() {
        if Instant::now() > deadline {
            bail!("the device does not connect; try the Wi-Fi settings on its screen");
        }
        sleep(Duration::from_millis(500));
    }
    Ok(())
}

fn add_account(paths: &Paths, device: &Device) -> Result<()> {
    guest(paths, "killall sickel nickel; sleep 1; sync")?;
    set_network(paths, device, Switch::On)?;
    let local = paths.state.join("KoboReader.sqlite");
    let wal = paths.state.join("KoboReader.sqlite-wal");
    pull(paths, DATABASE, &local)?;
    pull(paths, &format!("{DATABASE}-wal"), &wal)?;
    let db = rusqlite::Connection::open(&local)?;
    db.execute(
        "INSERT INTO user (UserID, UserKey, UserDisplayName, UserEmail) VALUES (?1, '', 'Emulator', 'emulator@localhost')",
        ["00000000-0000-0000-0000-000000000001"],
    )?;
    db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    db.close().map_err(|(_, e)| e)?;
    guest(paths, &format!("rm -f {DATABASE}-wal {DATABASE}-shm"))?;
    push(paths, &local, DATABASE)?;
    fs::remove_file(&local)?;
    let _ = fs::remove_file(&wal);
    Ok(())
}

/// Nickel stops the boot animation when its first page is ready.
/// The kernel suspends well after the screen says so: Nickel turns Wi-Fi off first.
fn wait_for_sleep(paths: &Paths, limit: Duration) -> Result<()> {
    let shm = Shm::open(&paths.shm())?;
    let deadline = Instant::now() + limit;
    while !shm.asleep() {
        if Instant::now() > deadline {
            bail!("the device did not go to sleep");
        }
        sleep(Duration::from_millis(200));
    }
    Ok(())
}

fn wait_for_nickel(paths: &Paths, limit: Duration) -> Result<()> {
    wait_for_nickel_while(paths, limit, &mut || Ok(()))
}

/// Stops with the error of `check`, e.g. that the emulator has ended.
fn wait_for_nickel_while(paths: &Paths, limit: Duration, check: &mut dyn FnMut() -> Result<()>) -> Result<()> {
    let deadline = Instant::now() + limit;
    let ready = "names=$(cat /proc/[0-9]*/comm 2> /dev/null); echo \"$names\" | grep -qx nickel && \
                 ! echo \"$names\" | grep -q 'animator.sh' && [ -d /mnt/onboard/.kobo ] && \
                 [ $(cut -d. -f1 /proc/uptime) -gt 10 ]";
    loop {
        let up = Shm::open(&paths.shm()).is_ok_and(|shm| shm.ready())
            && Agent::connect(&paths.run)
                .and_then(|mut agent| agent.run(ready, &mut io::empty(), &mut io::sink(), Duration::from_secs(15)))
                .is_ok_and(|status| status == 0);
        if up {
            return wait_for_page(paths);
        }
        check()?;
        if Instant::now() > deadline {
            bail!("Nickel did not start, see {}", paths.state.join("console.log").display());
        }
        sleep(Duration::from_millis(500));
    }
}

/// Waits for Nickel's first picture and then for the screen to settle.
fn wait_for_page(paths: &Paths) -> Result<()> {
    let shm = Shm::open(&paths.shm())?;
    let (mut last, mut since) = (shm.get(Hdr::UpdHead), Instant::now());
    let deadline = Instant::now() + Duration::from_secs(240);
    while Instant::now() < deadline {
        sleep(Duration::from_millis(50));
        // Firmware 6 starts with a black screen while it loads.
        let blank = || fs::read(paths.panel()).is_ok_and(|panel| panel.iter().all(|p| *p == panel[0]));
        if shm.redrawn(&mut last) || shm.get(Hdr::Splash) != 0 || blank() {
            since = Instant::now();
        } else if since.elapsed() > Duration::from_millis(1500) {
            return Ok(());
        }
    }
    bail!("the screen does not settle")
}

fn pull(paths: &Paths, from: &str, to: &Path) -> Result<()> {
    let mut file = File::create(to)?;
    let quoted = shell_quote(from);
    let status = Agent::connect(&paths.run)?.run(&format!("cat {quoted}"), &mut io::empty(), &mut file, Duration::from_secs(600))?;
    if status != 0 {
        fs::remove_file(to)?;
        bail!("cannot read {from} in the guest");
    }
    Ok(())
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn build_disk(paths: &Paths, device: &Device, force: bool, firmware: Option<PathBuf>) -> Result<()> {
    let _lock = lock_device(paths)?;
    if paths.disk().exists() && !unfinished(paths).exists() && !force {
        bail!("{} is already set up; --force erases it and starts over", device.name);
    }
    File::create(unfinished(paths))?;
    let firmware = match firmware {
        Some(file) => file,
        None => firmware::download(&paths.cache.join("firmware"), &firmware::find_url(&paths.cache.join("firmware"), device)?)?,
    };
    let version = firmware::version_of(&firmware.to_string_lossy())?;
    println!("Building {} with firmware {version}", device.name);
    image::build(
        &image::Inputs {
            device,
            firmware: &firmware,
            version: &version,
            guest_binary: &paths.guest.join("kobo-guest"),
            modules: &paths.guest.join("stubs"),
        },
        &paths.disk(),
    )?;
    Ok(fs::write(paths.state.join("firmware"), version)?)
}

/// Stops QEMU when the emulator exits for any reason.
struct Qemu(Child);
impl Qemu {
    fn stop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Drop for Qemu {
    fn drop(&mut self) {
        self.stop();
    }
}

/// `state` is a saved machine to continue instead of booting.
fn start_qemu(paths: &Paths, device: &Device, trace: bool, state: Option<&Path>) -> Result<Qemu> {
    let arg = |p: &Path| p.display().to_string();
    let mut append = format!(
        "console=ttyAMA0 loglevel=6 kobo_root=/dev/mmcblk0p{} kobohw={}",
        image::root_partition(device),
        device.driver_options()
    );
    if trace {
        append += ",trace:1";
    }
    let mut command = Command::new(paths::qemu(paths));
    // SAFETY: prctl is async-signal-safe. QEMU must not outlive us, even if we
    // are killed.
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    if let Some(state) = state {
        // QEMU before 8.2 has no "file:".
        command.args(["-incoming", &format!("exec:cat {}", shell_quote(&arg(state)))]);
    }
    // A snapshot needs the machine it was made with, also after a QEMU update.
    let made_with = state.map(|state| fs::read_to_string(state.with_file_name("machine")).ok());
    let machine = made_with.clone().flatten().unwrap_or_else(|| "virt".to_owned());
    // Network boot is of no use, and its ROM is not always installed. Early
    // snapshots have it, and the card in another slot.
    let early = made_with == Some(None);
    let mark = paths.run.join(session::EARLY);
    if early { fs::write(mark, "")? } else { let _ = fs::remove_file(mark); }
    let network = if early {
        vec!["-nic", "user,model=virtio-net-pci,hostname=kobo"]
    } else {
        vec!["-netdev", "user,id=net,hostname=kobo", "-device", "virtio-net-pci,netdev=net,romfile="]
    };
    let child = command
        .args(["-M", &format!("{machine},highmem=off"), "-cpu", "cortex-a15", "-display", "none", "-monitor", "none"])
        .args(["-m", &device.hardware.ram_mib.to_string(), "-smp", &device.hardware.cpus.to_string()])
        .args(["-kernel", &arg(&paths.guest.join("zImage"))])
        .args(["-initrd", &arg(&paths.guest.join("initramfs.gz"))])
        .args(["-append", &append])
        .args(["-serial", &format!("file:{}", arg(&paths.state.join("console.log")))])
        .args(["-qmp", &format!("unix:{},server=on,wait=off", arg(&paths.run.join("qmp.sock")))])
        .args(["-object", &format!("memory-backend-file,id=shm,share=on,size={},mem-path={}", shm::SIZE, arg(&paths.shm()))])
        .args(["-device", "ivshmem-plain,memdev=shm,master=on"])
        // Without "unsafe", each sync in the guest waits until this computer has
        // written the whole image, often seconds. Only its own crash could do harm.
        .args(["-drive", &format!("if=none,id=disk,format=raw,cache=unsafe,discard=unmap,file={}", arg(&paths.disk()))])
        .args(["-device", "virtio-blk-pci,drive=disk"])
        .args(["-chardev", &format!("socket,id=agent,server=on,wait=off,path={}", arg(&paths.run.join("agent.sock")))])
        .args(["-device", "virtio-serial-pci", "-device", "virtserialport,chardev=agent,name=kobo-emu.agent"])
        .args(network)
        .args(["-device", "virtio-rng-pci"])
        .stdin(Stdio::null())
        .spawn()
        .context("cannot start qemu-system-arm; see `kobo-emu doctor`")?;
    Ok(Qemu(child))
}

fn is_running(paths: &Paths) -> bool {
    File::open(paths.state.join("lock")).is_ok_and(|lock| !try_lock(&lock))
}

fn try_lock(file: &File) -> bool {
    // SAFETY: plain flock on a descriptor we own.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

fn unlock(file: &File) {
    // SAFETY: as above.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
}

/// Two emulators writing to one disk would corrupt it.
fn lock_device(paths: &Paths) -> Result<File> {
    let mut lock = File::options().write(true).create(true).truncate(false).open(paths.state.join("lock"))?;
    if !try_lock(&lock) {
        bail!("this device is already running");
    }
    lock.set_len(0)?;
    writeln!(lock, "{}", std::process::id())?;
    Ok(lock)
}

fn run(paths: &Paths, device: &Device, trace: bool, headless: bool, snapshot: Option<&str>) -> Result<()> {
    if !paths.disk().exists() || (unfinished(paths).exists() && std::env::var_os(IN_SETUP).is_none()) {
        setup(paths, device, false, None)?;
    }
    let mut session = Session::start(paths, device, trace, snapshot)?;
    if snapshot.is_some_and(|name| name != session::FACTORY) {
        // Needs the session to run, so another process does it.
        Command::new(std::env::current_exe()?).args(["--device", &paths.name, "set-clock"]).spawn()?;
    }
    if !headless {
        return viewer::run(session, device);
    }
    while session.pump()?.running {
        sleep(Duration::from_millis(8));
    }
    Ok(())
}

fn logs(paths: &Paths, follow: bool) -> Result<()> {
    let mut last = String::new();
    loop {
        // Init complains every second that there is no serial login. Firmware 6 logs to a file.
        let log = guest(paths, "if [ -s /var/log/messages ]; then cat /var/log/messages; else logread; fi | grep -v getty; true")?;
        let new = match log.rfind(&last) {
            Some(at) if !last.is_empty() => &log[at + last.len()..],
            _ => &log,
        };
        print!("{new}");
        io::stdout().flush()?;
        if !follow {
            return Ok(());
        }
        if let Some(line) = log.lines().last() {
            last = format!("{line}\n");
        }
        sleep(Duration::from_secs(1));
    }
}

/// Every line runs in a new shell that starts where the last one ended.
fn shell(paths: &Paths) -> Result<()> {
    let mut dir = String::from("/");
    for line in io::stdin().lines() {
        let line = line?;
        if line.trim() == "exit" {
            break;
        }
        let command = format!("cd {}; {line}\npwd > /tmp/.kobo-emu-pwd", shell_quote(&dir));
        Agent::connect(&paths.run)?.run(&command, &mut io::empty(), &mut io::stdout(), Duration::from_secs(600))?;
        dir = guest(paths, "cat /tmp/.kobo-emu-pwd")?.trim().to_owned();
        eprint!("{dir} # ");
    }
    Ok(())
}

fn push(paths: &Paths, from: &Path, to: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut file = File::open(from).with_context(|| from.display().to_string())?;
    let mode = file.metadata()?.permissions().mode() & 0o777;
    let to = if to.ends_with('/') {
        format!("{to}{}", from.file_name().context("no file name")?.to_string_lossy())
    } else {
        to.to_owned()
    };
    let path = shell_quote(&to);
    let command = format!("mkdir -p \"$(dirname {path})\" && cat > {path} && chmod {mode:o} {path}; r=$?; sync; exit $r");
    let mut output = Vec::new();
    let status = Agent::connect(&paths.run)?.run(&command, &mut file, &mut output, Duration::from_secs(600))?;
    if status != 0 {
        bail!("push failed: {}", String::from_utf8_lossy(&output));
    }
    Ok(())
}

/// Runs a guest command that must succeed.
fn guest(paths: &Paths, command: &str) -> Result<String> {
    let mut output = Vec::new();
    let status = Agent::connect(&paths.run)?.run(command, &mut io::empty(), &mut output, Duration::from_secs(60))?;
    let output = String::from_utf8_lossy(&output).into_owned();
    if status != 0 {
        bail!("`{command}` failed in the guest: {output}");
    }
    Ok(output)
}

fn usb(paths: &Paths, device: &Device, what: &str) -> Result<()> {
    let shm = Shm::open(&paths.shm())?;
    let (plugged, event) = match what {
        "computer" => (1, "plug add"),
        "charger" => (1, "ac add"),
        "unplug" if shm.get(Hdr::UsbPlugged) == 0 => bail!("nothing is plugged in"),
        "unplug" => (0, "plug remove"),
        _ => bail!("unknown USB action {what}; use computer, charger or unplug"),
    };
    shm.set(Hdr::UsbPlugged, plugged);
    if device.firmware_6 {
        // What its udev-plug.sh does
        let both = if plugged == 0 { "udev_event ac remove; " } else if event == "plug add" { "udev_event ac add; " } else { "" };
        return guest(paths, &format!("bash -c '. /usr/libexec/nickel/udev-common.sh; {both}udev_event {event}'")).map(drop);
    }
    guest(paths, &format!("echo usb {event} > /tmp/nickel-hardware-status")).map(drop)
}

fn reboot(paths: &Paths) -> Result<()> {
    guest(paths, "sync; (sleep 2; reboot) > /dev/null 2>&1 &")?;
    let shm = Shm::open(&paths.shm())?;
    // The driver sets it again when the new kernel loads it.
    shm.set(Hdr::Magic, 0);
    let awake = Awake::hold(&paths.run);
    let deadline = Instant::now() + Duration::from_secs(60);
    while !shm.ready() && Instant::now() < deadline {
        sleep(Duration::from_millis(100));
    }
    drop(awake);
    wait_for_nickel(paths, START_LIMIT)
}

/// Merges the packages, since the updater takes one at a time and restarts
/// after each.
fn install(paths: &Paths, packages: &[PathBuf]) -> Result<()> {
    let merged = paths.run.join("KoboRoot.tgz");
    let mut out = tar::Builder::new(flate2::write::GzEncoder::new(File::create(&merged)?, flate2::Compression::fast()));
    for package in packages {
        let package = &tools::package(paths, package.clone())?;
        let file = File::open(package).with_context(|| package.display().to_string())?;
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        for entry in archive.entries()? {
            let mut entry = entry.with_context(|| format!("{} is not a KoboRoot.tgz", package.display()))?;
            let (mut header, path) = (entry.header().clone(), entry.path()?.into_owned());
            match entry.link_name()?.map(|l| l.into_owned()) {
                Some(target) => out.append_link(&mut header, path, target)?,
                None => out.append_data(&mut header, path, &mut entry)?,
            }
        }
    }
    out.into_inner()?.finish()?;
    push(paths, &merged, "/mnt/onboard/.kobo/KoboRoot.tgz")?;
    fs::remove_file(&merged)?;
    reboot(paths)?;
    if guest(paths, "[ ! -e /mnt/onboard/.kobo/KoboRoot.tgz ]").is_err() {
        bail!("the updater did not accept the package");
    }
    Ok(())
}

fn kill(paths: &Paths) -> Result<()> {
    if !is_running(paths) {
        bail!("the emulator is not running");
    }
    let pid: i32 = fs::read_to_string(paths.state.join("lock"))?.trim().parse()?;
    // SAFETY: plain system call. The process holds the lock, so it is ours, and
    // QEMU ends with it.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    wait_until_off(paths)
}

fn poweroff(paths: &Paths) -> Result<()> {
    if !is_running(paths) {
        bail!("the emulator is not running");
    }
    let sent = guest(paths, "sync; (sleep 1; poweroff) > /dev/null 2>&1 &");
    // On a busy computer it may be off before its answer gets here.
    // Firmware 6 would even go to sleep while it shuts down.
    let _awake = Awake::hold(&paths.run);
    let off = wait_until_off(paths);
    if off.is_err() { sent.and(off) } else { off }
}

fn wait_until_off(paths: &Paths) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(90);
    while is_running(paths) {
        if Instant::now() > deadline {
            bail!("the device did not shut down");
        }
        sleep(Duration::from_millis(200));
    }
    Ok(())
}

const EV_SYN: u32 = 0;
const EV_KEY: u32 = 1;
const EV_ABS: u32 = 3;

fn touch(dev_event: &[(u32, u32, u32)]) -> Vec<InputEvent> {
    dev_event.iter().map(|&(kind, code, value)| InputEvent { dev: 1, kind, code, value }).collect()
}

/// `x`/`y` are in the panel's portrait orientation; the touch controller
/// reports with swapped axes and one of them mirrored.
const SYN_MT_REPORT: u32 = 2;
const BTN_TOUCH: u32 = 0x14a;
const BTN_STYLUS: u32 = 0x14b;
const BTN_STYLUS2: u32 = 0x14c;
const ABS_X: u32 = 0x00;
const ABS_Y: u32 = 0x01;
const ABS_PRESSURE: u32 = 0x18;
const ABS_MT_SLOT: u32 = 0x2f;
const ABS_MT_TOUCH_MAJOR: u32 = 0x30;
const ABS_MT_WIDTH_MAJOR: u32 = 0x32;
const ABS_MT_POSITION_X: u32 = 0x35;
const ABS_MT_POSITION_Y: u32 = 0x36;
const ABS_MT_TOOL_TYPE: u32 = 0x37;
const ABS_MT_TRACKING_ID: u32 = 0x39;
const ABS_MT_PRESSURE: u32 = 0x3a;
const ABS_MT_DISTANCE: u32 = 0x3b;

/// The touch panel's X axis runs along the long side.
fn raw_position(device: &Device, x: u32, y: u32) -> (u32, u32) {
    let (right, bottom) = (device.panel.width - 1, device.panel.height - 1);
    let (x, y) = (x.min(right), y.min(bottom));
    (
        if device.touch.mirror_y { bottom - y } else { y },
        if device.touch.mirror_x { right - x } else { x },
    )
}

fn touch_down(device: &Device, x: u32, y: u32, first: bool) -> Vec<InputEvent> {
    let (raw_x, raw_y) = raw_position(device, x, y);
    let position = [(EV_ABS, ABS_X, raw_x), (EV_ABS, ABS_Y, raw_y), (EV_ABS, ABS_PRESSURE, 100)];
    let mt = [(EV_ABS, ABS_MT_POSITION_X, raw_x), (EV_ABS, ABS_MT_POSITION_Y, raw_y)];
    let mut events = vec![];
    if first && !matches!(device.touch.protocol, Protocol::Phoenix | Protocol::Slots) {
        events.push((EV_KEY, BTN_TOUCH, 1));
    }
    match device.touch.protocol {
        Protocol::Single => events.extend(position),
        Protocol::Phoenix => {
            events.extend([(EV_ABS, ABS_MT_TRACKING_ID, 0), (EV_ABS, ABS_MT_TOUCH_MAJOR, 1), (EV_ABS, ABS_MT_WIDTH_MAJOR, 1)]);
            events.extend(mt);
            events.push((EV_SYN, SYN_MT_REPORT, 0));
        }
        Protocol::Snow => {
            events.push((EV_ABS, ABS_MT_TRACKING_ID, 0));
            events.extend(mt);
            events.extend([(EV_ABS, ABS_MT_TOUCH_MAJOR, 1), (EV_ABS, ABS_MT_PRESSURE, 100), (EV_SYN, SYN_MT_REPORT, 0)]);
            events.extend(position);
        }
        Protocol::Slots => {
            events.push((EV_ABS, ABS_MT_SLOT, 0));
            if first {
                events.push((EV_ABS, ABS_MT_TRACKING_ID, 1));
            }
            if device.touch.pen {
                events.extend([(EV_ABS, ABS_MT_TOOL_TYPE, 0), (EV_ABS, ABS_MT_DISTANCE, 0)]);
            }
            events.extend(mt);
            events.push((EV_ABS, ABS_MT_PRESSURE, 100));
            events.extend(position);
            if first {
                events.push((EV_KEY, BTN_TOUCH, 1));
            }
        }
    }
    events.push((EV_SYN, 0, 0));
    touch(&events)
}

/// Ends the contact at the position of the last `touch_down`.
fn touch_up(device: &Device, x: u32, y: u32) -> Vec<InputEvent> {
    let (raw_x, raw_y) = raw_position(device, x, y);
    match device.touch.protocol {
        // No SYN_MT_REPORT with snow: Nickel would take it for a second
        // finger that never lifts.
        Protocol::Snow | Protocol::Single => {
            touch(&[(EV_KEY, BTN_TOUCH, 0), (EV_ABS, ABS_PRESSURE, 0), (EV_SYN, 0, 0)])
        }
        Protocol::Phoenix => touch(&[
            (EV_ABS, ABS_MT_TRACKING_ID, 0),
            (EV_ABS, ABS_MT_TOUCH_MAJOR, 0),
            (EV_ABS, ABS_MT_WIDTH_MAJOR, 0),
            (EV_ABS, ABS_MT_POSITION_X, raw_x),
            (EV_ABS, ABS_MT_POSITION_Y, raw_y),
            (EV_SYN, SYN_MT_REPORT, 0),
            (EV_SYN, 0, 0),
        ]),
        Protocol::Slots => touch(&[
            (EV_ABS, ABS_MT_SLOT, 0),
            (EV_ABS, ABS_MT_TRACKING_ID, u32::MAX),
            (EV_KEY, BTN_TOUCH, 0),
            (EV_ABS, ABS_PRESSURE, 0),
            (EV_SYN, 0, 0),
        ]),
    }
}

fn tap(paths: &Paths, device: &Device, x: u32, y: u32, hold: u64) -> Result<()> {
    let shm = Shm::open(&paths.shm())?;
    shm.send_input(&touch_down(device, x, y, true))?;
    sleep(Duration::from_millis(hold));
    shm.send_input(&touch_up(device, x, y))
}

/// What a Kobo Stylus does with its buttons.
#[derive(Debug, Clone, Copy, PartialEq, clap::ValueEnum)]
pub enum Pen {
    Write,
    Erase,
    Highlight,
}

const PEN_PRESSURE: u32 = 120;

/// A report of the pen. It counts as hovering without pressure.
fn pen_report(device: &Device, x: u32, y: u32, pressure: u32) -> Vec<(u32, u32, u32)> {
    let (raw_x, raw_y) = raw_position(device, x, y);
    vec![
        (EV_ABS, ABS_MT_TOOL_TYPE, 1),
        (EV_ABS, ABS_MT_POSITION_X, raw_x),
        (EV_ABS, ABS_MT_POSITION_Y, raw_y),
        (EV_ABS, ABS_MT_PRESSURE, pressure),
        (EV_ABS, ABS_MT_DISTANCE, if pressure == 0 { 10 } else { 0 }),
    ]
}

/// The pen touches, or moves on. Nickel notices a pen only if BTN_TOUCH follows
/// the tool and a distance. All of it is one report, since Nickel makes a new
/// contact after hovering but the kernel drops the repeated tool type.
fn pen_down(device: &Device, pen: Pen, x: u32, y: u32, first: bool) -> Vec<InputEvent> {
    let mut events = vec![(EV_ABS, ABS_MT_SLOT, 0)];
    if first {
        events.push((EV_ABS, ABS_MT_TRACKING_ID, 2));
        events.extend(pen_report(device, x, y, 0));
        events.push((EV_KEY, BTN_TOUCH, 1));
        events.extend(pen_button(pen).map(|button| (EV_KEY, button, 1)));
    }
    events.extend(pen_report(device, x, y, PEN_PRESSURE));
    events.push((EV_SYN, 0, 0));
    touch(&events)
}

/// Lifts the pen and takes it out of range.
fn pen_up(device: &Device, pen: Pen, x: u32, y: u32) -> Vec<InputEvent> {
    let mut events = vec![(EV_ABS, ABS_MT_SLOT, 0)];
    events.extend(pen_report(device, x, y, 0));
    events.push((EV_SYN, 0, 0));
    events.extend(pen_button(pen).map(|button| (EV_KEY, button, 0)));
    events.extend([(EV_KEY, BTN_TOUCH, 0), (EV_ABS, ABS_MT_TOOL_TYPE, 0), (EV_ABS, ABS_MT_TRACKING_ID, u32::MAX), (EV_SYN, 0, 0)]);
    touch(&events)
}

fn pen_button(pen: Pen) -> Option<u32> {
    match pen {
        Pen::Write => None,
        Pen::Erase => Some(BTN_STYLUS),
        Pen::Highlight => Some(BTN_STYLUS2),
    }
}

/// Draws a line through all the points.
fn draw(paths: &Paths, device: &Device, pen: Pen, points: &[u32]) -> Result<()> {
    if !device.touch.pen {
        bail!("the {} has no pen", device.name);
    }
    if points.len() < 4 || !points.len().is_multiple_of(2) {
        bail!("give at least two points: X1 Y1 X2 Y2 ...");
    }
    let shm = Shm::open(&paths.shm())?;
    let points: Vec<_> = points.chunks(2).map(|p| (f64::from(p[0]), f64::from(p[1]))).collect();
    let mut first = true;
    for pair in points.windows(2) {
        let ((x1, y1), (x2, y2)) = (pair[0], pair[1]);
        // A quick hand: 10 pixels each time the panel reports
        let steps = ((x2 - x1).hypot(y2 - y1) / 10.0).ceil().max(1.0);
        for i in 0..=steps as u32 {
            let part = f64::from(i) / steps;
            shm.send_input(&pen_down(device, pen, (x1 + (x2 - x1) * part) as u32, (y1 + (y2 - y1) * part) as u32, first))?;
            first = false;
            sleep(Duration::from_millis(8));
        }
    }
    let (x, y) = points[points.len() - 1];
    shm.send_input(&pen_up(device, pen, x as u32, y as u32))
}

fn swipe(paths: &Paths, device: &Device, from: (u32, u32), to: (u32, u32), duration: u64) -> Result<()> {
    let shm = Shm::open(&paths.shm())?;
    // About as often as the touch controller reports.
    let steps = (duration / 12).max(2);
    let at = |a: u32, b: u32, i: u64| (i64::from(a) + (i64::from(b) - i64::from(a)) * i as i64 / steps as i64) as u32;
    for i in 0..=steps {
        shm.send_input(&touch_down(device, at(from.0, to.0, i), at(from.1, to.1, i), i == 0))?;
        sleep(Duration::from_millis(duration / steps));
    }
    shm.send_input(&touch_up(device, to.0, to.1))
}

fn key_code(name: &str) -> Result<u32> {
    Ok(match name {
        "power" => 116,
        "cover" => 59,
        "home" => 102,
        "light" => 90,
        "prev" => 193,
        "next" => 194,
        _ => bail!("unknown key {name}; use power, cover, home, light, prev or next"),
    })
}

fn key_events(code: u32, pressed: bool) -> [InputEvent; 2] {
    [
        InputEvent { dev: 0, kind: EV_KEY, code, value: pressed.into() },
        InputEvent { dev: 0, kind: EV_SYN, code: 0, value: 0 },
    ]
}

fn key(paths: &Paths, name: &str, hold: u64) -> Result<()> {
    let code = key_code(name)?;
    let shm = Shm::open(&paths.shm())?;
    shm.send_input(&key_events(code, true))?;
    sleep(Duration::from_millis(hold));
    shm.send_input(&key_events(code, false))
}

fn screenshot(paths: &Paths, device: &Device, file: &Path) -> Result<()> {
    let pixels = fs::read(paths.panel()).context("the emulator is not running")?;
    let mut encoder = png::Encoder::new(File::create(file)?, device.panel.width, device.panel.height);
    encoder.set_color(if device.channels() == 3 { png::ColorType::Rgb } else { png::ColorType::Grayscale });
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&pixels)?;
    io::stdout().flush()?;
    Ok(())
}
