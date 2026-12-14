//! The file explorer's Rust side: fills the Slint file lists from the library
//! on disk (each file's card from the app that opens it: `apps/`), runs file
//! management (new folder, select, rename, move, Trash; the disk side is
//! manage.rs), and launches apps: a file or launcher tile tapped shows the
//! app's page and leaves a request for the event loop, which runs the app.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use slint::{ComponentHandle as _, Global as _, Model as _, ModelRc, SharedString, VecModel};

use crate::app::{AppWindow, Entry, FileEntry, FileType, MenuItem, Page, Shell};
use crate::apps::{self, Launch, PreviewCx};
use crate::clock;
use crate::platform::SCALE_FACTOR;
use crate::previews::{self, Preview, Previews};
use crate::store::{self, Item, Kind, Library};

/// How many files the Recent view shows.
const RECENT: usize = 30;
const SORT_SETTING: &str = "files.sort";

/// What the files page is showing.
#[derive(Debug, Clone, PartialEq)]
enum View {
    Folder(String),
    Recent,
    Trash,
    /// A view that has no backing data yet (Starred, tags).
    Empty,
}

impl View {
    fn id(&self) -> &'static str {
        match self {
            View::Folder(_) => "folder",
            View::Recent => "recent",
            View::Trash => "trash",
            View::Empty => "empty",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Sort {
    Name,
    /// Most recently edited first.
    Edited,
}

/// What the name dialog's text is for.
#[derive(Debug, Clone, PartialEq)]
enum NameFor {
    /// A new folder in this one.
    Folder(String),
    /// The item at this path.
    Rename(String),
}

pub struct LibraryUi {
    lib: Library,
    view: RefCell<View>,
    sort: Cell<Sort>,
    /// The app to run and what it opens, for the event loop.
    launch: RefCell<Option<(String, Launch)>>,
    /// Paths picked on the files page.
    selected: RefCell<BTreeSet<String>>,
    name_for: RefCell<Option<NameFor>>,
    /// (from, to) for each item renamed or moved (`to` is `None` when
    /// trashed), for the event loop: the open notebook may be one of them.
    moves: RefCell<Vec<(String, Option<String>)>>,
    thumbs: RefCell<Previews>,
    /// Collects slow previews as they finish.
    thumb_timer: slint::Timer,
}

impl LibraryUi {
    /// Show app `app`'s page and ask the event loop to have it open
    /// `launch`. An id no app has (a launcher tile for an app not written
    /// yet) shows the placeholder page.
    pub fn launch(&self, ui: &AppWindow, app: &str, launch: Launch) {
        ui.set_sidebar_open(false);
        ui.set_quick_open(false);
        if apps::by_id(app).is_none() {
            ui.set_app_title(app.into());
            ui.set_app_icon("square".into());
            ui.set_app_detail("".into());
            ui.set_page(Page::Placeholder);
            return;
        }
        ui.set_app(app.into());
        ui.set_page(Page::App);
        *self.launch.borrow_mut() = Some((app.to_owned(), launch));
    }

    /// The app to run and what it opens, once.
    pub fn take_launch(&self) -> Option<(String, Launch)> {
        self.launch.borrow_mut().take()
    }

    /// Items renamed, moved (`Some(new path)`) or trashed (`None`) since the
    /// last call.
    pub fn take_moves(&self) -> Vec<(String, Option<String>)> {
        std::mem::take(&mut self.moves.borrow_mut())
    }

    /// The library itself.
    pub fn library(&self) -> &Library {
        &self.lib
    }

    /// Re-read the home and files lists (after a save, or on navigation).
    pub fn refresh(&self, ui: &AppWindow) {
        let canvas_width = ui.get_canvas_width() * SCALE_FACTOR;
        let shell = Shell::get(ui);
        let view = self.view.borrow().clone();
        let mut home = self.lib.list("").unwrap_or_default();
        sort(&mut home, self.sort.get());
        let files = match &view {
            View::Folder(path) => {
                let mut items = self.lib.list(path).unwrap_or_default();
                sort(&mut items, self.sort.get());
                items
            }
            View::Recent => self.lib.recent(RECENT),
            View::Trash => self.lib.trash_list(),
            View::Empty => Vec::new(),
        };
        // Picks that are gone (trashed elsewhere, renamed) are dropped.
        self.selected.borrow_mut().retain(|p| files.iter().any(|i| i.path == *p));
        let selected = self.selected.borrow();
        let thumbs = &mut *self.thumbs.borrow_mut();
        let lib = &self.lib;
        let mut entries = |items: &[Item], trash: bool| -> Vec<FileEntry> {
            let rows = items.iter().map(|i| {
                let mut e = entry(lib, thumbs, i, canvas_width);
                e.selected = selected.contains(&i.path);
                if trash {
                    let from = lib.trashed_from(&i.path).map(|o| store::parent(&o).to_owned()).unwrap_or_default();
                    let from = if from.is_empty() { "My files".to_owned() } else { from };
                    e.detail = format!("From {from} · deleted {}", clock::describe(i.modified)).into();
                }
                e
            });
            rows.collect::<Vec<_>>()
        };
        // Only the rows that changed: a list given a new model repaints whole.
        if let Some(m) = refill(shell.get_home_files(), entries(&home, false)) {
            shell.set_home_files(m);
        }
        if let Some(m) = refill(shell.get_files(), entries(&files, view == View::Trash)) {
            shell.set_files(m);
        }
        shell.set_view(view.id().into());
        shell.set_selected_count(selected.len() as i32);
        ui.set_home_summary(summary(&self.lib.recent(usize::MAX)).into());
        thumbs.send();
    }

    /// Put finished slow previews on their cards, in place: only those
    /// cards repaint (refilling the lists would repaint them whole).
    fn poll_thumbs(&self, ui: &AppWindow) {
        let changed = self.thumbs.borrow_mut().poll();
        if changed.is_empty() {
            return;
        }
        let shell = Shell::get(ui);
        let thumbs = self.thumbs.borrow();
        for model in [shell.get_home_files(), shell.get_files()] {
            for i in 0..model.row_count() {
                let Some(mut row) = model.row_data(i) else { continue };
                if changed.iter().any(|p| row.path == p.as_str())
                    && let Some(image) = thumbs.cached(&row.path)
                {
                    row.thumb = image;
                    model.set_row_data(i, row);
                }
            }
        }
    }

    /// Wait for every slow preview asked for, then refill the lists (tests).
    #[cfg(test)]
    pub fn finish_thumbs(&self, ui: &AppWindow) {
        if self.thumbs.borrow_mut().wait(Duration::from_secs(20)) {
            self.refresh(ui);
        }
    }

    fn show_folder(&self, ui: &AppWindow, path: &str) {
        let title = path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("My files");
        ui.set_files_title(title.into());
        ui.set_files_path(path.into());
        *self.view.borrow_mut() = View::Folder(path.to_owned());
        self.end_select(ui);
        self.refresh(ui);
    }

    /// The folder the files page shows ("" for the root and the views).
    fn folder(&self) -> String {
        match &*self.view.borrow() {
            View::Folder(path) => path.clone(),
            _ => String::new(),
        }
    }

    // --- Selection -------------------------------------------------------

    /// Mark the rows of the files list as picked or not, in place (no
    /// re-read, so thumbnails aren't redrawn).
    fn show_picks(&self, ui: &AppWindow) {
        let shell = Shell::get(ui);
        let selected = self.selected.borrow();
        let files = shell.get_files();
        for i in 0..files.row_count() {
            let Some(mut row) = files.row_data(i) else { continue };
            let on = selected.contains(row.path.as_str());
            if row.selected != on {
                row.selected = on;
                files.set_row_data(i, row);
            }
        }
        shell.set_selected_count(selected.len() as i32);
    }

    fn toggle_select(&self, ui: &AppWindow, path: &str) {
        {
            let mut selected = self.selected.borrow_mut();
            if !selected.remove(path) {
                selected.insert(path.to_owned());
            }
        }
        self.show_picks(ui);
    }

    fn select_all(&self, ui: &AppWindow) {
        let files = Shell::get(ui).get_files();
        self.selected.borrow_mut().extend(files.iter().map(|f| f.path.to_string()));
        self.show_picks(ui);
    }

    fn end_select(&self, ui: &AppWindow) {
        self.selected.borrow_mut().clear();
        Shell::get(ui).set_selecting(false);
        self.show_picks(ui);
    }

    fn picks(&self) -> Vec<String> {
        self.selected.borrow().iter().cloned().collect()
    }

    /// Run `op` on each pick; picks that fail stay picked and the first
    /// error is shown. Returns whether all went through.
    fn each_pick(&self, ui: &AppWindow, op: impl Fn(&str) -> std::io::Result<Option<Option<String>>>) -> bool {
        let mut failed = Vec::new();
        let mut first_error = None;
        for path in self.picks() {
            match op(&path) {
                Ok(moved) => {
                    if let Some(to) = moved {
                        self.moves.borrow_mut().push((path, to));
                    }
                }
                Err(e) => {
                    eprintln!("nib-tablet: {path}: {e}");
                    first_error.get_or_insert(e.to_string());
                    failed.push(path);
                }
            }
        }
        let ok = failed.is_empty();
        *self.selected.borrow_mut() = failed.into_iter().collect();
        Shell::get(ui).set_notice(first_error.unwrap_or_default().into());
        if ok {
            Shell::get(ui).set_selecting(false);
        }
        self.refresh(ui);
        ok
    }

    // --- Name dialog -----------------------------------------------------

    fn ask_name(&self, ui: &AppWindow, name_for: NameFor, text: &str) {
        let shell = Shell::get(ui);
        shell.set_name_mode(if matches!(name_for, NameFor::Folder(_)) { "folder" } else { "rename" }.into());
        shell.set_name_text(text.into());
        shell.set_name_error("".into());
        *self.name_for.borrow_mut() = Some(name_for);
    }

    fn ask_rename(&self, ui: &AppWindow) {
        let [path] = &self.picks()[..] else { return };
        // The shown name: folders whole, files without their extension.
        let file = path.rsplit('/').next().unwrap_or(path);
        let is_dir = self.lib.resolve(path).is_ok_and(|p| p.is_dir());
        let name = if is_dir { file } else { file.rsplit_once('.').map_or(file, |(stem, _)| stem) };
        self.ask_name(ui, NameFor::Rename(path.clone()), name);
    }

    fn name_done(&self, ui: &AppWindow) {
        let shell = Shell::get(ui);
        let text = shell.get_name_text();
        let Some(name_for) = self.name_for.borrow().clone() else { return };
        let done = match &name_for {
            NameFor::Folder(folder) => self.lib.create_folder(folder, &text).map(drop),
            NameFor::Rename(path) => self.lib.rename(path, &text).map(|to| {
                self.moves.borrow_mut().push((path.clone(), Some(to)));
            }),
        };
        match done {
            Ok(()) => {
                shell.set_name_mode("".into());
                *self.name_for.borrow_mut() = None;
                if matches!(name_for, NameFor::Rename(_)) {
                    self.selected.borrow_mut().clear();
                    shell.set_selecting(false);
                }
                self.refresh(ui);
            }
            Err(e) => shell.set_name_error(e.to_string().into()),
        }
    }

    // --- Move picker -----------------------------------------------------

    /// Show the folders in `folder` (not the ones being moved).
    fn move_browse(&self, ui: &AppWindow, folder: &str) {
        let shell = Shell::get(ui);
        let picks = self.selected.borrow();
        let canvas_width = ui.get_canvas_width() * SCALE_FACTOR;
        let thumbs = &mut *self.thumbs.borrow_mut();
        let rows: Vec<FileEntry> = self
            .lib
            .folders(folder)
            .iter()
            .filter(|i| !picks.contains(&i.path))
            .map(|i| entry(&self.lib, thumbs, i, canvas_width))
            .collect();
        shell.set_move_folders(ModelRc::new(VecModel::from(rows)));
        shell.set_move_path(folder.into());
        shell.set_move_error("".into());
    }

    fn move_here(&self, ui: &AppWindow) {
        let shell = Shell::get(ui);
        let folder = shell.get_move_path().to_string();
        if self.each_pick(ui, |p| self.lib.move_to(p, &folder).map(|to| (to != p).then_some(Some(to)))) {
            shell.set_move_open(false);
        } else {
            shell.set_move_error(shell.get_notice());
            shell.set_notice("".into());
        }
    }
}

/// Folders first, then by `by`.
fn sort(items: &mut [Item], by: Sort) {
    items.sort_by(|a, b| {
        let folders = (a.kind != Kind::Folder).cmp(&(b.kind != Kind::Folder));
        folders.then_with(|| match by {
            Sort::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            Sort::Edited => b.modified.cmp(&a.modified),
        })
    });
}

/// One list entry: a folder, or a file with the card, preview and detail
/// line its app gives it ("Edited today 10:16 · Notebook").
fn entry(lib: &Library, previews: &mut Previews, item: &Item, canvas_width: f32) -> FileEntry {
    let blank = FileEntry {
        name: item.name.as_str().into(),
        path: item.path.as_str().into(),
        kind: item.kind.as_str().into(),
        ..Default::default()
    };
    let Some((app, ty)) = apps::file_type(&item.ext).filter(|_| item.kind == Kind::File) else {
        return FileEntry { detail: plural(item.size, "item").into(), icon: "folder".into(), ..blank };
    };
    let thumb = match (app.preview)(&PreviewCx { lib, canvas_width }, item) {
        Preview::None => Default::default(),
        Preview::Now(buffer) => previews::now(buffer),
        Preview::Later { key, render } => previews.get(&item.path, key, render),
        Preview::Kept { key, render } => previews.kept(&item.path, key, || render(lib)),
    };
    FileEntry {
        detail: format!("Edited {} · {}", clock::describe(item.modified), app.name).into(),
        thumb,
        card: ty.card.as_str().into(),
        icon: ty.icon.into(),
        badge: if ty.badge { ty.label } else { "" }.into(),
        app: app.id.into(),
        app_name: app.name.into(),
        mode: ty.mode.into(),
        ..blank
    }
}

/// Put `rows` in `model` where they differ, if it holds as many: then
/// only those rows repaint. Otherwise, a new model to set.
fn refill(model: ModelRc<FileEntry>, rows: Vec<FileEntry>) -> Option<ModelRc<FileEntry>> {
    if let Some(vec) = model.as_any().downcast_ref::<VecModel<FileEntry>>()
        && vec.row_count() == rows.len()
    {
        for (i, row) in rows.into_iter().enumerate() {
            if vec.row_data(i).as_ref() != Some(&row) {
                vec.set_row_data(i, row);
            }
        }
        return None;
    }
    Some(ModelRc::new(VecModel::from(rows)))
}

fn plural(n: u64, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// The home page's line under the date.
fn summary(files: &[Item]) -> String {
    let day_ago = SystemTime::now() - Duration::from_secs(24 * 3600);
    let recent = files.iter().filter(|n| n.modified >= day_ago).count();
    match (files.len(), recent) {
        (0, _) => "No files yet".into(),
        (n, 0) => plural(n as u64, "file"),
        (n, r) => format!("{} · {r} edited in the last day", plural(n as u64, "file")),
    }
}

/// A callback body with the window and the library UI, if the window is
/// still there.
fn bind<A>(ui: &AppWindow, me: &Rc<LibraryUi>, f: impl Fn(&LibraryUi, &AppWindow, A) + 'static) -> impl Fn(A) + 'static {
    let (weak, me) = (ui.as_weak(), me.clone());
    move |a| {
        if let Some(ui) = weak.upgrade() {
            f(&me, &ui, a);
        }
    }
}

/// Hook up the library callbacks and fill the lists.
pub fn attach(ui: &AppWindow, lib: Library) -> Rc<LibraryUi> {
    let sort = if lib.setting(SORT_SETTING).as_deref() == Some("edited") { Sort::Edited } else { Sort::Name };
    let me = Rc::new(LibraryUi {
        lib,
        view: RefCell::new(View::Folder(String::new())),
        sort: Cell::new(sort),
        launch: RefCell::new(None),
        selected: RefCell::default(),
        name_for: RefCell::new(None),
        moves: RefCell::default(),
        thumbs: RefCell::default(),
        thumb_timer: slint::Timer::default(),
    });
    let shell = Shell::get(ui);
    shell.set_sort_by(if sort == Sort::Edited { "edited" } else { "name" }.into());
    me.refresh(ui);
    let (weak, this) = (ui.as_weak(), Rc::downgrade(&me));
    me.thumb_timer.start(slint::TimerMode::Repeated, Duration::from_millis(400), move || {
        if let (Some(ui), Some(this)) = (weak.upgrade(), this.upgrade()) {
            this.poll_thumbs(&ui);
        }
    });
    // What the apps open (Settings > File types) and make (the + menu,
    // after the library's own Folder).
    let types: Vec<FileType> = apps::APPS
        .iter()
        .flat_map(|a| {
            a.file_types.iter().map(|t| FileType {
                ext: t.ext.into(),
                label: t.label.into(),
                icon: t.icon.into(),
                app_name: a.name.into(),
                mode: t.mode.into(),
            })
        })
        .collect();
    shell.set_file_types(ModelRc::new(VecModel::from(types)));
    shell.set_apps(ModelRc::new(VecModel::from(launcher())));
    let folder = MenuItem { id: "folder".into(), label: "Folder".into(), icon: "folder-plus".into(), checked: false };
    let kinds = apps::APPS
        .iter()
        .flat_map(|a| a.new_kinds.iter())
        .map(|k| MenuItem { id: k.id.into(), label: k.label.into(), icon: k.icon.into(), checked: false });
    shell.set_new_kinds(ModelRc::new(VecModel::from(std::iter::once(folder).chain(kinds).collect::<Vec<_>>())));

    ui.on_show_folder(bind(ui, &me, |me, ui, path: SharedString| me.show_folder(ui, &path)));
    let up = bind(ui, &me, |me, ui, ()| {
        let up = store::parent(&me.folder()).to_owned();
        me.show_folder(ui, &up);
    });
    ui.on_folder_up(move || up(()));
    let show_view = bind(ui, &me, |me, ui, (id, name): (SharedString, SharedString)| {
        ui.set_files_title(name);
        ui.set_files_path("".into());
        *me.view.borrow_mut() = match id.as_str() {
            "recent" => View::Recent,
            "trash" => View::Trash,
            _ => View::Empty,
        };
        me.end_select(ui);
        me.refresh(ui);
    });
    ui.on_show_view(move |id, name| show_view((id, name)));

    // Launching: a file opens in the app its type belongs to; a launcher
    // tile or pin starts its app with the entry's name.
    let launch = bind(ui, &me, |me, ui, (app, path): (SharedString, SharedString)| me.launch(ui, &app, Launch::File(path.into())));
    ui.on_launch_file(move |app, path| launch((app, path)));
    ui.on_launch_app(bind(ui, &me, |me, ui, e: Entry| {
        me.launch(ui, &e.id, Launch::Entry(e.name.to_string()));
        if apps::by_id(&e.id).is_none() {
            ui.set_app_title(e.name);
            ui.set_app_icon(e.icon);
        }
    }));
    // The + menu: each app makes its own kinds.
    let make = bind(ui, &me, |_, ui, (kind, folder): (SharedString, SharedString)| {
        if let Some(app) = apps::maker(&kind) {
            (app.make)(ui, &kind, &folder);
        }
    });
    shell.on_make(move |kind, folder| make((kind, folder)));

    // File management.
    shell.on_set_sort(bind(ui, &me, |me, ui, by: SharedString| {
        let sort = if by == "edited" { Sort::Edited } else { Sort::Name };
        me.sort.set(sort);
        Shell::get(ui).set_sort_by(by.clone());
        if let Err(e) = me.lib.set_setting(SORT_SETTING, &by) {
            eprintln!("nib-tablet: could not save settings: {e}");
        }
        me.refresh(ui);
    }));
    shell.on_toggle_select(bind(ui, &me, |me, ui, path: SharedString| me.toggle_select(ui, &path)));
    let f = bind(ui, &me, |me, ui, ()| me.select_all(ui));
    shell.on_select_all(move || f(()));
    let f = bind(ui, &me, |me, ui, ()| me.end_select(ui));
    shell.on_end_select(move || f(()));
    let f = bind(ui, &me, |me, ui, ()| {
        me.each_pick(ui, |p| me.lib.trash(p).map(|()| Some(None)));
    });
    shell.on_trash_selected(move || f(()));
    let f = bind(ui, &me, |me, ui, ()| {
        me.each_pick(ui, |p| me.lib.restore(p).map(|_| None));
    });
    shell.on_restore_selected(move || f(()));
    let f = bind(ui, &me, |me, ui, ()| {
        me.each_pick(ui, |p| me.lib.delete_forever(p).map(|()| None));
    });
    shell.on_delete_selected(move || f(()));
    let f = bind(ui, &me, |me, ui, ()| {
        let result = me.lib.empty_trash();
        Shell::get(ui).set_notice(result.err().map(|e| e.to_string()).unwrap_or_default().into());
        me.end_select(ui);
        me.refresh(ui);
    });
    shell.on_empty_trash(move || f(()));

    shell.on_ask_folder_name(bind(ui, &me, |me, ui, folder: SharedString| me.ask_name(ui, NameFor::Folder(folder.into()), "")));
    let f = bind(ui, &me, |me, ui, ()| me.ask_rename(ui));
    shell.on_ask_rename(move || f(()));
    shell.on_name_key(bind(ui, &me, |_, ui, key: SharedString| {
        let shell = Shell::get(ui);
        let mut text = shell.get_name_text().to_string();
        if key == "back" {
            text.pop();
        } else {
            text.push_str(&key);
        }
        shell.set_name_text(text.into());
        shell.set_name_error("".into());
    }));
    let f = bind(ui, &me, |me, ui, ()| me.name_done(ui));
    shell.on_name_done(move || f(()));

    let f = bind(ui, &me, |me, ui, ()| {
        me.move_browse(ui, &me.folder());
        Shell::get(ui).set_move_open(true);
    });
    shell.on_ask_move(move || f(()));
    shell.on_move_browse(bind(ui, &me, |me, ui, path: SharedString| {
        let to = if path == ".." { store::parent(&Shell::get(ui).get_move_path()).to_owned() } else { path.into() };
        me.move_browse(ui, &to);
    }));
    let f = bind(ui, &me, |me, ui, ()| me.move_here(ui));
    shell.on_move_here(move || f(()));
    me
}

/// Home's app row: every app that exists (`apps::APPS`), then the shell's
/// own pages that are apps to the user (Files, Settings).
fn launcher() -> Vec<Entry> {
    let app = |a: &apps::AppDef| Entry { id: a.id.into(), name: a.name.into(), icon: a.icon.into(), kind: "app".into() };
    let page = |id: &str, name: &str, icon: &str| Entry { id: id.into(), name: name.into(), icon: icon.into(), kind: "page".into() };
    apps::APPS
        .iter()
        .map(|a| app(a))
        .chain([page("files", "Files", "folder"), page("settings", "Settings", "settings")])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_text() {
        assert_eq!(summary(&[]), "No files yet");
        let item = |age: u64| Item {
            name: "n".into(),
            path: "n.ink".into(),
            kind: Kind::File,
            ext: "ink".into(),
            modified: SystemTime::now() - Duration::from_secs(age),
            size: 0,
        };
        assert_eq!(summary(&[item(90_000)]), "1 file");
        assert_eq!(summary(&[item(60), item(90_000)]), "2 files · 1 edited in the last day");
    }

    #[test]
    fn folders_come_first_in_either_order() {
        let item = |name: &str, kind: Kind, age: u64| Item {
            name: name.into(),
            path: name.into(),
            kind,
            ext: String::new(),
            modified: SystemTime::now() - Duration::from_secs(age),
            size: 0,
        };
        let mut items = vec![item("b", Kind::File, 10), item("Z", Kind::Folder, 99), item("a", Kind::File, 50)];
        sort(&mut items, Sort::Name);
        assert_eq!(items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["Z", "a", "b"]);
        sort(&mut items, Sort::Edited);
        assert_eq!(items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["Z", "b", "a"]);
    }

    #[test]
    fn the_app_row_lists_only_real_apps() {
        let row = launcher();
        let ids: Vec<_> = row.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["notebook", "map", "outline", "files", "settings"]);
        assert!(row.iter().filter(|e| e.kind == "app").all(|e| apps::by_id(&e.id).is_some()), "every app tile opens a real app");
    }
}
