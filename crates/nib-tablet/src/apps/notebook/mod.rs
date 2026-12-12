//! The notebook app: notebooks (`.ink`, edited with the pen) and documents
//! (PDF, EPUB) read page by page and annotated on top (reader mode). Its UI
//! is `ui/apps/notebook/` and its state the `NotebookUi` global there.
//!
//! - `file.rs`: the notebook file format.
//! - `run.rs`: the running app (open, save, pen, reader requests).
//! - `reader.rs`, `book.rs`, `epub.rs`: documents (MuPDF), and `notes.rs`,
//!   the notes kept on a document in its sidecar (`<file>.nib`).
//! - `ask.rs`, `script.rs`: the Ask brush, which writes a question to a
//!   language model (through the nib server) and writes its reply back.
//!
//! Ink itself (strokes, tools, layers, the selection) is the shell's ink
//! layer (`drawing.rs`, `ink.rs`): this app loads it, saves it and hands it
//! the pen.

mod ask;
mod book;
#[cfg(feature = "reader")]
mod epub;
mod file;
mod notes;
mod reader;
mod run;
mod script;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use slint::{ComponentHandle as _, Global as _};

pub use file::{NOTEBOOK_EXT, Notebook, Template};
#[cfg(test)]
pub(crate) use file::decode;
#[cfg(test)]
pub(crate) use ask::{ASK_BRUSH, PAUSE as ASK_PAUSE};
#[cfg(test)]
pub(crate) use run::ink_color;

use crate::app::{AppWindow, HandRow, NotebookUi};
use crate::apps::{App, AppDef, Card, FileType, Launch, NewKind, PreviewCx};
use crate::drawing::LayerOp;
use crate::geom::DirtyRect;
use crate::ink::{Ink, StrokeData};
use crate::library_ui::LibraryUi;
use crate::pixel::Bgrx;
use crate::previews::{Preview, SIZE};
use crate::store::Item;

pub static APP: AppDef = AppDef {
    id: "notebook",
    name: "Notebook",
    file_types: &[
        FileType { ext: NOTEBOOK_EXT, label: "Notebook", icon: "notebook", mode: "edit", card: Card::Sheet, badge: false },
        FileType { ext: "pdf", label: "PDF", icon: "doc", mode: "read", card: Card::Page, badge: true },
        FileType { ext: "epub", label: "EPUB", icon: "book", mode: "read", card: Card::Page, badge: true },
    ],
    new_kinds: &[NewKind { id: "notebook", label: "Notebook", icon: "notebook" }],
    preview,
    make,
    start,
};

/// The reader's progress line is on (the default) unless this is "0".
const PROGRESS_SETTING: &str = "reader.progress";
/// The Ask brush's handwriting: a [`script::Hand`] id.
const HAND_SETTING: &str = "ask.hand";

/// Whether `path` is a document (read mode), not a notebook.
fn is_document(path: &str) -> bool {
    let ext = path.rsplit_once('.').map_or("", |(_, e)| e);
    APP.file_types.iter().any(|t| t.mode == "read" && t.ext.eq_ignore_ascii_case(ext))
}

/// A request from the reader menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReaderOp {
    Turn(i32),
    GoTo(usize),
    FontStep(i32),
}

/// Requests queued by the UI's callbacks for the next loop turn.
#[derive(Default)]
struct Requests {
    layers: Vec<LayerOp>,
    reader: Vec<ReaderOp>,
}

// --- Previews --------------------------------------------------------------

/// A notebook: its strokes on transparent (the card draws ruled paper under
/// them). A document: its cover (EPUB) or the page it was left at (PDF).
fn preview(cx: &PreviewCx, item: &Item) -> Preview {
    if item.ext == NOTEBOOK_EXT {
        let nb = cx.lib.load_notebook(&item.path).unwrap_or_default();
        return Preview::Now(sheet(&nb.visible_strokes(), cx.canvas_width));
    }
    document_preview(cx, item)
}

