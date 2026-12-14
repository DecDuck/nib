//! The hardware boundary: everything above this trait runs unchanged in the
//! simulator and on the tablet.

use std::time::Duration;

use crate::pixel::Bgrx;
use crate::refresh::{DirtyRect, Refresh};

/// Raw input in panel pixels. Touch (`Pointer*`) drives the UI; the pen
/// (`Pen*`) only ever produces ink, so palms cannot draw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputEvent {
    PointerDown { x: f32, y: f32 },
    PointerMove { x: f32, y: f32 },
    PointerUp { x: f32, y: f32 },
    /// Pointer left the surface (e.g. finger lifted off-screen, mouse left window).
    PointerExit,
    /// Pen tip (or eraser end) touched the glass. `pressure` is 0..=1, 0 if unknown.
    PenDown { x: f32, y: f32, pressure: f32, eraser: bool },
    PenMove { x: f32, y: f32, pressure: f32 },
    PenUp,
    /// Power key pressed or released. Short press = sleep/wake, long = quit.
    PowerKey { pressed: bool },
    /// The user or system asked the app to stop (simulator window closed / Esc).
    #[cfg_attr(not(any(feature = "simulator", test)), allow(dead_code))]
    Quit,
}

/// A BGRX32 panel that Slint renders into and that can show dirty rects.
pub trait Display {
    /// Panel size in physical pixels.
    fn size(&self) -> (u32, u32);

    /// The persistent framebuffer and its row stride in pixels. Contents must
    /// survive between frames (Slint renders with `ReusedBuffer`).
    fn pixels_mut(&mut self) -> (&mut [Bgrx], usize);

    /// Push one rendered rectangle to the glass.
    fn present(&mut self, rect: DirtyRect, refresh: Refresh);

    /// Push several rectangles of one frame. The device sends them as one
    /// update (a mode per rectangle), so the panel doesn't run one after the
    /// other.
    fn present_all(&mut self, parts: &[(DirtyRect, Refresh)]) {
        for &(rect, refresh) in parts {
            self.present(rect, refresh);
        }
    }

    /// Collect pending input without blocking.
    fn poll_input(&mut self, out: &mut Vec<InputEvent>);

    /// Idle for at most `timeout`, returning early on input where possible.
    fn wait(&mut self, timeout: Duration);
}

/// Milliseconds since nib started, for timing logs (`NIB_LOG_SWAPS`).
pub fn log_time() -> String {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    format!("@{}", START.get_or_init(std::time::Instant::now).elapsed().as_millis())
}
