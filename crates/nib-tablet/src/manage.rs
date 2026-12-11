//! File management on the library: new folders, rename, move, and a Trash
//! that can be restored from. A file's sidecar (`<file>.nib`, store.rs)
//! always goes where the file goes.
//!
//! Errors are `io::Error`s whose message is fit to show the user.
//!
//! The Trash is `.trash/` in the root (a dotfile, so never listed). Each
//! trashed item gets a folder of its own, `.trash/<id>/`, holding the item,
//! its sidecar and `.origin`: the library path it was trashed from.

use std::fs;
use std::io::{self, ErrorKind};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::store::sidecar;
use crate::store::{self, Item, Library, parent};

pub const TRASH: &str = ".trash";
const ORIGIN: &str = ".origin";
/// Longest name, in characters.
const MAX_NAME: usize = 120;

fn user_error(kind: ErrorKind, msg: impl Into<String>) -> io::Error {
    io::Error::new(kind, msg.into())
}

/// A name typed for a file or folder, trimmed, or why it can't be one.
pub fn check_name(name: &str) -> io::Result<&str> {
    let name = name.trim();
    let bad = |msg: &str| Err(user_error(ErrorKind::InvalidInput, msg));
    if name.is_empty() {
        bad("Type a name.")
    } else if name.contains(['/', '\\']) {
        bad("Names can't contain / or \\.")
    } else if name.starts_with('.') {
        bad("Names can't start with a dot.")
    } else if name.chars().count() > MAX_NAME {
        bad("That name is too long.")
    } else {
        Ok(name)
    }
}

