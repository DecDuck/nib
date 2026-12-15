//! The event loop: input → Slint / ink → render → dirty rects → panel.
//!
//! Apps run inside it through `apps::App`: the one whose page shows gets the
//! pen, decides what a finger on its page touches, and is given each turn
//! (`frame`) to apply its UI's requests before the frame is drawn. The loop
//! itself never names an app.

use std::time::{Duration, Instant};

use slint::{Global as _, LogicalPosition};
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::platform::{PointerEventButton, WindowEvent};

use crate::app::UiHost;
use crate::apps::{self, App, AppCx};
use crate::display::{Display, InputEvent};
use crate::drawing::{Drawing, Update};
use crate::geom::DirtyRect;
use crate::platform::SCALE_FACTOR;
use crate::refresh::{self, Refresh};
use crate::sleep::{self, PowerAction, Sleep};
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

/// How often the battery is checked while awake (to turn off when empty).
const BATTERY_CHECK: Duration = Duration::from_secs(60);
/// Time for the battery-empty screen's full refresh to finish before power off.
const OFF_SETTLE: Duration = if cfg!(test) { Duration::ZERO } else { Duration::from_secs(3) };
/// Woken by the alarm with the battery empty: read it again after this, so
/// one odd reading doesn't turn the tablet off.
const RECHECK: Duration = if cfg!(test) { Duration::ZERO } else { Duration::from_secs(2) };

fn ink_frame() -> Duration {
    static FRAME: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *FRAME.get_or_init(|| {
        std::env::var("NIB_INK_FRAME_MS").ok().and_then(|v| v.parse().ok()).map_or(INK_FRAME, Duration::from_millis)
    })
}

