//! Headless end-to-end check of the render pipeline: Slint → shadow buffer →
//! ink composite → dirty rects → refresh classification. Slint's platform is
//! process-global, so this is the only test that installs it.

use std::time::Duration;

use slint::{ComponentHandle, Global, Model};
use slint::platform::software_renderer::MinimalSoftwareWindow;

use crate::display::{Display, InputEvent};
use crate::pixel::Bgrx;
use crate::refresh::{DirtyRect, Refresh};
use crate::app::NotebookUi;
use crate::apps::notebook::ink_color;
use crate::{app, event_loop, platform};

const PANEL: (u32, u32) = (1620, 2160);

/// In-memory panel that records presents and scripts input per loop turn.
/// `MemDisplay::wait` really waits (timers, the Ask brush's pace).
static REAL_TIME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct MemDisplay {
    pixels: Vec<Bgrx>,
    presents: Vec<(DirtyRect, Refresh)>,
    script: Vec<Vec<InputEvent>>,
    /// Loop state kept between runs, as in one long-running app.
    session: Option<event_loop::Session>,
}

/// Run the loop for one turn per script entry, then quit. Returns the presents.
fn run(
    d: &mut MemDisplay,
    window: &MinimalSoftwareWindow,
    host: &app::UiHost,
    script: Vec<Vec<InputEvent>>,
) -> Vec<(DirtyRect, Refresh)> {
    d.script = script;
    let mut session = d.session.take().unwrap_or_else(|| event_loop::Session::new(PANEL));
    event_loop::run(d, window, host, &mut session);
    d.session = Some(session);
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
    fn wait(&mut self, d: Duration) {
        if REAL_TIME.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(d.min(Duration::from_millis(50)));
        }
    }
}

/// The unlock screen's pad, in panel pixels: its centred 3 x 4 round keys,
/// below fixed-height rows (`ui/passcode.slint`). Keys 0-9; 10 is
/// backspace, 11 the finishing ✓.
fn pad_key(key: u8) -> (f32, f32) {
    let (row, col) = match key {
        0 => (3, 1),
        10 => (3, 2), // backspace
        11 => (3, 0), // finish
        k => ((k - 1) / 3, (k - 1) % 3),
    };
    // Rows (`UnlockPage`): mark 56, 14, "nib" 40, 56, title 30, 6, message
    // 44, 28, dots 40, 44, pad 294, 44, link 44; centred in 1080. Keys 60
    // across, 28 apart sideways and 18 down: the pad is 236 wide.
    let rows = [56.0, 14.0, 40.0, 56.0, 30.0, 6.0, 44.0, 28.0, 40.0, 44.0, 294.0, 44.0, 44.0];
    let top = (1080.0 - rows.iter().sum::<f32>()) / 2.0;
    let pad_y = top + rows[..10].iter().sum::<f32>();
    let x = (810.0 - 236.0) / 2.0 + col as f32 * 88.0 + 30.0;
    let y = pad_y + row as f32 * 78.0 + 30.0;
    (x * 2.0, y * 2.0)
}

/// Woken from sleep, behind the passcode: type `pin` on the pad (laid out
/// as at boot), then wait for the key store's answer (a thread).
fn wake_unlock(d: &mut MemDisplay, window: &MinimalSoftwareWindow, host: &app::UiHost, pin: &[u8]) {
    assert!(app::LockUi::get(&host.ui).get_locked(), "woken behind the passcode");
    run(d, window, host, pad_taps(pin, 0));
    REAL_TIME.store(true, std::sync::atomic::Ordering::Relaxed);
    for _ in 0..40 {
        if !app::LockUi::get(&host.ui).get_locked() {
            break;
        }
        run(d, window, host, vec![vec![]; 3]);
    }
    REAL_TIME.store(false, std::sync::atomic::Ordering::Relaxed);
}

/// Turns that tap `keys` on the unlock pad, then `idle` empty turns.
fn pad_taps(keys: &[u8], idle: usize) -> Vec<Vec<InputEvent>> {
    let mut script: Vec<Vec<InputEvent>> = keys
        .iter()
        .map(|&k| {
            let (x, y) = pad_key(k);
            vec![InputEvent::PointerDown { x, y }, InputEvent::PointerUp { x, y }]
        })
        .collect();
    script.extend(std::iter::repeat_n(vec![], idle));
    script
}

/// A lock with the fake passcode `pin`, `wrong` tries already used.
fn test_lock(pin: &str, wrong: u32) -> crate::unlock::Lock {
    let mut passcode = nib_system::FakePasscode::new(pin);
    passcode.wrong = wrong;
    crate::unlock::Lock { passcode: Box::new(passcode), home_ready: Box::new(|| true), release: Box::new(|_| Ok(1)), power_off: Box::new(|| {}) }
}

/// Run the boot's passcode screen through `script`.
fn unlock(d: &mut MemDisplay, window: &MinimalSoftwareWindow, lock: crate::unlock::Lock, script: Vec<Vec<InputEvent>>) -> crate::unlock::Outcome {
    d.script = script;
    crate::unlock::run(d, window, lock).unwrap()
}