#[cfg(feature = "reader")]
fn document_preview(cx: &PreviewCx, item: &Item) -> Preview {
    use crate::previews::PreviewKey;
    let page = if item.ext == "pdf" { cx.lib.notes_page(&item.path) } else { 0 };
    let Ok(file) = cx.lib.resolve(&item.path) else { return Preview::None };
    Preview::Later {
        key: PreviewKey { modified: item.modified, variant: page as u64 },
        render: Box::new(move || book::thumbnail(&file, page, SIZE)),
    }
}

#[cfg(not(feature = "reader"))]
fn document_preview(_: &PreviewCx, _: &Item) -> Preview {
    Preview::None
}

/// Render `strokes` (canvas-relative panel pixels) so that a canvas
/// `canvas_width` wide fills the preview's width. Ink above or left of the
/// origin (an endless canvas panned that way) is shifted into view.
fn sheet(strokes: &[StrokeData], canvas_width: f32) -> slint::SharedPixelBuffer<slint::Rgba8Pixel> {
    let (w, h) = SIZE;
    let scale = if canvas_width > 0.0 { w as f32 / canvas_width } else { 1.0 };
    let pts = || strokes.iter().flat_map(|s| s.pts.iter());
    let min_x = pts().map(|p| p.x - p.r).fold(0.0, f32::min);
    let min_y = pts().map(|p| p.y - p.r).fold(0.0, f32::min);
    let mut ink = Ink::default();
    ink.replace(strokes, (-min_x * scale, -min_y * scale), scale);
    let mut px = vec![Bgrx::WHITE; (w * h) as usize];
    ink.paint(&mut px, w as usize, DirtyRect::new(0, 0, w, h));
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
    for (out, p) in buf.make_mut_slice().iter_mut().zip(&px) {
        // Ink is never pure white, so untouched pixels become transparent.
        *out = if *p == Bgrx::WHITE { slint::Rgba8Pixel::new(0, 0, 0, 0) } else { slint::Rgba8Pixel::new(p.r, p.g, p.b, 255) };
    }
    buf
}

/// A line written in `hand`, for its row in Settings (720 x 96: the row's
/// 360 x 48 logical pixels).
fn hand_sample(hand: script::Hand) -> slint::SharedPixelBuffer<slint::Rgba8Pixel> {
    let (w, h) = (720, 96);
    let pen = script::Pen { left: 4.0, right: f32::MAX, x: 4.0, baseline: 66.0, scale: 1.6, r: 1.5, hand };
    let mut writer = script::Writer::new(pen);
    let mut strokes = writer.push("Ask me anything.");
    strokes.extend(writer.finish());
    let data: Vec<StrokeData> = strokes
        .into_iter()
        .map(|pts| StrokeData { color: Bgrx::new(0, 0, 0), pts, layer: 0, highlight: false, halo: false })
        .collect();
    let mut ink = Ink::default();
    ink.replace(&data, (0.0, 0.0), 1.0);
    let mut px = vec![Bgrx::WHITE; (w * h) as usize];
    ink.paint(&mut px, w as usize, DirtyRect::new(0, 0, w, h));
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
    for (out, p) in buf.make_mut_slice().iter_mut().zip(&px) {
        *out = if *p == Bgrx::WHITE { slint::Rgba8Pixel::new(0, 0, 0, 0) } else { slint::Rgba8Pixel::new(p.r, p.g, p.b, 255) };
    }
    buf
}

// --- The + menu, start-up ----------------------------------------------------

/// New notebook: pick its page style first (the template picker, an overlay
/// of this app's UI), then `new-notebook` makes and opens it.
fn make(ui: &AppWindow, _kind: &str, folder: &str) {
    let g = NotebookUi::get(ui);
    g.set_picker_folder(folder.into());
    g.set_picker_open(true);
}

