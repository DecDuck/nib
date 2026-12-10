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
use crate::app::ReaderOp;
use crate::reader::Reader;
use crate::refresh::{self, Refresh};
use crate::sleep::{PowerAction, Sleep};
use crate::store::{Notebook, Template};
use crate::touch::{Gesture, Surface, Touch};

/// Longest idle wait. E-paper apps rarely animate, so this mostly bounds how
/// long until we notice timers or a quit request.
const MAX_IDLE: Duration = Duration::from_millis(50);

/// What the notebook page has open.
enum Open {
    Notebook { path: String, template: Template },
    /// A document (PDF, EPUB) in reader mode.
    Document(Box<Reader>),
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
    /// The notebook page itself moved: settle with a flashing refresh, which
    /// is the only one that clears the ghosting many fast frames leave.
    settle_full: bool,
    /// The next frame goes out as one flashing full refresh (every few page
    /// turns, to clear ghosting).
    flash_next: bool,
    /// The notebook or document whose ink is loaded.
    open: Option<Open>,
    /// The notebook page was showing last turn (to notice leaving it).
    on_notebook: bool,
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
            open: None,
            on_notebook: false,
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
                cx.save(true);
                return;
            }
        }
        if let Some(path) = host.library.take_open_request() {
            cx.open_notebook(path);
        }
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
        // Layer panel actions, and the new layer list into the UI, before
        // the holes are read: the layer flyout grows and shrinks with it.
        let (panel, stride) = cx.display.pixels_mut();
        for op in host.take_layer_ops() {
            cx.s.drawing.layer_op(op, panel, stride, &mut cx.s.updates);
        }
        cx.s.drawing.set_select_tool(host.tip().select, panel, stride, &mut cx.s.updates);
        cx.s.drawing.set_pen_enabled(!host.reading());
        for op in host.take_reader_ops() {
            cx.reader_op(op);
        }
        if let Some(Open::Document(r)) = &mut cx.s.open {
            r.poll();
        }
        if cx.s.drawing.take_layers_changed() {
            let (layers, current) = cx.s.drawing.layers();
            host.show_layers(layers, current);
        }
        // After input: a page change or closed overlay must be reflected
        // before render() composes ink into what Slint redraws.
        cx.s.drawing.set_canvas(host.canvas());
        cx.s.drawing.set_holes(host.ink_holes());

        let (panel, stride) = cx.display.pixels_mut();
        cx.s.drawing.tick(Instant::now(), panel, stride, &mut cx.s.updates);
        if host.take_refresh_request() || std::mem::take(&mut cx.s.flash_next) {
            cx.full_frame();
        } else {
            cx.render();
        }
        let (panel, stride) = cx.display.pixels_mut();
        cx.s.drawing.refresh_if_stale(panel, stride, &mut cx.s.updates);
        cx.present();
        cx.save(false);
        cx.notice_page();

        if !window.has_active_animations() {
            let mut wait = slint::platform::duration_until_next_timer_update().map_or(MAX_IDLE, |d| d.min(MAX_IDLE));
            if let Some(t) = cx.s.drawing.deadline() {
                wait = wait.min(t.saturating_duration_since(Instant::now()));
            }
            cx.display.wait(wait);
        }
    }
}

