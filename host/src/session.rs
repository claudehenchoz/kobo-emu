//! A running device: QEMU plus the simulated panel.

use std::fs::{self, File};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Context, Result};
use memmap2::MmapMut;
use serde_json::json;

use crate::device::Device;
use crate::panel::Panel;
use crate::qmp::Qmp;
use crate::shm::{Hdr, Shm};
use crate::paths::Paths;
use crate::{guest, is_running, lock_device, start_qemu, try_lock, unlock, Qemu};

/// In the flags of a screen update, see kernel/kobohw/shm.h.
const FLAG_NICKEL: u32 = 0x20000000;
/// Asks the running emulator to restore a snapshot or the freshly set-up state.
const REQUEST: &str = "restore";
/// Snapshot of the disk right after setup; not a valid name for users.
pub const FACTORY: &str = ".factory";
/// Exists while a machine runs that continues a snapshot from before 0.1.0.
/// Snapshots of it must not say what machine they need, like that one.
pub const EARLY: &str = "early";

pub struct Session<'a> {
    paths: &'a Paths,
    device: &'a Device,
    trace: bool,
    pub shm: Shm,
    pub panel: Panel,
    /// Copy of the panel for the screenshot command.
    shown: MmapMut,
    qemu: Qemu,
    agent_lock: File,
    /// The last picture before Nickel drew. Its first refresh can still show it.
    boot: Vec<u8>,
    start: Instant,
    checked: Instant,
    _lock: File,
}

pub struct State {
    pub running: bool,
    pub changed: bool,
    /// Parts that got a full refresh, which flashes on e-ink.
    pub flashes: Vec<[u32; 4]>,
}

impl<'a> Session<'a> {
    pub fn start(paths: &'a Paths, device: &'a Device, trace: bool, snapshot: Option<&str>) -> Result<Session<'a>> {
        let lock = lock_device(paths)?;
        let _ = fs::remove_file(paths.run.join(REQUEST));
        let shm = Shm::create(&paths.shm())?;
        shm.set(Hdr::BatCapacity, 80);
        let mut panel = Panel::new(device);
        let file = File::options().read(true).write(true).create(true).truncate(true).open(paths.panel())?;
        file.set_len(panel.pixels.len() as u64)?;
        // SAFETY: only this process writes; readers tolerate torn frames.
        let mut shown = unsafe { MmapMut::map_mut(&file)? };
        let qemu = match snapshot {
            Some(name) => restore(paths, device, trace, name, &mut panel)?,
            None => start_qemu(paths, device, trace, None)?,
        };
        shown.copy_from_slice(&panel.pixels);
        Ok(Session {
            paths,
            device,
            trace,
            shm,
            panel,
            shown,
            qemu,
            agent_lock: File::create(paths.run.join("agent.lock"))?,
            boot: vec![],
            start: Instant::now(),
            checked: Instant::now(),
            _lock: lock,
        })
    }

    /// Handles everything the guest did since the last call.
    pub fn pump(&mut self) -> Result<State> {
        let mut state = State { running: true, changed: false, flashes: vec![] };
        if self.checked.elapsed() > Duration::from_millis(100) {
            self.checked = Instant::now();
            if let Some(status) = self.qemu.0.try_wait()? {
                println!("The device powered off ({status})");
                state.running = false;
                return Ok(state);
            }
            // A killed client cannot let the device sleep again itself.
            if self.shm.get(Hdr::StayAwake) != 0 && try_lock(&self.agent_lock) {
                self.shm.set(Hdr::StayAwake, 0);
                unlock(&self.agent_lock);
            }
            let request = self.paths.run.join(REQUEST);
            if let Ok(name) = fs::read_to_string(&request) {
                self.qemu.stop();
                self.shm.clear_header();
                self.shm.set(Hdr::BatCapacity, 80);
                self.panel.pixels.fill(0xff);
                let restored = restore(self.paths, self.device, self.trace, &name, &mut self.panel);
                fs::remove_file(&request)?;
                self.qemu = restored?;
                state.changed = true;
            }
        }
        while let Some(update) = self.shm.next_update() {
            self.panel.apply(&self.shm, &update);
            if self.shm.get(Hdr::Splash) != 0 {
                if update.flags & FLAG_NICKEL == 0 {
                    self.boot.clone_from(&self.panel.pixels);
                } else if self.panel.pixels != self.boot {
                    self.shm.set(Hdr::Splash, 0);
                }
            }
            self.shm.finish_update();
            state.changed = true;
            if update.mode == 1 {
                state.flashes.extend(self.panel.area(&update));
            }
            if self.trace {
                println!("{:8.2} {update:?}", self.start.elapsed().as_secs_f32());
            }
        }
        if state.changed {
            self.shown.copy_from_slice(&self.panel.pixels);
        }
        Ok(state)
    }

    /// Starts a clean shutdown; `pump` reports when it is done.
    pub fn power_off(&self) -> Result<()> {
        if !self.shm.ready() {
            bail!("still starting");
        }
        Command::new(std::env::current_exe()?).args(["--device", &self.paths.name, "poweroff"]).spawn()?;
        Ok(())
    }
}

fn snapshot_dir(paths: &Paths, name: &str) -> PathBuf {
    paths.state.join("snapshots").join(name)
}

