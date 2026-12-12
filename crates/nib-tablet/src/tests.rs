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

#[test]
fn ui_frames_and_pen_ink() {
    let mut display = MemDisplay {
        pixels: vec![Bgrx::WHITE; (PANEL.0 * PANEL.1) as usize],
        presents: Vec::new(),
        script: Vec::new(),
        session: None,
    };
    let window = platform::NibPlatform::install(PANEL).unwrap();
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
    let testdata = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata");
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
    let host = app::build("simulator", crate::services::Services::fake(), demo_library()).unwrap();
    host.ui.show().unwrap();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/screenshots");
    std::fs::create_dir_all(&dir).unwrap();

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
    ui.set_settings_section(8);
    shot("06h-about", vec![]);
    // Pen & ink: the Ask brush's handwriting, ticked; the replies below are
    // written in the one picked.
    ui.set_settings_section(3);
    assert_eq!(NotebookUi::get(ui).get_hands().row_count(), 5);
    NotebookUi::get(ui).invoke_hand_picked(1);
    shot("06i-pen-ink", vec![]);
    assert_eq!(NotebookUi::get(ui).get_hand(), 1);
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
        // The toggle: right end of the 300 px dropup, over the bar.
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
    shot("20-new-menu", tap(2.0 * 772.0, 2.0 * 92.0));
    assert_eq!(ui.get_drop(), "new");
    shot("20b-new-folder", tap(2.0 * 674.0, 2.0 * 146.0));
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
    shot("23-sort", tap(2.0 * 616.0, 2.0 * 92.0));
    assert_eq!(ui.get_drop(), "sort");
    shot("23b-sorted", tap(2.0 * 518.0, 2.0 * 194.0));
    assert_eq!(shell.get_sort_by(), "edited");
    assert_eq!(lib.setting("files.sort").as_deref(), Some("edited"));

    ui.set_page(Page::Home);
    ui.set_sleeping(true);
    shot("09-sleep", vec![]);
    ui.set_sleeping(false);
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