/// `NIB_LOG_SWAPS=1` also logs each frame's render time and how long after
/// the finger it went out.
fn log_frames() -> bool {
    static LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LOG.get_or_init(|| std::env::var_os("NIB_LOG_SWAPS").is_some_and(|v| v != "0"))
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
    /// The app didn't use the pen down: the pen is a finger until it lifts,
    /// and this is where it last was.
    pen_finger: Option<(f32, f32)>,
    /// An app asked for its next redraw inside the second rect to go out as
    /// one flashing refresh of the first (`AppCx::flash`).
    flash: Option<(DirtyRect, DirtyRect)>,
    /// Updates are being held (see [`HOLD`]) until this time.
    hold_until: Option<Instant>,
    /// When the finger input the next UI frame answers came (for the log).
    input_at: Option<Instant>,
    /// Live ink drawn but not yet sent, and when ink last went out (see
    /// [`INK_FRAME`]).
    ink: DirtyRect,
    ink_sent: Option<Instant>,
    /// When the battery is next checked, and how many checks in a row found
    /// it empty (two turn the tablet off).
    battery_at: Option<Instant>,
    empty_reads: u8,
    /// The system is turning off: draw nothing more, wait to be stopped.
    off: bool,
    /// [`run`] returned to restart into an installed update.
    pub restart: bool,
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

#[cfg(test)]
impl Session {
    /// Pretend nothing was touched for `d`.
    pub fn untouched_for(&mut self, d: Duration) {
        self.sleep.touched(Instant::now() - d);
    }

    /// Check the battery on the next turn rather than a minute on.
    pub fn check_battery_now(&mut self) {
        self.battery_at = None;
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
            pen_finger: None,
            flash: None,
            hold_until: None,
            input_at: None,
            ink: DirtyRect::default(),
            ink_sent: None,
            battery_at: None,
            empty_reads: 0,
            off: false,
            restart: false,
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
        if log_frames() && input.iter().any(|e| matches!(e, InputEvent::PointerUp { .. })) {
            cx.s.input_at.get_or_insert_with(Instant::now);
        }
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
        // Turning off: the battery-empty screen stays on the glass.
        if cx.s.off {
            cx.display.wait(MAX_IDLE);
            continue;
        }
        if host.take_sleep_request() {
            cx.toggle_sleep();
        }
        // An update is in place (Settings > About): save, and let main exit
        // so run-nib.sh starts the new nib.
        if host.take_restart_request() {
            cx.flush();
            cx.save_all();
            cx.s.restart = true;
            return;
        }
        let now = Instant::now();
        if cx.s.sleep.idle_due(now, host.sleep_after()) {
            eprintln!("nib-tablet: nothing touched for a while; sleeping");
            cx.fall_asleep();
        }
        if !cx.s.sleep.is_asleep() && !cx.check_battery(now) {
            return;
        }
        // The power chip's timer is a sysfs read: only when a suspend is due.
        if cx.s.sleep.deadline().is_some_and(|t| t <= Instant::now()) {
            let busy = host.services.borrow().power.busy_for();
            if cx.s.sleep.ready_to_suspend(Instant::now(), busy) && !cx.suspend() {
                return;
            }
        }
        if cx.s.off {
            continue;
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
        let mut cx = AppCx { host: self.host, ink: &mut self.s.drawing, panel, stride, updates: &mut self.s.updates, turned: &mut turned, flash: &mut self.s.flash };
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

    /// Pen input to the app that got the pen down: None if there is none,
    /// else whether it used it.
    fn pen(&mut self, event: InputEvent) -> Option<bool> {
        let index = self.s.pen_app?;
        self.with_index(index, |app, cx| app.pen(cx, event))
    }

    /// Route one input event. Returns false to quit.
    fn handle(&mut self, event: InputEvent) -> bool {
        if self.s.off {
            return event != InputEvent::Quit;
        }
        let asleep = self.s.sleep.is_asleep();
        if !asleep && event != InputEvent::Quit {
            self.s.sleep.touched(Instant::now());
        }
        match event {
            InputEvent::Quit => return false,
            InputEvent::PowerKey { pressed } => match self.s.sleep.on_power_key(pressed, Instant::now()) {
                PowerAction::Quit => return false,
                PowerAction::Toggle => self.toggle_sleep(),
                PowerAction::None => {}
            },
            _ if asleep => {}
            // Behind a passcode screen: no ink, only taps on the pad.
            InputEvent::PenDown { .. } | InputEvent::PenMove { .. } | InputEvent::PenUp if self.passcode_up() => {}
            InputEvent::PenDown { x, y, .. } => {
                self.s.pen_app = self.shown_index();
                if self.pen(event) == Some(false) {
                    // Not the app's: the pen taps and scrolls like a finger.
                    self.s.pen_finger = Some((x, y));
                    self.touch(InputEvent::PointerDown { x, y });
                }
            }
            InputEvent::PenMove { x, y, .. } if self.s.pen_finger.is_some() => {
                self.s.pen_finger = Some((x, y));
                self.touch(InputEvent::PointerMove { x, y });
            }
            InputEvent::PenMove { .. } => {
                self.pen(event);
            }
            InputEvent::PenUp if self.s.pen_finger.is_some() => {
                let (x, y) = self.s.pen_finger.take().unwrap_or_default();
                self.touch(InputEvent::PointerUp { x, y });
                self.s.pen_app = None;
            }
            InputEvent::PenUp => {
                // A stroke ends in the app it started in, even if the page
                // changed meanwhile; with none, the ink layer just lets go.
                if self.pen(event).is_none() {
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
                    _ if self.passcode_up() => Surface::Ui,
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
            Gesture::SwipeDown if self.passcode_up() => {}
            Gesture::SwipeDown => {
                self.host.ui.set_sidebar_open(false);
                self.host.ui.set_quick_open(true);
            }
        }
    }

    /// A passcode screen is up (the lock after sleep, or changing it): it
    /// takes every tap, and nothing inks or opens under it.
    fn passcode_up(&self) -> bool {
        crate::app::LockUi::get(&self.host.ui).get_locked() || !crate::app::PasscodeUi::get(&self.host.ui).get_step().is_empty()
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

    /// Suspend now (blocks on the device until resume), with an alarm to
    /// wake and check the battery. Returns false to quit.
    fn suspend(&mut self) -> bool {
        let percent = self.host.services.borrow().battery.status().map_or(100, |s| s.percent);
        let alarm = sleep::alarm_after(percent);
        eprintln!("nib-tablet: suspending at {percent}%; checking the battery in {} min", alarm.as_secs() / 60);
        let outcome = self.host.services.borrow_mut().power.suspend(Some(alarm));
        eprintln!("nib-tablet: suspend returned {outcome:?}");
        match outcome {
            Ok(nib_system::SuspendOutcome::StayAsleep) => {}
            // Never slept (a device was busy): stay on the sleep screen and retry.
            Ok(nib_system::SuspendOutcome::Failed) => {
                let wait = self.s.sleep.suspend_failed(Instant::now());
                eprintln!("nib-tablet: suspend refused; trying again in {} s", wait.as_secs());
            }
            Ok(nib_system::SuspendOutcome::Alarm) => return self.alarm_woke(),
            Ok(nib_system::SuspendOutcome::Resumed) | Err(_) => self.wake(),
        }
        true
    }

    /// The alarm woke the tablet: turn off if the battery is empty, else
    /// sleep again. Nothing is drawn either way unless it turns off.
    fn alarm_woke(&mut self) -> bool {
        let read = |cx: &Self| cx.host.services.borrow().battery.status().ok().filter(sleep::battery_empty);
        if read(self).is_some() {
            std::thread::sleep(RECHECK);
            if let Some(status) = read(self) {
                return self.power_off(status.percent);
            }
        }
        self.s.sleep.sleep_again(Instant::now());
        true
    }

    /// Awake, every [`BATTERY_CHECK`]: turn off once two checks in a row
    /// find the battery empty. Returns false to quit.
    fn check_battery(&mut self, now: Instant) -> bool {
        if self.s.battery_at.is_some_and(|t| now < t) {
            return true;
        }
        self.s.battery_at = Some(now + BATTERY_CHECK);
        let Ok(status) = self.host.services.borrow().battery.status() else { return true };
        self.s.empty_reads = if sleep::battery_empty(&status) { self.s.empty_reads + 1 } else { 0 };
        self.s.empty_reads < 2 || self.power_off(status.percent)
    }

    /// Save, draw the battery-empty screen (it stays on the glass with the
    /// power off), and turn the tablet off. Returns false to quit (it
    /// can't turn off, e.g. in the simulator).
    fn power_off(&mut self, percent: u8) -> bool {
        eprintln!("nib-tablet: on battery at {percent}%: turning off");
        self.save_all();
        self.s.sleep.wake();
        self.host.refresh_status();
        self.host.ui.set_sleeping(false);
        self.host.ui.set_battery_empty(true);
        let _ = self.host.services.borrow_mut().frontlight.set_percent(0);
        self.full_frame();
        std::thread::sleep(OFF_SETTLE);
        match self.host.services.borrow_mut().power.power_off() {
            Ok(()) => {
                self.s.off = true;
                true
            }
            Err(e) => {
                eprintln!("nib-tablet: can't turn off ({e}); quitting");
                false
            }
        }
    }

    fn wake(&mut self) {
        if let Some(light) = self.s.sleep.wake() {
            let _ = self.host.services.borrow_mut().frontlight.set_percent(light);
        }
        self.host.refresh_status();
        // Set under the sleep screen: what was open never shows before it.
        self.host.wake_lock.borrow_mut().lock(&self.host.ui);
        self.host.ui.set_sleeping(false);
        self.full_frame();
    }

    /// Render what changed, then show the whole panel with a full refresh.
    fn full_frame(&mut self) {
        // Called straight after the UI changed (the sleep screen going up):
        // where ink may show must follow first, or the frame composes the
        // ink over whatever now covers it.
        self.s.drawing.set_canvas(self.host.canvas());
        self.s.drawing.set_holes(self.host.ink_holes());
        self.render();
        self.s.updates.clear();
        // Held live ink goes out with it.
        self.s.ink = DirtyRect::default();
        let (w, h) = self.display.size();
        self.display.present(DirtyRect::new(0, 0, w, h), Refresh::Full);
    }

    fn render(&mut self) {
        let fast = self.host.fast_area();
        let (drawing, display, updates) = (&mut self.s.drawing, &mut *self.display, &mut self.s.updates);
        let start = Instant::now();
        self.window.draw_if_needed(|renderer| {
            let (shadow, shadow_stride) = drawing.shadow_mut();
            let region = renderer.render(shadow, shadow_stride);
            let (panel, stride) = display.pixels_mut();
            for (pos, size) in region.iter() {
                let rect = DirtyRect::new(pos.x as u32, pos.y as u32, size.width, size.height);
                drawing.compose(panel, stride, rect);
                drawing.redrawn(rect);
                // Colour waveforms only where there is colour; the passcode
                // dots fast.
                updates.extend(refresh::fast_inside(panel, stride, rect, fast));
            }
            if log_frames() {
                let area: u64 = region.iter().map(|(_, size)| size.width as u64 * size.height as u64).sum();
                let (w, h) = display.size();
                eprintln!("nib-tablet: {} frame rendered ({:.0}% of the panel) in {:.1} ms", crate::display::log_time(), 100.0 * area as f32 / (w * h) as f32, start.elapsed().as_secs_f32() * 1000.0);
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
        if let Some((area, covers)) = self.s.flash.take() {
            updates.retain(|u| u.1 == Refresh::Fast || u.0.intersect(covers) != u.0);
            if !area.is_empty() {
                updates.push((area, Refresh::Full));
            }
        }
        updates.dedup();
        if !updates.is_empty() {
            self.display.present_all(&updates);
            if let Some(at) = self.s.input_at.take() {
                eprintln!("nib-tablet: {} frame out {:.0} ms after the finger lifted", crate::display::log_time(), at.elapsed().as_secs_f32() * 1000.0);
            }
        }
    }
}
