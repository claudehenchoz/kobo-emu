//! Builds the internal storage of a device from an update package.
//!
//! 6.x packages hold a whole root file system. A 4.x update only replaces files on a device that already has a system, so the
//! library symlinks, /etc/passwd and udev are missing and are added here.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, ensure, Context, Result};
use fatfs::{FatType, FormatVolumeOptions, FsOptions};
use flate2::read::GzDecoder;
use fscommon::StreamSlice;
use object::read::elf::{Dyn, FileHeader, ProgramHeader};

use crate::device::{Device, Soc};
use crate::paths::tool;

const MIB: u64 = 1 << 20;
const SECTOR: u64 = 512;
/// QEMU only accepts power-of-two SD cards. The file is sparse.
const DISK: u64 = 4096 * MIB;

/// (number, name, start, size). NXP and AllWinner models have an MBR and ignore the names.
/// MediaTek's names are those in the installer of 6.x; the unused partitions are guesses.
type Partition = (usize, &'static str, u64, u64);
const NXP: [Partition; 3] = [
    (1, "rootfs", 16 * MIB, 768 * MIB),
    (2, "recoveryfs", 784 * MIB, 64 * MIB),
    (3, "KOBOeReader", 848 * MIB, DISK - 848 * MIB),
];
const MEDIATEK: [Partition; 12] = [
    (1, "proinfo", 16 * MIB, MIB),
    (2, "UBOOT", 17 * MIB, 4 * MIB),
    (3, "misc", 21 * MIB, MIB),
    (4, "boot_a", 22 * MIB, 32 * MIB),
    (5, "tee_a", 54 * MIB, 4 * MIB),
    (6, "hwcfg", 58 * MIB, MIB),
    (7, "boot_b", 59 * MIB, 32 * MIB),
    (8, "waveform", 91 * MIB, 8 * MIB),
    (9, "aux", 99 * MIB, 8 * MIB),
    (10, "system_a", 128 * MIB, 1024 * MIB),
    (11, "recovery", 1152 * MIB, 64 * MIB),
    (12, "userdata", 1216 * MIB, DISK - 1217 * MIB),
];

struct Layout {
    partitions: &'static [Partition],
    root: usize,
    recovery: usize,
    onboard: usize,
    /// Empty file systems that the boot scripts mount
    others: &'static [usize],
    /// Where the hardware config block is
    hwconfig: u64,
}

impl Layout {
    fn of(device: &Device) -> Layout {
        match device.hardware.soc {
            Soc::Nxp | Soc::AllWinner => Layout { partitions: &NXP, root: 1, recovery: 2, onboard: 3, others: &[], hwconfig: 512 * 1024 },
            Soc::MediaTek => Layout {
                partitions: &MEDIATEK,
                root: 10,
                recovery: 11,
                onboard: 12,
                others: &[8, 9],
                hwconfig: 58 * MIB + SECTOR,
            },
        }
    }

    fn get(&self, number: usize) -> (u64, u64) {
        let (.., start, size) = self.partitions[number - 1];
        (start, size)
    }
}

pub fn root_partition(device: &Device) -> usize {
    Layout::of(device).root
}

pub struct Inputs<'a> {
    pub device: &'a Device,
    pub firmware: &'a Path,
    pub version: &'a str,
    pub guest_binary: &'a Path,
    /// Modules that replace the vendor's, matched by file name.
    pub modules: &'a Path,
}

pub fn build(inputs: &Inputs, disk: &Path) -> Result<()> {
    let work = disk.with_extension("work");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)?;
    let result = build_in(inputs, disk, &work);
    fs::remove_dir_all(&work)?;
    result
}

