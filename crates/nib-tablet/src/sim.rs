//! Desktop simulator: renders into the same BGRX panel buffer the tablet uses
//! and shows it, downscaled, in a window. Logs each dirty rect and the
//! refresh class the device would use.
//! Left mouse = touch, right mouse = pen, Shift + right = eraser, P = power key, Esc = quit.

use std::time::Duration;

use minifb::{Key, MouseButton, MouseMode, Window, WindowOptions};

use crate::display::{Display, InputEvent};
use crate::pixel::Bgrx;
use crate::refresh::{DirtyRect, Refresh};

/// Paper Pro panel resolution (portrait).
pub const PANEL: (u32, u32) = (1620, 2160);
/// Panel pixels per window pixel, so the simulator fits on a desktop screen.
const DOWNSCALE: u32 = 2;
const FRAME: Duration = Duration::from_millis(16);

pub struct SimDisplay {
    panel: Vec<Bgrx>,
    view: Vec<u32>,
    window: Window,
    mouse_down: bool,
    pen_down: bool,
    power_down: bool,
    last_mouse: Option<(f32, f32)>,
}

impl SimDisplay {
    pub fn open() -> Result<Self, minifb::Error> {
        let (vw, vh) = view_size();
        let window = Window::new("nib tablet (simulator)", vw, vh, WindowOptions::default())?;
        Ok(Self {
            panel: vec![Bgrx::WHITE; (PANEL.0 * PANEL.1) as usize],
            view: vec![0x00FF_FFFF; vw * vh],
            window,
            mouse_down: false,
            pen_down: false,
            power_down: false,
            last_mouse: None,
        })
    }

    /// Box-filter the panel rect into the window buffer.
    fn blit(&mut self, rect: DirtyRect) {
        let s = DOWNSCALE;
        let (vw, _) = view_size();
        let (vx0, vy0) = (rect.x / s, rect.y / s);
        let vx1 = (rect.x + rect.w).div_ceil(s).min(PANEL.0 / s);
        let vy1 = (rect.y + rect.h).div_ceil(s).min(PANEL.1 / s);
        for vy in vy0..vy1 {
            for vx in vx0..vx1 {
                let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
                for dy in 0..s {
                    for dx in 0..s {
                        let px = self.panel[((vy * s + dy) * PANEL.0 + vx * s + dx) as usize];
                        (r, g, b) = (r + px.r as u32, g + px.g as u32, b + px.b as u32);
                    }
                }
                let n = s * s;
                self.view[vy as usize * vw + vx as usize] = (r / n) << 16 | (g / n) << 8 | (b / n);
            }
        }
    }
}

impl SimDisplay {
    /// Right mouse button = pen (Shift + right = eraser end), fixed pressure.
    fn poll_pen(&mut self, pos: Option<(f32, f32)>, out: &mut Vec<InputEvent>) {
        let down = self.window.get_mouse_down(MouseButton::Right) && pos.is_some();
        let eraser = self.window.is_key_down(Key::LeftShift) || self.window.is_key_down(Key::RightShift);
        match (pos, self.pen_down, down) {
            (Some((x, y)), false, true) => out.push(InputEvent::PenDown { x, y, pressure: 0.5, eraser }),
            (_, true, false) => out.push(InputEvent::PenUp),
            (Some((x, y)), true, true) if pos != self.last_mouse => {
                out.push(InputEvent::PenMove { x, y, pressure: 0.5 })
            }
            _ => {}
        }
        self.pen_down = down;
    }
}

fn view_size() -> (usize, usize) {
    ((PANEL.0 / DOWNSCALE) as usize, (PANEL.1 / DOWNSCALE) as usize)
}

impl Display for SimDisplay {
    fn size(&self) -> (u32, u32) {
        PANEL
    }

    fn pixels_mut(&mut self) -> (&mut [Bgrx], usize) {
        (&mut self.panel, PANEL.0 as usize)
    }

    fn present(&mut self, rect: DirtyRect, refresh: Refresh) {
        eprintln!("present {:>4},{:<4} {:>4}x{:<4} {refresh:?}", rect.x, rect.y, rect.w, rect.h);
        self.blit(rect);
        let (vw, vh) = view_size();
        if let Err(e) = self.window.update_with_buffer(&self.view, vw, vh) {
            eprintln!("simulator: blit failed: {e}");
        }
    }

    fn poll_input(&mut self, out: &mut Vec<InputEvent>) {
        if !self.window.is_open() || self.window.is_key_down(Key::Escape) {
            out.push(InputEvent::Quit);
            return;
        }
        let s = DOWNSCALE as f32;
        let pos = self.window.get_mouse_pos(MouseMode::Discard).map(|(x, y)| (x * s, y * s));
        let down = self.window.get_mouse_down(MouseButton::Left);
        match (pos, self.mouse_down, down) {
            (Some((x, y)), false, true) => out.push(InputEvent::PointerDown { x, y }),
            (Some((x, y)), true, false) => out.push(InputEvent::PointerUp { x, y }),
            (Some((x, y)), _, _) if pos != self.last_mouse => out.push(InputEvent::PointerMove { x, y }),
            (None, _, _) if self.last_mouse.is_some() => out.push(InputEvent::PointerExit),
            _ => {}
        }
        self.poll_pen(pos, out);
        let power = self.window.is_key_down(Key::P);
        if power != self.power_down {
            out.push(InputEvent::PowerKey { pressed: power });
            self.power_down = power;
        }
        self.mouse_down = down && pos.is_some();
        self.last_mouse = pos;
    }

    fn wait(&mut self, timeout: Duration) {
        std::thread::sleep(timeout.min(FRAME));
        self.window.update();
    }
}
