//! The app-owned event loop: input → Slint / ink → render → dirty rects → panel.

use std::time::{Duration, Instant};

use slint::LogicalPosition;
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::platform::{PointerEventButton, WindowEvent};

use crate::app::UiHost;
use crate::display::{Display, InputEvent};
use crate::drawing::{Drawing, Update};
use crate::geom::DirtyRect;
use crate::platform::SCALE_FACTOR;
use crate::refresh::{self, Refresh};

/// Longest idle wait. E-paper apps rarely animate, so this mostly bounds how
/// long until we notice timers or a quit request.
const MAX_IDLE: Duration = Duration::from_millis(50);

/// Run until the display reports [`InputEvent::Quit`].
pub fn run(display: &mut dyn Display, window: &MinimalSoftwareWindow, host: &UiHost) {
    let (width, height) = display.size();
    let mut drawing = Drawing::new(width, height);
    let mut input = Vec::new();
    let mut updates: Vec<Update> = Vec::new();
    loop {
        slint::platform::update_timers_and_animations();
        drawing.set_canvas(host.canvas());

        input.clear();
        display.poll_input(&mut input);
        for &event in &input {
            if !handle(event, display, &mut drawing, window, host, &mut updates) {
                return;
            }
        }

        let (panel, stride) = display.pixels_mut();
        if host.take_clear_request() {
            drawing.clear(panel, stride, &mut updates);
        }
        drawing.tick(Instant::now(), panel, stride, &mut updates);

        window.draw_if_needed(|renderer| {
            let (shadow, shadow_stride) = drawing.shadow_mut();
            let region = renderer.render(shadow, shadow_stride);
            let (panel, stride) = display.pixels_mut();
            for (pos, size) in region.iter() {
                let rect = DirtyRect::new(pos.x as u32, pos.y as u32, size.width, size.height);
                drawing.compose(panel, stride, rect);
                updates.push((rect, refresh::classify(panel, stride, rect)));
            }
        });

        present(display, &mut updates);

        if !window.has_active_animations() {
            let mut wait = slint::platform::duration_until_next_timer_update().map_or(MAX_IDLE, |d| d.min(MAX_IDLE));
            if let Some(t) = drawing.deadline() {
                wait = wait.min(t.saturating_duration_since(Instant::now()));
            }
            display.wait(wait);
        }
    }
}

/// Route one input event. Returns false to quit.
fn handle(event: InputEvent, display: &mut dyn Display, drawing: &mut Drawing, window: &MinimalSoftwareWindow, host: &UiHost, out: &mut Vec<Update>) -> bool {
    let (panel, stride) = display.pixels_mut();
    match event {
        InputEvent::Quit => return false,
        InputEvent::PenDown { x, y, pressure, eraser } => {
            drawing.pen_down((x, y, pressure), eraser, host.ink_color(), panel, stride, out)
        }
        InputEvent::PenMove { x, y, pressure } => drawing.pen_move((x, y, pressure), panel, stride, out),
        InputEvent::PenUp => drawing.pen_up(Instant::now()),
        pointer => window.dispatch_event(to_window_event(pointer)),
    }
    true
}

/// Push updates: all live-ink rects merged into one fast swap first (lowest
/// latency), then UI/dry rects one by one.
fn present(display: &mut dyn Display, updates: &mut Vec<Update>) {
    let fast = updates.iter().filter(|u| u.1 == Refresh::Fast).fold(DirtyRect::default(), |a, u| a.union(u.0));
    if !fast.is_empty() {
        display.present(fast, Refresh::Fast);
    }
    for &(rect, refresh) in updates.iter().filter(|u| u.1 != Refresh::Fast) {
        display.present(rect, refresh);
    }
    updates.clear();
}

/// Touch in panel pixels → Slint logical event.
fn to_window_event(event: InputEvent) -> WindowEvent {
    let at = |x: f32, y: f32| LogicalPosition::new(x / SCALE_FACTOR, y / SCALE_FACTOR);
    let button = PointerEventButton::Left;
    match event {
        InputEvent::PointerDown { x, y } => WindowEvent::PointerPressed { position: at(x, y), button },
        InputEvent::PointerMove { x, y } => WindowEvent::PointerMoved { position: at(x, y) },
        InputEvent::PointerUp { x, y } => WindowEvent::PointerReleased { position: at(x, y), button },
        _ => WindowEvent::PointerExited,
    }
}