#[test]
fn ui_frames_and_pen_ink() {
    let mut display = MemDisplay {
        pixels: vec![Bgrx::WHITE; (PANEL.0 * PANEL.1) as usize],
        presents: Vec::new(),
        script: Vec::new(),
        session: None,
    };
    let window = platform::NibPlatform::install(PANEL).unwrap();

    // The boot's passcode screen comes first, on the same window.
    use crate::unlock::Outcome;
    let d = &mut display;
    let first = unlock(d, &window, test_lock("1234", 0), vec![vec![]]);
    assert_eq!(first, Outcome::Quit, "the script ran out");
    assert_eq!(d.presents.first().map(|p| p.1), Some(Refresh::Full), "the screen replaces what was on the glass");
    d.presents.clear();
    // Wrong (sent once the 4th digit is in), then right.
    let script = [pad_taps(&[1, 1, 1, 1], 3), pad_taps(&[1, 2, 3, 4], 4)].concat();
    assert_eq!(unlock(d, &window, test_lock("1234", 0), script), Outcome::Unlocked);
    let fulls = d.presents.iter().filter(|p| p.1 == Refresh::Full).count();
    assert!(fulls == 1 && d.presents.len() > 4, "after the first frame, digits and answers are partial refreshes: {:?}", d.presents);
    // Typed digits only fill dots: those go out with the fast waveform.
    d.presents.clear();
    assert_eq!(unlock(d, &window, test_lock("12345678", 0), pad_taps(&[1, 2, 3], 1)), Outcome::Quit);
    let fast = d.presents.iter().filter(|p| p.1 == Refresh::Fast).count();
    assert!(fast >= 3, "each dot is a fast refresh: {:?}", d.presents);
    // A typo taken back, and Unlock tapped.
    assert_eq!(unlock(d, &window, test_lock("1234", 0), pad_taps(&[1, 2, 9, 10, 3, 4], 4)), Outcome::Unlocked);
    // Locked: only xochitl (with the PUK) opens it; the pad is gone.
    let locked = unlock(d, &window, test_lock("1234", nib_system::FakePasscode::TRIES), pad_taps(&[1, 2, 3, 4], 4));
    assert_eq!(locked, Outcome::Quit, "a locked key store takes no passcode");
    // No passcode set: xochitl unlocks, without showing anything.
    d.presents.clear();
    assert_eq!(unlock(d, &window, test_lock("", 0), vec![vec![]]), Outcome::Xochitl);
    assert!(d.presents.is_empty());
    d.presents.clear();

    let host = app::build("test", crate::services::Services::fake(), crate::store::tests::temp_library("ui")).unwrap();
    host.ui.show().unwrap();

    let d = &mut display;
    // Initial frame paints the whole panel and needs colour.
    let first = run(d, &window, &host, vec![vec![]]);
    let covered: u64 = first.iter().map(|(r, _)| r.w as u64 * r.h as u64).sum();
    assert!(covered >= PANEL.0 as u64 * PANEL.1 as u64, "first frame must paint the whole panel");
    assert!(first.iter().any(|&(_, r)| r == Refresh::Color));

    // Touch is tap-only: finger-down draws nothing (no pressed state), and the
    // tap acts on finger-up. The menu button sits at the top-left.
    let (mx, my) = (60.0, 48.0);
    // A held finger (down, then an idle turn) repaints nothing.
    let held = run(d, &window, &host, vec![vec![InputEvent::PointerDown { x: mx, y: my }], vec![]]);
    assert!(held.is_empty(), "finger-down must not repaint anything: {held:?}");
    assert!(!host.ui.get_sidebar_open());
    // The loop keeps the touch within one run, so down and up go together.
    run(d, &window, &host, vec![vec![InputEvent::PointerDown { x: mx, y: my }], vec![InputEvent::PointerUp { x: mx, y: my }]]);
    assert!(host.ui.get_sidebar_open(), "tap on the menu opens the sidebar");
    host.ui.set_sidebar_open(false);
    run(d, &window, &host, vec![vec![]]);

    // No inking on the home page; the notebook page enables the canvas.
    assert!(host.canvas().is_empty(), "canvas is only live on the notebook page");
    host.ui.set_app("notebook".into());
    host.ui.set_page(app::Page::App);
    run(d, &window, &host, vec![vec![]]);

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
    assert_eq!(inked, ink_color(&host.ui), "wet ink is drawn in the selected colour");

    // The pen never inks over the notebook's tool button (the "ink hole").
    let hole = host.ink_hole();
    assert!(!hole.is_empty() && canvas.contains(hole.x as f32, hole.y as f32), "tool button sits on the canvas");
    let (hx, hy) = ((hole.x + hole.w / 2) as f32, (hole.y + hole.h / 2) as f32);
    let outside = run(d, &window, &host, vec![
        vec![InputEvent::PenDown { x: hx, y: hy, pressure: 0.5, eraser: false }],
        vec![InputEvent::PenMove { x: hx + 5.0, y: hy, pressure: 0.5 }],
    ]);
    assert!(outside.iter().all(|&(_, f)| f != Refresh::Fast));

    // Swipe down from the top edge opens the quick actions, here inside the
    // full-screen notebook (which has no status bar).
    assert!(host.ui.get_fullscreen());
    run(d, &window, &host, vec![
        vec![InputEvent::PointerDown { x: 600.0, y: 20.0 }],
        vec![InputEvent::PointerMove { x: 600.0, y: 120.0 }],
        vec![InputEvent::PointerMove { x: 600.0, y: 260.0 }],
        vec![InputEvent::PointerUp { x: 600.0, y: 260.0 }],
    ]);
    assert!(host.ui.get_quick_open(), "swipe down opens quick actions");
    host.ui.set_quick_open(false);
    run(d, &window, &host, vec![vec![]]);

    // Sleep cycle in one run (sleep state lives in the loop): power tap →
    // sleep screen with full refresh; pen ignored while asleep; tap → awake.
    assert_eq!(host.services.borrow().frontlight.percent().unwrap(), 40);
    let tap = || vec![InputEvent::PowerKey { pressed: true }, InputEvent::PowerKey { pressed: false }];
    let pen = vec![InputEvent::PenDown { x: cx, y: cy + 300.0, pressure: 0.5, eraser: false }, InputEvent::PenUp];
    let cycle = run(d, &window, &host, vec![tap(), pen, tap()]);
    let fulls = cycle.iter().filter(|&&(r, f)| f == Refresh::Full && r.w == PANEL.0 && r.h == PANEL.1).count();
    assert_eq!(fulls, 2, "sleep screen and wake each get one full-panel refresh");
    assert!(cycle.iter().all(|&(_, f)| f != Refresh::Fast), "no ink while asleep");
    assert!(!host.ui.get_sleeping());
    assert_eq!(host.services.borrow().frontlight.percent().unwrap(), 40, "light restored on wake");
    // Woken: the passcode first. No ink, no quick actions until it's typed;
    // a wrong one says so; the right one opens what was there.
    let lock = app::LockUi::get(&host.ui);
    assert!(lock.get_locked() && !host.ui.get_canvas_live(), "the passcode, over a dead canvas");
    let behind = run(d, &window, &host, vec![
        vec![InputEvent::PenDown { x: cx, y: cy + 300.0, pressure: 0.5, eraser: false }, InputEvent::PenMove { x: cx + 40.0, y: cy + 300.0, pressure: 0.5 }, InputEvent::PenUp],
        vec![InputEvent::PointerDown { x: 600.0, y: 20.0 }],
        vec![InputEvent::PointerMove { x: 600.0, y: 140.0 }],
        vec![InputEvent::PointerMove { x: 600.0, y: 260.0 }],
        vec![InputEvent::PointerUp { x: 600.0, y: 260.0 }],
    ]);
    assert!(behind.iter().all(|&(_, f)| f != Refresh::Fast), "no ink behind the passcode");
    assert!(!host.ui.get_quick_open(), "no quick actions behind the passcode");
    wake_unlock(d, &window, &host, &[9, 9, 9, 9]);
    assert!(lock.get_locked() && lock.get_message().contains("isn't"), "a wrong one: {}", lock.get_message());
    assert!(lock.get_typed().is_empty(), "the digits go once checked");
    wake_unlock(d, &window, &host, &[1, 2, 3, 4]);
    assert!(!lock.get_locked(), "the right one unlocks");
    // Changing the passcode is the same screen, full screen: the pad is where
    // it is at boot, and its dots go out fast too.
    let change = app::PasscodeUi::get(&host.ui);
    change.invoke_open();
    run(d, &window, &host, vec![vec![]]);
    let typed = run(d, &window, &host, pad_taps(&[5], 2));
    assert_eq!(change.get_typed(), "•", "the pad sits where the boot screen's does");
    assert!(typed.iter().any(|p| p.1 == Refresh::Fast), "the dot is a fast refresh: {typed:?}");
    change.invoke_cancel();
    run(d, &window, &host, vec![vec![]]);

    // Nothing touched for longer than Settings > Sleep & power says: asleep.
    // "Never" never sleeps.
    let power = app::PowerUi::get(&host.ui);
    assert_eq!(power.get_sleep_minutes(), 15, "15 minutes until changed");
    power.invoke_sleep_minutes_picked(0);
    assert_eq!(host.library.library().setting("power.sleep-minutes").as_deref(), Some("0"), "saved");
    d.session.as_mut().unwrap().untouched_for(Duration::from_secs(24 * 60 * 60));
    run(d, &window, &host, vec![vec![]]);
    assert!(!host.ui.get_sleeping(), "never");
    power.invoke_sleep_minutes_picked(15);
    d.session.as_mut().unwrap().untouched_for(Duration::from_secs(16 * 60));
    let idle = run(d, &window, &host, vec![vec![]]);
    assert!(host.ui.get_sleeping(), "idle for 16 minutes: asleep");
    assert!(idle.iter().any(|&(r, f)| f == Refresh::Full && r.w == PANEL.0), "the sleep screen went out");
    let ink_at = d.pixels[cy as usize * PANEL.0 as usize + cx as usize + 100];
    assert_ne!(ink_at, ink_color(&host.ui), "the sleep screen covers the ink");
    assert_eq!(host.services.borrow().frontlight.percent().unwrap(), 0);
    run(d, &window, &host, vec![tap()]);
    assert!(!host.ui.get_sleeping() && host.services.borrow().frontlight.percent().unwrap() == 40, "power wakes it");
    wake_unlock(d, &window, &host, &[1, 2, 3, 4]);
    d.session.as_mut().unwrap().untouched_for(Duration::from_secs(14 * 60));
    run(d, &window, &host, vec![vec![InputEvent::PointerDown { x: 5.0, y: 1500.0 }, InputEvent::PointerUp { x: 5.0, y: 1500.0 }], vec![]]);
    d.session.as_mut().unwrap().untouched_for(Duration::ZERO);
    assert!(!host.ui.get_sleeping(), "a touch starts the time again");

    // On battery and nearly empty: two checks in a row turn it off, behind
    // the battery-empty screen. The simulator can't power off, so it quits.
    let healthy = nib_system::FakeBattery::default();
    let mut empty = nib_system::FakeBattery::default();
    empty.status.percent = sleep_off_percent();
    host.services.borrow_mut().battery = Box::new(empty);
    d.session.as_mut().unwrap().check_battery_now();
    run(d, &window, &host, vec![vec![], vec![]]);
    assert!(!host.ui.get_battery_empty(), "one empty reading isn't enough");
    d.session.as_mut().unwrap().check_battery_now();
    let off = run(d, &window, &host, vec![vec![], vec![], vec![]]);
    assert!(host.ui.get_battery_empty(), "turned off");
    assert_eq!(off.last().map(|&(r, f)| (r.w, f)), Some((PANEL.0, Refresh::Full)), "the battery-empty screen is the last thing drawn");
    assert_eq!(host.services.borrow().frontlight.percent().unwrap(), 0, "light off");
    // Plugged in, it stays on however low.
    let mut plugged = nib_system::FakeBattery::default();
    (plugged.status.percent, plugged.status.plugged_in) = (1, true);
    host.services.borrow_mut().battery = Box::new(plugged);
    host.ui.set_battery_empty(false);
    let _ = host.services.borrow_mut().frontlight.set_percent(40);
    d.session = None;
    for _ in 0..2 {
        d.session.get_or_insert_with(|| event_loop::Session::new(PANEL)).check_battery_now();
        run(d, &window, &host, vec![vec![]]);
    }
    assert!(!host.ui.get_battery_empty(), "plugged in");
    host.services.borrow_mut().battery = Box::new(healthy);

    // Notebooks persist: draw in "Quick sheet", quit (which saves), and it
    // shows up in the library and reloads with its ink.
    let quick = app::Entry { id: "notebook".into(), name: "Quick sheet".into(), icon: "notebook".into(), kind: "app".into() };
    host.ui.invoke_open(quick.clone());
    let (px, py) = (cx + 50.0, cy + 500.0);
    run(d, &window, &host, vec![
        vec![],
        vec![InputEvent::PenDown { x: px, y: py, pressure: 0.5, eraser: false }],
        vec![InputEvent::PenMove { x: px + 300.0, y: py, pressure: 0.5 }],
        vec![InputEvent::PenUp],
    ]);
    host.library.refresh(&host.ui);
    let home: Vec<app::FileEntry> = app::Shell::get(&host.ui).get_home_files().iter().collect();
    let saved = home.iter().find(|f| f.name == "Quick sheet").expect("saved notebook is listed");
    assert!(saved.detail.starts_with("Edited today") && saved.detail.ends_with("· Notebook"), "{}", saved.detail);

    host.ui.set_page(app::Page::Home);
    run(d, &window, &host, vec![vec![]]);
    let at = |d: &MemDisplay| d.pixels[py as usize * PANEL.0 as usize + px as usize + 150];
    assert_eq!(at(d), Bgrx::WHITE, "home page hides the ink");
    host.ui.invoke_open(quick);
    run(d, &window, &host, vec![vec![], vec![]]);
    assert_eq!(at(d), ink_color(&host.ui), "reopened notebook shows its saved ink");

    // A finger dragged on the page is a palm while the move tool is off: the
    // page stays put and nothing is redrawn.
    let drag = || {
        let mut drag = vec![vec![InputEvent::PointerDown { x: 800.0, y: 1500.0 }]];
        for i in 1..=5 {
            drag.push(vec![InputEvent::PointerMove { x: 800.0, y: 1500.0 - i as f32 * 25.0 }]);
        }
        drag.push(vec![InputEvent::PointerUp { x: 800.0, y: 1375.0 }]);
        drag.push(vec![]);
        drag
    };
    let nb = NotebookUi::get(&host.ui);
    assert!(!nb.get_move_tool(), "a notebook opens with the move tool off");
    let palm = run(d, &window, &host, drag());
    assert!(palm.is_empty(), "palm drags do nothing: {palm:?}");
    assert_eq!(nb.get_scroll(), 0.0);

    // With the move tool on, it scrolls: fast frames while the finger moves,
    // then one flashing refresh that clears their ghosting.
    nb.set_move_tool(true);
    run(d, &window, &host, vec![vec![]]);
    let scrolled = run(d, &window, &host, drag());
    assert!(nb.get_scroll() > 0.0, "the page scrolled");
    assert!(scrolled.iter().any(|&(_, f)| f == Refresh::Scroll), "the drag itself is fast");
    assert_eq!(scrolled.iter().filter(|&&(_, f)| f == Refresh::Full).count(), 1, "settled once, with a flash: {scrolled:?}");
    assert_eq!(scrolled.last().map(|u| u.1), Some(Refresh::Full));

    // The quick panel's Wi-Fi tile leads to Settings > Wi-Fi.
    host.ui.invoke_open_wifi();
    assert_eq!((host.ui.get_page(), host.ui.get_settings_section()), (app::Page::Settings, 0));

    // New notebook: the picker's middle tile (Ruled) sits at the centre of
    // the screen; tapping it creates and opens a ruled notebook.
    host.ui.set_page(app::Page::Home);
    app::Shell::get(&host.ui).invoke_make("notebook".into(), "".into());
    run(d, &window, &host, vec![vec![]]);
    let (mx, my) = (PANEL.0 as f32 / 2.0, PANEL.1 as f32 / 2.0);
    run(d, &window, &host, vec![vec![InputEvent::PointerDown { x: mx, y: my }], vec![InputEvent::PointerUp { x: mx, y: my }], vec![]]);
    assert!(!nb.get_picker_open(), "picking a template closes the picker");
    assert_eq!((host.ui.get_page(), host.ui.get_app().as_str()), (app::Page::App, "notebook"));
    assert_eq!(nb.get_template(), "ruled");
    host.library.refresh(&host.ui);
    let home: Vec<app::FileEntry> = app::Shell::get(&host.ui).get_home_files().iter().collect();
    assert!(home.iter().any(|f| f.name == "Notebook 1"), "the new notebook is listed");

    // Outline: the pen writes in the field, fast; after a pause the strokes
    // go to be read (here not signed in, so it says why) and are cleared.
    host.ui.invoke_open(app::Entry { id: "outline".into(), name: "Outline".into(), icon: "doc-search".into(), kind: "app".into() });
    run(d, &window, &host, vec![vec![], vec![]]);
    let s = crate::platform::SCALE_FACTOR;
    let (fx, fy) = (host.ui.get_outline_write_x() * s, host.ui.get_outline_write_y() * s);
    let (fw, fh) = (host.ui.get_outline_write_width() * s, host.ui.get_outline_write_height() * s);
    assert!(fw > 600.0 && fh > 120.0, "a field to write in: {fw}x{fh}");
    let (wx, wy) = (fx + fw * 0.7, fy + fh / 2.0);
    let mut stroke = vec![vec![InputEvent::PenDown { x: wx, y: wy, pressure: 0.5, eraser: false }]];
    for i in 1..=10 {
        stroke.push(vec![InputEvent::PenMove { x: wx + i as f32 * 8.0, y: wy + (i % 2) as f32 * 20.0, pressure: 0.5 }]);
    }
    stroke.push(vec![InputEvent::PenUp]);
    let written = run(d, &window, &host, stroke);
    // A point on the stroke (the fifth): its first dot goes with the placeholder.
    let px = |d: &MemDisplay| d.pixels[(wy + 20.0) as usize * PANEL.0 as usize + (wx + 40.0) as usize];
    assert_eq!(px(d), Bgrx::new(0, 0, 0), "the stroke is drawn");
    let fast = written.iter().filter(|u| u.1 == Refresh::Fast).fold(DirtyRect::default(), |a, u| a.union(u.0));
    assert!(fast.contains(wx + 40.0, wy + 20.0), "the ink goes out fast: {written:?}");
    // The one other update is the placeholder stepping aside, clear of the ink.
    assert!(written.iter().filter(|u| u.1 != Refresh::Fast).all(|u| !u.0.contains(wx + 40.0, wy + 20.0)), "{written:?}");
    assert!(written.iter().all(|&(r, _)| r.y as f32 >= fy && (r.bottom() as f32) <= fy + fh), "all in the field: {written:?}");
    assert!(app::OutlineUi::get(&host.ui).get_inking(), "the placeholder steps aside");
    let outline = app::OutlineUi::get(&host.ui);
    let end = std::time::Instant::now() + Duration::from_secs(5);
    while outline.get_hint().is_empty() && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
        run(d, &window, &host, vec![vec![]]);
    }
    assert!(outline.get_hint().contains("isn't signed in"), "{}", outline.get_hint());
    run(d, &window, &host, vec![vec![]]);
    assert_eq!(px(d), Bgrx::WHITE, "the strokes read are cleared");
    assert!(!outline.get_inking(), "and the placeholder is back");
    // Off the field the pen is a finger: it taps Ask (the last button, at
    // the page's right margin). With nothing written it says so.
    let (ax, ay) = (PANEL.0 as f32 - 28.0 * s - 40.0, fy + fh / 2.0);
    let pen_tap = vec![vec![InputEvent::PenDown { x: ax, y: ay, pressure: 0.5, eraser: false }], vec![InputEvent::PenUp], vec![]];
    run(d, &window, &host, pen_tap.clone());
    assert!(outline.get_hint().contains("question"), "{}", outline.get_hint());
    assert_eq!(px(d), Bgrx::WHITE, "and leaves no ink");
    outline.set_field("vex".into());
    run(d, &window, &host, pen_tap);
    assert_eq!((outline.get_view().as_str(), outline.get_title().as_str()), ("ask", "vex"), "the question is asked");

    // Maps, from the launcher: a new map, all sea. The Land brush paints
    // fast; on pen-up the bands are redrawn, the quality refresh that
    // settles it, with the coast drawn round the land.
    use crate::apps::map::Brush;
    host.ui.invoke_open(app::Entry { id: "map".into(), name: "Maps".into(), icon: "map".into(), kind: "app".into() });
    run(d, &window, &host, vec![vec![], vec![]]);
    assert_eq!(host.ui.get_app(), "map");
    let map_ui = app::MapUi::get(&host.ui);
    let brush = |b: Brush| Brush::ALL.iter().position(|&o| o == b).unwrap() as i32;
    map_ui.set_brush(brush(Brush::Land));
    map_ui.set_size(1);
    let stroke = |from: (f32, f32), to: (f32, f32)| {
        let mut ev = vec![vec![InputEvent::PenDown { x: from.0, y: from.1, pressure: 0.5, eraser: false }]];
        ev.extend((1..=12).map(|i| {
            let t = i as f32 / 12.0;
            vec![InputEvent::PenMove { x: from.0 + (to.0 - from.0) * t, y: from.1 + (to.1 - from.1) * t, pressure: 0.5 }]
        }));
        ev.push(vec![InputEvent::PenUp]);
        ev.push(vec![]);
        ev
    };
    let painted = run(d, &window, &host, stroke((500.0, 1000.0), (900.0, 1000.0)));
    assert!(painted.iter().any(|u| u.1 == Refresh::Fast && u.0.contains(700.0, 1000.0)), "painted fast: {painted:?}");
    assert!(painted.iter().any(|u| u.1 == Refresh::Full && u.0.contains(700.0, 1000.0)), "dried with a flash: {painted:?}");
    assert!(!painted.iter().any(|u| u.1 == Refresh::Mono && u.0.contains(700.0, 1000.0)), "and no other refresh of it: {painted:?}");
    let black = |d: &MemDisplay, x0: u32, x1: u32, y: u32| (x0..x1).filter(|&x| d.pixels[(y * PANEL.0 + x) as usize] == Bgrx::new(0, 0, 0)).count();
    assert!(black(d, 380, 470, 1000) >= 2, "the coast and its ripples west of the land");
    assert_eq!(black(d, 600, 800, 1000), 0, "inland is white");
    let saved = || host.library.library().load_map("Map 1.map").unwrap();
    assert!(saved().is_land(700.0, 1000.0), "saved");
    // Mountains scattered over it.
    map_ui.set_brush(brush(Brush::Mountains));
    run(d, &window, &host, stroke((550.0, 1000.0), (850.0, 1000.0)));
    assert!(!saved().symbols.is_empty(), "mountains");
    assert!(black(d, 600, 800, 1000) > 0, "drawn");
    // With Move on, a finger drags the map (and back).
    map_ui.set_move_tool(true);
    let drag = |from: f32, to: f32| {
        let mut ev = vec![vec![InputEvent::PointerDown { x: from, y: 1300.0 }]];
        ev.extend((1..=4).map(|i| vec![InputEvent::PointerMove { x: from + (to - from) * i as f32 / 4.0, y: 1300.0 }]));
        ev.extend([vec![InputEvent::PointerUp { x: to, y: 1300.0 }], vec![], vec![]]);
        ev
    };
    run(d, &window, &host, drag(600.0, 1000.0));
    assert!(black(d, 780, 870, 1000) >= 2, "the coast moved right");
    let longest = |d: &MemDisplay, x0: u32, x1: u32, y: u32| {
        (x0..x1).fold((0, 0), |(run, best), x| if d.pixels[(y * PANEL.0 + x) as usize] == Bgrx::new(0, 0, 0) { (run + 1, best.max(run + 1)) } else { (0, best) }).1
    };
    assert!(longest(d, 380, 470, 1000) < 3, "and left the sea behind (a stipple dot is smaller than the coast)");
    run(d, &window, &host, drag(1000.0, 600.0));
    assert!(black(d, 380, 470, 1000) >= 2, "and back");
    map_ui.set_move_tool(false);
    // Zoomed out to 50 % about the middle of the screen, the coast is half
    // as far from it; back at 100 % it is where it was.
    map_ui.set_zoom(1);
    let zoomed = run(d, &window, &host, vec![vec![], vec![]]);
    assert!(zoomed.iter().any(|u| u.1 == Refresh::Full && u.0.w == PANEL.0), "zooming flashes the page: {zoomed:?}");
    assert!(black(d, 600, 640, 1040) >= 1, "the coast at half the distance");
    map_ui.set_zoom(2);
    run(d, &window, &host, vec![vec![], vec![]]);
    assert!(black(d, 380, 470, 1000) >= 2, "and back at 100 %");
    // The pen taps the strip's eraser cell (it is a finger there): the
    // eraser undoes the brush, Clear for the mountains, Sea for the land.
    let (px, py) = ((PANEL.0 as f32) - (12.0 + 26.0) * s, (12.0 + 2.0 * 52.0 + 26.0) * s);
    let tap_eraser = vec![vec![InputEvent::PenDown { x: px, y: py, pressure: 0.5, eraser: false }], vec![InputEvent::PenUp], vec![]];
    run(d, &window, &host, tap_eraser.clone());
    assert!(map_ui.get_erasing());
    // Large, so it reaches mountains at the edge of the stroke that put
    // them there (the map's seed, and so where they are, is new each run).
    map_ui.set_size(2);
    run(d, &window, &host, stroke((500.0, 1000.0), (900.0, 1000.0)));
    assert!(saved().symbols.is_empty(), "the mountains cleared: {:?}", saved().symbols);
    assert!(saved().is_land(700.0, 1000.0), "the land left");
    map_ui.set_brush(brush(Brush::Land));
    run(d, &window, &host, stroke((500.0, 1000.0), (900.0, 1000.0)));
    assert!(!saved().is_land(700.0, 1000.0), "the land is sea again");
    // The rough coast frays a coast; its eraser smooths it.
    map_ui.set_brush(brush(Brush::Land));
    map_ui.set_erasing(false);
    run(d, &window, &host, stroke((500.0, 1000.0), (900.0, 1000.0)));
    let plain = saved();
    map_ui.set_brush(brush(Brush::Rough));
    run(d, &window, &host, stroke((420.0, 900.0), (420.0, 1100.0)));
    assert_ne!(saved(), plain, "frayed");
    let frayed = saved();
    run(d, &window, &host, tap_eraser.clone());
    assert!(map_ui.get_erasing());
    run(d, &window, &host, stroke((420.0, 900.0), (420.0, 1100.0)));
    assert_ne!(saved(), frayed, "smoothed");
    // Layers: a second one, mountains on it, then hidden. The symbols on it
    // go from the map (one flash), and come back with it.
    map_ui.set_brush(brush(Brush::Land));
    map_ui.set_erasing(false);
    run(d, &window, &host, stroke((500.0, 1000.0), (900.0, 1000.0)));
    map_ui.invoke_layer_op("add".into(), 0);
    run(d, &window, &host, vec![vec![]]);
    assert_eq!((map_ui.get_layers().row_count(), map_ui.get_current_layer()), (2, 1), "a second layer, current");
    map_ui.set_brush(brush(Brush::Mountains));
    run(d, &window, &host, stroke((550.0, 1000.0), (850.0, 1000.0)));
    let on_two = saved();
    assert!(!on_two.symbols.is_empty() && on_two.symbols.iter().all(|s| s.layer == 1), "on the second layer");
    let peaks = black(d, 520, 880, 1000);
    assert!(peaks > 0, "drawn");
    map_ui.invoke_layer_op("toggle".into(), 1);
    let hidden = run(d, &window, &host, vec![vec![], vec![]]);
    assert!(hidden.iter().any(|u| u.1 == Refresh::Full && u.0.w == PANEL.0), "the map flashes: {hidden:?}");
    assert_eq!(black(d, 520, 880, 1000), 0, "hidden");
    assert!(!saved().layers[1].visible, "saved hidden");
    map_ui.invoke_layer_op("toggle".into(), 1);
    run(d, &window, &host, vec![vec![], vec![]]);
    assert_eq!(black(d, 520, 880, 1000), peaks, "shown again");
    // Deleting it takes its symbols with it.
    map_ui.invoke_layer_op("delete".into(), 0);
    run(d, &window, &host, vec![vec![], vec![]]);
    assert!(saved().symbols.is_empty() && saved().layers.len() == 1, "gone with its layer");
    // Back to sea, the eraser left on for what follows.
    map_ui.set_brush(brush(Brush::Land));
    map_ui.set_erasing(true);
    run(d, &window, &host, stroke((500.0, 1000.0), (900.0, 1000.0)));
    // The pen, the last brush, inks; its eraser erases ink, not the map.
    run(d, &window, &host, tap_eraser);
    assert!(!map_ui.get_erasing());
    map_ui.set_brush(Brush::ALL.len() as i32);
    run(d, &window, &host, stroke((200.0, 1500.0), (400.0, 1600.0)));
    // Home (the last cell) saves it.
    let home = (12.0 + 6.0 * 52.0 + 26.0) * s;
    run(d, &window, &host, vec![vec![InputEvent::PenDown { x: px, y: home, pressure: 0.5, eraser: false }], vec![InputEvent::PenUp], vec![], vec![]]);
    assert_eq!(host.ui.get_page(), app::Page::Home, "home");
    assert_eq!(saved().strokes.len(), 1, "inked");
    assert!(!saved().is_land(300.0, 1550.0), "the pen doesn't paint land");
}