fn check_name(name: &str) -> Result<()> {
    let valid = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    ensure!(!name.is_empty() && !name.starts_with('.') && name.chars().all(valid), "use letters, digits, - and _ in snapshot names");
    Ok(())
}

fn copy_disk(from: &std::path::Path, to: &std::path::Path) -> Result<()> {
    // Keeps the file sparse and shares blocks where the file system can.
    let status = Command::new("cp").args(["--sparse=always", "--reflink=auto", "--"]).arg(from).arg(to).status()?;
    ensure!(status.success(), "cannot copy {}", from.display());
    Ok(())
}

fn restore(paths: &Paths, device: &Device, trace: bool, name: &str, panel: &mut Panel) -> Result<Qemu> {
    let dir = snapshot_dir(paths, name);
    ensure!(dir.join("disk.img").exists(), "there is no snapshot {name}");
    copy_disk(&dir.join("disk.img"), &paths.disk())?;
    let ram = dir.join("ram");
    if !ram.exists() {
        return start_qemu(paths, device, trace, None);
    }
    let pixels = fs::read(dir.join("panel"))?;
    ensure!(pixels.len() == panel.pixels.len(), "snapshot {name} is damaged");
    panel.pixels = pixels;
    let qemu = start_qemu(paths, device, trace, Some(&ram))?;
    resume(paths)?;
    Ok(qemu)
}

/// The saved machine was stopped, and stays so once it is loaded.
fn resume(paths: &Paths) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let socket = paths.run.join("qmp.sock");
    let mut qmp = loop {
        match Qmp::connect(&socket) {
            Ok(qmp) => break qmp,
            Err(e) if Instant::now() > deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    while qmp.run("query-status", json!({}))?["status"] == "inmigrate" {
        ensure!(Instant::now() < deadline, "the snapshot does not load");
        std::thread::sleep(Duration::from_millis(20));
    }
    qmp.run("cont", json!({}))?;
    Ok(())
}

/// Keeps the disk as it is now for `reset`. The device must be off.
pub fn save_factory(paths: &Paths) -> Result<()> {
    let _lock = lock_device(paths)?;
    let dir = snapshot_dir(paths, FACTORY);
    fs::create_dir_all(&dir)?;
    copy_disk(&paths.disk(), &dir.join("disk.img"))
}

pub fn save(paths: &Paths, name: &str) -> Result<()> {
    check_name(name)?;
    let dir = snapshot_dir(paths, name);
    let part = snapshot_dir(paths, &format!(".{name}.part"));
    let _ = fs::remove_dir_all(&part);
    fs::create_dir_all(&part)?;
    // No command may be half-way through the serial port.
    let agent = crate::agent::Agent::connect(&paths.run)?;
    let mut qmp = Qmp::connect(&paths.run.join("qmp.sock"))?;
    qmp.run("stop", json!({}))?;
    let saved = (|| {
        // Let the viewer finish drawing what the guest has sent.
        std::thread::sleep(Duration::from_millis(50));
        qmp.save_state(&part.join("ram"))?;
        let machine = qmp.run("qom-get", json!({ "path": "/machine", "property": "type" }))?;
        let machine = machine.as_str().context("no machine type")?;
        if !paths.run.join(EARLY).exists() {
            fs::write(part.join("machine"), machine.trim_end_matches("-machine"))?;
        }
        fs::copy(paths.panel(), part.join("panel"))?;
        copy_disk(&paths.disk(), &part.join("disk.img"))
    })();
    qmp.run("cont", json!({})).context("the device stays paused")?;
    drop(agent);
    if let Err(e) = saved {
        fs::remove_dir_all(&part)?;
        return Err(e);
    }
    let _ = fs::remove_dir_all(&dir);
    Ok(fs::rename(&part, &dir)?)
}

/// Restores a snapshot into the running emulator.
pub fn load(paths: &Paths, name: &str) -> Result<()> {
    if name != FACTORY {
        check_name(name)?;
    }
    ensure!(snapshot_dir(paths, name).join("disk.img").exists(), "there is no snapshot {name}");
    ensure!(is_running(paths), "the emulator is not running; use start --snapshot {name} or start --fresh");
    let request = paths.run.join(REQUEST);
    fs::write(&request, name)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    while request.exists() {
        ensure!(Instant::now() < deadline, "the emulator does not react");
        std::thread::sleep(Duration::from_millis(20));
    }
    if name == FACTORY {
        return Ok(());
    }
    set_clock(paths)
}

/// A restored device still has the time of its snapshot.
pub fn set_clock(paths: &Paths) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        match guest(paths, &format!("date -u -s @{now}")) {
            Ok(_) => return Ok(()),
            Err(e) if Instant::now() > deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

pub fn list(paths: &Paths) -> Result<Vec<String>> {
    let Ok(entries) = fs::read_dir(paths.state.join("snapshots")) else { return Ok(vec![]) };
    let mut names: Vec<_> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    Ok(names)
}

pub fn delete(paths: &Paths, name: &str) -> Result<()> {
    check_name(name)?;
    fs::remove_dir_all(snapshot_dir(paths, name)).with_context(|| format!("there is no snapshot {name}"))
}
