//! The file explorer's Rust side: fills the Slint file lists from the library
//! on disk and turns "open this notebook" taps into requests for the event
//! loop, which owns the ink.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use slint::{ComponentHandle as _, Global as _, ModelRc, VecModel};

use crate::app::{AppWindow, FileEntry, FileType, Page, Shell};
use crate::clock;
use crate::filetypes;
use crate::platform::SCALE_FACTOR;
use crate::store::{self, Item, Kind, Library, Notebook, Template};
use crate::thumb;

/// How many notebooks the Recent view shows.
const RECENT: usize = 30;

/// What the files page is showing.
#[derive(Debug, Clone, PartialEq)]
enum View {
    Folder(String),
    Recent,
    /// A view that has no backing data yet (Starred, tags, Trash).
    Empty,
}

pub struct LibraryUi {
    lib: Library,
    view: RefCell<View>,
    open_request: RefCell<Option<String>>,
}

impl LibraryUi {
    /// The notebook the user asked to open, once.
    pub fn take_open_request(&self) -> Option<String> {
        self.open_request.borrow_mut().take()
    }

    /// The library itself (document notes live there too).
    pub fn library(&self) -> &Library {
        &self.lib
    }

    pub fn load(&self, path: &str) -> Notebook {
        self.lib.load(path).unwrap_or_else(|e| {
            eprintln!("nib-tablet: could not read {path}: {e}");
            Notebook::default()
        })
    }

    pub fn save(&self, path: &str, notebook: &Notebook) {
        if let Err(e) = self.lib.save(path, notebook) {
            eprintln!("nib-tablet: could not save {path}: {e}");
        }
    }

    /// Re-read the home and files lists (after a save, or on navigation).
    pub fn refresh(&self, ui: &AppWindow) {
        let canvas_width = ui.get_canvas_width() * SCALE_FACTOR;
        let entries = |items: Vec<Item>| -> ModelRc<FileEntry> {
            let lib = &self.lib;
            ModelRc::new(VecModel::from(items.iter().map(|i| entry(lib, i, canvas_width)).collect::<Vec<_>>()))
        };
        let shell = Shell::get(ui);
        shell.set_home_files(entries(self.lib.list("").unwrap_or_default()));
        let files = match &*self.view.borrow() {
            View::Folder(path) => self.lib.list(path).unwrap_or_default(),
            View::Recent => self.lib.recent(RECENT),
            View::Empty => Vec::new(),
        };
        shell.set_files(entries(files));
        ui.set_home_summary(summary(&self.lib.recent(usize::MAX)).into());
    }

    fn show_folder(&self, ui: &AppWindow, path: &str) {
        let title = path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("My files");
        ui.set_files_title(title.into());
        ui.set_files_path(path.into());
        *self.view.borrow_mut() = View::Folder(path.to_owned());
        self.refresh(ui);
    }
}

/// One list entry. Notebooks are read for their thumbnail. The detail line
/// is when the file last changed and the app that opens it.
fn entry(lib: &Library, item: &Item, canvas_width: f32) -> FileEntry {
    let (icon, badge, app, mode) = match (item.kind, filetypes::lookup(&item.ext)) {
        (Kind::Folder, _) => ("folder", "", "", ""),
        (Kind::Notebook, _) | (Kind::Document, None) => {
            let t = filetypes::NOTEBOOK;
            (t.icon, "", t.app, t.mode)
        }
        (Kind::Document, Some(t)) => (t.icon, t.label, t.app, t.mode),
    };
    let (detail, thumb) = match item.kind {
        Kind::Folder => (plural(item.size, "item"), Default::default()),
        Kind::Notebook => {
            let nb = lib.load(&item.path).unwrap_or_default();
            (detail(item, app), thumb::render(&nb.visible_strokes(), canvas_width))
        }
        Kind::Document => (detail(item, app), Default::default()),
    };
    FileEntry {
        name: item.name.as_str().into(),
        path: item.path.as_str().into(),
        kind: item.kind.as_str().into(),
        detail: detail.into(),
        starred: false,
        thumb,
        icon: icon.into(),
        badge: badge.into(),
        app: app.into(),
        app_name: filetypes::app_name(app).into(),
        mode: mode.into(),
    }
}