impl Ctx<'_> {
    /// Save the open notebook if its ink changed: once the pen is done with
    /// it, or right away with `force` (switching notebooks, quitting, sleep).
    /// For a document, ink is saved as soon as it changes and the page
    /// position only with `force`.
    fn save(&mut self, force: bool) {
        let origin = self.host.canvas_origin();
        match &mut self.s.open {
            Some(Open::Notebook { path, template }) if self.s.drawing.take_unsaved(force) => {
                let strokes = self.s.drawing.export(origin);
                let (layers, current) = self.s.drawing.layers();
                let nb = Notebook { template: *template, strokes, layers: layers.to_vec(), current_layer: current };
                self.host.library.save(path, &nb);
            }
            Some(Open::Document(r)) => {
                let ink = self.s.drawing.take_unsaved(force);
                if ink {
                    r.capture(&self.s.drawing, origin);
                }
                if ink || (force && r.dirty) {
                    if let Err(e) = self.host.library.library().save_notes(&r.path, &r.notes) {
                        eprintln!("nib-tablet: could not save notes on {}: {e}", r.path);
                    }
                    r.dirty = false;
                }
            }
            _ => {}
        }
    }

    fn open_path(&self) -> Option<&str> {
        match &self.s.open {
            Some(Open::Notebook { path, .. }) => Some(path),
            Some(Open::Document(r)) => Some(&r.path),
            None => None,
        }
    }

    /// Swap in another notebook's ink and page style, or a document.
    fn open_notebook(&mut self, path: String) {
        if self.open_path() == Some(path.as_str()) {
            return;
        }
        self.save(true);
        if crate::filetypes::is_document(&path) {
            return self.open_document(path);
        }
        let ui = &self.host.ui;
        ui.set_reader(false);
        ui.set_page_image(slint::Image::default());
        let nb = self.host.library.load(&path);
        let width = self.host.ui.get_canvas_width() * SCALE_FACTOR;
        let page_height = nb.template.page_height(width);
        self.s.drawing.load(&nb.strokes, &nb.layers, nb.current_layer, self.host.canvas_origin(), page_height);
        self.host.ui.set_notebook_template(nb.template.as_str().into());
        self.host.ui.set_notebook_scroll(0.0);
        self.s.open = Some(Open::Notebook { path, template: nb.template });
    }

    /// Open a document in reader mode, at the page its notes remember.
    fn open_document(&mut self, path: String) {
        let reader = Reader::open(self.host.library.library(), &path, self.host.canvas_size());
        let ui = &self.host.ui;
        ui.set_reader(true);
        ui.set_annotate(false);
        ui.set_reader_error(reader.error().unwrap_or_default().into());
        ui.set_reflowable(reader.reflowable());
        ui.set_notebook_template("document".into());
        ui.set_notebook_scroll(0.0);
        self.s.open = Some(Open::Document(Box::new(reader)));
        self.show_page();
    }

    /// Show the document's current page and load its ink.
    fn show_page(&mut self) {
        let Some(Open::Document(r)) = &mut self.s.open else { return };
        let ui = &self.host.ui;
        match r.render() {
            Ok(image) => ui.set_page_image(slint::Image::from_rgb8(image)),
            Err(e) => {
                ui.set_page_image(slint::Image::default());
                if r.error().is_none() {
                    eprintln!("nib-tablet: page {} of {}: {e}", r.page() + 1, r.path);
                }
            }
        }
        ui.set_doc_page(r.page() as i32);
        ui.set_doc_pages(r.pages() as i32);
        ui.set_font_size(r.font_size().round() as i32);
        ui.set_has_notes(r.notes.has_ink());
        let height = self.host.canvas_size().1 as f32;
        r.load_ink(&mut self.s.drawing, self.host.canvas_origin(), height);
    }

    /// Turn the page, jump, or change the font size. The ink of the page
    /// being left is saved first.
    fn reader_op(&mut self, op: ReaderOp) {
        let origin = self.host.canvas_origin();
        let Some(Open::Document(r)) = &mut self.s.open else { return };
        if self.s.drawing.take_unsaved(true) {
            r.capture(&self.s.drawing, origin);
            if let Err(e) = self.host.library.library().save_notes(&r.path, &r.notes) {
                eprintln!("nib-tablet: could not save notes on {}: {e}", r.path);
            }
        }
        let flash = match op {
            ReaderOp::Turn(d) if r.turn(d) => r.count_turn(),
            ReaderOp::GoTo(p) if r.go_to(p) => r.count_turn(),
            // The whole page changes: always flash.
            ReaderOp::FontStep(d) if r.step_font(d) => true,
            _ => return,
        };
        // A swipe that turned the page leaves nothing to settle: the new
        // page goes out with a quality (or flashing) refresh of its own.
        self.s.fast_mode = false;
        self.s.settle = DirtyRect::default();
        self.s.flash_next |= flash;
        self.show_page();
    }

    /// Leaving the notebook page: save, and refresh the file lists so their
    /// thumbnails show the new ink.
    fn notice_page(&mut self) {
        let on_notebook = self.host.ui.get_page() == crate::app::Page::Notebook;
        if self.s.on_notebook && !on_notebook {
            self.save(true);
            self.host.library.refresh(&self.host.ui);
        }
        self.s.on_notebook = on_notebook;
    }

    /// Route one input event. Returns false to quit.
    fn handle(&mut self, event: InputEvent) -> bool {
        let asleep = self.s.sleep.is_asleep();
        let (panel, stride) = self.display.pixels_mut();
        let out = &mut self.s.updates;
        match event {
            InputEvent::Quit => return false,
            InputEvent::PowerKey { pressed } => match self.s.sleep.on_power_key(pressed, Instant::now()) {
                PowerAction::Quit => return false,
                PowerAction::Toggle => self.toggle_sleep(),
                PowerAction::None => {}
            },
            _ if asleep => {}
            InputEvent::PenDown { x, y, pressure, eraser } => {
                self.s.drawing.pen_down((x, y, pressure), self.host.tip(), eraser, panel, stride, out)
            }
            InputEvent::PenMove { x, y, pressure } => self.s.drawing.pen_move((x, y, pressure), panel, stride, out),
            InputEvent::PenUp => self.s.drawing.pen_up(Instant::now(), panel, stride, out),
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
                // Fingers on the canvas are palms unless the move tool is
                // on: they neither scroll the page nor reach Slint.
                let canvas = match self.s.drawing.scrollable_at(x, y) {
                    false => Surface::Ui,
                    // Reading a document: taps and swipes turn pages (Slint).
                    true if self.host.reading() => Surface::Ui,
                    true if self.host.move_tool() => Surface::Scroll,
                    true => Surface::Palm,
                };
                self.s.touch.down(x, y, canvas);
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
                if self.s.drawing.scroll_by(dx, dy) {
                    self.s.fast_mode = true;
                    self.s.settle_full = true;
                    self.host.ui.set_notebook_scroll(self.s.drawing.scroll().1 / SCALE_FACTOR);
                }
            }
            Gesture::ScrollEnd => {}
            Gesture::SwipeDown => {
                self.host.ui.set_sidebar_open(false);
                self.host.ui.set_picker_open(false);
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
        self.save(true);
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
                updates.push((rect, refresh::classify(panel, stride, rect)));
            }
        });
    }

    /// Push updates: live-ink rects merged into one fast swap first (lowest
    /// latency), then UI/dry rects one by one. While a drag or scroll is
    /// moving things, everything goes out fast and is settled afterwards.
    fn present(&mut self) {
        if self.s.fast_mode {
            let all = self.s.updates.iter().fold(DirtyRect::default(), |a, u| a.union(u.0));
            if !all.is_empty() {
                self.display.present(all, Refresh::Fast);
                self.s.settle = self.s.settle.union(all);
            }
            self.s.updates.clear();
            if !self.s.touch.is_moving() && !self.window.has_active_animations() {
                self.s.fast_mode = false;
                let area = std::mem::take(&mut self.s.settle);
                let full = std::mem::take(&mut self.s.settle_full);
                if !area.is_empty() {
                    let (panel, stride) = self.display.pixels_mut();
                    let refresh = match refresh::classify(panel, stride, area) {
                        _ if full => Refresh::Full,
                        Refresh::Fast => Refresh::Mono,
                        other => other,
                    };
                    self.display.present(area, refresh);
                }
            }
            return;
        }
        let fast = self.s.updates.iter().filter(|u| u.1 == Refresh::Fast).fold(DirtyRect::default(), |a, u| a.union(u.0));
        if !fast.is_empty() {
            self.display.present(fast, Refresh::Fast);
        }
        for &(rect, refresh) in self.s.updates.iter().filter(|u| u.1 != Refresh::Fast) {
            self.display.present(rect, refresh);
        }
        self.s.updates.clear();
    }
}