fn build_in(inputs: &Inputs, disk: &Path, work: &Path) -> Result<()> {
    let layout = Layout::of(inputs.device);
    let part = work.join("disk.img");
    let mut out = OpenOptions::new().read(true).write(true).create_new(true).open(&part)?;
    out.set_len(DISK)?;
    match inputs.device.hardware.soc {
        Soc::Nxp | Soc::AllWinner => {
            out.write_all(&mbr(layout.partitions))?;
            out.seek(SeekFrom::Start(SECTOR))?;
            out.write_all(format!("SN-{}", inputs.device.serial).as_bytes())?;
        }
        Soc::MediaTek => {
            write_gpt(&mut out, layout.partitions)?;
            // The fifth sector of hwcfg, according to the installer of 6.x
            out.seek(SeekFrom::Start(layout.hwconfig + 3 * SECTOR))?;
            out.write_all(format!("SN-{}", inputs.device.serial).as_bytes())?;
        }
    }
    if let Some(block) = inputs.device.hwconfig_block() {
        out.seek(SeekFrom::Start(layout.hwconfig))?;
        out.write_all(&block)?;
    }
    let image = work.join("part.ext4");
    let (start, size) = layout.get(layout.root);
    if inputs.device.firmware_6 {
        unpack_rootfs(inputs, work, &image)?;
        ensure!(image.metadata()?.len() <= size, "the root file system does not fit its partition");
    } else {
        let tar = work.join("rootfs.tar");
        write_rootfs_tar(inputs, &tar)?;
        let root = work.join("rootfs");
        let owners = unpack_tar(&tar, &root)?;
        fs::remove_file(&tar)?;
        mke2fs(&image, size, layout.partitions[layout.root - 1].1, Some(&root))?;
        debugfs(&image, &owners)?;
        let stat = debugfs(&image, "stat /sbin/kobo-guest\n")?;
        ensure!(stat.contains("Mode:  0755") && stat.contains("User:     0 "), "could not set the owners in the image: {stat}");
    }
    copy_sparse(&image, &mut out, start)?;
    fs::remove_file(&image)?;
    for number in [&[layout.recovery], layout.others].concat() {
        let (start, size) = layout.get(number);
        mke2fs(&image, size, layout.partitions[number - 1].1, None)?;
        copy_sparse(&image, &mut out, start)?;
        fs::remove_file(&image)?;
    }
    format_onboard(&mut out, inputs, layout.get(layout.onboard))?;
    fs::rename(&part, disk)?;
    Ok(())
}

fn mbr(partitions: &[Partition]) -> [u8; 512] {
    let mut mbr = [0u8; 512];
    for (i, (.., start, size)) in partitions.iter().enumerate() {
        let entry = &mut mbr[446 + i * 16..][..16];
        entry[4] = if i == 2 { 0x0b } else { 0x83 };
        entry[8..12].copy_from_slice(&((start / SECTOR) as u32).to_le_bytes());
        entry[12..16].copy_from_slice(&((size / SECTOR) as u32).to_le_bytes());
    }
    mbr[510..].copy_from_slice(&[0x55, 0xaa]);
    mbr
}

