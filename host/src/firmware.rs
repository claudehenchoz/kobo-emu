//! Finds and downloads firmware from Kobo's own servers.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::device::Device;

/// Like `latest_url`, but works offline once it has been asked for a device.
pub fn find_url(cache: &Path, device: &Device) -> Result<String> {
    let known = cache.join(format!("{}{}.url", device.id, if device.firmware_6 { "-6" } else { "" }));
    match latest_url(device) {
        Ok(url) => {
            fs::create_dir_all(cache)?;
            fs::write(&known, &url)?;
            Ok(url)
        }
        Err(error) => match fs::read_to_string(&known) {
            Ok(url) => {
                eprintln!("Cannot ask Kobo for the newest firmware, using the last known one ({error:#})");
                Ok(url)
            }
            Err(_) => Err(error),
        },
    }
}

/// Asks Kobo's update service for the newest firmware of a device. A generic
/// serial is sent, nothing about the user.
fn latest_url(device: &Device) -> Result<String> {
    // Coming from too old a version yields an intermediate release on some models.
    // Firmware 6 is only offered to devices that already run it.
    let versions: &[&str] = if device.firmware_6 { &["6.0.0"] } else { &["4.38.21908", "0.0"] };
    for from in versions {
        let url = format!(
            "https://api.kobobooks.com/1.0/UpgradeCheck/Device/{}/kobo/{from}/N0",
            device.uuid()
        );
        let reply: serde_json::Value = ureq::get(&url).call()?.into_json()?;
        if let Some(url) = reply["UpgradeURL"].as_str() {
            return Ok(url.to_owned());
        }
    }
    bail!("Kobo offers no firmware for {}", device.name)
}

/// "4.38.23852" from ".../kobo-update-4.38.23852.zip".
pub fn version_of(url: &str) -> Result<String> {
    let file = url.rsplit('/').next().unwrap_or(url);
    file.trim_end_matches(".zip")
        .split('-')
        .find(|part| part.split('.').count() == 3 && part.starts_with(|c: char| c.is_ascii_digit()))
        .map(str::to_owned)
        .with_context(|| format!("no version in {file}"))
}

/// Downloads `url` unless it is cached. The zip's checksums are verified when
/// its members are read.
pub fn download(cache: &Path, url: &str) -> Result<PathBuf> {
    let mut parts = url.rsplit('/');
    let file = parts.next().context("bad URL")?;
    let dir = cache.join(url.split("/firmwares/").nth(1).and_then(|p| p.split('/').next()).unwrap_or("misc"));
    let path = dir.join(file);
    fs::create_dir_all(&dir)?;
    // Several models share a file and may be set up at the same time.
    let lock = File::create(dir.join("lock"))?;
    lock.lock()?;
    if path.exists() {
        return Ok(path);
    }
    let response = ureq::get(url).call()?;
    let expected: Option<u64> = response.header("content-length").and_then(|v| v.parse().ok());
    eprintln!("Downloading {url} ({} MB)", expected.unwrap_or(0) / 1_000_000);
    let part = dir.join(format!("{file}.part"));
    let size = io::copy(&mut response.into_reader(), &mut File::create(&part)?)?;
    if expected.is_some_and(|e| e != size) {
        bail!("download of {url} was cut short");
    }
    fs::rename(&part, &path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_versions() {
        assert_eq!(version_of("https://x/kobo-update-4.38.23852.zip").unwrap(), "4.38.23852");
        assert_eq!(version_of("https://x/kobo-update-4.28.17826-TouchFW-6417.zip").unwrap(), "4.28.17826");
        assert_eq!(version_of("https://x/qt6-update-6.1.286258.zip").unwrap(), "6.1.286258");
        assert!(version_of("https://x/thing.zip").is_err());
    }
}
