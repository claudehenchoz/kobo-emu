//! Where things are. A release unpacks to one folder and keeps its data in the
//! user's home; in a source checkout everything is under build/.

use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

pub struct Paths {
    pub name: String,
    /// Device profiles, devices/*.toml.
    pub profiles: PathBuf,
    /// Kernel, initramfs and drivers for the guest.
    pub guest: PathBuf,
    /// Downloads, shared by all devices.
    pub cache: PathBuf,
    /// Persistent state of this device.
    pub state: PathBuf,
    /// Files that only exist while it runs.
    pub run: PathBuf,
}

impl Paths {
    pub fn new(device: &str) -> Result<Paths> {
        let exe = std::env::current_exe()?;
        let release = exe.parent().context("no program folder")?;
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let var = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let (profiles, guest, data) = if release.join("devices").is_dir() {
            let data = match var("XDG_DATA_HOME") {
                Some(data) => data,
                None => var("HOME").context("HOME is not set")?.join(".local/share"),
            };
            (release.join("devices"), release.join("guest"), data.join("kobo-emu"))
        } else {
            (checkout.join("devices"), checkout.join("build/guest"), checkout.join("build"))
        };
        let data = var("KOBO_EMU_HOME").map_or(Ok(data), std::path::absolute)?;
        // A separate set of devices, for a project or for tests.
        let set = std::env::var("KOBO_EMU_SET").map_or_else(|_| String::new(), |set| format!("-{set}"));
        let runtime = var("XDG_RUNTIME_DIR").filter(|dir| dir.is_dir()).unwrap_or_else(|| {
            // SAFETY: always succeeds.
            std::env::temp_dir().join(format!("kobo-emu-{}", unsafe { libc::getuid() }))
        });
        // Installations with different data must not share their sockets.
        let place = if data == checkout.join("build") {
            String::new()
        } else {
            use std::os::unix::ffi::OsStrExt;
            let hash = Sha256::digest(data.as_os_str().as_bytes());
            format!("-{:02x}{:02x}{:02x}{:02x}", hash[0], hash[1], hash[2], hash[3])
        };
        Ok(Paths {
            name: device.to_owned(),
            profiles,
            guest,
            state: data.join(format!("devices{set}")).join(device),
            cache: data,
            run: runtime.join(format!("kobo-emu{set}{place}")).join(device),
        })
    }

    pub fn create(&self) -> Result<()> {
        fs::create_dir_all(&self.state).with_context(|| format!("cannot create {}", self.state.display()))?;
        // Whoever can write here controls the device.
        let run = fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.run);
        run.with_context(|| format!("cannot create {}", self.run.display()))
    }

    pub fn disk(&self) -> PathBuf {
        self.state.join("disk.img")
    }

    pub fn shm(&self) -> PathBuf {
        self.run.join("shm")
    }

    pub fn panel(&self) -> PathBuf {
        self.run.join("panel")
    }
}

/// Finds a program. Debian keeps some in /usr/sbin, which users do not have in
/// their PATH.
pub fn tool(name: &str) -> PathBuf {
    find_tool(name).unwrap_or_else(|| name.into())
}

pub fn find_tool(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(["/usr/sbin", "/sbin", "/usr/local/sbin"].map(PathBuf::from))
        .map(|dir| dir.join(name))
        .find(|file| file.is_file())
}

/// `KOBO_EMU_QEMU`, or the one of qemu/build.sh, or the system's.
pub fn qemu(paths: &Paths) -> PathBuf {
    if let Some(qemu) = std::env::var_os("KOBO_EMU_QEMU") {
        return qemu.into();
    }
    let own = paths.cache.join("qemu/qemu-system-arm");
    if own.exists() { own } else { tool("qemu-system-arm") }
}