/// Protective MBR, and the partition table at both ends of the disk.
fn write_gpt(out: &mut File, partitions: &[Partition]) -> Result<()> {
    const ENTRIES: usize = 128;
    const TABLE_SECTORS: u64 = 32;
    // "Linux filesystem data" in its on-disk byte order
    const TYPE: [u8; 16] = [0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4];
    let crc = |data: &[u8]| {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        crc.sum()
    };
    let last = DISK / SECTOR - 1;
    let mut protective = [0u8; 512];
    protective[446 + 4] = 0xee;
    protective[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
    protective[446 + 12..446 + 16].copy_from_slice(&(last as u32).to_le_bytes());
    protective[510..].copy_from_slice(&[0x55, 0xaa]);
    out.write_all(&protective)?;

    let mut table = vec![0u8; ENTRIES * 128];
    for (number, name, start, size) in partitions {
        let entry = &mut table[(number - 1) * 128..][..128];
        entry[..16].copy_from_slice(&TYPE);
        entry[16..32].copy_from_slice(&[*number as u8; 16]);
        entry[32..40].copy_from_slice(&(start / SECTOR).to_le_bytes());
        entry[40..48].copy_from_slice(&((start + size) / SECTOR - 1).to_le_bytes());
        for (i, c) in name.encode_utf16().enumerate() {
            entry[56 + i * 2..58 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
    }
    let table_crc = crc(&table);
    for (this, other, table_at) in [(1, last, 2), (last, 1, last - TABLE_SECTORS)] {
        let mut header = [0u8; 92];
        header[..8].copy_from_slice(b"EFI PART");
        header[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        header[12..16].copy_from_slice(&92u32.to_le_bytes());
        header[24..32].copy_from_slice(&u64::to_le_bytes(this));
        header[32..40].copy_from_slice(&u64::to_le_bytes(other));
        header[40..48].copy_from_slice(&(TABLE_SECTORS + 2).to_le_bytes());
        header[48..56].copy_from_slice(&(last - TABLE_SECTORS - 1).to_le_bytes());
        header[56..72].copy_from_slice(&[0x4b; 16]);
        header[72..80].copy_from_slice(&u64::to_le_bytes(table_at));
        header[80..84].copy_from_slice(&(ENTRIES as u32).to_le_bytes());
        header[84..88].copy_from_slice(&128u32.to_le_bytes());
        header[88..92].copy_from_slice(&table_crc.to_le_bytes());
        let sum = crc(&header);
        header[16..20].copy_from_slice(&sum.to_le_bytes());
        out.seek(SeekFrom::Start(this * SECTOR))?;
        out.write_all(&header)?;
        out.seek(SeekFrom::Start(table_at * SECTOR))?;
        out.write_all(&table)?;
    }
    Ok(())
}

/// Unpacks an archive as a normal user, and returns the debugfs commands that
/// give the files in the image their real owners and modes. (Only the newest
/// mke2fs reads archives itself.)
fn unpack_tar(tar: &Path, dir: &Path) -> Result<String> {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(dir)?;
    // Packages have some paths twice; the last one counts.
    let mut files = BTreeMap::from([(String::new(), (0, 0, Some(0o040755)))]);
    for entry in tar::Archive::new(File::open(tar)?).entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let kind = entry.header().entry_type();
        ensure!(entry.unpack_in(dir)?, "unexpected path {} in the firmware", path.display());
        let name = path.to_str().filter(|name| !name.contains(['"', '\n'])).context("odd file name in the firmware")?;
        let name = name.trim_end_matches('/');
        let (uid, gid) = (entry.header().uid()?, entry.header().gid()?);
        if kind.is_symlink() || kind.is_hard_link() {
            files.insert(name.to_owned(), (uid, gid, None));
            continue;
        }
        let mode = entry.header().mode()? & 0o7777 | if kind.is_dir() { 0o040000 } else { 0o100000 };
        files.insert(name.to_owned(), (uid, gid, Some(mode)));
        // mke2fs must be able to read it, and we to delete it.
        let file = dir.join(&path);
        fs::set_permissions(&file, fs::Permissions::from_mode(if kind.is_dir() { 0o755 } else { 0o644 }))?;
    }
    let mut script = String::new();
    for (name, (uid, gid, mode)) in files {
        script += &format!("set_inode_field \"/{name}\" uid {uid}\nset_inode_field \"/{name}\" gid {gid}\n");
        if let Some(mode) = mode {
            script += &format!("set_inode_field \"/{name}\" mode 0{mode:o}\n");
        }
    }
    Ok(script)
}

fn mke2fs(image: &Path, size: u64, label: &str, contents: Option<&Path>) -> Result<()> {
    let run = |features: &str| {
        let mut cmd = Command::new(tool("mke2fs"));
        cmd.args(["-q", "-F", "-t", "ext4", "-O", features, "-L", label]);
        if let Some(dir) = contents {
            cmd.arg("-d").arg(dir);
        }
        cmd.arg(image).arg(format!("{}M", size / MIB)).output().context("cannot run mke2fs (package e2fsprogs)")
    };
    // The oldest firmware tools and kernels know nothing of newer features.
    let mut output = run("^metadata_csum,^64bit,^orphan_file")?;
    if !output.status.success() {
        // Before e2fsprogs 1.47 it does not know the last one either.
        output = run("^metadata_csum,^64bit")?;
    }
    ensure!(output.status.success(), "mke2fs failed: {}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

fn copy_sparse(from: &Path, to: &mut File, offset: u64) -> Result<()> {
    write_sparse(&mut File::open(from)?, to, offset).map(drop)
}

/// Skips empty blocks and returns the position after the last one.
fn write_sparse(from: &mut dyn Read, to: &mut File, offset: u64) -> Result<u64> {
    let mut buf = vec![0u8; 64 << 10];
    let mut pos = offset;
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            return Ok(pos);
        }
        if buf[..n].iter().any(|b| *b != 0) {
            to.seek(SeekFrom::Start(pos))?;
            to.write_all(&buf[..n])?;
        }
        pos += n as u64;
    }
}

fn format_onboard(disk: &mut File, inputs: &Inputs, (start, size): (u64, u64)) -> Result<()> {
    let mut slice = StreamSlice::new(disk, start, start + size)?;
    fatfs::format_volume(
        &mut slice,
        FormatVolumeOptions::new().fat_type(FatType::Fat32).volume_label(*b"KOBOeReader"),
    )?;
    slice.seek(SeekFrom::Start(0))?;
    let fs = fatfs::FileSystem::new(fscommon::BufStream::new(slice), FsOptions::new())?;
    let kobo = fs.root_dir().create_dir(".kobo")?;
    let d = inputs.device;
    // serial, kernel, firmware, kernel, kernel, device
    let version = [&d.serial, &d.kernel_version, inputs.version, &d.kernel_version, &d.kernel_version, &d.uuid()].join(",");
    kobo.create_file("version")?.write_all(version.as_bytes())?;
    // Otherwise Nickel starts with its language picker.
    kobo.create_dir("Kobo")?
        .create_file("Kobo eReader.conf")?
        .write_all(b"[ApplicationPreferences]\nCurrentLocale=en\n")?;
    drop(kobo);
    fs.unmount()?;
    Ok(())
}

/// Unpacks the root file system of a 6.x package and adds our files to it.
fn unpack_rootfs(inputs: &Inputs, work: &Path, image: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(inputs.firmware)?)?;
    let member = zip.by_name("update.tar").context("not a 6.x update package (no update.tar)")?;
    let mut archive = tar::Archive::new(member);
    let mut found = false;
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.path()?.as_ref() != Path::new("rootfs.img") {
            continue;
        }
        let mut out = File::create(image)?;
        let size = write_sparse(&mut zstd::Decoder::new(&mut entry)?, &mut out, 0).context("cannot unpack rootfs.img")?;
        out.set_len(size)?;
        found = true;
        break;
    }
    ensure!(found, "no rootfs.img in the update package");

    let hosts_file = work.join("hosts");
    fs::write(&hosts_file, hosts() + "127.0.1.1 ereader\n")?;
    // Kobo's configuration loads every voice, which holds up the start by more
    // than a minute here. There is no sound, so a silent voice is enough.
    let speech = work.join("speechd.conf");
    fs::write(&speech, "LogLevel 0\nLogDir \"default\"\nAddModule \"dummy\" \"sd_dummy\" \"\"\nDefaultModule dummy\n")?;
    let mut files = vec![
        (inputs.guest_binary.to_owned(), "/sbin/kobo-guest".to_owned(), 0o755),
        (hosts_file, "/etc/hosts".to_owned(), 0o644),
        (speech, "/etc/speech-dispatcher/speechd.conf".to_owned(), 0o644),
    ];
    const DRIVERS: &str = "/drivers/mt8113t-ntx/mt66xx";
    let listing = debugfs(image, &format!("ls -p {DRIVERS}\n"))?;
    for name in listing.split('/').filter(|name| name.ends_with(".ko")) {
        let ours = inputs.modules.join(name);
        ensure!(ours.exists(), "no replacement for the driver {name}, run guest/build.sh");
        files.push((ours, format!("{DRIVERS}/{name}"), 0o644));
    }
    let mut script = String::new();
    for (from, to, mode) in &files {
        script += &format!("rm {to}\nwrite \"{}\" {to}\nset_inode_field {to} mode 0100{mode:o}\n", from.display());
    }
    debugfs(image, &script)?;
    for (from, to, _) in &files {
        let stat = debugfs(image, &format!("stat {to}\n"))?;
        let size = from.metadata()?.len();
        ensure!(stat.contains(&format!("Size: {size}")), "could not write {to} into the image");
    }
    Ok(())
}

/// Runs debugfs commands on an ext4 image. It never reports failure.
fn debugfs(image: &Path, script: &str) -> Result<String> {
    let mut child = Command::new(tool("debugfs"))
        .args(["-w", "-f", "-"])
        .arg(image)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("cannot run debugfs (package e2fsprogs)")?;
    let mut stdin = child.stdin.take().unwrap();
    // It repeats each command, and stops when nobody reads that.
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(script.as_bytes()));
        let output = child.wait_with_output()?;
        writer.join().expect("the writer does not panic")?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    })
}

