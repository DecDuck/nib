//! The event loop: input → Slint / ink → render → dirty rects → panel.
//!
//! Apps run inside it through `apps::App`: the one whose page shows gets the
//! pen, decides what a finger on its page touches, and is given each turn
//! (`frame`) to apply its UI's requests before the frame is drawn. The loop
//! itself never names an app.

use std::time::{Duration, Instant};

use slint::LogicalPosition;
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::platform::{PointerEventButton, WindowEvent};

use crate::app::UiHost;
use crate::apps::{self, App, AppCx};
use crate::display::{Display, InputEvent};
use crate::drawing::{Drawing, Update};
use crate::geom::DirtyRect;
use crate::platform::SCALE_FACTOR;
use crate::refresh::{self, Refresh};
use crate::sleep::{PowerAction, Sleep};
use crate::touch::{Gesture, Surface, Touch};

/// Longest idle wait. E-paper apps rarely animate, so this mostly bounds how
/// long until we notice timers or a quit request.
const MAX_IDLE: Duration = Duration::from_millis(50);

/// How long a frame that no input caused (a preview arriving, a clock tick)
/// may wait for others, so a burst of them goes out as one refresh.
const HOLD: Duration = Duration::from_millis(150);

/// Least time between fast swaps of live ink (`NIB_INK_FRAME_MS` overrides).
/// The pen reports a few hundred samples a second, each a tiny rect that
/// overlaps the one before; sent one by one, every update waits for the last
/// to finish on the glass, the queue grows and the ink falls behind the tip.
/// Samples in between are drawn into the panel and go out together.
const INK_FRAME: Duration = Duration::from_millis(20);

fn ink_frame() -> Duration {
    static FRAME: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *FRAME.get_or_init(|| {
        std::env::var("NIB_INK_FRAME_MS").ok().and_then(|v| v.parse().ok()).map_or(INK_FRAME, Duration::from_millis)
    })
}

/// Loop state that outlives one [`run`] call (tests drive several runs).
pub struct Session {
    drawing: Drawing,
    updates: Vec<Update>,
    sleep: Sleep,
    touch: Touch,
    /// A drag or scroll moved things: updates go out with the fast waveform
    /// until it ends, then `settle` gets one quality refresh.
    fast_mode: bool,
    settle: DirtyRect,
    /// An app's page itself moved: settle with a flashing refresh, which is
    /// the only one that clears the ghosting many fast frames leave.
    settle_full: bool,
    /// The next frame goes out as one flashing full refresh (every few page
    /// turns, to clear ghosting).
    flash_next: bool,
    /// The app whose page showed last turn (to notice leaving it).
    shown: Option<String>,
    /// The app that got the pen down, which gets the rest of the stroke.
    pen_app: Option<usize>,
    /// Updates are being held (see [`HOLD`]) until this time.
    hold_until: Option<Instant>,
    /// Live ink drawn but not yet sent, and when ink last went out (see
    /// [`INK_FRAME`]).
    ink: DirtyRect,
    ink_sent: Option<Instant>,
}

impl Session {
    /// When held live ink is due out.
    fn ink_due(&self) -> Option<Instant> {
        match self.ink.is_empty() {
            true => None,
            false => Some(self.ink_sent.map_or_else(Instant::now, |t| t + ink_frame())),
        }
    }
}

impl Session {
    pub fn new((width, height): (u32, u32)) -> Self {
        Session {
            drawing: Drawing::new(width, height),
            updates: Vec::new(),
            sleep: Sleep::default(),
            touch: Touch::default(),
            fast_mode: false,
            settle: DirtyRect::default(),
            settle_full: false,
            flash_next: false,
            shown: None,
            pen_app: None,
            hold_until: None,
            ink: DirtyRect::default(),
            ink_sent: None,
        }
    }
}

struct Ctx<'a> {
    display: &'a mut dyn Display,
    window: &'a MinimalSoftwareWindow,
    host: &'a UiHost,
    s: &'a mut Session,
}

