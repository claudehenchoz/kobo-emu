//! Commands that make scripts and coding agents comfortable.

use std::fs::{self, File};
use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::device::Device;
use crate::paths::{find_tool, qemu, Paths};
use crate::session;
use crate::shm::{Hdr, Shm};
use crate::{is_running, setup, unfinished, wait_for_nickel_while, START_LIMIT};

/// Starts the emulator in the background and returns once Nickel is ready.
pub fn start(paths: &Paths, device: &Device, trace: bool, window: bool, snapshot: Option<&str>) -> Result<()> {
    if is_running(paths) {
        if let Some(name) = snapshot {
            session::load(paths, name)?;
        }
        wait_for_nickel_while(paths, START_LIMIT, &mut || Ok(()))?;
        println!("{} is running", paths.name);
        return Ok(());
    }
    if !paths.disk().exists() || unfinished(paths).exists() {
        setup(paths, device, false, None)?;
    }
    // Do not take the last run for this one.
    let _ = fs::remove_file(paths.shm());
    let log_file = paths.state.join("run.log");
    let log = File::create(&log_file)?;
    let mut command = Command::new(std::env::current_exe()?);
    command.args(["--device", &paths.name, "run"]);
    if !window {
        command.arg("--headless");
    }
    if trace {
        command.arg("--trace");
    }
    if let Some(name) = snapshot {
        command.args(["--snapshot", name]);
    }
    command.stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    // SAFETY: setsid is async-signal-safe. The emulator must outlive the
    // terminal or agent that starts it.
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    wait_for_nickel_while(paths, START_LIMIT, &mut || {
        if let Some(status) = child.try_wait()? {
            bail!("the emulator stopped ({status}):\n{}", fs::read_to_string(&log_file)?.trim());
        }
        Ok(())
    })?;
    println!("{} is running, its log is {}", paths.name, log_file.display());
    Ok(())
}

pub fn status(paths: &Paths, device: &Device, as_json: bool) -> Result<()> {
    let state = if is_running(paths) {
        match Shm::open(&paths.shm()) {
            Ok(shm) if shm.get(Hdr::Suspended) != 0 => "asleep",
            Ok(shm) if shm.ready() && shm.get(Hdr::Splash) == 0 => "running",
            _ => "starting",
        }
    } else if paths.disk().exists() && !unfinished(paths).exists() {
        "off"
    } else {
        "not set up"
    };
    let firmware = fs::read_to_string(paths.state.join("firmware")).ok();
    let panel = &device.panel;
    if as_json {
        let info = json!({
            "device": paths.name, "name": device.name, "state": state, "firmware": firmware,
            "width": panel.width, "height": panel.height, "dpi": panel.dpi,
            "color": device.channels() == 3, "pen": device.touch.pen,
            "snapshots": session::list(paths)?, "folder": paths.state,
        });
        println!("{info:#}");
    } else {
        println!("{} ({}): {state}", paths.name, device.name);
        println!("firmware {}, panel {} x {} pixels, {} dpi", firmware.as_deref().unwrap_or("unknown"), panel.width, panel.height, panel.dpi);
        println!("files in {}", paths.state.display());
    }
    Ok(())
}

/// Fails early, before a long download.
pub fn check(paths: &Paths) -> Result<()> {
    qemu_version(&qemu(paths)).map_err(|e| anyhow::anyhow!("{e}; see `kobo-emu doctor`"))?;
    for name in ["mke2fs", "debugfs"] {
        ensure!(find_tool(name).is_some(), "{name} is missing, install e2fsprogs; see `kobo-emu doctor`");
    }
    Ok(())
}

