//! Apps. Each one is a module of its own (`src/apps/<id>/`, its UI in
//! `ui/apps/<id>/`) that tells the shell what it opens and makes, renders the
//! previews of its files, and runs full screen behind the [`App`] trait. The
//! shell (library, file lists, event loop) reaches apps only through this
//! module and never names one.
//!
//! Adding an app:
//! 1. `src/apps/<id>/mod.rs`: a `pub static APP: AppDef` and a type that
//!    implements [`App`]; list it in [`APPS`].
//! 2. `ui/apps/<id>/`: a global with the app's state and callbacks (its Rust
//!    side reads and binds it) and its page. Place the page in `ui/app.slint`,
//!    shown while `app == "<id>"`, and any overlays it shows over the shell
//!    (dialogs started from the + menu).
//! 3. A launcher tile: an `Entry` with `kind: "app"` and its id in
//!    `ui/data.slint`.

use std::rc::Rc;

use crate::app::{AppWindow, LayerRow, UiHost};
use crate::calls::Cloud;
use crate::display::InputEvent;
use crate::drawing::{Drawing, LayerOp, Update};
use crate::ink::Layer;
use crate::geom::DirtyRect;
use crate::library_ui::LibraryUi;
use crate::pixel::Bgrx;
use crate::previews::Preview;
use crate::store::{Item, Library};
use crate::touch::Surface;

pub mod map;
pub mod notebook;
pub mod outline;

/// Every app, in the order its file types and + menu entries are listed.
pub static APPS: &[&AppDef] = &[&notebook::APP, &map::APP, &outline::APP];

/// One extension an app opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileType {
    /// Lower-case, without the dot.
    pub ext: &'static str,
    /// Short name for badges and lists ("PDF").
    pub label: &'static str,
    /// Icon for lists, and for cards without a preview.
    pub icon: &'static str,
    /// What the app does with it: `edit` or `read` (Settings > File types).
    pub mode: &'static str,
    /// How a file card shows the preview.
    pub card: Card,
    /// The card carries a badge with `label` (documents: "PDF").
    pub badge: bool,
}

/// How a file card shows its preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Card {
    /// Ruled paper with the preview on top (transparent where it is empty).
    Sheet,
    /// The preview fitted on white (a cover, a page); the icon until there is one.
    Page,
}

impl Card {
    /// The name the UI uses (`FileEntry.card`).
    pub fn as_str(self) -> &'static str {
        match self {
            Card::Sheet => "sheet",
            Card::Page => "page",
        }
    }
}

/// Something the + menu makes (the folder is the library's own).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewKind {
    pub id: &'static str,
    pub label: &'static str,
    pub icon: &'static str,
}

/// What a preview may look at.
pub struct PreviewCx<'a> {
    pub lib: &'a Library,
    /// The width of the app canvas, panel pixels (what a page is drawn at).
    pub canvas_width: f32,
}

/// An app, as the shell sees it before it runs.
pub struct AppDef {
    /// Its page in the UI (`AppWindow.app`) and its files' `FileEntry.app`.
    pub id: &'static str,
    pub name: &'static str,
    /// Its launcher tile's icon (`ui/icons.slint`).
    pub icon: &'static str,
    pub file_types: &'static [FileType],
    pub new_kinds: &'static [NewKind],
    /// The card preview of `item`, one of this app's files. Called whenever
    /// the lists are filled: anything slow goes in a [`Preview::Later`].
    pub preview: fn(&PreviewCx, &Item) -> Preview,
    /// One of `new_kinds` was picked in the + menu: make it in the library
    /// folder given (typically after asking something, in the app's UI).
    pub make: fn(ui: &AppWindow, kind: &str, folder: &str),
    /// Bind the app's UI callbacks and return it, ready to open files.
    pub start: fn(&AppWindow, &Rc<LibraryUi>) -> Box<dyn App>,
}

/// The app with `id` and its index in [`APPS`].
pub fn by_id(id: &str) -> Option<(usize, &'static AppDef)> {
    APPS.iter().copied().enumerate().find(|(_, a)| a.id == id)
}

/// The app that opens files with extension `ext` (any case), and the type.
pub fn file_type(ext: &str) -> Option<(&'static AppDef, &'static FileType)> {
    APPS.iter().find_map(|a| a.file_types.iter().find(|t| t.ext.eq_ignore_ascii_case(ext)).map(|t| (*a, t)))
}

/// The app that makes the + menu entry `kind`.
pub fn maker(kind: &str) -> Option<&'static AppDef> {
    APPS.iter().copied().find(|a| a.new_kinds.iter().any(|k| k.id == kind))
}

/// What an app is asked to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// A file of one of its types (library path).
    File(String),
    /// A launcher tile or pin (`Entry.name`), e.g. a named notebook.
    Entry(String),
}

/// What an app gets while it runs: the UI and library (`host`), the ink layer
/// (drawn over the UI, pen input straight to it; see drawing.rs) and the
/// panel it draws into, with the updates to push.
pub struct AppCx<'a> {
    pub host: &'a UiHost,
    pub ink: &'a mut Drawing,
    pub panel: &'a mut [Bgrx],
    pub stride: usize,
    pub updates: &'a mut Vec<Update>,
    pub(crate) turned: &'a mut Option<bool>,
    pub(crate) flash: &'a mut Option<(DirtyRect, DirtyRect)>,
}