/// Library directories where the dynamic linker looks for sonames.
const LIB_DIRS: [&str; 3] = ["lib", "usr/lib", "usr/local/Qt-5.2.1-arm/lib"];

fn write_rootfs_tar(inputs: &Inputs, tar: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(inputs.firmware)?)?;
    let member = zip
        .by_name("KoboRoot.tgz")
        .context("not a 4.x update package (no KoboRoot.tgz)")?;
    let mut archive = tar::Archive::new(GzDecoder::new(member));
    let mut out = tar::Builder::new(io::BufWriter::new(File::create(tar)?));

    let mut seen = BTreeSet::new();
    let mut sonames: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut passwd = None;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let path = path.strip_prefix(".").unwrap_or(&path).to_owned();
        if path.as_os_str().is_empty() {
            continue;
        }
        let mut header = entry.header().clone();
        // Update packages carry the build machine's users.
        if header.uid()? >= 500 {
            header.set_uid(0);
            header.set_gid(0);
        }
        seen.insert(path.clone());
        if header.entry_type().is_symlink() || header.entry_type().is_hard_link() {
            let target = entry.link_name()?.context("link without target")?.into_owned();
            out.append_link(&mut header, &path, target)?;
            continue;
        }
        if !header.entry_type().is_file() {
            out.append_data(&mut header, &path, io::empty())?;
            continue;
        }
        let mut data = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut data)?;
        if let (Some(dir), Some(soname)) = (path.parent(), soname(&data)) {
            if LIB_DIRS.iter().any(|d| Path::new(d) == dir) {
                let file = path.file_name().unwrap().to_string_lossy().into_owned();
                let best = sonames.entry(dir.join(soname)).or_default();
                if *best < file {
                    *best = file;
                }
            }
        }
        if path == Path::new("etc/passwds").join(format!("passwd-{}", inputs.device.codename)) {
            passwd = Some(data.clone());
        }
        if path.starts_with("drivers") && path.extension().is_some_and(|e| e == "ko") {
            if let Ok(ours) = fs::read(inputs.modules.join(path.file_name().unwrap())) {
                header.set_size(ours.len() as u64);
                data = ours;
            }
        }
        out.append_data(&mut header, &path, data.as_slice())?;
    }

    let mut add = Additions { out: &mut out, seen: &mut seen };
    // What ldconfig would create on a device.
    for (link, target) in &sonames {
        add.link(link, target)?;
    }
    add.link(Path::new("lib/ld-linux.so.3"), "ld-2.11.1.so")?;
    // Links that point at development names, which updates leave out.
    add.link(Path::new("usr/lib/libcrypto.so"), "libcrypto.so.0.9.8")?;
    add.link(Path::new("lib/libpng.so"), "libpng12.so.0.43.0")?;
    for dir in ["proc", "sys", "dev", "tmp", "root", "var", "mnt/onboard", "mnt/user", "mnt/sd", "etc/wpa_supplicant"] {
        add.dir(Path::new(dir))?;
    }
    if inputs.device.hardware.soc == Soc::AllWinner {
        // Not in the update package, although Nickel loads it from here.
        for name in ["8821cs.ko", "sdio_wifi_pwr.ko"] {
            let module = fs::read(inputs.modules.join(name)).context("run guest/build.sh")?;
            add.file(&Path::new("drivers/b300-ntx").join(name), &module, 0o644)?;
        }
    }
    let guest = fs::read(inputs.guest_binary).context("guest binary missing, run guest/build.sh")?;
    add.file(Path::new("sbin/kobo-guest"), &guest, 0o755)?;
    add.link(Path::new("sbin/udevd"), "kobo-guest")?;
    add.link(Path::new("sbin/udevadm"), "kobo-guest")?;
    let Some(passwd) = passwd else { bail!("no passwd file for {}", inputs.device.codename) };
    add.file(Path::new("etc/passwd"), &passwd, 0o644)?;
    add.file(Path::new("etc/group"), b"root:x:0:\nmessagebus:x:30:\nnobody:x:99:\n", 0o644)?;
    add.file(Path::new("etc/dbus-1/system.conf"), DBUS_SYSTEM.as_bytes(), 0o644)?;
    add.file(Path::new("etc/dbus-1/session.conf"), DBUS_SESSION.as_bytes(), 0o644)?;
    add.file(Path::new("etc/wpa_supplicant/wpa_supplicant.conf.template"), WPA_TEMPLATE.as_bytes(), 0o644)?;
    add.file(Path::new("etc/hosts"), hosts().as_bytes(), 0o644)?;
    add.file(Path::new("etc/nsswitch.conf"), b"passwd: files\ngroup: files\nhosts: files dns\n", 0o644)?;
    out.into_inner()?.flush()?;
    Ok(())
}

