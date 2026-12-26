//! Device profiles (devices/*.toml).

use std::path::Path;

use anyhow::{ensure, Context, Result};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub name: String,
    pub codename: String,
    /// Last three digits of the device UUID.
    pub id: u32,
    pub serial: String,
    pub kernel_version: String,
    pub panel: Panel,
    #[serde(default)]
    pub touch: Touch,
    pub hardware: Hardware,
    /// Whether Kobo offers firmware 6.x, as the device "NAME-6"
    #[serde(default)]
    pub has_firmware_6: bool,
    /// This is that device.
    #[serde(skip)]
    pub firmware_6: bool,
    /// Missing on the first Kobo Touch.
    pub hwconfig: Option<HwConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Panel {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    /// What each framebuffer rotation shows: 0 upright, 1 turned clockwise,
    /// 2 upside down, 3 counter-clockwise.
    pub rotations: [u8; 4],
    pub boot_rotation: u32,
    /// Which requested rotations the kernel turns by 180 degrees.
    #[serde(default)]
    pub inverted_rotations: Inverted,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Inverted {
    #[default]
    None,
    Odd,
    All,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Touch {
    pub protocol: Protocol,
    /// Whether the long axis of the touch panel starts at the top right corner
    /// instead of the top left.
    pub mirror_x: bool,
    /// Whether the long axis starts at the bottom.
    pub mirror_y: bool,
    /// Works with a Kobo Stylus; needs the "slots" protocol.
    pub pen: bool,
}

impl Default for Touch {
    fn default() -> Touch {
        Touch { protocol: Protocol::Snow, mirror_x: true, mirror_y: false, pen: false }
    }
}

/// How the touch driver reports a contact; named as in KOReader.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    /// ABS_X, ABS_Y and pressure only
    Single,
    Phoenix,
    Snow,
    /// The kernel's type B protocol
    Slots,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hardware {
    pub ram_mib: u32,
    pub cpus: u32,
    #[serde(default)]
    pub soc: Soc,
    pub battery: String,
    /// See `mixer` in kernel/kobohw/main.c.
    pub mixer: String,
}

/// Decides the disk layout and the display driver's interface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Soc {
    #[default]
    Nxp,
    MediaTek,
    AllWinner,
}

/// The fields of the NTX hardware config block that firmware looks at.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HwConfig {
    pub pcb: u8,
    pub cpu: u8,
    pub customer: u8,
    pub wifi: u8,
    /// Colour filter on the panel
    #[serde(default)]
    pub colour: bool,
}

impl Device {
    pub fn load(dir: &Path, name: &str) -> Result<Device> {
        let (profile, firmware_6) = match name.strip_suffix("-6") {
            Some(profile) => (profile, true),
            None => (name, false),
        };
        let path = dir.join(format!("{profile}.toml"));
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("unknown device {name} (no {})", path.display()))?;
        let mut device: Device = toml::from_str(&text).with_context(|| format!("in {}", path.display()))?;
        if firmware_6 {
            ensure!(device.has_firmware_6, "there is no firmware 6 for the {}", device.name);
            device.firmware_6 = true;
            device.name += ", firmware 6";
            // Its kernel names it differently.
            device.hardware.battery = "battery".to_owned();
        }
        Ok(device)
    }

    pub fn uuid(&self) -> String {
        format!("00000000-0000-0000-0000-{:012}", self.id)
    }

    /// The block `ntx_hwconfig` and Kobo's scripts read to identify the board.
    pub fn hwconfig_block(&self) -> Option<[u8; 512]> {
        const PAYLOAD: usize = 76;
        /// Long side of the panel by DisplayResolution value.
        const LONG_SIDES: [u32; 16] = [800, 1024, 1024, 1440, 1366, 1448, 1600, 400, 1872, 960, 0, 2200, 1440, 1600, 1920, 1680];
        let config = self.hwconfig.as_ref()?;
        let mut block = [0u8; 512];
        block[..14].copy_from_slice(b"HW CONFIG v3.8");
        block[15] = PAYLOAD as u8;
        let payload = &mut block[16..16 + PAYLOAD];
        payload[0] = config.pcb;
        payload[4] = config.wifi;
        payload[13] = config.customer;
        payload[27] = config.cpu;
        payload[64] = u8::from(config.colour) << 3;
        payload[31] = LONG_SIDES.iter().position(|l| *l == self.panel.height).unwrap_or(0) as u8;
        Some(block)
    }

    /// Bytes per pixel of the simulated panel.
    pub fn channels(&self) -> usize {
        if self.hwconfig.as_ref().is_some_and(|c| c.colour) { 3 } else { 1 }
    }

    /// Parameters of the kobohw driver.
    pub fn driver_options(&self) -> String {
        let p = &self.panel;
        let protocol = format!("{:?}", self.touch.protocol).to_lowercase();
        let rotations: String = p.rotations.iter().map(|r| r.to_string()).collect();
        format!(
            "width:{},height:{},rotations:{rotations},boot_rotate:{},rota_quirk:{},touch_protocol:{protocol},pen:{},hwtcon:{},sunxi:{},battery_name:{},mixer:{}",
            p.width, p.height, p.boot_rotation, p.inverted_rotations as u8, u8::from(self.touch.pen),
            u8::from(self.hardware.soc == Soc::MediaTek),
            u8::from(self.hardware.soc == Soc::AllWinner), self.hardware.battery, self.hardware.mixer
        )
    }

    pub fn names(dir: &Path) -> Result<Vec<String>> {
        let mut names: Vec<_> = std::fs::read_dir(dir)?
            .filter_map(|e| Some(e.ok()?.file_name().to_str()?.strip_suffix(".toml")?.to_owned()))
            .collect();
        names.sort();
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_are_valid() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../devices");
        for name in Device::names(&dir).unwrap() {
            let device = Device::load(&dir, &name).unwrap();
            let mut rotations = device.panel.rotations;
            rotations.sort();
            assert_eq!(rotations, [0, 1, 2, 3], "{name}");
            assert!(device.panel.boot_rotation < 4 && device.panel.width < device.panel.height, "{name}");
            // The kernel cuts its command line at 1024 bytes and we split at , and :
            assert!(device.driver_options().len() < 250, "{name}");
        }
    }
}