/// A story map: a continent with a mountain range, forest, hills and a
/// marsh, a few towns and a castle, an island off the coast, and a river
/// inked down to the sea.
fn demo_map() -> crate::apps::map::Map {
    use crate::apps::map::{Brush, Map, Symbol};
    use nib_render::map::Kind;
    use crate::ink::{Pt, StrokeData};
    let mut map = Map::new(42);
    // The continent: discs along a wandering line, and a bay cut out.
    for i in 0..40 {
        let t = i as f32 / 39.0;
        let (x, y) = (300.0 + 900.0 * t + 120.0 * (t * 7.0).sin(), 350.0 + 1300.0 * t + 90.0 * (t * 11.0).cos());
        map.paint_land(x, y, 230.0 + 80.0 * (t * 5.0).sin(), true);
    }
    map.paint_land(1150.0, 700.0, 160.0, false);
    map.paint_land(220.0, 1650.0, 120.0, true);
    map.paint_land(330.0, 1760.0, 90.0, true);
    // The north-west coast weathered.
    for _ in 0..3 {
        for (x, y) in [(120.0, 380.0), (150.0, 600.0), (330.0, 180.0)] {
            map.weather(x, y, 200.0, true);
        }
    }
    for i in 0..14 {
        let t = i as f32 / 13.0;
        map.scatter(Brush::Mountains, 450.0 + 500.0 * t, 500.0 + 520.0 * t, 70.0, 1.0, 0);
    }
    map.scatter(Brush::Forest, 900.0, 1250.0, 160.0, 1.0, 0);
    map.scatter(Brush::Forest, 600.0, 1450.0, 110.0, 1.0, 0);
    map.scatter(Brush::Hills, 1000.0, 1000.0, 90.0, 1.0, 0);
    map.scatter(Brush::Swamp, 1180.0, 1650.0, 90.0, 1.0, 0);
    map.scatter(Brush::Grass, 650.0, 1100.0, 120.0, 1.0, 0);
    for (kind, x, y, size) in [(Kind::City, 760.0, 1180.0, 62.0), (Kind::Town, 1100.0, 1450.0, 42.0), (Kind::Castle, 420.0, 900.0, 50.0), (Kind::Tower, 290.0, 1700.0, 44.0), (Kind::Ruins, 1050.0, 520.0, 40.0)] {
        map.add(Symbol { kind, x, y, size, variant: 1, layer: 0 });
    }
    let river: Vec<Pt> = (0..80)
        .map(|i| {
            let t = i as f32 / 79.0;
            Pt { x: 700.0 + 450.0 * t + 40.0 * (t * 10.0).sin(), y: 800.0 + 950.0 * t, r: 3.0 }
        })
        .collect();
    map.strokes.push(StrokeData { color: Bgrx::new(0, 0, 0), pts: river, layer: 0, highlight: false, halo: false });
    map
}