/// Connecting there fails at once. The loopback interface is off, so 127.0.0.1
/// would make Nickel try for a minute.
const NOWHERE: &str = "255.255.255.255";

/// Kobo's servers would update the firmware and see a made-up serial number.
const BLOCKED: [&str; 24] = [
    "kobo.com", "www.kobo.com", "authorize.kobo.com", "storeapi.kobo.com", "static.kobo.com", "help.kobo.com",
    "readingservices.kobo.com", "cdn.kobo.com", "social.kobobooks.com", "ereaderfiles.kobo.com",
    "kobobooks.com", "www.kobobooks.com", "api.kobobooks.com", "store.kobobooks.com", "mobile.kobobooks.com",
    "auth.kobobooks.com", "images.kobobooks.com", "ecimages.kobobooks.com", "download.kobobooks.com",
    "cdn.kobobooks.com", "ereaderfiles.kobobooks.com", "notes.kobobooks.com", "storage.kobobooks.com",
    "secure.kobobooks.com",
];

fn hosts() -> String {
    let mut text = String::from("127.0.0.1 localhost kobo\n# Blocked by kobo-emu:\n");
    for name in BLOCKED {
        text += &format!("{NOWHERE} {name}\n");
    }
    text
}

const DBUS_SYSTEM: &str = r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>system</type>
  <user>root</user>
  <standard_system_servicedirs/>
  <servicehelper>/libexec/dbus-daemon-launch-helper</servicehelper>
  <listen>unix:path=/var/run/dbus/system_bus_socket</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow user="*"/>
    <allow own="*"/>
    <allow send_type="method_call"/>
    <allow send_type="signal"/>
    <allow send_requested_reply="true" send_type="method_return"/>
    <allow send_requested_reply="true" send_type="error"/>
    <allow receive_type="method_call"/>
    <allow receive_type="method_return"/>
    <allow receive_type="error"/>
    <allow receive_type="signal"/>
  </policy>
  <includedir>system.d</includedir>
