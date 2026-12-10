//! Paper Pro input: pen digitiser, multitouch screen, power key → InputEvents.
//!
//! Axis orientation: the pen mapping (raw axis → panel axis, no swap/flip)
//! matches quill's on-device scribble demo. Touch orientation is unverified;
//! override with `NIB_PEN_AXES` / `NIB_TOUCH_AXES` = comma list of
//! `swap`, `flipx`, `flipy` (applied in that order).

use crate::display::InputEvent;
use crate::evdev::{self as ev, EvDev, Event};

/// Raw digitiser coordinates → panel pixels.
struct Mapping {
    x: (i32, i32),
    y: (i32, i32),
    swap: bool,
    flip_x: bool,
    flip_y: bool,
    panel: (f32, f32),
}

impl Mapping {
    fn new(dev: &EvDev, codes: (u16, u16), env: &str, panel: (u32, u32)) -> Self {
        let x = dev.abs_range(codes.0).unwrap_or((0, 1));
        let y = dev.abs_range(codes.1).unwrap_or((0, 1));
        let opts = std::env::var(env).unwrap_or_default();
        let has = |o: &str| opts.split(',').any(|s| s.trim() == o);
        let m = Self { x, y, swap: has("swap"), flip_x: has("flipx"), flip_y: has("flipy"), panel: (panel.0 as f32, panel.1 as f32) };
        eprintln!("nib-tablet: {} ({}) x={x:?} y={y:?} {env}={opts:?}", dev.name, dev.path);
        m
    }

    fn map(&self, rx: i32, ry: i32) -> (f32, f32) {
        let norm = |v: i32, (lo, hi): (i32, i32)| ((v - lo) as f32 / (hi - lo).max(1) as f32).clamp(0.0, 1.0);
        let (mut nx, mut ny) = (norm(rx, self.x), norm(ry, self.y));
        if self.swap {
            (nx, ny) = (ny, nx);
        }
        if self.flip_x {
            nx = 1.0 - nx;
        }
        if self.flip_y {
            ny = 1.0 - ny;
        }
        (nx * (self.panel.0 - 1.0), ny * (self.panel.1 - 1.0))
    }
}

pub struct Pen {
    dev: EvDev,
    map: Mapping,
    pressure_max: f32,
    raw: (i32, i32, i32),
    touching: bool,
    eraser: bool,
    /// Pen or eraser end hovering within range: touch is suppressed.
    pub in_range: bool,
    down_sent: bool,
    moved: bool,
}

impl Pen {
    pub fn open(panel: (u32, u32)) -> std::io::Result<Self> {
        let dev = EvDev::open_by_name("marker input")?;
        let map = Mapping::new(&dev, (ev::ABS_X, ev::ABS_Y), "NIB_PEN_AXES", panel);
        let pressure_max = dev.abs_range(ev::ABS_PRESSURE).map_or(4095, |r| r.1).max(1) as f32;
        Ok(Self { dev, map, pressure_max, raw: (0, 0, 0), touching: false, eraser: false, in_range: false, down_sent: false, moved: false })
    }

    pub fn poll(&mut self, buf: &mut Vec<Event>, out: &mut Vec<InputEvent>) {
        buf.clear();
        if let Err(e) = self.dev.read_into(buf) {
            eprintln!("nib-tablet: pen read failed: {e}");
        }
        for e in buf.iter() {
            match (e.kind, e.code) {
                (ev::EV_ABS, ev::ABS_X) => (self.raw.0, self.moved) = (e.value, true),
                (ev::EV_ABS, ev::ABS_Y) => (self.raw.1, self.moved) = (e.value, true),
                (ev::EV_ABS, ev::ABS_PRESSURE) => (self.raw.2, self.moved) = (e.value, true),
                (ev::EV_KEY, ev::BTN_TOUCH) => self.touching = e.value != 0,
                (ev::EV_KEY, ev::BTN_TOOL_RUBBER) => (self.eraser, self.in_range) = (e.value != 0, e.value != 0),
                (ev::EV_KEY, ev::BTN_TOOL_PEN) => self.in_range = e.value != 0,
                (ev::EV_SYN, ev::SYN_REPORT) => self.report(out),
                _ => {}
            }
        }
    }

