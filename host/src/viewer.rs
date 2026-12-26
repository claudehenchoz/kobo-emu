//! The window: shows the panel, turns the mouse into touch and keys into buttons.

use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use softbuffer::{Context, Surface};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use crate::device::Device;
use crate::session::Session;
use crate::{key_code, key_events, pen_down, pen_up, touch_down, touch_up, Pen};

/// How long a full refresh shows the inverted image.
const FLASH: Duration = Duration::from_millis(120);
const FRAME: Duration = Duration::from_millis(8);

type Screen = Surface<Rc<Window>, Rc<Window>>;

struct Viewer<'a> {
    session: Session<'a>,
    device: &'a Device,
    window: Option<(Rc<Window>, Screen)>,
    mouse: PhysicalPosition<f64>,
    /// Last touched panel position while the button is down.
    finger: Option<(u32, u32)>,
    /// The same for the pen, which is the right button (middle: erase).
    pen: Option<(Pen, u32, u32)>,
    /// Parts of the panel that show inverted for a moment
    flashes: Vec<([u32; 4], Instant)>,
    /// Set by the first attempt to close the window.
    closing: bool,
    result: Result<()>,
}

pub fn run(session: Session, device: &Device) -> Result<()> {
    let events = EventLoop::new()?;
    let mut viewer = Viewer {
        session,
        device,
        window: None,
        mouse: PhysicalPosition::new(0.0, 0.0),
        finger: None,
        pen: None,
        flashes: vec![],
        closing: false,
        result: Ok(()),
    };
    events.run_app(&mut viewer)?;
    viewer.result
}

/// Largest centred area with the panel's aspect: x, y, width, height.
fn fit(window: (u32, u32), panel: (u32, u32)) -> (u32, u32, u32, u32) {
    let (ww, wh, pw, ph) = (window.0 as u64, window.1 as u64, panel.0 as u64, panel.1 as u64);
    let (w, h) = if ww * ph <= wh * pw { (ww, ww * ph / pw) } else { (wh * pw / ph, wh) };
    (((ww - w) / 2) as u32, ((wh - h) / 2) as u32, w.max(1) as u32, h.max(1) as u32)
}

/// Averages the panel pixels behind each window pixel, so text stays legible.
fn scale(pixels: &[u8], panel: (u32, u32), out: &mut [u32], window: (u32, u32), inverted: &[[u32; 4]]) {
    let channels = pixels.len() / (panel.0 * panel.1) as usize;
    let (ox, oy, w, h) = fit(window, panel);
    out.fill(0x0040_4040);
    let span = |i: u32, from: u32, to: u32| {
        let a = (u64::from(i) * u64::from(from) / u64::from(to)) as usize;
        let b = (u64::from(i + 1) * u64::from(from)).div_ceil(u64::from(to)) as usize;
        a..b.max(a + 1)
    };
    let columns: Vec<_> = (0..w).map(|x| span(x, panel.0, w)).collect();
    for y in 0..h {
        let rows = span(y, panel.1, h);
        let row = rows.start as u32;
        let inverted: Vec<_> = inverted.iter().filter(|[_, top, _, bottom]| (*top..*bottom).contains(&row)).collect();
        let line = &mut out[((oy + y) * window.0 + ox) as usize..][..w as usize];
        for (px, cols) in line.iter_mut().zip(&columns) {
            let mut sums = [0u32; 3];
            for row in rows.clone() {
                let start = row * panel.0 as usize;
                for px in pixels[(start + cols.start) * channels..(start + cols.end) * channels].chunks_exact(channels) {
                    sums.iter_mut().enumerate().for_each(|(i, sum)| *sum += u32::from(px[i % channels]));
                }
            }
            let column = cols.start as u32;
            let invert = inverted.iter().any(|[left, _, right, _]| (*left..*right).contains(&column));
            let count = (rows.len() * cols.len()) as u32;
            *px = sums.iter().fold(0, |rgb, sum| {
                let level = sum / count;
                rgb << 8 | if invert { 255 - level } else { level }
            });
        }
    }
}