</busconfig>
"#;

const DBUS_SESSION: &str = r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=/tmp</listen>
  <standard_session_servicedirs/>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#;

const WPA_TEMPLATE: &str = "ctrl_interface=/var/run/wpa_supplicant\nupdate_config=1\n";

/// Adds files the update package does not have; existing ones win.
struct Additions<'a, W: Write> {
    out: &'a mut tar::Builder<W>,
    seen: &'a mut BTreeSet<PathBuf>,
}

impl<W: Write> Additions<'_, W> {
    fn header(kind: tar::EntryType, mode: u32, size: usize) -> tar::Header {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_mode(mode);
        header.set_size(size as u64);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(1_600_000_000);
        header
    }

    fn link(&mut self, path: &Path, target: &str) -> Result<()> {
        if path.file_name().is_some_and(|f| f == target) || !self.seen.insert(path.to_owned()) {
            return Ok(());
        }
        let mut header = Self::header(tar::EntryType::Symlink, 0o777, 0);
        Ok(self.out.append_link(&mut header, path, target)?)
    }

    fn dir(&mut self, path: &Path) -> Result<()> {
        if !self.seen.insert(path.to_owned()) {
            return Ok(());
        }
        let mut header = Self::header(tar::EntryType::Directory, 0o755, 0);
        Ok(self.out.append_data(&mut header, path, io::empty())?)
    }

    fn file(&mut self, path: &Path, data: &[u8], mode: u32) -> Result<()> {
        if !self.seen.insert(path.to_owned()) {
            return Ok(());
        }
        let mut header = Self::header(tar::EntryType::Regular, mode, data.len());
        Ok(self.out.append_data(&mut header, path, data)?)
    }
}

/// DT_SONAME of a 32-bit ELF library.
fn soname(data: &[u8]) -> Option<String> {
    type Elf = object::elf::FileHeader32<object::Endianness>;
    if !data.starts_with(b"\x7fELF\x01") {
        return None;
    }
    let elf = Elf::parse(data).ok()?;
    let endian = elf.endian().ok()?;
    let segments = elf.program_headers(endian, data).ok()?;
    let dynamic = segments.iter().find_map(|s| s.dynamic(endian, data).ok().flatten())?;
    let value = |tag: u32| {
        dynamic.iter().find(|d| d.d_tag(endian) == tag).map(|d| u64::from(d.d_val(endian)))
    };
    let (strtab, name) = (value(object::elf::DT_STRTAB)?, value(object::elf::DT_SONAME)?);
    let bytes = segments
        .iter()
        .find_map(|s| s.data_range(endian, data, strtab + name, 1).ok().flatten().map(|b| b.as_ptr()))?;
    let at = bytes as usize - data.as_ptr() as usize;
    let end = data[at..].iter().position(|b| *b == 0)?;
    String::from_utf8(data[at..at + end].to_vec()).ok()
}