/// `folder/name` as a library path.
fn join(folder: &str, name: &str) -> String {
    let folder = folder.trim_end_matches('/');
    if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The file name's extension, with its dot ("" for none or a folder).
fn dot_ext(name: &str) -> &str {
    name.rfind('.').filter(|&i| i > 0).map_or("", |i| &name[i..])
}

/// Where a path goes when `from` moves to `to`: the path itself, or one
/// inside a moved folder. `None` if it isn't affected.
pub fn remap(path: &str, from: &str, to: &str) -> Option<String> {
    if path == from {
        Some(to.to_owned())
    } else {
        path.strip_prefix(from).filter(|rest| rest.starts_with('/')).map(|rest| format!("{to}{rest}"))
    }
}

impl Library {
    fn exists(&self, path: &str) -> bool {
        self.resolve(path).is_ok_and(|p| fs::symlink_metadata(p).is_ok())
    }

    fn is_dir(&self, path: &str) -> bool {
        self.resolve(path).is_ok_and(|p| p.is_dir())
    }

    /// Move `from` to `to` (library paths), with its sidecar.
    fn shift(&self, from: &str, to: &str) -> io::Result<()> {
        fs::rename(self.resolve(from)?, self.resolve(to)?)?;
        let side = sidecar(from);
        if self.exists(&side) {
            fs::rename(self.resolve(&side)?, self.resolve(&sidecar(to))?)?;
        }
        Ok(())
    }

    /// A name for `name` in `folder` that isn't taken: "name", "name 2", ...
    fn free_name(&self, folder: &str, name: &str) -> String {
        let ext = dot_ext(name);
        let stem = &name[..name.len() - ext.len()];
        (1..)
            .map(|n| if n == 1 { name.to_owned() } else { format!("{stem} {n}{ext}") })
            .find(|n| !self.exists(&join(folder, n)))
            .unwrap()
    }

    /// Make the folder `name` in `folder`. Returns its path.
    pub fn create_folder(&self, folder: &str, name: &str) -> io::Result<String> {
        let path = join(folder, check_name(name)?);
        if self.exists(&path) {
            return Err(user_error(ErrorKind::AlreadyExists, "Something here already has that name."));
        }
        fs::create_dir_all(self.resolve(folder)?)?;
        fs::create_dir(self.resolve(&path)?)?;
        Ok(path)
    }

    /// Rename `path` to `name` (a file keeps its extension). Returns the new path.
    pub fn rename(&self, path: &str, name: &str) -> io::Result<String> {
        let name = check_name(name)?;
        let ext = if self.is_dir(path) { "" } else { dot_ext(file_name(path)) };
        let to = join(parent(path), &format!("{name}{ext}"));
        if to == path {
            return Ok(to);
        }
        // A change of case only is the same file on some file systems.
        if self.exists(&to) && !to.eq_ignore_ascii_case(path) {
            return Err(user_error(ErrorKind::AlreadyExists, "Something here already has that name."));
        }
        self.shift(path, &to)?;
        Ok(to)
    }

    /// Move `path` into `folder`. Returns the new path.
    pub fn move_to(&self, path: &str, folder: &str) -> io::Result<String> {
        let name = file_name(path);
        let to = join(folder, name);
        if parent(path) == folder.trim_end_matches('/') {
            return Ok(path.to_owned());
        }
        if remap(folder, path, "").is_some() {
            return Err(user_error(ErrorKind::InvalidInput, format!("{name} can't go inside itself.")));
        }
        if self.exists(&to) {
            let place = if folder.is_empty() { "My files" } else { file_name(folder) };
            return Err(user_error(ErrorKind::AlreadyExists, format!("{place} already has something called {name}.")));
        }
        self.shift(path, &to)?;
        Ok(to)
    }

    /// Put `path` in the Trash.
    pub fn trash(&self, path: &str) -> io::Result<()> {
        if path.is_empty() || remap(path, TRASH, "").is_some() {
            return Err(user_error(ErrorKind::InvalidInput, "That can't go in the Trash."));
        }
        if !self.exists(path) {
            return Err(user_error(ErrorKind::NotFound, format!("{} isn't there any more.", file_name(path))));
        }
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let id = (0..).map(|n| format!("{TRASH}/{stamp}-{n}")).find(|d| !self.exists(d)).unwrap();
        fs::create_dir_all(self.resolve(&id)?)?;
        fs::write(self.resolve(&join(&id, ORIGIN))?, path)?;
        self.shift(path, &join(&id, file_name(path)))
    }

    /// What's in the Trash, most recently trashed first. Paths are inside the
    /// Trash; [`trashed_from`](Self::trashed_from) says where each came from.
    pub fn trash_list(&self) -> Vec<Item> {
        let Ok(ids) = self.resolve(TRASH).and_then(fs::read_dir) else { return Vec::new() };
        let mut items: Vec<Item> = ids
            .flatten()
            .filter_map(|id| {
                let folder = join(TRASH, &id.file_name().to_string_lossy());
                let trashed = id.metadata().and_then(|m| m.modified()).ok()?;
                let mut item = fs::read_dir(id.path()).ok()?.flatten().find_map(|e| store::item(&folder, &e))?;
                item.modified = trashed;
                Some(item)
            })
            .collect();
        items.sort_by_key(|i| std::cmp::Reverse(i.modified));
        items
    }

    /// The library path a trashed item came from.
    pub fn trashed_from(&self, path: &str) -> Option<String> {
        let id = self.trash_id(path).ok()?;
        fs::read_to_string(self.resolve(&join(&id, ORIGIN)).ok()?).ok().map(|s| s.trim().to_owned())
    }

    /// The `.trash/<id>` folder holding a trashed item.
    fn trash_id(&self, path: &str) -> io::Result<String> {
        let id = parent(path);
        if parent(id) != TRASH {
            return Err(user_error(ErrorKind::InvalidInput, "That isn't in the Trash."));
        }
        Ok(id.to_owned())
    }

    /// Put a trashed item back where it came from (renamed if that name has
    /// been taken since). Returns its path.
    pub fn restore(&self, path: &str) -> io::Result<String> {
        let id = self.trash_id(path)?;
        let origin = self.trashed_from(path).unwrap_or_else(|| file_name(path).to_owned());
        let folder = parent(&origin);
        // The folder it was in may have been trashed or renamed since.
        fs::create_dir_all(self.resolve(folder)?)?;
        let to = join(folder, &self.free_name(folder, file_name(&origin)));
        self.shift(path, &to)?;
        fs::remove_dir_all(self.resolve(&id)?)?;
        Ok(to)
    }

    /// Delete a trashed item for good.
    pub fn delete_forever(&self, path: &str) -> io::Result<()> {
        fs::remove_dir_all(self.resolve(&self.trash_id(path)?)?)
    }

    pub fn empty_trash(&self) -> io::Result<()> {
        match fs::remove_dir_all(self.resolve(TRASH)?) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Folders directly in `folder`, by name.
    pub fn folders(&self, folder: &str) -> Vec<Item> {
        self.list(folder).unwrap_or_default().into_iter().filter(|i| i.kind == store::Kind::Folder).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::tests::temp_library;

    fn names(lib: &Library, folder: &str) -> Vec<String> {
        lib.list(folder).unwrap().into_iter().map(|i| i.path).collect()
    }

    #[test]
    fn names_are_checked() {
        assert_eq!(check_name("  Work  ").unwrap(), "Work");
        for bad in ["", "   ", "a/b", "a\\b", ".hidden"] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        assert!(check_name(&"x".repeat(200)).is_err());
    }

    #[test]
    fn create_rename_and_move_keep_notes_with_their_document() {
        let lib = temp_library("manage-move");
        assert_eq!(lib.create_folder("", "Books").unwrap(), "Books");
        assert!(lib.create_folder("", "Books").is_err(), "taken");
        lib.create_folder("Books", "Old").unwrap();
        std::fs::write(lib.resolve("a.pdf").unwrap(), b"%PDF").unwrap();
        std::fs::write(lib.resolve("a.pdf.nib").unwrap(), b"notes").unwrap();

        assert_eq!(lib.rename("a.pdf", "Manual").unwrap(), "Manual.pdf", "keeps the extension");
        assert!(lib.exists("Manual.pdf.nib") && !lib.exists("a.pdf.nib"), "notes follow");
        assert_eq!(lib.move_to("Manual.pdf", "Books/Old").unwrap(), "Books/Old/Manual.pdf");
        assert!(lib.exists("Books/Old/Manual.pdf.nib"));
        assert_eq!(names(&lib, ""), vec!["Books"]);

        assert!(lib.move_to("Books", "Books/Old").is_err(), "not into itself");
        assert_eq!(lib.rename("Books", "Library").unwrap(), "Library", "folders have no extension");
        std::fs::write(lib.resolve("Manual.pdf").unwrap(), b"%PDF").unwrap();
        assert!(lib.move_to("Manual.pdf", "Library/Old").is_err(), "name taken there");
        assert_eq!(lib.list("Library").unwrap()[0].size, 1, "notes aren't counted");
    }

    #[test]
    fn trash_restores_to_where_it_was() {
        let lib = temp_library("manage-trash");
        lib.create_folder("", "Work").unwrap();
        std::fs::write(lib.resolve("Work/b.epub").unwrap(), b"PK").unwrap();
        std::fs::write(lib.resolve("Work/b.epub.nib").unwrap(), b"notes").unwrap();
        lib.trash("Work/b.epub").unwrap();
        assert!(names(&lib, "Work").is_empty() && names(&lib, "").len() == 1, "the Trash isn't listed");

        let trashed = lib.trash_list();
        assert_eq!(trashed.len(), 1);
        assert_eq!(trashed[0].name, "b");
        assert_eq!(lib.trashed_from(&trashed[0].path).as_deref(), Some("Work/b.epub"));
        // Something new took the name meanwhile: restored beside it.
        std::fs::write(lib.resolve("Work/b.epub").unwrap(), b"PK").unwrap();
        assert_eq!(lib.restore(&trashed[0].path).unwrap(), "Work/b 2.epub");
        assert!(lib.exists("Work/b 2.epub.nib"), "notes come back too");
        assert!(lib.trash_list().is_empty());

        lib.trash("Work").unwrap();
        lib.trash("Work").unwrap_err();
        let t = lib.trash_list();
        assert_eq!(t[0].kind, store::Kind::Folder);
        assert!(lib.delete_forever("Work").is_err(), "only from the Trash");
        lib.delete_forever(&t[0].path).unwrap();
        assert!(lib.trash_list().is_empty());
        std::fs::write(lib.resolve("c.ink").unwrap(), b"").unwrap();
        lib.trash("c.ink").unwrap();
        lib.empty_trash().unwrap();
        assert!(lib.trash_list().is_empty() && names(&lib, "").is_empty());
    }

    #[test]
    fn remap_follows_moved_paths() {
        assert_eq!(remap("A/b.ink", "A/b.ink", "C/b.ink").as_deref(), Some("C/b.ink"));
        assert_eq!(remap("A/x/b.ink", "A", "Z").as_deref(), Some("Z/x/b.ink"));
        assert_eq!(remap("AB/b.ink", "A", "Z"), None);
    }
}