/// Checks everything the emulator needs from this computer.
pub fn doctor(paths: &Paths) -> Result<()> {
    let mut problems = 0;
    let mut report = |what: &str, result: Result<String, String>| match result {
        Ok(found) => println!("ok    {what}: {found}"),
        Err(help) => {
            println!("MISSING  {what}: {help}");
            problems += 1;
        }
    };
    let program = qemu(paths);
    report("QEMU 6.2 or newer", qemu_version(&program).and_then(|version| {
        if version < (6, 2) {
            return Err(format!("{} is version {}.{}", program.display(), version.0, version.1));
        }
        Ok(format!("{}.{}, {}", version.0, version.1, program.display()))
    }));
    for name in ["mke2fs", "debugfs"] {
        let found = find_tool(name).map(|path| path.display().to_string());
        report(name, found.ok_or_else(|| "install e2fsprogs".to_owned()));
    }
    let kernel = paths.guest.join("zImage");
    report("guest files", if kernel.exists() {
        Ok(paths.guest.display().to_string())
    } else {
        Err(format!("no {}; in a source checkout run kernel/build.sh and guest/build.sh", kernel.display()))
    });
    fs::create_dir_all(&paths.cache)?;
    let free = free_space(&paths.cache)? / 1_000_000_000;
    let place = format!("{free} GB in {}", paths.cache.display());
    report("free disk space (2 GB for each model)", if free >= 2 { Ok(place) } else { Err(place) });
    if problems > 0 {
        println!();
        println!("Debian, Ubuntu:  sudo apt install qemu-system-arm e2fsprogs");
        println!("Fedora:          sudo dnf install qemu-system-arm e2fsprogs");
        println!("Arch:            sudo pacman -S qemu-system-arm e2fsprogs");
        bail!("requirements missing: {problems}");
    }
    println!("This computer can run kobo-emu.");
    Ok(())
}

fn qemu_version(program: &std::path::Path) -> Result<(u32, u32), String> {
    let output = Command::new(program).arg("--version").output().map_err(|_| "install qemu-system-arm".to_owned())?;
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.split("version ").nth(1).unwrap_or_default();
    let mut numbers = version.split(|c: char| !c.is_ascii_digit()).map(str::parse);
    match (numbers.next(), numbers.next()) {
        (Some(Ok(major)), Some(Ok(minor))) => Ok((major, minor)),
        _ => Err(format!("{} does not work: {}", program.display(), String::from_utf8_lossy(&output.stderr).trim())),
    }
}

fn free_space(dir: &std::path::Path) -> Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let dir = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    // SAFETY: a zeroed statvfs is valid, and the path ends in a null byte.
    unsafe {
        let mut info: libc::statvfs = std::mem::zeroed();
        ensure!(libc::statvfs(dir.as_ptr(), &mut info) == 0, "statvfs: {}", io::Error::last_os_error());
        Ok(info.f_bavail * info.f_frsize)
    }
}

/// Returns when the screen has not changed for `quiet`, apart from icons.
pub fn wait_until_still(paths: &Paths, quiet: Duration, limit: Duration) -> Result<()> {
    let shm = Shm::open(&paths.shm())?;
    let (start, mut since) = (Instant::now(), Instant::now());
    let mut last = shm.get(Hdr::UpdHead);
    while since.elapsed() < quiet {
        ensure!(start.elapsed() < limit, "the screen still changes after {} s", limit.as_secs());
        thread::sleep(Duration::from_millis(10));
        if shm.redrawn(&mut last) {
            since = Instant::now();
        }
    }
    Ok(())
}

struct Measured {
    /// Until the action itself was over, e.g. the finger was lifted
    action: f64,
    first: Option<f64>,
    last: Option<f64>,
    updates: u32,
    full: u32,
}

/// Runs an action and times the screen updates that follow it.
fn measure_once(paths: &Paths, quiet: Duration, limit: Duration, action: &mut dyn FnMut() -> Result<()>) -> Result<Measured> {
    let ms = |t: Duration| (t.as_secs_f64() * 10_000.0).round() / 10.0;
    let done = AtomicBool::new(false);
    let shm = Shm::open(&paths.shm())?;
    let mut head = shm.get(Hdr::UpdHead);
    let start = Instant::now();
    thread::scope(|scope| {
        let watcher = scope.spawn(|| -> Result<Measured> {
            let shm = Shm::open(&paths.shm())?;
            let mut m = Measured { action: 0.0, first: None, last: None, updates: 0, full: 0 };
            let (mut since, mut finished) = (start, None);
            loop {
                let now = shm.get(Hdr::UpdHead);
                while head != now {
                    m.full += u32::from(shm.update(head).mode == 1);
                    m.updates += 1;
                    head = head.wrapping_add(1);
                    since = Instant::now();
                    m.first.get_or_insert(ms(start.elapsed()));
                    m.last = Some(ms(start.elapsed()));
                }
                if finished.is_none() && done.load(Ordering::Acquire) {
                    finished = Some(Instant::now());
                }
                if let Some(finished) = finished {
                    // Without any update, give the app time to react.
                    let patience = if m.updates > 0 { quiet } else { limit };
                    if since.max(finished).elapsed() > patience {
                        return Ok(m);
                    }
                }
                thread::sleep(Duration::from_millis(1));
            }
        });
        let result = action();
        let took = ms(start.elapsed());
        done.store(true, Ordering::Release);
        let measured = watcher.join().expect("the watcher does not panic")?;
        result?;
        Ok(Measured { action: took, ..measured })
    })
}