    fn report(&mut self, out: &mut Vec<InputEvent>) {
        let (x, y) = self.map.map(self.raw.0, self.raw.1);
        let pressure = self.raw.2 as f32 / self.pressure_max;
        match (self.touching, self.down_sent) {
            (true, false) => out.push(InputEvent::PenDown { x, y, pressure, eraser: self.eraser }),
            (true, true) if self.moved => out.push(InputEvent::PenMove { x, y, pressure }),
            (false, true) => out.push(InputEvent::PenUp),
            _ => {}
        }
        self.down_sent = self.touching;
        self.moved = false;
    }

    pub fn fd(&self) -> std::os::fd::RawFd {
        self.dev.fd()
    }
}

const SLOTS: usize = 16;

/// Multitouch (protocol B) reduced to one pointer: the first finger down.
pub struct Touch {
    dev: EvDev,
    map: Mapping,
    ids: [i32; SLOTS],
    pos: [(i32, i32); SLOTS],
    slot: usize,
    pointer: Option<usize>,
    moved: bool,
}

impl Touch {
    pub fn open(panel: (u32, u32)) -> std::io::Result<Self> {
        let dev = EvDev::open_by_name("touch input")?;
        let map = Mapping::new(&dev, (ev::ABS_MT_POSITION_X, ev::ABS_MT_POSITION_Y), "NIB_TOUCH_AXES", panel);
        Ok(Self { dev, map, ids: [-1; SLOTS], pos: [(0, 0); SLOTS], slot: 0, pointer: None, moved: false })
    }

    /// `suppress`: pen in range, so treat touches as palms.
    pub fn poll(&mut self, buf: &mut Vec<Event>, suppress: bool, out: &mut Vec<InputEvent>) {
        buf.clear();
        if let Err(e) = self.dev.read_into(buf) {
            eprintln!("nib-tablet: touch read failed: {e}");
        }
        for e in buf.iter() {
            let s = self.slot;
            match (e.kind, e.code) {
                (ev::EV_ABS, ev::ABS_MT_SLOT) => self.slot = (e.value.max(0) as usize).min(SLOTS - 1),
                (ev::EV_ABS, ev::ABS_MT_TRACKING_ID) => self.ids[s] = e.value,
                (ev::EV_ABS, ev::ABS_MT_POSITION_X) => (self.pos[s].0, self.moved) = (e.value, true),
                (ev::EV_ABS, ev::ABS_MT_POSITION_Y) => (self.pos[s].1, self.moved) = (e.value, true),
                (ev::EV_SYN, ev::SYN_REPORT) => self.report(suppress, out),
                _ => {}
            }
        }
    }

    fn report(&mut self, suppress: bool, out: &mut Vec<InputEvent>) {
        let at = |s: usize| self.map.map(self.pos[s].0, self.pos[s].1);
        match self.pointer {
            Some(_) if suppress => {
                out.push(InputEvent::PointerExit);
                self.pointer = None;
            }
            Some(s) if self.ids[s] < 0 => {
                let (x, y) = at(s);
                out.push(InputEvent::PointerUp { x, y });
                self.pointer = None;
            }
            Some(s) if self.moved => {
                let (x, y) = at(s);
                out.push(InputEvent::PointerMove { x, y });
            }
            None if !suppress => {
                if let Some(s) = (0..SLOTS).find(|&s| self.ids[s] >= 0) {
                    let (x, y) = at(s);
                    out.push(InputEvent::PointerDown { x, y });
                    self.pointer = Some(s);
                }
            }
            _ => {}
        }
        self.moved = false;
    }

    pub fn fd(&self) -> std::os::fd::RawFd {
        self.dev.fd()
    }
}

/// Power key press/release (autorepeat ignored).
pub fn poll_power(dev: &mut EvDev, buf: &mut Vec<Event>, out: &mut Vec<InputEvent>) {
    buf.clear();
    let _ = dev.read_into(buf);
    for e in buf.iter().filter(|e| e.kind == ev::EV_KEY && e.code == ev::KEY_POWER && e.value != 2) {
        out.push(InputEvent::PowerKey { pressed: e.value == 1 });
    }
}