/// A small library with folders, notebooks with ink, and documents, for
/// the screenshots.
fn demo_library() -> crate::store::Library {
    use crate::ink::{Pt, StrokeData};
    use crate::apps::notebook::{Notebook, Template};
    let lib = crate::store::tests::temp_library("demo");
    let nb = |template, strokes: Vec<StrokeData>| Notebook::new(template, strokes);
    let wave = |color: Bgrx, y: f32, amp: f32| StrokeData {
        color,
        pts: (0..80).map(|i| Pt { x: 80.0 + i as f32 * 16.0, y: y + amp * (i as f32 / 8.0).sin(), r: 4.0 }).collect(),
        layer: 0,
        highlight: false,
        halo: false,
    };
    // A straight highlighter pass from x0 to x1.
    let highlight = |color: Bgrx, y: f32, x0: f32, x1: f32| StrokeData {
        color,
        pts: vec![Pt { x: x0, y, r: 22.0 }, Pt { x: x1, y: y + 4.0, r: 22.0 }],
        layer: 0,
        highlight: true,
        halo: false,
    };
    let yellow = Bgrx::new(0xff, 0xd6, 0x00);
    let red = Bgrx::new(0xd3, 0x2f, 0x2f);
    let blue = Bgrx::new(0x19, 0x76, 0xd2);
    let black = Bgrx::new(0, 0, 0);
    lib.save_notebook("Work/Standup.ink", &nb(Template::Ruled, vec![wave(black, 200.0, 30.0)])).unwrap();
    lib.save_notebook("Personal/Journal.ink", &nb(Template::Ruled, vec![])).unwrap();
    let daily = vec![wave(black, 200.0, 40.0), wave(black, 400.0, 20.0), highlight(yellow, 400.0, 200.0, 900.0), wave(red, 600.0, 60.0)];
    lib.save_notebook("Daily notes.ink", &nb(Template::Ruled, daily)).unwrap();
    lib.save_notebook("Sketches.ink", &nb(Template::Infinite, vec![wave(blue, 300.0, 120.0), wave(red, 700.0, 90.0)])).unwrap();
    let meeting = vec![wave(black, 150.0, 10.0), wave(black, 250.0, 10.0), highlight(yellow, 250.0, 100.0, 700.0), wave(black, 350.0, 10.0)];
    lib.save_notebook("Meeting 9 Dec.ink", &nb(Template::Blank, meeting)).unwrap();
    lib.save_notebook("Ideas.ink", &nb(Template::Blank, vec![])).unwrap();
    let root = std::env::temp_dir().join(format!("nib-test-demo-{}", std::process::id()));
    let testdata = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../nib-render/src/testdata");
    std::fs::copy(testdata.join("sample.pdf"), root.join("Paper Pro manual.pdf")).unwrap();
    std::fs::copy(testdata.join("sample.epub"), root.join("The Rust Book.epub")).unwrap();
    std::fs::write(root.join("Broken.pdf"), vec![0u8; 1000]).unwrap();
    lib
}

