//! Settings > Storage: how full the disk holding the library is, and what of
//! nib's takes the room: each file type the apps open (`apps::file_type`),
//! the notes written on documents, and the Trash (emptied from here, through
//! the files page's confirm dialog).
//!
//! Counted when the pane opens (`StorageUi.check`): the library is a few
//! hundred files at most, so walking it is quick.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::rc::Rc;

use slint::{ComponentHandle as _, Global as _, ModelRc, VecModel};

use crate::app::{AppWindow, StorageRow, StorageUi};
use crate::apps;
use crate::library_ui::LibraryUi;
use crate::manage::TRASH;

/// What one kind of file takes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub files: u64,
    pub bytes: u64,
}

impl Usage {
    fn add(&mut self, bytes: u64) {
        self.files += 1;
        self.bytes += bytes;
    }
}

/// The library, counted.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// By the label of the file type the apps register ("Notebook", "PDF").
    pub types: BTreeMap<&'static str, (Usage, &'static str)>,
    /// Notes written on documents (`<file>.nib` beside them).
    pub notes: Usage,
    /// Anything else: nib's settings, the account, files no app opens.
    pub other: Usage,
    pub trash: Usage,
}

impl Tally {
    pub fn total(&self) -> u64 {
        self.types.values().map(|(u, _)| u.bytes).sum::<u64>() + self.notes.bytes + self.other.bytes + self.trash.bytes
    }
}

/// Count every file under the library's `root`.
pub fn tally(root: &Path) -> Tally {
    let mut tally = Tally::default();
    walk(root, false, &mut tally);
    tally
}

fn walk(dir: &Path, in_trash: bool, tally: &mut Tally) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        let path = entry.path();
        if meta.is_dir() {
            walk(&path, in_trash || entry.file_name() == TRASH, tally);
            continue;
        }
        let bytes = meta.len();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if in_trash {
            tally.trash.add(bytes);
        } else if ext == "nib" {
            tally.notes.add(bytes);
        } else if let Some((_, t)) = apps::file_type(&ext) {
            tally.types.entry(t.label).or_insert((Usage::default(), t.icon)).0.add(bytes);
        } else {
            tally.other.add(bytes);
        }
    }
}

/// Bytes as people read them: 0 B, 812 KB, 14.2 MB, 3.1 GB (powers of 1000).
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if value < 10.0 { format!("{value:.1} {}", UNITS[unit]) } else { format!("{value:.0} {}", UNITS[unit]) }
}

fn files(n: u64) -> String {
    if n == 1 { "1 file".into() } else { format!("{n} files") }
}

/// Fill `StorageUi` from the disk and the library.
fn check(ui: &AppWindow, root: &Path) {
    let g = StorageUi::get(ui);
    match nib_system::disk_space(root) {
        Ok(space) => {
            g.set_known(true);
            g.set_free(size(space.free).into());
            g.set_total(size(space.total).into());
            g.set_used(size(space.used()).into());
            g.set_used_fraction(if space.total == 0 { 0.0 } else { space.used() as f32 / space.total as f32 });
        }
        Err(e) => {
            eprintln!("nib-tablet: disk space unknown: {e}");
            g.set_known(false);
        }
    }
    let tally = tally(root);
    let row = |icon: &str, label: &str, u: Usage| StorageRow { icon: icon.into(), label: label.into(), detail: files(u.files).into(), size: size(u.bytes).into() };
    let mut rows: Vec<StorageRow> = tally.types.iter().map(|(label, (u, icon))| row(icon, label, *u)).collect();
    if tally.notes.files > 0 {
        rows.push(row("pen", "Notes on documents", tally.notes));
    }
    rows.push(row("settings", "Other", tally.other));
    g.set_rows(ModelRc::new(VecModel::from(rows)));
    g.set_library(size(tally.total()).into());
    g.set_trash_files(tally.trash.files as i32);
    g.set_trash_size(size(tally.trash.bytes).into());
}

/// Hook up `StorageUi`.
pub fn attach(ui: &AppWindow, library: &Rc<LibraryUi>) {
    let root = library.library().root().to_owned();
    let w = ui.as_weak();
    StorageUi::get(ui).on_check(move || {
        if let Some(ui) = w.upgrade() {
            check(&ui, &root);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_like_people_write_them() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_500), "1.5 KB");
        assert_eq!(size(14_200_000), "14 MB");
        assert_eq!(size(3_100_000_000), "3.1 GB");
    }

    #[test]
    fn files_are_counted_by_kind() {
        let lib = crate::store::tests::temp_library("storage");
        let root = lib.root();
        fs::create_dir_all(root.join("Work")).unwrap();
        fs::create_dir_all(root.join(TRASH).join("1-0")).unwrap();
        fs::write(root.join("a.ink"), [0; 10]).unwrap();
        fs::write(root.join("Work/b.ink"), [0; 20]).unwrap();
        fs::write(root.join("m.pdf"), [0; 100]).unwrap();
        fs::write(root.join("m.pdf.nib"), [0; 5]).unwrap();
        fs::write(root.join(".settings"), [0; 3]).unwrap();
        fs::write(root.join(TRASH).join("1-0/old.ink"), [0; 7]).unwrap();
        let t = tally(root);
        assert_eq!(t.types["Notebook"].0, Usage { files: 2, bytes: 30 });
        assert_eq!(t.types["PDF"].0, Usage { files: 1, bytes: 100 });
        assert_eq!(t.notes, Usage { files: 1, bytes: 5 });
        assert_eq!(t.other, Usage { files: 1, bytes: 3 });
        assert_eq!(t.trash, Usage { files: 1, bytes: 7 }, "the Trash's notebooks count as Trash");
        assert_eq!(t.total(), 145);
    }
}