pub fn measure(
    paths: &Paths, count: u32, quiet: Duration, limit: Duration, as_json: bool, action: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let mut runs = vec![];
    for _ in 0..count.max(1) {
        wait_until_still(paths, quiet, Duration::from_secs(60))?;
        runs.push(measure_once(paths, quiet, limit, action)?);
    }
    let median = |value: &dyn Fn(&Measured) -> Option<f64>| {
        let mut values: Vec<f64> = runs.iter().filter_map(value).collect();
        values.sort_by(f64::total_cmp);
        values.get(values.len() / 2).copied()
    };
    let row = |action: Option<f64>, first: Option<f64>, last: Option<f64>, updates: Value, full: Value| {
        json!({ "action_ms": action, "first_update_ms": first, "last_update_ms": last, "updates": updates, "full_refreshes": full })
    };
    let middle = row(
        median(&|m| Some(m.action)), median(&|m| m.first), median(&|m| m.last),
        json!(median(&|m| Some(f64::from(m.updates))).map(|v| v as u32)),
        json!(median(&|m| Some(f64::from(m.full))).map(|v| v as u32)),
    );
    let rows: Vec<Value> =
        runs.iter().map(|m| row(Some(m.action), m.first, m.last, json!(m.updates), json!(m.full))).collect();
    if as_json {
        println!("{:#}", json!({ "median": middle, "runs": rows }));
        return Ok(());
    }
    println!("{:>8} {:>10} {:>13} {:>12} {:>8} {:>6}", "", "action ms", "first update", "last update", "updates", "full");
    let text = |v: &Value| if v.is_null() { "-".to_owned() } else { v.to_string() };
    for (name, r) in rows.iter().enumerate().map(|(i, r)| ((i + 1).to_string(), r)).chain([("median".to_owned(), &middle)]) {
        println!(
            "{name:>8} {:>10} {:>13} {:>12} {:>8} {:>6}",
            text(&r["action_ms"]), text(&r["first_update_ms"]), text(&r["last_update_ms"]), text(&r["updates"]), text(&r["full_refreshes"])
        );
    }
    Ok(())
}

/// Mods that `install` knows by name: URL and SHA-256.
const MODS: [(&str, &str, &str); 2] = [
    (
        "nickelmenu",
        "https://github.com/pgaskin/NickelMenu/releases/download/v0.6.0/KoboRoot.tgz",
        "322ff9aa863860e8f5f7e0b55cae561c54bf95983b9bce1d19819d1225d064af",
    ),
    (
        "nickeldbus",
        "https://github.com/shermp/NickelDBus/releases/download/0.2.0/KoboRoot.tgz",
        "9fdb3d16d0f43c1ea6f2f1264b10fcde1d72a674e55f12955de812d476eb5dc5",
    ),
];

/// A package on disk: the given file, or a known mod, downloaded.
pub fn package(paths: &Paths, given: PathBuf) -> Result<PathBuf> {
    if given.exists() {
        return Ok(given);
    }
    let Some((name, url, sha256)) = MODS.iter().find(|m| given.as_os_str() == m.0) else {
        bail!("there is no file {} (known names: nickelmenu, nickeldbus)", given.display());
    };
    let file = paths.cache.join("mods").join(format!("{name}-{}.tgz", &sha256[..12]));
    if !file.exists() {
        fs::create_dir_all(paths.cache.join("mods"))?;
        let mut data = vec![];
        io::copy(&mut ureq::get(url).call().with_context(|| format!("cannot download {name}"))?.into_reader(), &mut data)?;
        let sum: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
        ensure!(sum == *sha256, "{url} is not the file it was");
        let part = file.with_extension("part");
        fs::write(&part, data)?;
        fs::rename(&part, &file)?;
    }
    Ok(file)
}
