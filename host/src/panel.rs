//! The simulated e-ink panel: applies the guest's updates to an image that
//! only changes where and when the firmware refreshes it, like the real thing.

use crate::device::Device;
use crate::shm::{Shm, Update};

const FLAG_INVERT: u32 = 0x01;
const FLAG_MONOCHROME: u32 = 0x02;
/// KOBOHW_FLAG_OFFSET: `dither` is where the picture starts.
const FLAG_OFFSET: u32 = 0x4000_0000;
/// KOBOHW_FLAG_NO_CFA: show in grey although the panel has a colour filter.
const FLAG_NO_CFA: u32 = 0x8000_0000;

pub struct Panel {
    pub width: usize,
    pub height: usize,
    /// One grey byte per pixel, or three for red, green and blue, as seen with
    /// the device held upright.
    pub pixels: Vec<u8>,
    pub channels: usize,
    /// What earlier pictures left behind, per pixel. Only the window shows it.
    ghosts: Vec<i8>,
    /// See `device::Panel`.
    rotations: [u8; 4],
}

impl Panel {
    pub fn new(device: &Device) -> Panel {
        let (width, height, channels) = (device.panel.width as usize, device.panel.height as usize, device.channels());
        Panel { width, height, channels, pixels: vec![0xff; width * height * channels], ghosts: vec![0; width * height], rotations: device.panel.rotations }
    }

    pub fn apply(&mut self, shm: &Shm, u: &Update) {
        let Some(mut colours) = read_colours(shm, u) else { return };
        // DU (1) and A2 (4) only drive pixels to black or white.
        let two_level = matches!(u.waveform, 1 | 4) || u.flags & FLAG_MONOCHROME != 0;
        let greys: Vec<u8> = colours.iter().map(|c| luma(*c)).collect();
        if self.channels == 3 && !two_level && u.flags & FLAG_NO_CFA == 0 {
            blur_colour(&mut colours, u);
        } else {
            colours.iter_mut().zip(&greys).for_each(|(c, g)| *c = [*g; 3]);
        }
        let shown = self.rotations[u.rotate as usize & 3];
        let level = |v: u8| match two_level {
            true if v >= 128 => 255,
            true => 0,
            false => (v >> 4) * 17,
        };
        for (i, (colour, grey)) in colours.iter().zip(&greys).enumerate() {
            let (x, y) = (i % u.width as usize + u.left as usize, i / u.width as usize + u.top as usize);
            let Some(at) = self.index(x, y, shown) else { continue };
            let before = self.grey(at);
            if self.channels == 1 {
                self.pixels[at] = level(*grey);
            } else {
                self.pixels[at * 3..at * 3 + 3].copy_from_slice(&colour.map(level));
            }
            self.ghosts[at] = ghost(before, self.grey(at), self.ghosts[at], u.mode == 1, two_level);
        }
    }

    fn grey(&self, at: usize) -> u8 {
        match self.channels {
            1 => self.pixels[at],
            _ => luma([self.pixels[at * 3], self.pixels[at * 3 + 1], self.pixels[at * 3 + 2]]),
        }
    }

    /// The pixels with their ghosts.
    pub fn visible(&self) -> Vec<u8> {
        let mut out = self.pixels.clone();
        for (px, ghost) in out.chunks_exact_mut(self.channels).zip(&self.ghosts) {
            px.iter_mut().for_each(|v| *v = v.saturating_add_signed(*ghost));
        }
        out
    }

    /// Where an update ends up on the upright panel: left, top, right, bottom.
    pub fn area(&self, u: &Update) -> Option<[u32; 4]> {
        let shown = self.rotations[u.rotate as usize & 3];
        let (right, bottom) = (u.left + u.width.checked_sub(1)?, u.top + u.height.checked_sub(1)?);
        let corners = [self.index(u.left as usize, u.top as usize, shown)?, self.index(right as usize, bottom as usize, shown)?];
        let [a, b] = corners.map(|at| ((at % self.width) as u32, (at / self.width) as u32));
        Some([a.0.min(b.0), a.1.min(b.1), a.0.max(b.0) + 1, a.1.max(b.1) + 1])
    }

