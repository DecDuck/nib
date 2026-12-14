//! The running notebook app: what is open, saving it, the pen, and the
//! reader's page turns.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use slint::{ComponentHandle as _, Global as _, Model as _};

use super::ask::{ASK_BRUSH, Ask, Context, new_thread};
use super::file::Thread;
use super::reader::Reader;
use super::script::Hand;
use super::{NOTEBOOK_EXT, Notebook, ReaderOp, Requests, Template, is_document};
use crate::app::{AppWindow, LayerRow, NotebookUi, Palette};
use crate::apps::{App, AppCx, Launch};
use crate::cloud::Fail;
use crate::display::InputEvent;
use crate::drawing::{BRUSHES, SelectMode, Tip};
use crate::ink::Layer;
use crate::pixel::Bgrx;
use crate::platform::SCALE_FACTOR;
use crate::touch::Surface;

/// Brush size limits, percent (as `Tools.size-min` / `size-max` in
/// ui/apps/notebook/notebook.slint).
const SIZE_LIMITS: (i32, i32) = (5, 5000);

/// What the notebook page has open.
enum Open {
    Notebook { path: String, template: Template, thread: Thread },
    /// A document (PDF, EPUB) in reader mode.
    Document(Box<Reader>),
}

pub struct NotebookApp {
    open: Option<Open>,
    requests: Rc<RefCell<Requests>>,
    ask: Ask,
    /// The handwriting picked in Settings.
    hand: Rc<Cell<Hand>>,
}

/// Brush, size, colour, eraser and select tool as chosen in the tools.
pub fn tip(window: &AppWindow) -> Tip {
    let ui = NotebookUi::get(window);
    let brush = BRUSHES.get(ui.get_brush_index() as usize).copied().unwrap_or(BRUSHES[0]);
    let size = ui.get_size_percent().clamp(SIZE_LIMITS.0, SIZE_LIMITS.1) as f32 / 100.0;
    let eraser = ui.get_eraser();
    let select = match (ui.get_select_tool() && !eraser, ui.get_select_area()) {
        (false, _) => None,
        (true, false) => Some(SelectMode::Strokes),
        (true, true) => Some(SelectMode::Area),
    };
    Tip { color: ink_color(window), brush, size, eraser, select }
}

/// The Ask brush is the pen's tool (not the eraser or select tool).
fn asking(window: &AppWindow) -> bool {
    let ui = NotebookUi::get(window);
    ui.get_brush_index() as usize == ASK_BRUSH && !ui.get_eraser() && !ui.get_select_tool()
}

/// List the Ask brush only if the server has a language model to ask: not
/// signed in, a server without models, or one too old to know of them hide
/// it (and put the pen back to the first brush if it was the Ask brush). An
/// unreachable server leaves it as it was.
fn check_ask(cx: &mut AppCx) {
    let cloud = cx.cloud();
    let weak = cx.ui().as_weak();
    let show = move |available: bool| {
        let Some(window) = weak.upgrade() else { return };
        let ui = NotebookUi::get(&window);
        ui.set_ask_available(available);
        if !available && ui.get_brush_index() as usize == ASK_BRUSH {
            ui.set_brush_index(0);
        }
    };
    if !cloud.signed_in() {
        return show(false);
    }
    cloud.call(
        |client| async move { client.ai_models().send().await.map(|r| r.into_inner()).map_err(Fail::from) },
        move |result| match result {
            Ok(models) => show(!models.models.is_empty()),
            Err(Fail::Unreachable(_)) => {}
            Err(_) => show(false),
        },
    );
}

/// The selected colour, which new strokes dry to.
pub fn ink_color(window: &AppWindow) -> Bgrx {
    let accents = Palette::get(window).get_accents();
    let c = accents.row_data(NotebookUi::get(window).get_accent_index() as usize).unwrap_or_default();
    Bgrx::new(c.red(), c.green(), c.blue())
}

/// A document is open and being read (not annotated): fingers turn pages
/// and the pen does nothing.
fn reading(ui: &NotebookUi) -> bool {
    ui.get_reader() && !ui.get_annotate()
}