/// Render each shell state to `target/screenshots/*.png` (half size) for
/// design review. Ignored by default; installs the platform, so run it alone:
/// `cargo test -p nib-tablet -- --ignored screenshots`.
#[test]
#[ignore]
fn screenshots() {
    use app::Page;
    let mut d = MemDisplay {
        pixels: vec![Bgrx::WHITE; (PANEL.0 * PANEL.1) as usize],
        presents: Vec::new(),
        script: Vec::new(),
        session: None,
    };
    let window = platform::NibPlatform::install(PANEL).unwrap();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/screenshots");
    std::fs::create_dir_all(&dir).unwrap();
    // The boot's passcode screen, before the shell exists.
    let mut locked = |name: &str, lock, script| {
        unlock(&mut d, &window, lock, script);
        save_png(&dir.join(format!("{name}.png")), &d.pixels);
    };
    locked("00a-unlock", test_lock("12345678", 0), vec![vec![]]);
    locked("00b-unlock-typing", test_lock("12345678", 0), pad_taps(&[1, 2, 3], 1));
    locked("00c-unlock-wrong", test_lock("12345678", 0), pad_taps(&[1, 1, 1, 1, 1, 1, 1, 1], 3));
    locked("00d-unlock-last-try", test_lock("12345678", nib_system::FakePasscode::TRIES - 2), pad_taps(&[1, 1, 1, 1, 1, 1, 1, 1], 3));
    locked("00e-unlock-locked", test_lock("12345678", nib_system::FakePasscode::TRIES), vec![vec![]]);
    d.presents.clear();

    let host = app::build("simulator", crate::services::Services::fake(), demo_library()).unwrap();
    host.ui.show().unwrap();

    let ui = &host.ui;
    let mut shot = |name: &str, script: Vec<Vec<InputEvent>>| {
        run(&mut d, &window, &host, if script.is_empty() { vec![vec![]] } else { script });
        save_png(&dir.join(format!("{name}.png")), &d.pixels);
    };
    // Document previews render on their own thread.
    host.library.finish_thumbs(ui);
    #[cfg(feature = "reader")]
    {
        let home: Vec<app::FileEntry> = app::Shell::get(ui).get_home_files().iter().collect();
        let thumb = |name: &str| home.iter().find(|f| f.name == name).map(|f| f.thumb.size().width);
        assert_eq!(thumb("The Rust Book"), Some(crate::previews::SIZE.0), "the EPUB's cover");
        assert_eq!(thumb("Paper Pro manual"), Some(crate::previews::SIZE.0), "the PDF's page");
        assert_eq!(thumb("Broken"), Some(0), "no preview: the icon");
    }
    shot("01-home", vec![]);
    ui.set_quick_open(true);
    shot("02-quick", vec![]);
    // The Wi-Fi tile leads to Settings > Wi-Fi.
    let (wx, wy) = (PANEL.0 as f32 - 2.0 * (12.0 + 12.0 + 64.0 + 8.0 + 32.0), 2.0 * (48.0 + 6.0 + 12.0 + 28.0));
    shot("02b-quick-wifi-tile", vec![vec![InputEvent::PointerDown { x: wx, y: wy }], vec![InputEvent::PointerUp { x: wx, y: wy }], vec![]]);
    assert_eq!((ui.get_page(), ui.get_settings_section()), (Page::Settings, 0), "Wi-Fi tile opens Settings > Wi-Fi");
    ui.set_page(Page::Home);
    ui.set_quick_open(false);
    ui.set_sidebar_open(true);
    shot("03-sidebar", vec![]);
    ui.set_sidebar_open(false);
    ui.set_files_grid(false);
    ui.invoke_open(app::Entry { id: "files".into(), name: "My files".into(), icon: "folder".into(), kind: "page".into() });
    shot("04-files-list", vec![]);
    ui.set_files_grid(true);
    shot("04b-files-grid", vec![]);
    ui.set_page(Page::Settings);
    shot("05-settings", vec![]);
    ui.set_settings_section(0);
    shot("06-settings-wifi", vec![]);
    let net = app::Net::get(ui);
    net.invoke_ask("Neighbours 5G".into());
    for k in ["h", "u", "n", "t", "e", "r", "2"] {
        net.invoke_key(k.into());
    }
    shot("06b-wifi-join", vec![]);
    net.set_join_open(false);
    ui.set_settings_section(6);
    shot("06c-file-types", vec![]);
    // Sync & account: no server yet, then a code to confirm, then signed in.
    ui.set_settings_section(7);
    shot("06d-account", vec![]);
    let account = app::Account::get(ui);
    account.invoke_edit_server();
    for k in ["n", "i", "b", ".", "e", "x", "a", "m", "p", "l", "e", ".", "c", "o", "m"] {
        account.invoke_key(k.into());
    }
    shot("06e-account-server", vec![]);
    account.set_edit_open(false);
    // Staged from here on: the tick would put back the real (signed-out) state.
    host.account_timer.stop();
    let link = "https://nib.example.com/link?code=BCDF-GHJK";
    let (qr, side) = crate::cloud_ui::qr_image(link).unwrap();
    account.set_server("nib.example.com".into());
    account.set_link("nib.example.com/link".into());
    account.set_code("BCDF-GHJK".into());
    account.set_qr(qr);
    account.set_qr_size(side as f32 / 2.0);
    account.set_state("code".into());
    shot("06f-account-code", vec![]);
    account.set_name("Ada Lovelace".into());
    account.set_email("ada@example.com".into());
    account.set_state("signed-in".into());
    host.sync.stop_ticking();
    account.set_sync("Up to date".into());
    shot("06g-account-signed-in", vec![]);
    account.set_sync("Offline · last synced today 14:05".into());
    shot("06g-account-sync-offline", vec![]);
    // Woken from sleep: the passcode again, over whatever was open.
    let lock = app::LockUi::get(ui);
    lock.set_length(8);
    lock.set_typed("•••".into());
    lock.set_locked(true);
    shot("06i-wake-lock", vec![]);
    lock.set_typed("".into());
    lock.set_locked(false);
    // Settings > Passcode, and changing it (the fake passcode is 1234).
    ui.set_settings_section(8);
    shot("06i-passcode", vec![]);
    let pass = app::PasscodeUi::get(ui);
    pass.invoke_open();
    pass.invoke_digit(1);
    pass.invoke_digit(2);
    shot("06i-passcode-current", vec![]);
    for d in [3, 4] {
        pass.invoke_digit(d);
    }
    assert_eq!(pass.get_step(), "new", "the known length moves on by itself");
    for d in [5, 6] {
        pass.invoke_digit(d);
    }
    pass.invoke_next();
    assert_eq!(pass.get_message(), "At least 4 digits.");
    shot("06i-passcode-short", vec![]);
    for d in [7, 8] {
        pass.invoke_digit(d);
    }
    pass.invoke_next();
    for d in [5, 6, 7, 9] {
        pass.invoke_digit(d);
    }
    pass.invoke_next();
    assert_eq!((pass.get_step().as_str(), pass.get_typed().as_str()), ("new", ""), "a mismatch starts the new one again");
    shot("06i-passcode-mismatch", vec![]);
    pass.invoke_cancel();
    assert_eq!(pass.get_step(), "");
    ui.set_settings_section(9);
    shot("06h-about", vec![]);
    // The software update: another build on the server, then installing it.
    use crate::update_ui::{State, show};
    let offer: crate::update::Wanted = crate::update_ui::tests::build("1a2b3c4 2026-12-14 02:10").into();
    show(ui, &State::Available(offer.clone()));
    shot("06h-about-update", vec![]);
    show(ui, &State::Installing(offer));
    shot("06h-about-installing", vec![]);
    // The button checks again; this tablet's client isn't signed in.
    app::Update::get(ui).invoke_act();
    assert_eq!(app::Update::get(ui).get_detail(), "Sign in under Sync & account to get updates");
    show(ui, &State::Current);
    // Pen & ink: the Ask brush's handwriting, ticked; the replies below are
    // written in the one picked.
    ui.set_settings_section(3);
    assert_eq!(NotebookUi::get(ui).get_hands().row_count(), 5);
    NotebookUi::get(ui).invoke_hand_picked(1);
    shot("06i-pen-ink", vec![]);
    assert_eq!(NotebookUi::get(ui).get_hand(), 1);
    // Sleep & power: when to sleep, ticked; when it turns off.
    ui.set_settings_section(4);
    app::PowerUi::get(ui).invoke_sleep_minutes_picked(30);
    shot("06j-sleep-power", vec![]);
    // Storage: the disk, then the library by kind and the Trash.
    ui.set_settings_section(5);
    shot("06k-storage", vec![]);
    let rows = app::StorageUi::get(ui).get_rows();
    assert!(slint::Model::iter(&rows).any(|r| r.label == "Notebook"), "the notebooks are counted");
    // Outline: not signed in, then its pages as the server would fill them.
    ui.invoke_open(app::Entry { id: "outline".into(), name: "Outline".into(), icon: "doc-search".into(), kind: "app".into() });
    shot("08a-outline-signed-out", vec![]);
    let outline = app::OutlineUi::get(ui);
    let end = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while outline.get_message().is_empty() && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(10));
        host.cloud.deliver();
    }
    assert!(outline.get_message().contains("isn't signed in"), "{}", outline.get_message());
    shot("08a-outline-signed-out", vec![]);
    crate::apps::outline::stage::home(ui);
    shot("08b-outline-home", vec![]);
    outline.set_field("vex".into());
    outline.set_typing(true);
    shot("08c-outline-typing", vec![]);
    outline.set_typing(false);
    crate::apps::outline::stage::search(ui);
    shot("08d-outline-search", vec![]);
    outline.set_field("".into());
    crate::apps::outline::stage::document(ui);
    shot("08e-outline-document", vec![]);
    crate::apps::outline::stage::answer(ui);
    shot("08f-outline-answer", vec![]);
    // Writing in the field: "vex", roughly, in fast ink.
    crate::apps::outline::stage::home(ui);
    shot("08g-outline-writing", vec![vec![]]);
    let sf = crate::platform::SCALE_FACTOR;
    let (fx, fy, fh) = (ui.get_outline_write_x() * sf, ui.get_outline_write_y() * sf, ui.get_outline_write_height() * sf);
    let (x0, base) = (fx + 60.0, fy + fh * 0.72);
    let letters: [&[(f32, f32)]; 3] = [
        &[(0.0, -50.0), (18.0, 0.0), (36.0, -50.0)],
        &[(52.0, -24.0), (88.0, -26.0), (82.0, -48.0), (60.0, -44.0), (54.0, -14.0), (74.0, 0.0), (92.0, -8.0)],
        &[(104.0, -50.0), (140.0, 0.0), (140.0, -50.0), (104.0, 0.0)],
    ];
    let mut pen = Vec::new();
    for l in letters {
        let at = |p: (f32, f32)| (x0 + p.0, base + p.1);
        let (sx, sy) = at(l[0]);
        pen.push(vec![InputEvent::PenDown { x: sx, y: sy, pressure: 0.5, eraser: false }]);
        for w in l.windows(2) {
            for i in 1..=6 {
                let t = i as f32 / 6.0;
                let (x, y) = at((w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t));
                pen.push(vec![InputEvent::PenMove { x, y, pressure: 0.5 }]);
            }
        }
        pen.push(vec![InputEvent::PenUp]);
    }
    shot("08g-outline-writing", pen);
    // Maps: a region painted hex by hex, a river and names inked over it.
    host.library.library().save_map("Westmarch.map", &demo_map()).unwrap();
    host.library.refresh(ui);
    let map_file = app::FileEntry { name: "Westmarch".into(), path: "Westmarch.map".into(), kind: "file".into(), card: "page".into(), app: "map".into(), mode: "edit".into(), ..Default::default() };
    ui.invoke_open_file(map_file);
    shot("24a-map", vec![vec![], vec![]]);
    app::MapUi::get(ui).set_menu("brush".into());
    shot("24b-map-brushes", vec![]);
    app::MapUi::get(ui).set_menu("zoom".into());
    shot("24d-map-zoom", vec![]);
    app::MapUi::get(ui).invoke_layer_op("add".into(), 0);
    app::MapUi::get(ui).set_menu("layers".into());
    shot("24e-map-layers", vec![vec![], vec![]]);
    app::MapUi::get(ui).invoke_layer_op("delete".into(), 0);
    app::MapUi::get(ui).set_menu("".into());
    ui.set_page(Page::Files);
    shot("24c-map-card", vec![vec![], vec![]]);
    let notebook = |name: &str| app::Entry { id: "notebook".into(), name: name.into(), icon: "notebook".into(), kind: "app".into() };
    let nb = NotebookUi::get(ui);
    ui.invoke_open(notebook("Daily notes"));
    shot("07-notebook", vec![vec![], vec![]]);
    let c = host.canvas();
    let (x, y) = ((c.x + 200) as f32, (c.y + 900) as f32);
    let mut stroke = vec![vec![InputEvent::PenDown { x, y, pressure: 0.6, eraser: false }]];
    for i in 1..60 {
        let t = i as f32 / 10.0;
        stroke.push(vec![InputEvent::PenMove { x: x + i as f32 * 14.0, y: y + 80.0 * t.sin(), pressure: 0.6 }]);
    }
    stroke.push(vec![InputEvent::PenUp]);
    shot("07-notebook", stroke);
    // Calligraphy: a loop, thin and broad by direction.
    nb.set_brush_index(4);
    let (x, y) = ((c.x + 800) as f32, (c.y + 1500) as f32);
    let mut nib = vec![vec![InputEvent::PenDown { x: x + 160.0, y, pressure: 0.5, eraser: false }]];
    for i in 1..=80 {
        let t = i as f32 / 80.0 * std::f32::consts::TAU;
        nib.push(vec![InputEvent::PenMove { x: x + 160.0 * t.cos() + i as f32 * 4.0, y: y + 160.0 * t.sin(), pressure: 0.5 }]);
    }
    nib.push(vec![InputEvent::PenUp]);
    shot("07b-calligraphy", nib);
    nb.set_brush_index(2);
    nb.set_accent_index(5);
    ui.invoke_open(notebook("Daily notes"));
    // Strip cells (52 logical px). Collapsed: 0 tool (opens it), 1 move,
    // 2 layer (opens it on the layer flyout). Open: 0 collapse, 1 move,
    // 2 layer, 3 brush, 4 size, 5 colour, 6 eraser, 7 home.
    // Tapping layer, brush, size or colour opens its flyout; the next switches to it.
    let cell = 52.0 * crate::platform::SCALE_FACTOR;
    let strip = host.ink_hole();
    let cell_at = |i: f32| (strip.x as f32 + cell / 2.0, strip.y as f32 + cell * (i + 0.5));
    let tap = |x: f32, y: f32| vec![vec![InputEvent::PointerDown { x, y }], vec![InputEvent::PointerUp { x, y }], vec![]];
    let tap_cell = |i: f32| tap(cell_at(i).0, cell_at(i).1);
    shot("10-notebook-tools", tap_cell(0.0));
    // Not signed in, so the Ask brush is hidden; list it as a server with a
    // model would.
    assert!(!nb.get_ask_available());
    nb.set_ask_available(true);
    assert_eq!(host.ink_hole().h, strip.h + 5 * cell as u32, "the strip opened to eight cells");
    shot("10b-notebook-brush", tap_cell(3.0));
    shot("10c-notebook-colour", tap_cell(5.0));
    shot("10d-notebook-size", tap_cell(4.0));
    // Close the flyout, turn on move and the eraser, collapse.
    shot("10e-notebook-move-eraser", [tap_cell(4.0), tap_cell(1.0), tap_cell(6.0)].concat());
    shot("10f-notebook-collapsed-move", tap_cell(0.0));
    nb.set_move_tool(false);

    // Eraser: a stippled trail while the pen is down, cut on pen-up.
    let pen = |pts: &[(f32, f32)], up: bool| {
        // An empty frame first, so queued UI actions (layer ops) land before the pen.
        let mut s = vec![vec![], vec![InputEvent::PenDown { x: pts[0].0, y: pts[0].1, pressure: 0.5, eraser: false }]];
        s.extend(pts[1..].iter().map(|&(x, y)| vec![InputEvent::PenMove { x, y, pressure: 0.5 }]));
        if up {
            s.push(vec![InputEvent::PenUp]);
        }
        s.push(vec![]);
        s
    };
    let across: Vec<(f32, f32)> = (0..=20).map(|i| (300.0 + i as f32 * 35.0, 360.0 + i as f32 * 4.0)).collect();
    shot("14-eraser-trail", pen(&across, false));
    shot("14b-erased", vec![vec![InputEvent::PenUp], vec![]]);
    nb.set_eraser(false);

    // Select area: cut out the middle of the red wave and move it down.
    nb.set_select_tool(true);
    nb.set_select_area(true);
    let lasso = [(500.0, 500.0), (1100.0, 500.0), (1100.0, 720.0), (500.0, 720.0), (500.0, 505.0)];
    shot("15-select-area", pen(&lasso, true));
    shot("15b-select-moved", pen(&[(800.0, 600.0), (800.0, 700.0), (800.0, 800.0), (820.0, 900.0)], true));
    // Select strokes: the whole top wave.
    nb.set_select_area(false);
    let lasso = [(40.0, 120.0), (1400.0, 120.0), (1400.0, 300.0), (40.0, 300.0), (40.0, 125.0)];
    shot("15c-select-strokes", pen(&lasso, true));
    nb.set_select_tool(false);

    // Layers: the collapsed layer cell opens the layer flyout, and the strip
    // stays collapsed.
    shot("16-layers", tap_cell(2.0));
    assert_eq!(host.ink_hole().h, strip.h, "strip still collapsed");
    assert!(!host.ink_holes()[1].is_empty(), "layer flyout open");
    nb.invoke_layer_op("add".into(), 0);
    nb.invoke_layer_op("add".into(), 0);
    let wave: Vec<(f32, f32)> = (0..=30).map(|i| (200.0 + i as f32 * 30.0, 1100.0 + 60.0 * (i as f32 / 3.0).sin())).collect();
    shot("16b-layers-added", pen(&wave, true));
    assert_eq!((nb.get_layers().row_count(), nb.get_current_layer()), (3, 2));
    nb.invoke_layer_op("toggle".into(), 0);
    shot("16c-layer-hidden", vec![vec![], vec![]]);
    assert!(!nb.get_layers().row_data(2).unwrap().visible, "bottom layer (last row) hidden");
    nb.invoke_layer_op("toggle".into(), 0);
    // Picking a layer (the middle row of three) closes the flyout.
    let row_y = (12.0 + 2.0 * 52.0 + 6.0 + 48.0 * 1.5) * crate::platform::SCALE_FACTOR;
    shot("16d-layer-picked", tap(strip.x as f32 - 200.0, row_y));
    assert_eq!(nb.get_current_layer(), 1, "picked Layer 2");
    assert!(host.ink_holes()[1].is_empty(), "picking closed the flyout");

    // Size dialog: from the size flyout's last button, beside the strip.
    shot("17-size-flyout", [tap_cell(0.0), tap_cell(4.0)].concat());
    let (_, y) = cell_at(4.0);
    shot("17b-size-dialog", tap(strip.x as f32 - 29.0 * crate::platform::SCALE_FACTOR, y));
    assert!(host.canvas().is_empty(), "no ink while the size dialog is open");
    shot("17c-size-dialog-closed", tap(100.0, 2100.0));
    assert!(!host.canvas().is_empty());

    // Ask: a question, and after the pause the reply is written under it.
    // Not signed in, the reply says so, in grey, as handwriting.
    nb.set_ask_available(true);
    nb.set_brush_index(crate::apps::notebook::ASK_BRUSH as i32);
    // From the top layer, which has ink: asking adds the Ask layer on top.
    nb.invoke_layer_op("pick".into(), 2);
    let layers = nb.get_layers().row_count();
    let question: Vec<(f32, f32)> = (0..=40).map(|i| (160.0 + i as f32 * 12.0, 1500.0 + 30.0 * (i as f32 / 2.0).sin())).collect();
    shot("18-ask-question", pen(&question, true));
    assert_eq!(nb.get_layers().row_count(), layers + 1, "asking moved to the Ask layer");
    assert!(nb.get_layers().row_data(0).unwrap().ask, "on top");
    std::thread::sleep(crate::apps::notebook::ASK_PAUSE);
    REAL_TIME.store(true, std::sync::atomic::Ordering::Relaxed);
    shot("18b-ask-reply", vec![vec![]; 120]);
    REAL_TIME.store(false, std::sync::atomic::Ordering::Relaxed);
    nb.set_brush_index(0);
    // The layer cell and flyout show the Ask layer by its icon; hide them all.
    shot("18c-ask-layer", tap_cell(2.0));
    nb.invoke_layer_op("all".into(), 0);
    shot("18d-layers-hidden", vec![vec![], vec![]]);
    assert!(!nb.get_all_layers_visible());
    nb.invoke_layer_op("all".into(), 1);
    shot("18e-layers-shown", [vec![vec![]], tap_cell(2.0)].concat());

    // Documents open in the notebook's reader mode.
    #[cfg(feature = "reader")]
    {
        let open_doc = |name: &str| {
            let f = app::FileEntry {
                name: name.rsplit_once('.').unwrap().0.into(),
                path: name.into(),
                kind: "file".into(),
                card: "page".into(),
                app: "notebook".into(),
                mode: "read".into(),
                ..Default::default()
            };
            ui.invoke_open_file(f);
        };
        let (w, h) = (PANEL.0 as f32, PANEL.1 as f32);
        open_doc("Paper Pro manual.pdf");
        shot("18-reader-pdf", vec![vec![], vec![]]);
        assert!(nb.get_reader() && nb.get_pages() == 5 && nb.get_page() == 0);
        assert!(host.ink_hole().is_empty(), "no strip while reading");
        // The right third turns on; a swipe right turns back.
        shot("18b-reader-turned", tap(w - 100.0, h / 2.0));
        assert_eq!(nb.get_page(), 1);
        let swipe = vec![
            vec![InputEvent::PointerDown { x: 300.0, y: 1200.0 }],
            vec![InputEvent::PointerMove { x: 500.0, y: 1210.0 }],
            vec![InputEvent::PointerMove { x: 800.0, y: 1220.0 }],
            vec![InputEvent::PointerUp { x: 800.0, y: 1220.0 }],
            vec![],
        ];
        shot("18b2-reader-swiped-back", swipe);
        assert_eq!(nb.get_page(), 0, "swiped back");
        // The pen does nothing while reading.
        let scribble = |y: f32| {
            let mut s = vec![vec![], vec![InputEvent::PenDown { x: 300.0, y, pressure: 0.5, eraser: false }]];
            s.extend((1..20).map(|i| vec![InputEvent::PenMove { x: 300.0 + i as f32 * 30.0, y: y + 40.0 * (i as f32 / 3.0).sin(), pressure: 0.5 }]));
            s.push(vec![InputEvent::PenUp]);
            s.push(vec![]);
            s
        };
        shot("18b3-reader-pen-ignored", scribble(700.0));
        // The middle opens the menu; Annotate in it brings the pen and strip.
        shot("18c-reader-menu", tap(w / 2.0, h / 2.0));
        assert!(host.canvas().is_empty(), "no ink under the menu");
        // Bottom bar (logical px): ‹ 0–44, page number 44–174, › 174–218;
        // Aa, pen and sliders are the last three 44 px cells.
        let bar_y = h - 2.0 * 22.0;
        let cell = |from_right: f32| w - 2.0 * 44.0 * from_right + 44.0;
        shot("18c2-reader-goto", tap(2.0 * 109.0, bar_y));
        assert_eq!(nb.get_page(), 0);
        shot("18c3-reader-options", tap(cell(1.0), bar_y));
        // The toggle: right end of the 340 px dropup, over the bar.
        let toggle = (2.0 * (810.0 - 14.0 - 10.0 - 26.0), 2.0 * (1080.0 - 46.0 - 4.0 - 5.0 - 35.0));
        shot("18c4-reader-progress-off", tap(toggle.0, toggle.1));
        assert!(!nb.get_reader_progress());
        assert_eq!(host.library.library().setting("reader.progress").as_deref(), Some("0"), "saved");
        shot("18c5-reader-progress-on", tap(toggle.0, toggle.1));
        assert!(nb.get_reader_progress());
        // The pen starts annotating and closes the menu.
        shot("18d-reader-annotate", [tap(cell(2.0), bar_y), scribble(1200.0)].concat());
        assert!(nb.get_annotate() && !host.ink_hole().is_empty(), "strip while annotating");
        // Notes stay with their page.
        nb.set_annotate(false);
        shot("18e-reader-notes-next-page", tap(w - 100.0, h / 2.0));
        shot("18f-reader-notes-back", tap(100.0, h / 2.0));
        let notes = host.library.library().load_notes("Paper Pro manual.pdf");
        assert_eq!(notes.pages.keys().copied().collect::<Vec<_>>(), vec![0], "one page of notes, saved on the turn");

        open_doc("The Rust Book.epub");
        shot("19-reader-epub", vec![vec![], vec![]]);
        assert!(nb.get_reflowable());
        shot("19b-reader-epub-menu", tap(w / 2.0, h / 2.0));
        shot("19b2-reader-font", tap(cell(3.0), bar_y));
        // + is the font dropup's last button.
        let plus = (2.0 * (810.0 - 14.0 - 6.0 - 22.0), 2.0 * (1080.0 - 46.0 - 4.0 - 5.0 - 28.0));
        shot("19b3-reader-font-up", tap(plus.0, plus.1));
        assert_eq!(nb.get_font_size(), 13);
        open_doc("Broken.pdf");
        shot("19c-reader-error", vec![vec![], vec![]]);
        assert!(!nb.get_reader_error().is_empty());
    }
    nb.set_eraser(false);
    nb.set_move_tool(false);
    ui.set_quick_open(true);
    shot("11-quick-in-app", vec![]);
    ui.set_quick_open(false);
    // An infinite page, dragged up by a finger on the canvas (move tool on).
    ui.invoke_open(notebook("Sketches"));
    nb.set_move_tool(true);
    let mut drag = vec![vec![], vec![InputEvent::PointerDown { x: 800.0, y: 1600.0 }]];
    for i in 1..=10 {
        drag.push(vec![InputEvent::PointerMove { x: 800.0, y: 1600.0 - i as f32 * 40.0 }]);
    }
    drag.push(vec![InputEvent::PointerUp { x: 800.0, y: 1200.0 }]);
    shot("12-notebook-scrolled", drag);
    // Infinite pans every way: drag down and to the right, past the start.
    let mut pan = vec![vec![], vec![InputEvent::PointerDown { x: 600.0, y: 900.0 }]];
    for i in 1..=10 {
        pan.push(vec![InputEvent::PointerMove { x: 600.0 + i as f32 * 30.0, y: 900.0 + i as f32 * 60.0 }]);
    }
    pan.push(vec![InputEvent::PointerUp { x: 900.0, y: 1500.0 }]);
    shot("12b-notebook-panned", pan);
    ui.set_page(Page::Home);
    app::Shell::get(ui).invoke_make("notebook".into(), "".into());
    shot("13-new-notebook", vec![]);
    nb.set_picker_open(false);
    ui.invoke_open(app::Entry { id: "reader".into(), name: "Reader".into(), icon: "book".into(), kind: "app".into() });
    shot("08-placeholder", vec![]);
    // File management: every step is a tap (logical px x 2 = panel px).
    let shell = app::Shell::get(ui);
    let lib = host.library.library();
    let files_page = || app::Entry { id: "files".into(), name: "My files".into(), icon: "folder".into(), kind: "page".into() };
    ui.set_page(Page::Home);
    // Home's + (the header's last button), then Folder, the menu's first row.
    shot("20-new-menu", tap(2.0 * 756.0, 2.0 * 132.0));
    assert_eq!(ui.get_drop(), "new");
    shot("20b-new-folder", tap(2.0 * 650.0, 2.0 * 200.0));
    assert_eq!(shell.get_name_mode(), "folder");
    for k in ["P", "r", "o", "j", "e", "c", "t", "s"] {
        shell.invoke_name_key(k.into());
    }
    shot("20c-new-folder-typed", vec![]);
    shell.invoke_name_done();
    assert_eq!(shell.get_name_mode(), "");
    assert!(lib.resolve("Projects").unwrap().is_dir());

    // Pick two notebooks and move them into it. The action bar is the
    // bottom 46 px: Rename, Move, Delete in thirds.
    ui.invoke_open(files_page());
    shell.set_selecting(true);
    shell.invoke_toggle_select("Ideas.ink".into());
    shell.invoke_toggle_select("Sketches.ink".into());
    shot("21-select", vec![]);
    assert_eq!(shell.get_selected_count(), 2);
    let bar = |third: f32| (2.0 * (135.0 + 270.0 * third), 2.0 * (1080.0 - 22.0));
    let (mx, my) = bar(1.0);
    shot("21b-move", tap(mx, my));
    assert!(shell.get_move_open());
    shell.invoke_move_browse("Projects".into());
    shot("21c-move-into", vec![]);
    shell.invoke_move_here();
    assert!(!shell.get_move_open() && !shell.get_selecting());
    assert!(lib.resolve("Projects/Ideas.ink").unwrap().exists() && !lib.resolve("Ideas.ink").unwrap().exists());

    // Rename a PDF: its notes go with it.
    shell.set_selecting(true);
    shell.invoke_toggle_select("Paper Pro manual.pdf".into());
    let (rx, ry) = bar(0.0);
    shot("21d-rename", tap(rx, ry));
    assert_eq!(shell.get_name_text(), "Paper Pro manual");
    for _ in 0.." manual".len() {
        shell.invoke_name_key("back".into());
    }
    shell.invoke_name_done();
    assert!(lib.resolve("Paper Pro.pdf").unwrap().exists());
    assert!(lib.resolve("Paper Pro.pdf.nib").unwrap().exists(), "notes follow");

    // Delete goes to the Trash, which restores.
    shell.set_selecting(true);
    shell.invoke_toggle_select("Broken.pdf".into());
    let (dx, dy) = bar(2.0);
    shot("21e-deleted", tap(dx, dy));
    assert!(!lib.resolve("Broken.pdf").unwrap().exists());
    ui.invoke_open(app::Entry { id: "trash".into(), name: "Trash".into(), icon: "trash".into(), kind: "view".into() });
    shot("22-trash", vec![]);
    assert_eq!(shell.get_view(), "trash");
    let trashed = slint::Model::row_data(&shell.get_files(), 0).unwrap();
    shell.invoke_toggle_select(trashed.path);
    shot("22b-trash-picked", vec![]);
    shell.invoke_restore_selected();
    assert!(lib.resolve("Broken.pdf").unwrap().exists(), "restored");

    // Sort: the files header's first button, then Last edited.
    ui.invoke_open(files_page());
    shot("23-sort", tap(2.0 * 576.0, 2.0 * 132.0));
    assert_eq!(ui.get_drop(), "sort");
    shot("23b-sorted", tap(2.0 * 470.0, 2.0 * 260.0));
    assert_eq!(shell.get_sort_by(), "edited");
    assert_eq!(lib.setting("files.sort").as_deref(), Some("edited"));

    ui.set_page(Page::Home);
    ui.set_sleeping(true);
    shot("09-sleep", vec![]);
    ui.set_sleeping(false);
    ui.set_battery_empty(true);
    shot("09b-battery-empty", vec![]);
    ui.set_battery_empty(false);
}

/// Half-size RGB PNG of the panel buffer (2x2 box filter).
fn save_png(path: &std::path::Path, px: &[Bgrx]) {
    let (w, h) = (PANEL.0 / 2, PANEL.1 / 2);
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let at = |dx: usize, dy: usize| px[(2 * y + dy) * PANEL.0 as usize + 2 * x + dx];
            let q = [at(0, 0), at(1, 0), at(0, 1), at(1, 1)];
            let avg = |f: fn(&Bgrx) -> u8| (q.iter().map(|p| f(p) as u32).sum::<u32>() / 4) as u8;
            rgb.extend([avg(|p| p.r), avg(|p| p.g), avg(|p| p.b)]);
        }
    }
    let file = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let mut enc = png::Encoder::new(file, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.write_header().unwrap().write_image_data(&rgb).unwrap();
}

fn sleep_off_percent() -> u8 {
    crate::sleep::OFF_PERCENT
}