    fn index(&self, x: usize, y: usize, shown: u8) -> Option<usize> {
        let (w, h) = (self.width, self.height);
        let (px, py) = match shown {
            0 => (x, y),
            1 => ((w - 1).checked_sub(y)?, x),
            2 => ((w - 1).checked_sub(x)?, (h - 1).checked_sub(y)?),
            _ => (y, (h - 1).checked_sub(x)?),
        };
        (px < w && py < h).then_some(py * w + px)
    }
}

/// What remains of the old grey level after an update. A full refresh clears
/// it; other updates leave pixels alone that do not change. The percentages are
/// guesses that look plausible, not measurements.
fn ghost(before: u8, now: u8, ghost: i8, full: bool, two_level: bool) -> i8 {
    if full {
        return 0;
    }
    if before == now {
        return ghost;
    }
    let percent = if two_level { 10 } else { 5 };
    ((i32::from(before) + i32::from(ghost) - i32::from(now)) * percent / 100) as i8
}

/// The updated part of the framebuffer.
fn read_colours(shm: &Shm, u: &Update) -> Option<Vec<[u8; 3]>> {
    let bytes = u.bpp as usize / 8;
    let mut row = vec![0u8; u.width as usize * bytes];
    let mut colours = Vec::with_capacity((u.width * u.height) as usize);
    let start = if u.flags & FLAG_OFFSET != 0 { u.dither as usize } else { 0 };
    for y in u.top..u.top + u.height {
        let offset = start + (y + u.yoffset) as usize * u.line_length as usize + u.left as usize * bytes;
        if !shm.read_fb(offset, &mut row) {
            return None;
        }
        for px in row.chunks_exact(bytes) {
            let colour = match *px {
                [g] if u.grayscale == 2 => [255 - g; 3],
                [g] => [g; 3],
                [lo, hi] => {
                    let v = u32::from(u16::from_le_bytes([lo, hi]));
                    [(v >> 11) * 255 / 31, (v >> 5 & 63) * 255 / 63, (v & 31) * 255 / 31].map(|c| c as u8)
                }
                [b, g, r, _] => [r, g, b],
                _ => return None,
            };
            colours.push(if u.flags & FLAG_INVERT != 0 { colour.map(|c| 255 - c) } else { colour });
        }
    }
    Some(colours)
}

/// Roughly what a colour filter does: full detail in brightness, half of it in
/// colour, and paler than on a computer screen.
fn blur_colour(colours: &mut [[u8; 3]], u: &Update) {
    const SATURATION: i32 = 60; // percent
    let (width, height) = (u.width as usize, u.height as usize);
    for y in (0..height).step_by(2) {
        for x in (0..width).step_by(2) {
            let cell = [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)];
            let cell = cell.iter().filter(|(x, y)| *x < width && *y < height).map(|(x, y)| y * width + x);
            let (mut sum, mut n) = ([0i32; 3], 0);
            for i in cell.clone() {
                (0..3).for_each(|c| sum[c] += i32::from(colours[i][c]));
                n += 1;
            }
            let mean = sum.map(|s| (s / n) as u8);
            let tint = mean.map(|c| (i32::from(c) - i32::from(luma(mean))) * SATURATION / 100);
            for i in cell {
                let grey = i32::from(luma(colours[i]));
                colours[i] = tint.map(|t| (grey + t).clamp(0, 255) as u8);
            }
        }
    }
}

fn luma([r, g, b]: [u8; 3]) -> u8 {
    ((u32::from(r) * 77 + u32::from(g) * 151 + u32::from(b) * 28) >> 8) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_refreshes_clear_ghosts() {
        let after_fast = ghost(0, 255, 0, false, true);
        assert!(after_fast < 0);
        assert_eq!(ghost(255, 255, after_fast, false, false), after_fast);
        assert!(ghost(0, 255, 0, false, false) > after_fast);
        assert_eq!(ghost(255, 255, after_fast, true, false), 0);
    }

    #[test]
    fn grey_stays_grey_and_red_stays_reddish() {
        let u = Update { width: 2, height: 1, ..Default::default() };
        let mut grey = [[10; 3], [200; 3]];
        blur_colour(&mut grey, &u);
        assert_eq!(grey, [[10; 3], [200; 3]]);
        let mut red = [[255, 0, 0]; 2];
        blur_colour(&mut red, &u);
        assert!(red[0][0] > red[0][1] + 100 && red[0][0] < 255);
    }
}