/// "Edited today 10:16 · Notebook".
fn detail(item: &Item, app: &str) -> String {
    format!("Edited {} · {}", clock::describe(item.modified), filetypes::app_name(app))
}

fn plural(n: u64, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// The home page's line under the date.
fn summary(notebooks: &[Item]) -> String {
    let day_ago = SystemTime::now() - Duration::from_secs(24 * 3600);
    let recent = notebooks.iter().filter(|n| n.modified >= day_ago).count();
    match (notebooks.len(), recent) {
        (0, _) => "No notebooks yet".into(),
        (n, 0) => plural(n as u64, "notebook"),
        (n, r) => format!("{} · {r} edited in the last day", plural(n as u64, "notebook")),
    }
}

/// Hook up the library callbacks and fill the lists.
pub fn attach(ui: &AppWindow, lib: Library) -> Rc<LibraryUi> {
    let me = Rc::new(LibraryUi { lib, view: RefCell::new(View::Folder(String::new())), open_request: RefCell::new(None) });
    me.refresh(ui);
    let types: Vec<FileType> = filetypes::FILE_TYPES
        .iter()
        .map(|t| FileType {
            ext: t.ext.into(),
            label: t.label.into(),
            icon: t.icon.into(),
            app_name: filetypes::app_name(t.app).into(),
            mode: t.mode.into(),
        })
        .collect();
    Shell::get(ui).set_file_types(ModelRc::new(VecModel::from(types)));

    let (weak, this) = (ui.as_weak(), me.clone());
    ui.on_show_folder(move |path| {
        if let Some(ui) = weak.upgrade() {
            this.show_folder(&ui, &path);
        }
    });

    let (weak, this) = (ui.as_weak(), me.clone());
    ui.on_folder_up(move || {
        let Some(ui) = weak.upgrade() else { return };
        let up = match &*this.view.borrow() {
            View::Folder(path) => store::parent(path).to_owned(),
            _ => String::new(),
        };
        this.show_folder(&ui, &up);
    });

    let (weak, this) = (ui.as_weak(), me.clone());
    ui.on_show_view(move |id, name| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_files_title(name);
        ui.set_files_path("".into());
        *this.view.borrow_mut() = if id == "recent" { View::Recent } else { View::Empty };
        this.refresh(&ui);
    });

    let this = me.clone();
    ui.on_open_notebook(move |path, _title| {
        *this.open_request.borrow_mut() = Some(path.into());
    });

    let (weak, this) = (ui.as_weak(), me.clone());
    ui.on_new_notebook(move |folder, template| {
        let Some(ui) = weak.upgrade() else { return };
        match this.lib.create_notebook(&folder, Template::from_id(&template)) {
            Ok(path) => {
                let name = path.rsplit('/').next().unwrap_or(&path).trim_end_matches(".ink").to_owned();
                ui.set_notebook_title(name.into());
                ui.set_sidebar_open(false);
                ui.set_page(Page::Notebook);
                *this.open_request.borrow_mut() = Some(path);
                this.refresh(&ui);
            }
            Err(e) => eprintln!("nib-tablet: could not create a notebook in {folder:?}: {e}"),
        }
    });
    me
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_text() {
        assert_eq!(summary(&[]), "No notebooks yet");
        let item = |age: u64| Item {
            name: "n".into(),
            path: "n.ink".into(),
            kind: Kind::Notebook,
            ext: "ink".into(),
            modified: SystemTime::now() - Duration::from_secs(age),
            size: 0,
        };
        assert_eq!(summary(&[item(90_000)]), "1 notebook");
        assert_eq!(summary(&[item(60), item(90_000)]), "2 notebooks · 1 edited in the last day");
    }
}