impl<'a> AppCx<'a> {
    /// The window (borrowed from the host, not from `self`, so it can be held
    /// while the ink is changed).
    pub fn ui(&self) -> &'a AppWindow {
        &self.host.ui
    }

    pub fn library(&self) -> &'a Rc<LibraryUi> {
        &self.host.library
    }

    /// The nib server, as the signed-in tablet: [`Cloud::call`] and
    /// [`Cloud::stream`] (see `calls.rs`).
    #[allow(dead_code)]
    pub fn cloud(&self) -> &'a Rc<Cloud> {
        &self.host.cloud
    }

    /// The whole page changed under the finger (a page turn): end any drag
    /// in progress, and with `flash` clear ghosting with a full refresh.
    pub fn page_turned(&mut self, flash: bool) {
        *self.turned = Some(self.turned.unwrap_or(false) || flash);
    }

    /// The UI's next redraw inside `covers` (panel pixels) goes out as one
    /// flashing refresh of `area`, which clears the ghosting fast frames
    /// left there: what changed under them is `area`, so the rest of
    /// `covers` is the same on the glass and needs no refresh.
    pub fn flash(&mut self, area: DirtyRect, covers: DirtyRect) {
        let (a, c) = self.flash.unwrap_or_default();
        *self.flash = Some((a.union(area), c.union(covers)));
    }
}

/// The layer flyout's rows (`ui/apps/layers.slint`), top layer first.
pub fn layer_rows(layers: &[Layer]) -> slint::ModelRc<LayerRow> {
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
    Rc::new(slint::VecModel::from(rows)).into()
}

/// The layer flyout's `layer-op(op, index)` as an op on the ink's layers.
pub fn layer_op(op: &str, i: i32) -> Option<LayerOp> {
    Some(match op {
        "add" => LayerOp::Add,
        "delete" => LayerOp::Delete,
        "up" => LayerOp::Move(1),
        "down" => LayerOp::Move(-1),
        "pick" => LayerOp::Pick(i.max(0) as usize),
        "toggle" => LayerOp::ToggleVisible(i.max(0) as usize),
        "all" => LayerOp::ShowAll(i != 0),
        _ => return None,
    })
}

/// A running app. Calls come from the event loop; all have do-nothing
/// defaults but [`open`](App::open).
pub trait App {
    /// Open a file or a launcher entry. The app's page is already showing.
    fn open(&mut self, cx: &mut AppCx, launch: Launch);

    /// Once per loop turn while the app's page shows, before the frame is
    /// drawn: apply what the UI asked for since the last turn.
    fn frame(&mut self, _cx: &mut AppCx) {}

    /// Save what changed: when idle (`force` false, every turn the page
    /// shows) or now (`force`: the page was left, sleep, quit).
    fn save(&mut self, _cx: &mut AppCx, _force: bool) {}

    /// A file was renamed or moved (`Some(new path)`), or trashed (`None`):
    /// follow it if it is open.
    fn follow_move(&mut self, _from: &str, _to: Option<&str>) {}

    /// The library paths it has open and writes to (a file, its sidecar).
    /// While its page shows, sync leaves them alone.
    fn open_files(&self) -> Vec<String> {
        Vec::new()
    }

    /// Sync changed `path` on disk (from another device; its page isn't
    /// showing). If the app has it loaded, it reads it again next time.
    fn changed_on_disk(&mut self, _path: &str) {}

    /// Pen input while the page shows (pen down, move, up). True if the app
    /// used it. A pen down it doesn't use makes the pen a finger until it
    /// lifts, so it taps buttons and scrolls lists.
    fn pen(&mut self, _cx: &mut AppCx, _event: InputEvent) -> bool {
        false
    }

    /// What a finger landing at panel (`x`, `y`) touches: the UI (the
    /// default), the page to scroll, or nothing (a palm).
    fn surface(&self, _cx: &AppCx, _x: f32, _y: f32) -> Surface {
        Surface::Ui
    }

    /// A finger scrolled the page by (`dx`, `dy`) panel pixels. True if it
    /// moved (the drag then ends with a flashing refresh).
    fn scroll(&mut self, _cx: &mut AppCx, _dx: f32, _dy: f32) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups() {
        assert_eq!(file_type("PDF").map(|(a, t)| (a.id, t.mode)), Some(("notebook", "read")));
        assert_eq!(file_type("ink").map(|(a, t)| (a.id, t.card)), Some(("notebook", Card::Sheet)));
        assert!(file_type("txt").is_none());
        assert_eq!(maker("notebook").map(|a| a.id), Some("notebook"));
        assert!(by_id("calendar").is_none());
    }

    #[test]
    fn ids_and_extensions_are_unique() {
        let exts: Vec<_> = APPS.iter().flat_map(|a| a.file_types.iter().map(|t| t.ext)).collect();
        let kinds: Vec<_> = APPS.iter().flat_map(|a| a.new_kinds.iter().map(|k| k.id)).collect();
        for (i, e) in exts.iter().enumerate() {
            assert!(!exts[i + 1..].contains(e), "{e} registered twice");
        }
        assert!(!kinds.contains(&"folder"), "folder is the library's");
        assert!(APPS.iter().enumerate().all(|(i, a)| by_id(a.id).map(|(j, _)| j) == Some(i)), "ids are unique");
    }
}