/// Run until the user quits (long power press, or Quit from the backend).
pub fn run(display: &mut dyn Display, window: &MinimalSoftwareWindow, host: &UiHost, session: &mut Session) {
    let mut cx = Ctx { display, window, host, s: session };
    let mut input = Vec::new();
    loop {
        slint::platform::update_timers_and_animations();
        cx.s.drawing.set_canvas(host.canvas());
        cx.s.drawing.set_holes(host.ink_holes());

        input.clear();
        cx.display.poll_input(&mut input);
        for &event in &input {
            if !cx.handle(event) {
                cx.flush();
                cx.save_all();
                return;
            }
        }
        let moves = host.library.take_moves();
        if !moves.is_empty() {
            host.sync.poke();
        }
        for (from, to) in moves {
            for app in host.apps.borrow_mut().iter_mut() {
                app.follow_move(&from, to.as_deref());
            }
        }
        // Before anything opens: an app's copy of a file sync replaced is
        // stale. Not the shown app's: sync holds off its files.
        let shown = cx.shown_index();
        for path in host.sync.take_changed() {
            for (i, app) in host.apps.borrow_mut().iter_mut().enumerate() {
                if Some(i) != shown {
                    app.changed_on_disk(&path);
                }
            }
        }
        if let Some((app, launch)) = host.library.take_launch() {
            cx.with_app(&app, |app, cx| app.open(cx, launch));
        }
        // Sync leaves the shown app's files alone (and is poked once it lets
        // them go: a page left was saved).
        let held = cx.shown_index().and_then(|i| cx.with_index(i, |app, _| app.open_files())).unwrap_or_default();
        host.sync.hold(&held);
        if host.take_sleep_request() {
            cx.toggle_sleep();
        }
        let busy = host.services.borrow().power.busy_for();
        if cx.s.sleep.ready_to_suspend(Instant::now(), busy) {
            cx.suspend();
        }
        // Asleep, the sleep screen is already on the glass. Drawing anything
        // (a clock tick under it) would restart the power chip's timer and
        // put the suspend off, so nothing is rendered until wake.
        if cx.s.sleep.is_asleep() {
            cx.display.wait(cx.s.sleep.deadline().map_or(MAX_IDLE, |t| t.saturating_duration_since(Instant::now()).min(MAX_IDLE)));
            continue;
        }
        // The shown app applies its UI's requests before the holes are read
        // (a flyout may grow or shrink with them).
        if let Some(app) = host.shown_app() {
            cx.with_app(&app, |app, cx| app.frame(cx));
        }
        // Leaving an app refills the file lists: before rendering, so the
        // page and its lists go out in one refresh, not two in a row (the
        // second would wait for the first to finish on the glass).
        cx.notice_page();
        // After input: a page change or closed overlay must be reflected
        // before render() composes ink into what Slint redraws.
        cx.s.drawing.set_canvas(host.canvas());
        cx.s.drawing.set_holes(host.ink_holes());

        let (panel, stride) = cx.display.pixels_mut();
        let before = cx.s.updates.len();
        cx.s.drawing.tick(Instant::now(), panel, stride, &mut cx.s.updates);
        let inked = cx.s.updates.len() != before;
        if host.take_refresh_request() || std::mem::take(&mut cx.s.flash_next) {
            cx.full_frame();
        } else {
            cx.render();
        }
        let (panel, stride) = cx.display.pixels_mut();
        let before = cx.s.updates.len();
        cx.s.drawing.refresh_if_stale(panel, stride, &mut cx.s.updates);
        let inked = inked || cx.s.updates.len() != before;
        // Only a frame that is all UI and that no input caused may wait for
        // others: ink and its cleanup never do.
        cx.present(input.is_empty() && !inked);
        if let Some(app) = host.shown_app() {
            cx.with_app(&app, |app, cx| app.save(cx, false));
        }

        if !window.has_active_animations() {
            let mut wait = slint::platform::duration_until_next_timer_update().map_or(MAX_IDLE, |d| d.min(MAX_IDLE));
            for t in [cx.s.drawing.deadline(), cx.s.hold_until, cx.s.ink_due()].into_iter().flatten() {
                wait = wait.min(t.saturating_duration_since(Instant::now()));
            }
            cx.display.wait(wait);
        }
    }
}