fn start(ui: &AppWindow, library: &Rc<LibraryUi>) -> Box<dyn App> {
    let g = NotebookUi::get(ui);
    let requests: Rc<RefCell<Requests>> = Rc::default();
    let q = requests.clone();
    g.on_layer_op(move |op, i| {
        let op = match op.as_str() {
            "add" => LayerOp::Add,
            "delete" => LayerOp::Delete,
            "up" => LayerOp::Move(1),
            "down" => LayerOp::Move(-1),
            "pick" => LayerOp::Pick(i.max(0) as usize),
            "toggle" => LayerOp::ToggleVisible(i.max(0) as usize),
            "all" => LayerOp::ShowAll(i != 0),
            _ => return,
        };
        q.borrow_mut().layers.push(op);
    });
    let q = requests.clone();
    g.on_turn(move |d| q.borrow_mut().reader.push(ReaderOp::Turn(d)));
    let q = requests.clone();
    g.on_go_to(move |p| q.borrow_mut().reader.push(ReaderOp::GoTo(p.max(0) as usize)));
    let q = requests.clone();
    g.on_font_step(move |d| q.borrow_mut().reader.push(ReaderOp::FontStep(d)));

    g.set_reader_progress(library.library().setting(PROGRESS_SETTING).as_deref() != Some("0"));
    let lib = library.clone();
    g.on_reader_progress_changed(move |on| {
        if let Err(e) = lib.library().set_setting(PROGRESS_SETTING, if on { "1" } else { "0" }) {
            eprintln!("nib-tablet: could not save settings: {e}");
        }
    });

    let hand = Rc::new(Cell::new(script::Hand::from_id(&library.library().setting(HAND_SETTING).unwrap_or_default())));
    let rows: Vec<HandRow> =
        script::Hand::ALL.iter().map(|&h| HandRow { name: h.name().into(), sample: slint::Image::from_rgba8(hand_sample(h)) }).collect();
    g.set_hands(slint::ModelRc::new(slint::VecModel::from(rows)));
    g.set_hand(script::Hand::ALL.iter().position(|&h| h == hand.get()).unwrap_or(0) as i32);
    let (weak, lib, h) = (ui.as_weak(), library.clone(), hand.clone());
    g.on_hand_picked(move |i| {
        let Some(&picked) = script::Hand::ALL.get(i.max(0) as usize) else { return };
        h.set(picked);
        if let Some(ui) = weak.upgrade() {
            NotebookUi::get(&ui).set_hand(i);
        }
        if let Err(e) = lib.library().set_setting(HAND_SETTING, picked.id()) {
            eprintln!("nib-tablet: could not save settings: {e}");
        }
    });

    let (weak, lib) = (ui.as_weak(), library.clone());
    g.on_new_notebook(move |folder, template| {
        let Some(ui) = weak.upgrade() else { return };
        match lib.library().create_notebook(&folder, Template::from_id(&template)) {
            Ok(path) => {
                lib.refresh(&ui);
                lib.launch(&ui, APP.id, Launch::File(path));
            }
            Err(e) => eprintln!("nib-tablet: could not create a notebook in {folder:?}: {e}"),
        }
    });
    Box::new(run::NotebookApp::new(requests, hand))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ink::Pt;

    #[test]
    fn scales_strokes_into_the_preview() {
        let red = Bgrx::new(200, 0, 0);
        // A horizontal line across the middle of a 1200 px wide canvas.
        let pts = (0..=12).map(|i| Pt { x: i as f32 * 100.0, y: 600.0, r: 4.0 }).collect();
        let buf = sheet(&[StrokeData { color: red, pts, layer: 0, highlight: false, halo: false }], 1200.0);
        assert_eq!((buf.width(), buf.height()), SIZE);
        let at = |x: u32, y: u32| buf.as_slice()[(y * SIZE.0 + x) as usize];
        assert_eq!(at(120, 120).a, 255, "line lands at 600 * 0.2 = 120");
        assert_eq!(at(120, 40).a, 0, "paper is transparent");
    }

    #[test]
    fn ink_left_of_the_origin_is_shifted_into_view() {
        let red = Bgrx::new(200, 0, 0);
        let pts = (0..=6).map(|i| Pt { x: -600.0 + i as f32 * 100.0, y: -100.0, r: 4.0 }).collect();
        let buf = sheet(&[StrokeData { color: red, pts, layer: 0, highlight: false, halo: false }], 1200.0);
        let at = |x: u32, y: u32| buf.as_slice()[(y * SIZE.0 + x) as usize];
        assert_eq!(at(60, 1).a, 255, "the stroke now starts at the top-left");
    }

    #[test]
    fn documents_are_told_apart_by_type() {
        assert!(is_document("Work/Manual.PDF") && is_document("b.epub"));
        assert!(!is_document("Notes.ink") && !is_document("x.txt"));
    }
}
