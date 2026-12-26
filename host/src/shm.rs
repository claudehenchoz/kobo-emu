//! Memory shared with the guest driver. Keep in step with kernel/kobohw/shm.h.

use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::atomic::{fence, AtomicU32, Ordering};

use anyhow::{bail, Context, Result};
use memmap2::MmapRaw;

pub const SIZE: u64 = 32 << 20;
const MAGIC: u32 = 0x4f42_4f4b;
const OFF_UPD: usize = 0x1000;
const OFF_INP: usize = 0x8000;
const OFF_FB: usize = 0x10_0000;
const UPD_SLOTS: u32 = 256;
const INP_SLOTS: u32 = 1024;

/// Header fields, as u32 indices.
#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Hdr {
    Magic = 0,
    UpdHead = 9,
    UpdTail = 10,
    InpHead = 11,
    InpTail = 12,
    BatCapacity = 18,
    UsbPlugged = 20,
    Suspended = 22,
    StayAwake = 23,
    Splash = 25,
}

#[derive(Debug, Clone, Copy)]
#[repr(C)]
#[derive(Default)]
pub struct Update {
    pub top: u32,
    pub left: u32,
    pub width: u32,
    pub height: u32,
    pub waveform: u32,
    pub mode: u32,
    pub marker: u32,
    pub flags: u32,
    pub bpp: u32,
    pub rotate: u32,
    pub line_length: u32,
    pub xres: u32,
    pub yres: u32,
    pub yoffset: u32,
    pub grayscale: u32,
    pub dither: u32,
}

#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct InputEvent {
    pub dev: u32,
    pub kind: u32,
    pub code: u32,
    pub value: u32,
}

pub struct Shm {
    map: MmapRaw,
    file: File,
}

impl Shm {
    pub fn create(path: &Path) -> Result<Shm> {
        // A new file each time: shrinking the old one would crash clients that
        // still have it mapped.
        let new = path.with_extension("new");
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&new)?;
        file.set_len(SIZE)?;
        std::fs::rename(&new, path)?;
        Ok(Shm { map: MmapRaw::map_raw(&file)?, file })
    }

    pub fn open(path: &Path) -> Result<Shm> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .context("the emulator is not running")?;
        if file.metadata()?.len() != SIZE {
            bail!("unexpected size of {}", path.display());
        }
        Ok(Shm { map: MmapRaw::map_raw(&file)?, file })
    }

    fn hdr(&self, field: Hdr) -> &AtomicU32 {
        // SAFETY: in bounds, aligned, and the mapping lives as long as self.
        unsafe { &*(self.map.as_mut_ptr() as *const AtomicU32).add(field as usize) }
    }

    pub fn get(&self, field: Hdr) -> u32 {
        self.hdr(field).load(Ordering::Acquire)
    }

    pub fn set(&self, field: Hdr, value: u32) {
        self.hdr(field).store(value, Ordering::Release);
    }

    /// Wakes the device and keeps it awake until `StayAwake` is cleared.
    pub fn hold_awake(&self) -> Result<()> {
        self.set(Hdr::StayAwake, 1);
        fence(Ordering::SeqCst);
        for _ in 0..1000 {
            if self.get(Hdr::Suspended) == 0 {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        bail!("the device does not wake up")
    }

    /// Forgets the last guest. Only while no guest runs.
    pub fn clear_header(&self) {
        // SAFETY: the first page is inside the mapping.
        unsafe { std::ptr::write_bytes(self.map.as_mut_ptr(), 0, OFF_UPD) };
    }

    /// Really asleep, not only napping until the next touch. Snapshots from
    /// before 0.1.0 have 3 here for both.
    pub fn asleep(&self) -> bool {
        self.get(Hdr::Suspended) >= 2
    }

    pub fn ready(&self) -> bool {
        self.get(Hdr::Magic) == MAGIC
    }

    /// The next screen update, if any. Call `finish_update` once it is shown.
    pub fn next_update(&self) -> Option<Update> {
        let tail = self.get(Hdr::UpdTail);
        if !self.ready() || tail == self.get(Hdr::UpdHead) {
            return None;
        }
        Some(self.update(tail))
    }

    /// Whether something larger than a clock or an icon was drawn since `last`,
    /// which moves on to now.
    pub fn redrawn(&self, last: &mut u32) -> bool {
        let head = self.get(Hdr::UpdHead);
        let count = head.wrapping_sub(*last);
        *last = head;
        (1..=count.min(UPD_SLOTS)).any(|i| {
            let update = self.update(head.wrapping_sub(i));
            u64::from(update.width) * u64::from(update.height) * 100 > u64::from(update.xres) * u64::from(update.yres)
        })
    }

    /// The update with this number. Only the last 256 are there.
    pub fn update(&self, number: u32) -> Update {
        let slot = (number % UPD_SLOTS) as usize * size_of::<Update>();
        // SAFETY: the slot is inside the mapping; the guest filled it before
        // publishing upd_head.
        unsafe { self.map.as_ptr().add(OFF_UPD + slot).cast::<Update>().read_volatile() }
    }

    pub fn finish_update(&self) {
        self.set(Hdr::UpdTail, self.get(Hdr::UpdTail).wrapping_add(1));
    }

    /// Copies `len` framebuffer bytes at `offset` into `out`.
    pub fn read_fb(&self, offset: usize, out: &mut [u8]) -> bool {
        if offset.saturating_add(out.len()) > SIZE as usize - OFF_FB {
            return false;
        }
        // SAFETY: bounds checked above. The guest may write concurrently, which
        // can only tear pixels.
        unsafe {
            let src = self.map.as_ptr().add(OFF_FB + offset);
            std::ptr::copy_nonoverlapping(src, out.as_mut_ptr(), out.len());
        }
        true
    }

    /// Queues events for the guest. Several processes may call this at once.
    pub fn send_input(&self, events: &[InputEvent]) -> Result<()> {
        if !self.ready() {
            bail!("the guest has not started its input driver yet");
        }
        use std::os::fd::AsRawFd;
        // SAFETY: plain flock on a descriptor we own.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_EX) };
        let mut head = self.get(Hdr::InpHead);
        let free = INP_SLOTS - head.wrapping_sub(self.get(Hdr::InpTail));
        let fits = events.len() as u32 <= free;
        if fits {
            for event in events {
                let slot = (head % INP_SLOTS) as usize * size_of::<InputEvent>();
                // SAFETY: the slot is inside the mapping and not in use.
                unsafe {
                    self.map.as_mut_ptr().add(OFF_INP + slot).cast::<InputEvent>().write_volatile(*event)
                };
                head = head.wrapping_add(1);
            }
            fence(Ordering::Release);
            self.set(Hdr::InpHead, head);
        }
        // SAFETY: as above.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
        if !fits {
            bail!("the guest is not reading input");
        }
        Ok(())
    }
}