impl Ctx<'_> {
    /// Run `f` on app `index` with what it may touch; then apply what it
    /// asked of the loop.
    fn with_index<R>(&mut self, index: usize, f: impl FnOnce(&mut dyn App, &mut AppCx) -> R) -> Option<R> {
        let mut apps = self.host.apps.borrow_mut();
        let app = apps.get_mut(index)?;
        let (panel, stride) = self.display.pixels_mut();
        let mut turned = None;
        let mut cx = AppCx { host: self.host, ink: &mut self.s.drawing, panel, stride, updates: &mut self.s.updates, turned: &mut turned };
        let out = f(app.as_mut(), &mut cx);
        if let Some(flash) = turned {
            // The page changed under the finger: nothing is left to settle;
            // the new page goes out with a refresh of its own.
            self.s.fast_mode = false;
            self.s.settle = DirtyRect::default();
            self.s.flash_next |= flash;
        }
        Some(out)
    }

    /// [`with_index`](Self::with_index) for the app with `id`.
    fn with_app<R>(&mut self, id: &str, f: impl FnOnce(&mut dyn App, &mut AppCx) -> R) -> Option<R> {
        let (index, _) = apps::by_id(id)?;
        self.with_index(index, f)
    }

    /// The shown app's index, if one shows.
    fn shown_index(&self) -> Option<usize> {
        self.host.shown_app().and_then(|a| apps::by_id(&a)).map(|(i, _)| i)
    }

    /// Every app saves now (sleep, quit).
    fn save_all(&mut self) {
        for i in 0..apps::APPS.len() {
            self.with_index(i, |app, cx| app.save(cx, true));
        }
    }

    /// Leaving an app's page: it saves, and the file lists are refilled so
    /// their previews show what changed.
    fn notice_page(&mut self) {
        let shown = self.host.shown_app().map(|a| a.to_string());
        if shown == self.s.shown {
            return;
        }
        if let Some(left) = self.s.shown.take() {
            self.with_app(&left, |app, cx| app.save(cx, true));
            self.host.library.refresh(&self.host.ui);
        }
        self.s.shown = shown;
    }

    /// Pen input to the app that got the pen down. False if there is none.
    fn pen(&mut self, event: InputEvent) -> bool {
        let Some(index) = self.s.pen_app else { return false };
        self.with_index(index, |app, cx| app.pen(cx, event)).is_some()
    }

    /// Route one input event. Returns false to quit.
    fn handle(&mut self, event: InputEvent) -> bool {
        let asleep = self.s.sleep.is_asleep();
        match event {
            InputEvent::Quit => return false,
            InputEvent::PowerKey { pressed } => match self.s.sleep.on_power_key(pressed, Instant::now()) {
                PowerAction::Quit => return false,
                PowerAction::Toggle => self.toggle_sleep(),
                PowerAction::None => {}
            },
            _ if asleep => {}
            InputEvent::PenDown { .. } => {
                self.s.pen_app = self.shown_index();
                self.pen(event);
            }
            InputEvent::PenMove { .. } => {
                self.pen(event);
            }
            InputEvent::PenUp => {
                // A stroke ends in the app it started in, even if the page
                // changed meanwhile; with none, the ink layer just lets go.
                if !self.pen(event) {
                    let (panel, stride) = self.display.pixels_mut();
                    self.s.drawing.pen_up(Instant::now(), panel, stride, &mut self.s.updates);
                }
                self.s.pen_app = None;
            }
            pointer => self.touch(pointer),
        }
        true
    }

    /// Finger input, through the gesture recogniser (`touch.rs`). Taps reach
    /// Slint as press + release + exit together, so no pressed state is ever
    /// drawn; drags reach Slint as a real press/move/release so lists scroll.
    fn touch(&mut self, event: InputEvent) {
        let gesture = match event {
            InputEvent::PointerDown { x, y } => {
                // The shown app says what the finger is on: its UI, its page
                // to scroll, or nothing (a palm).
                let surface = match self.shown_index() {
                    Some(i) => self.with_index(i, |app, cx| app.surface(cx, x, y)).unwrap_or(Surface::Ui),
                    None => Surface::Ui,
                };
                self.s.touch.down(x, y, surface);
                None
            }
            InputEvent::PointerMove { x, y } => self.s.touch.moved(x, y),
            InputEvent::PointerUp { x, y } => self.s.touch.up(x, y),
            InputEvent::PointerExit => self.s.touch.cancel(0.0, 0.0),
            _ => None,
        };
        let Some(gesture) = gesture else { return };
        let at = |x: f32, y: f32| LogicalPosition::new(x / SCALE_FACTOR, y / SCALE_FACTOR);
        let button = PointerEventButton::Left;
        let send = |e| self.window.dispatch_event(e);
        match gesture {
            Gesture::Tap { x, y } => {
                send(WindowEvent::PointerPressed { position: at(x, y), button });
                send(WindowEvent::PointerReleased { position: at(x, y), button });
                send(WindowEvent::PointerExited);
            }
            Gesture::DragStart { from, to } => {
                self.s.fast_mode = true;
                send(WindowEvent::PointerPressed { position: at(from.0, from.1), button });
                send(WindowEvent::PointerMoved { position: at(to.0, to.1) });
            }
            Gesture::DragMove { x, y } => send(WindowEvent::PointerMoved { position: at(x, y) }),
            Gesture::DragEnd { x, y } => {
                send(WindowEvent::PointerReleased { position: at(x, y), button });
                send(WindowEvent::PointerExited);
            }
            Gesture::Scroll { dx, dy } => {
                let moved = self.shown_index().and_then(|i| self.with_index(i, |app, cx| app.scroll(cx, dx, dy)));
                if moved == Some(true) {
                    self.s.fast_mode = true;
                    self.s.settle_full = true;
                }
            }
            Gesture::ScrollEnd => {}
            Gesture::SwipeDown => {
                self.host.ui.set_sidebar_open(false);
                self.host.ui.set_quick_open(true);
            }
        }
    }

    fn toggle_sleep(&mut self) {
        if self.s.sleep.is_asleep() { self.wake() } else { self.fall_asleep() }
    }

    /// Sleep screen → full refresh → light off. The suspend itself follows
    /// once the hardware allows it (`Sleep::ready_to_suspend`).
    fn fall_asleep(&mut self) {
        self.save_all();
        self.host.refresh_status();
        self.host.ui.set_sleeping(true);
        self.full_frame();
        let mut services = self.host.services.borrow_mut();
        let light = services.frontlight.percent().unwrap_or(0);
        let _ = services.frontlight.set_percent(0);
        self.s.sleep.fall_asleep(light, Instant::now());
    }

    /// Suspend now (blocks on the device until resume).
    fn suspend(&mut self) {
        eprintln!("nib-tablet: suspending");
        let outcome = self.host.services.borrow_mut().power.suspend();
        eprintln!("nib-tablet: suspend returned {outcome:?}");
        match outcome {
            Ok(nib_system::SuspendOutcome::StayAsleep) => {}
            // Never slept (a device was busy): stay on the sleep screen and retry.
            Ok(nib_system::SuspendOutcome::Failed) => {
                if !self.s.sleep.suspend_failed(Instant::now()) {
                    eprintln!("nib-tablet: giving up on suspend; staying on the sleep screen");
                }
            }
            Ok(nib_system::SuspendOutcome::Resumed) | Err(_) => self.wake(),
        }
    }

    fn wake(&mut self) {
        if let Some(light) = self.s.sleep.wake() {
            let _ = self.host.services.borrow_mut().frontlight.set_percent(light);
        }
        self.host.refresh_status();
        self.host.ui.set_sleeping(false);
        self.full_frame();
    }

    /// Render what changed, then show the whole panel with a full refresh.
    fn full_frame(&mut self) {
        self.render();
        self.s.updates.clear();
        // Held live ink goes out with it.
        self.s.ink = DirtyRect::default();
        let (w, h) = self.display.size();
        self.display.present(DirtyRect::new(0, 0, w, h), Refresh::Full);
    }

    fn render(&mut self) {
        let (drawing, display, updates) = (&mut self.s.drawing, &mut *self.display, &mut self.s.updates);
        self.window.draw_if_needed(|renderer| {
            let (shadow, shadow_stride) = drawing.shadow_mut();
            let region = renderer.render(shadow, shadow_stride);
            let (panel, stride) = display.pixels_mut();
            for (pos, size) in region.iter() {
                let rect = DirtyRect::new(pos.x as u32, pos.y as u32, size.width, size.height);
                drawing.compose(panel, stride, rect);
                drawing.redrawn(rect);
                // Colour waveforms only where there is colour.
                updates.extend(refresh::split(panel, stride, rect));
            }
        });
    }

    /// Push updates: live-ink rects merged into one fast swap first (lowest
    /// latency), then the rest of the frame as one update. While a drag or
    /// scroll is moving things, everything goes out with the scroll waveform
    /// and is settled afterwards. With `hold`, the UI part may wait (up to
    /// [`HOLD`]) for more frames to go out with it.
    fn present(&mut self, hold: bool) {
        if self.s.fast_mode {
            let held = std::mem::take(&mut self.s.ink);
            let all = self.s.updates.iter().fold(held, |a, u| a.union(u.0));
            if !all.is_empty() {
                self.display.present(all, Refresh::Scroll);
                self.s.settle = self.s.settle.union(all);
            }
            self.s.hold_until = None;
            self.s.updates.clear();
            if !self.s.touch.is_moving() && !self.window.has_active_animations() {
                self.s.fast_mode = false;
                let area = std::mem::take(&mut self.s.settle);
                let full = std::mem::take(&mut self.s.settle_full);
                if full {
                    self.display.present(area, Refresh::Full);
                } else if !area.is_empty() {
                    let (panel, stride) = self.display.pixels_mut();
                    let parts = refresh::split(panel, stride, area);
                    self.display.present_all(&parts);
                }
            }
            return;
        }
        let fast = self.s.updates.iter().filter(|u| u.1 == Refresh::Fast).fold(DirtyRect::default(), |a, u| a.union(u.0));
        self.s.ink = self.s.ink.union(fast);
        self.s.updates.retain(|u| u.1 != Refresh::Fast);
        self.send_ink(false);
        if self.s.updates.is_empty() {
            self.s.hold_until = None;
            return;
        }
        if hold {
            let now = Instant::now();
            if now < *self.s.hold_until.get_or_insert(now + HOLD) {
                return;
            }
        }
        self.flush();
    }

    /// Send held live ink if [`INK_FRAME`] has passed since the last (or
    /// now, with `force`).
    fn send_ink(&mut self, force: bool) {
        let now = Instant::now();
        if self.s.ink.is_empty() || !(force || self.s.ink_sent.is_none_or(|t| now >= t + ink_frame())) {
            return;
        }
        self.display.present(std::mem::take(&mut self.s.ink), Refresh::Fast);
        self.s.ink_sent = Some(now);
    }

    /// Push held updates now, as one update.
    fn flush(&mut self) {
        self.send_ink(true);
        self.s.hold_until = None;
        let mut updates = std::mem::take(&mut self.s.updates);
        updates.dedup();
        if !updates.is_empty() {
            self.display.present_all(&updates);
        }
    }
}