/// The layers in the layer flyout, top first. Layers are numbered from the
/// bottom, the Ask layer left out.
fn show_layers(ui: &NotebookUi, layers: &[Layer], current: usize) {
    let mut number = 0;
    let mut rows: Vec<LayerRow> = layers
        .iter()
        .enumerate()
        .map(|(i, l)| {
            number += i32::from(!l.ask);
            LayerRow { index: i as i32, visible: l.visible, ask: l.ask, number }
        })
        .collect();
    rows.reverse();
    ui.set_layers(Rc::new(slint::VecModel::from(rows)).into());
    ui.set_current_layer(current as i32);
    ui.set_all_layers_visible(layers.iter().all(|l| l.visible));
}

/// A file opens with the strip collapsed, flyouts and menus closed, and
/// fingers ignored.
fn reset_tools(ui: &NotebookUi) {
    ui.set_tools_open(false);
    ui.set_menu("".into());
    ui.set_size_open(false);
    ui.set_reader_menu(false);
    ui.set_reader_drop("".into());
    ui.set_font_warning(false);
    ui.set_font_warned(false);
    ui.set_annotate(false);
    ui.set_move_tool(false);
}

/// The name a file is shown by: its file name without the extension.
fn title(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.rsplit_once('.').map_or(file, |(stem, _)| stem)
}

impl NotebookApp {
    pub(super) fn new(requests: Rc<RefCell<Requests>>, hand: Rc<Cell<Hand>>) -> Self {
        NotebookApp { open: None, requests, ask: Ask::default(), hand }
    }

    fn open_path(&self) -> Option<&str> {
        match &self.open {
            Some(Open::Notebook { path, .. }) => Some(path),
            Some(Open::Document(r)) => Some(&r.path),
            None => None,
        }
    }

    fn open_notebook(&mut self, cx: &mut AppCx, path: String) {
        let ui = NotebookUi::get(cx.ui());
        ui.set_reader(false);
        ui.set_page_image(slint::Image::default());
        let nb = cx.library().library().load_notebook(&path).unwrap_or_else(|e| {
            eprintln!("nib-tablet: could not read {path}: {e}");
            Notebook::default()
        });
        let width = cx.host.canvas_size().0 as f32;
        let page_height = nb.template.page_height(width);
        cx.ink.load(&nb.strokes, &nb.layers, nb.current_layer, cx.host.canvas_origin(), page_height);
        ui.set_template(nb.template.as_str().into());
        ui.set_scroll(0.0);
        self.open = Some(Open::Notebook { path, template: nb.template, thread: nb.thread });
    }

    /// Open a document in reader mode, at the page its notes remember.
    fn open_document(&mut self, cx: &mut AppCx, path: String) {
        let reader = Reader::open(cx.library().library(), &path, cx.host.canvas_size());
        let ui = NotebookUi::get(cx.ui());
        ui.set_reader(true);
        ui.set_reader_error(reader.error().unwrap_or_default().into());
        ui.set_reflowable(reader.reflowable());
        ui.set_template("document".into());
        ui.set_scroll(0.0);
        self.open = Some(Open::Document(Box::new(reader)));
        self.show_page(cx);
    }

    /// Show the document's current page and load its ink.
    fn show_page(&mut self, cx: &mut AppCx) {
        let Some(Open::Document(r)) = &mut self.open else { return };
        let ui = NotebookUi::get(&cx.host.ui);
        match r.render() {
            Ok(image) => ui.set_page_image(slint::Image::from_rgb8(image)),
            Err(e) => {
                ui.set_page_image(slint::Image::default());
                if r.error().is_none() {
                    eprintln!("nib-tablet: page {} of {}: {e}", r.page() + 1, r.path);
                }
            }
        }
        ui.set_page(r.page() as i32);
        ui.set_pages(r.pages() as i32);
        ui.set_font_size(r.font_size().round() as i32);
        ui.set_has_notes(r.notes.has_ink());
        let height = cx.host.canvas_size().1 as f32;
        r.load_ink(cx.ink, cx.host.canvas_origin(), height);
    }

