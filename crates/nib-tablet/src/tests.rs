//! Headless end-to-end check of the render pipeline: Slint → shadow buffer →
//! ink composite → dirty rects → refresh classification. Slint's platform is
//! process-global, so this is the only test that installs it.

use std::time::Duration;

use slint::ComponentHandle;
use slint::platform::software_renderer::MinimalSoftwareWindow;

use crate::display::{Display, InputEvent};
use crate::pixel::Bgrx;
use crate::refresh::{DirtyRect, Refresh};
use crate::{app, event_loop, platform};

const PANEL: (u32, u32) = (1620, 2160);

/// In-memory panel that records presents and scripts input per loop turn.
struct MemDisplay {
    pixels: Vec<Bgrx>,
    presents: Vec<(DirtyRect, Refresh)>,
    script: Vec<Vec<InputEvent>>,
}

/// Run the loop for one turn per script entry, then quit. Returns the presents.
fn run(
    d: &mut MemDisplay,
    window: &MinimalSoftwareWindow,
    host: &app::UiHost,
    script: Vec<Vec<InputEvent>>,
) -> Vec<(DirtyRect, Refresh)> {
    d.script = script;
    event_loop::run(d, window, host);
    std::mem::take(&mut d.presents)
}

impl Display for MemDisplay {
    fn size(&self) -> (u32, u32) {
        PANEL
    }
    fn pixels_mut(&mut self) -> (&mut [Bgrx], usize) {
        (&mut self.pixels, PANEL.0 as usize)
    }
    fn present(&mut self, rect: DirtyRect, refresh: Refresh) {
        self.presents.push((rect, refresh));
    }
    fn poll_input(&mut self, out: &mut Vec<InputEvent>) {
        match self.script.is_empty() {
            true => out.push(InputEvent::Quit),
            false => out.extend(self.script.remove(0)),
        }
    }
    fn wait(&mut self, _: Duration) {}
}

#[test]
fn ui_frames_and_pen_ink() {
    let mut display = MemDisplay {
        pixels: vec![Bgrx::WHITE; (PANEL.0 * PANEL.1) as usize],
        presents: Vec::new(),
        script: Vec::new(),
    };
    let window = platform::NibPlatform::install(PANEL).unwrap();
    let host = app::build("test").unwrap();
    host.ui.show().unwrap();

    let d = &mut display;
    // Initial frame paints the whole panel and needs colour.
    let first = run(d, &window, &host, vec![vec![]]);
    let covered: u64 = first.iter().map(|(r, _)| r.w as u64 * r.h as u64).sum();
    assert!(covered >= PANEL.0 as u64 * PANEL.1 as u64, "first frame must paint the whole panel");
    assert!(first.iter().any(|&(_, r)| r == Refresh::Color));

    // A pen stroke across the canvas is pushed with the fast waveform.
    let canvas = host.canvas();
    assert!(!canvas.is_empty(), "canvas geometry must reach Rust");
    let (cx, cy) = ((canvas.x + 100) as f32, (canvas.y + 100) as f32);
    let strokes = run(d, &window, &host, vec![
        vec![InputEvent::PenDown { x: cx, y: cy, pressure: 0.5, eraser: false }],
        vec![InputEvent::PenMove { x: cx + 200.0, y: cy, pressure: 0.5 }],
        vec![InputEvent::PenUp],
    ]);
    assert!(strokes.iter().any(|&(r, f)| f == Refresh::Fast && r.contains(cx + 100.0, cy)));
    let inked = d.pixels[cy as usize * PANEL.0 as usize + cx as usize + 100];
    assert_eq!(inked, host.ink_color(), "wet ink is drawn in the selected colour");

    // Pen outside the canvas never inks.
    let outside = run(d, &window, &host, vec![
        vec![InputEvent::PenDown { x: 5.0, y: 5.0, pressure: 0.5, eraser: false }],
        vec![InputEvent::PenMove { x: 50.0, y: 5.0, pressure: 0.5 }],
    ]);
    assert!(outside.iter().all(|&(_, f)| f != Refresh::Fast));
}