impl Viewer<'_> {
    fn panel_size(&self) -> (u32, u32) {
        (self.device.panel.width, self.device.panel.height)
    }

    fn panel_position(&self) -> Option<(u32, u32)> {
        let size = self.window.as_ref()?.0.inner_size();
        let panel = self.panel_size();
        let (ox, oy, w, h) = fit((size.width, size.height), panel);
        let x = ((self.mouse.x - f64::from(ox)) * f64::from(panel.0) / f64::from(w)) as i64;
        let y = ((self.mouse.y - f64::from(oy)) * f64::from(panel.1) / f64::from(h)) as i64;
        let inside = (0..i64::from(panel.0)).contains(&x) && (0..i64::from(panel.1)).contains(&y);
        inside.then_some((x as u32, y as u32))
    }

    fn draw(&mut self) -> Result<()> {
        let panel = self.panel_size();
        let Some((window, surface)) = &mut self.window else { return Ok(()) };
        let size = window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return Ok(());
        };
        let error = |e: softbuffer::SoftBufferError| anyhow!("cannot draw the window: {e}");
        surface.resize(w, h).map_err(error)?;
        let mut buffer = surface.buffer_mut().map_err(error)?;
        let inverted: Vec<_> = self.flashes.iter().map(|(area, _)| *area).collect();
        scale(&self.session.panel.visible(), panel, &mut buffer, (size.width, size.height), &inverted);
        window.pre_present_notify();
        buffer.present().map_err(error)
    }

    fn open(&mut self, events: &ActiveEventLoop) -> Result<()> {
        // Near the panel's real size on a 96 dpi screen, enlarged to be usable.
        let height = f64::from(self.device.panel.height) * 96.0 / f64::from(self.device.panel.dpi) * 1.7;
        let width = height * f64::from(self.device.panel.width) / f64::from(self.device.panel.height);
        let attributes = Window::default_attributes()
            .with_title(&self.device.name)
            .with_inner_size(LogicalSize::new(width, height));
        let window = Rc::new(events.create_window(attributes)?);
        let context = Context::new(window.clone()).map_err(|e| anyhow!("{e}"))?;
        let surface = Surface::new(&context, window.clone()).map_err(|e| anyhow!("{e}"))?;
        self.window = Some((window, surface));
        Ok(())
    }

    fn input(&self, events: &[crate::shm::InputEvent]) {
        // Fails only before the guest's driver has started.
        let _ = self.session.shm.send_input(events);
    }

    fn step(&mut self) -> Result<bool> {
        let state = self.session.pump()?;
        let now = Instant::now();
        let mut redraw = state.changed;
        let before = self.flashes.len();
        self.flashes.retain(|(_, until)| now < *until);
        redraw |= self.flashes.len() != before;
        self.flashes.extend(state.flashes.into_iter().map(|area| (area, now + FLASH)));
        if let (true, Some((window, _))) = (redraw, &self.window) {
            window.request_redraw();
        }
        Ok(state.running)
    }
}

impl ApplicationHandler for Viewer<'_> {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.window.is_none() {
            if let Err(e) = self.open(events) {
                self.result = Err(e);
                events.exit();
            }
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        match self.step() {
            Ok(true) => events.set_control_flow(ControlFlow::WaitUntil(Instant::now() + FRAME)),
            Ok(false) => events.exit(),
            Err(e) => {
                self.result = Err(e);
                events.exit();
            }
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::RedrawRequested => {
                if let Err(e) = self.draw() {
                    self.result = Err(e);
                    events.exit();
                }
            }
            WindowEvent::Resized(_) => {
                if let Some((window, _)) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse = position;
                if let (Some(last), Some(now)) = (self.finger, self.panel_position()) {
                    if last != now {
                        self.input(&touch_down(self.device, now.0, now.1, false));
                        self.finger = Some(now);
                    }
                }
                if let (Some((pen, x, y)), Some(now)) = (self.pen, self.panel_position()) {
                    if (x, y) != now {
                        self.input(&pen_down(self.device, pen, now.0, now.1, false));
                        self.pen = Some((pen, now.0, now.1));
                    }
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                if let Some((x, y)) = self.panel_position() {
                    self.input(&touch_down(self.device, x, y, true));
                    self.finger = Some((x, y));
                }
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } => {
                if let Some((x, y)) = self.finger.take() {
                    self.input(&touch_up(self.device, x, y));
                }
            }
            WindowEvent::MouseInput { state, button: button @ (MouseButton::Right | MouseButton::Middle), .. } if self.device.touch.pen => {
                let pen = if button == MouseButton::Right { Pen::Write } else { Pen::Erase };
                match (state, self.pen, self.panel_position()) {
                    (ElementState::Pressed, None, Some((x, y))) => {
                        self.input(&pen_down(self.device, pen, x, y, true));
                        self.pen = Some((pen, x, y));
                    }
                    (ElementState::Released, Some((held, x, y)), _) if held == pen => {
                        self.input(&pen_up(self.device, pen, x, y));
                        self.pen = None;
                    }
                    _ => {}
                }
            }
            WindowEvent::KeyboardInput { event, .. } if !event.repeat => {
                let name = match &event.logical_key {
                    Key::Named(NamedKey::ArrowRight | NamedKey::PageDown | NamedKey::Space) => "next",
                    Key::Named(NamedKey::ArrowLeft | NamedKey::PageUp) => "prev",
                    Key::Character(c) if c == "p" => "power",
                    Key::Character(c) if c == "c" => "cover",
                    _ => return,
                };
                if let Ok(code) = key_code(name) {
                    self.input(&key_events(code, event.state.is_pressed()));
                }
            }
            WindowEvent::CloseRequested => {
                // Shut down like a power-off so nothing is lost; a second try quits.
                if self.closing || self.session.power_off().is_err() {
                    events.exit();
                }
                self.closing = true;
                if let Some((window, _)) = &self.window {
                    window.set_title("Shutting down… (close again to force)");
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_aspect() {
        assert_eq!(fit((1264, 1680), (1264, 1680)), (0, 0, 1264, 1680));
        assert_eq!(fit((2000, 840), (1264, 1680)), (684, 0, 632, 840));
        assert_eq!(fit((632, 1000), (1264, 1680)), (0, 80, 632, 840));
    }

    #[test]
    fn averages_when_shrinking() {
        let mut out = [0u32; 1];
        scale(&[0, 255, 255, 0], (2, 2), &mut out, (1, 1), &[]);
        assert_eq!(out[0], 0x7f_7f7f);
        scale(&[0, 0, 0, 0], (2, 2), &mut out, (1, 1), &[[0, 0, 1, 1]]);
        assert_eq!(out[0], 0xff_ffff);
    }
}
