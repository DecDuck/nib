//! The on-disk library: a folder tree of the files apps open. It knows
//! files, folders, paths and settings, not formats: which files are listed,
//! and which app opens them, comes from the app registry (`apps/`).
//!
//! A file may have a *sidecar*, `<file>.nib` (see [`sidecar`]): data an app
//! keeps about that file (the notebook's notes on a document). It is never
//! listed, and moves, is trashed and restored with its file.

use std::fs;
use std::io::{self, ErrorKind};

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::apps;

/// The extension of sidecar files (see [`sidecar`]).
pub const SIDECAR_EXT: &str = "nib";

/// The sidecar of library path `path`: `<path>.nib`.
pub fn sidecar(path: &str) -> String {
    format!("{path}.{SIDECAR_EXT}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Folder,
    /// A file with a type some app registered (`apps/`).
    File,
}

impl Kind {
    /// The name the UI uses (`FileEntry.kind`).
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Folder => "folder",
            Kind::File => "file",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Item {
    /// Shown name (the file stem for files).
    pub name: String,
    /// Relative to the library root, `/`-separated.
    pub path: String,
    pub kind: Kind,
    /// Lower-case extension ("" for folders).
    pub ext: String,
    pub modified: SystemTime,
    /// Children for folders, bytes for files.
    pub size: u64,
}

/// Settings file in the library root.
const SETTINGS: &str = ".settings";

pub struct Library {
    root: PathBuf,
}

/// Where the library lives: `NIB_DATA`, else a per-target default.
pub fn default_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("NIB_DATA") {
        return dir.into();
    }
    if cfg!(feature = "device") { "/home/root/nib/data".into() } else { std::env::temp_dir().join("nib-data") }
}

impl Library {
    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    /// The library's folder on disk.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolve a library path, refusing anything that would leave the root.
    pub fn resolve(&self, rel: &str) -> io::Result<PathBuf> {
        let mut out = self.root.clone();
        for part in rel.split('/').filter(|p| !p.is_empty()) {
            if part == "." || part == ".." || part.contains('\\') {
                return Err(io::Error::new(ErrorKind::InvalidInput, format!("bad library path {rel:?}")));
            }
            out.push(part);
        }
        Ok(out)
    }

    /// One folder's contents: folders first, then by name (case-insensitive).
    /// Hidden files and unknown types are skipped.
    pub fn list(&self, folder: &str) -> io::Result<Vec<Item>> {
        let dir = self.resolve(folder)?;
        let mut items = Vec::new();
        for entry in fs::read_dir(&dir)? {
            if let Some(item) = item(folder, &entry?) {
                items.push(item);
            }
        }
        items.sort_by(|a, b| {
            (a.kind != Kind::Folder).cmp(&(b.kind != Kind::Folder)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(items)
    }

    /// Files anywhere in the library, most recently changed first.
    pub fn recent(&self, limit: usize) -> Vec<Item> {
        let mut out = Vec::new();
        let mut folders = vec![String::new()];
        while let Some(folder) = folders.pop() {
            for item in self.list(&folder).unwrap_or_default() {
                match item.kind {
                    Kind::Folder => folders.push(item.path),
                    Kind::File => out.push(item),
                }
            }
        }
        out.sort_by_key(|i| std::cmp::Reverse(i.modified));
        out.truncate(limit);
        out
    }

    /// Write `bytes` to a library path via a temp file and rename, so a
    /// crash never leaves half a file. Creates the folder.
    pub fn write_atomic(&self, path: &str, bytes: &[u8]) -> io::Result<()> {
        let file = self.resolve(path)?;
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut tmp = file.clone().into_os_string();
        tmp.push(".tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &file)
    }

    /// A setting from `.settings` in the library root (`key=value` lines;
    /// a dotfile, so it isn't listed).
    pub fn setting(&self, key: &str) -> Option<String> {
        let text = fs::read_to_string(self.resolve(SETTINGS).ok()?).ok()?;
        text.lines().find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == key).map(|(_, v)| v.trim().to_owned()))
    }

    pub fn set_setting(&self, key: &str, value: &str) -> io::Result<()> {
        let text = self.resolve(SETTINGS).and_then(fs::read_to_string).unwrap_or_default();
        let mut lines: Vec<String> =
            text.lines().filter(|l| l.split_once('=').is_none_or(|(k, _)| k.trim() != key)).map(str::to_owned).collect();
        lines.push(format!("{key}={value}\n"));
        self.write_atomic(SETTINGS, lines.join("\n").as_bytes())
    }
}

/// The list entry for `entry` in library folder `folder`: `None` for hidden
/// files and types no app opens.
pub fn item(folder: &str, entry: &fs::DirEntry) -> Option<Item> {
    let file_name = entry.file_name().to_string_lossy().into_owned();
    if file_name.starts_with('.') {
        return None;
    }
    let meta = entry.metadata().ok()?;
    let path = Path::new(&file_name);
    let (kind, name, ext) = if meta.is_dir() {
        (Kind::Folder, file_name.clone(), String::new())
    } else {
        // Only files some app opens are listed.
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
        apps::file_type(&ext)?;
        (Kind::File, path.file_stem().unwrap_or_default().to_string_lossy().into_owned(), ext)
    };
    let size = match kind {
        Kind::Folder => fs::read_dir(entry.path()).map_or(0, |d| d.flatten().filter(listed).count() as u64),
        Kind::File => meta.len(),
    };
    let rel = if folder.is_empty() { file_name } else { format!("{}/{file_name}", folder.trim_end_matches('/')) };
    Some(Item { name, path: rel, kind, ext, modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), size })
}

/// Whether `entry` shows in lists (without reading into folders).
fn listed(entry: &fs::DirEntry) -> bool {
    let name = entry.file_name().to_string_lossy().into_owned();
    if name.starts_with('.') {
        return false;
    }
    entry.file_type().is_ok_and(|t| t.is_dir())
        || name.rsplit_once('.').is_some_and(|(_, ext)| apps::file_type(ext).is_some())
}

/// Parent folder of a library path ("" for the root).
pub fn parent(path: &str) -> &str {
    path.trim_end_matches('/').rsplit_once('/').map_or("", |(p, _)| p)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A fresh, empty library under the system temp dir.
    pub fn temp_library(tag: &str) -> Library {
        let dir = std::env::temp_dir().join(format!("nib-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Library::open(dir).unwrap()
    }

    #[test]
    fn settings_are_kept_and_hidden() {
        let lib = temp_library("settings");
        assert_eq!(lib.setting("reader.progress"), None);
        lib.set_setting("reader.progress", "0").unwrap();
        lib.set_setting("other", "x").unwrap();
        lib.set_setting("reader.progress", "1").unwrap();
        assert_eq!(lib.setting("reader.progress").as_deref(), Some("1"));
        assert_eq!(lib.setting("other").as_deref(), Some("x"));
        assert!(lib.list("").unwrap().is_empty(), "not listed");
    }

    #[test]
    fn lists_registered_types_and_recent_files() {
        let lib = temp_library("list");
        fs::create_dir_all(lib.root.join("Work")).unwrap();
        fs::write(lib.root.join("manual.pdf"), b"%PDF").unwrap();
        fs::write(lib.root.join("notes.txt"), b"skip").unwrap();
        fs::write(lib.root.join("manual.pdf.nib"), b"sidecar").unwrap();
        lib.write_atomic("Notebook 1.ink", b"a").unwrap();
        lib.write_atomic("Work/Notebook 1.ink", b"abc").unwrap();
        // Files written back to back can share a timestamp: age the others so the order is certain.
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        for older in ["manual.pdf", "Notebook 1.ink"] {
            fs::File::options().write(true).open(lib.root.join(older)).unwrap().set_modified(past).unwrap();
        }

        let root = lib.list("").unwrap();
        let names: Vec<_> = root.iter().map(|i| (i.name.as_str(), i.kind)).collect();
        assert_eq!(names, [("Work", Kind::Folder), ("manual", Kind::File), ("Notebook 1", Kind::File)], "no .txt, no sidecar");
        assert_eq!(root[0].size, 1, "a folder's size is what it lists");
        let work = lib.list("Work").unwrap();
        assert_eq!((work[0].path.as_str(), work[0].size), ("Work/Notebook 1.ink", 3));
        assert_eq!(lib.recent(10).len(), 3);
        assert_eq!(lib.recent(10)[0].path, "Work/Notebook 1.ink", "last written is most recent");
    }

    #[test]
    fn paths_cannot_escape_the_root() {
        let lib = temp_library("escape");
        assert!(lib.resolve("../x.ink").is_err());
        assert!(lib.write_atomic("a/../../x.ink", b"").is_err());
        assert_eq!(parent("Work/Sub/a.ink"), "Work/Sub");
        assert_eq!(parent("a.ink"), "");
    }
}