    /// Turn the page, jump, or change the font size. The ink of the page
    /// being left is saved first.
    fn reader_op(&mut self, cx: &mut AppCx, op: ReaderOp) {
        let origin = cx.host.canvas_origin();
        let Some(Open::Document(r)) = &mut self.open else { return };
        if cx.ink.take_unsaved(true) {
            r.capture(cx.ink, origin);
            if let Err(e) = cx.host.library.library().save_notes(&r.path, &r.notes) {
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
        cx.page_turned(flash);
        self.show_page(cx);
    }
}

impl NotebookApp {
    /// The Ask brush's turn: send a question whose pause is over (giving the
    /// file a thread id if it has none), and write what has come back.
    fn ask_turn(&mut self, cx: &mut AppCx) {
        let now = Instant::now();
        if self.ask.due(now, cx.ink.pen_busy()) {
            let page = match &mut self.open {
                Some(Open::Notebook { path, template, thread }) => {
                    if *thread == [0; 16] {
                        *thread = new_thread();
                    }
                    Some((*thread, title(path).to_string(), None, *template == Template::Ruled))
                }
                Some(Open::Document(r)) => {
                    if r.notes.thread == [0; 16] {
                        r.notes.thread = new_thread();
                        r.dirty = true;
                    }
                    Some((r.notes.thread, title(&r.path).to_string(), Some(r.page()), false))
                }
                None => None,
            };
            if let Some((thread, document, page, ruled)) = page {
                self.ask.send(cx, Context { thread, document: &document, page, ruled, hand: self.hand.get() });
            }
        }
        self.ask.tick(cx, now);
    }
}

impl App for NotebookApp {
    /// Swap in another notebook's ink and page style, or a document. A
    /// launcher entry ("Quick sheet") is a notebook of that name in the
    /// library root.
    fn open(&mut self, cx: &mut AppCx, launch: Launch) {
        let path = match launch {
            Launch::File(path) => path,
            Launch::Entry(name) => format!("{name}.{NOTEBOOK_EXT}"),
        };
        let ui = NotebookUi::get(cx.ui());
        reset_tools(&ui);
        check_ask(cx);
        ui.set_title(title(&path).into());
        // Still loaded, unless another app has had the ink layer since.
        if self.open_path() == Some(path.as_str()) && cx.ink.owner() == super::APP.id {
            return;
        }
        self.save(cx, true);
        self.ask.reset(cx);
        if is_document(&path) { self.open_document(cx, path) } else { self.open_notebook(cx, path) }
        cx.ink.set_owner(super::APP.id);
    }

    /// Layer panel actions and reader requests, and the new layer list into
    /// the UI (before the shell reads the ink holes: the layer flyout grows
    /// and shrinks with it).
    fn frame(&mut self, cx: &mut AppCx) {
        let requests = std::mem::take(&mut *self.requests.borrow_mut());
        let (select, pen) = (tip(cx.ui()).select, !reading(&NotebookUi::get(cx.ui())));
        for op in requests.layers {
            cx.ink.layer_op(op, cx.panel, cx.stride, cx.updates);
        }
        cx.ink.set_select_tool(select, cx.panel, cx.stride, cx.updates);
        cx.ink.set_pen_enabled(pen);
        for op in requests.reader {
            self.reader_op(cx, op);
        }
        if let Some(Open::Document(r)) = &mut self.open {
            r.poll();
        }
        self.ask_turn(cx);
        if cx.ink.take_layers_changed() {
            let (layers, current) = cx.ink.layers();
            show_layers(&NotebookUi::get(&cx.host.ui), layers, current);
        }
    }

    /// Save the open notebook if its ink changed: once the pen is done with
    /// it, or right away with `force`. For a document, ink is saved as soon
    /// as it changes and the page position only with `force`.
    fn save(&mut self, cx: &mut AppCx, force: bool) {
        // The ink layer holds another app's ink: this file's was saved
        // when that app took it.
        if cx.ink.owner() != super::APP.id {
            return;
        }
        let origin = cx.host.canvas_origin();
        let lib = cx.host.library.library();
        match &mut self.open {
            Some(Open::Notebook { path, template, thread }) if cx.ink.take_unsaved(force) => {
                let strokes = cx.ink.export(origin);
                let (layers, current) = cx.ink.layers();
                let nb = Notebook { template: *template, strokes, layers: layers.to_vec(), current_layer: current, thread: *thread };
                if let Err(e) = lib.save_notebook(path, &nb) {
                    eprintln!("nib-tablet: could not save {path}: {e}");
                }
            }
            Some(Open::Document(r)) => {
                let ink = cx.ink.take_unsaved(force);
                if ink {
                    r.capture(cx.ink, origin);
                }
                if ink || (force && r.dirty) {
                    if let Err(e) = lib.save_notes(&r.path, &r.notes) {
                        eprintln!("nib-tablet: could not save notes on {}: {e}", r.path);
                    }
                    r.dirty = false;
                }
            }
            _ => {}
        }
    }

    /// Follow the open file to its new path; if it was trashed, forget it,
    /// unsaved, so nothing writes to the old path (its ink was saved when
    /// the page was left).
    fn follow_move(&mut self, from: &str, to: Option<&str>) {
        let Some(path) = self.open_path() else { return };
        let Some(new) = crate::manage::remap(path, from, to.unwrap_or_default()) else { return };
        match (&mut self.open, to) {
            (_, None) => self.open = None,
            (Some(Open::Notebook { path, .. }), Some(_)) => *path = new,
            (Some(Open::Document(r)), Some(_)) => r.path = new,
            (None, _) => {}
        }
    }

    fn open_files(&self) -> Vec<String> {
        match &self.open {
            Some(Open::Notebook { path, .. }) => vec![path.clone()],
            Some(Open::Document(r)) => vec![r.path.clone(), crate::store::sidecar(&r.path)],
            None => Vec::new(),
        }
    }

    /// Forget it, so opening it again reads the new version. Its own ink
    /// was saved when its page was left.
    fn changed_on_disk(&mut self, path: &str) {
        if self.open_files().iter().any(|p| p == path) {
            self.open = None;
        }
    }

    /// The notebook takes every pen touch: on its chrome, the ink layer
    /// leaves it alone (`ink-hole-*`).
    fn pen(&mut self, cx: &mut AppCx, event: InputEvent) -> bool {
        let tip = tip(cx.ui());
        match event {
            InputEvent::PenDown { x, y, pressure, eraser } => {
                let ask = asking(cx.ui()) && !eraser;
                if ask {
                    self.ask.before_stroke(cx);
                }
                cx.ink.pen_down((x, y, pressure), tip, eraser, cx.panel, cx.stride, cx.updates);
                if ask {
                    self.ask.started(cx);
                }
            }
            InputEvent::PenMove { x, y, pressure } => cx.ink.pen_move((x, y, pressure), cx.panel, cx.stride, cx.updates),
            InputEvent::PenUp => {
                let now = Instant::now();
                cx.ink.pen_up(now, cx.panel, cx.stride, cx.updates);
                self.ask.after_stroke(cx, tip.color, now);
            }
            _ => {}
        }
        true
    }

    /// Fingers on the page are palms unless the move tool is on: they neither
    /// scroll the page nor reach the UI. Reading a document, taps and swipes
    /// turn pages (the UI's).
    fn surface(&self, cx: &AppCx, x: f32, y: f32) -> Surface {
        let ui = NotebookUi::get(cx.ui());
        match cx.ink.scrollable_at(x, y) {
            false => Surface::Ui,
            true if reading(&ui) => Surface::Ui,
            true if ui.get_move_tool() => Surface::Scroll,
            true => Surface::Palm,
        }
    }

    fn scroll(&mut self, cx: &mut AppCx, dx: f32, dy: f32) -> bool {
        if !cx.ink.scroll_by(dx, dy) {
            return false;
        }
        NotebookUi::get(cx.ui()).set_scroll(cx.ink.scroll().1 / SCALE_FACTOR);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::title;

    #[test]
    fn titles_are_file_names_without_extensions() {
        assert_eq!(title("Work/Meeting 9 Dec.ink"), "Meeting 9 Dec");
        assert_eq!(title("Book.v2.pdf"), "Book.v2");
        assert_eq!(title("Quick sheet.ink"), "Quick sheet");
    }
}
