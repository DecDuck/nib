//! The device's side: what is in the library folder now, and the manifest,
//! what each path was when it was last in step with the server.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use nib_client::types::{EntryKind, SyncEntry};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The manifest, in the library root.
pub const MANIFEST: &str = ".sync";
/// A file named `<file>.nib` (a sidecar: an app's data on `<file>`) belongs
/// with `<file>`: a conflicted copy of one gets a copy of the other.
pub const SIDECAR: &str = ".nib";

/// What a path holds. Comparing these says whether something changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    None,
    Folder,
    /// The contents' SHA-256, hex.
    File(String),
}

impl Content {
    pub fn of(entry: &SyncEntry) -> Self {
        match (entry.deleted, entry.kind, &entry.hash) {
            (true, ..) => Content::None,
            (false, EntryKind::Folder, _) => Content::Folder,
            (false, EntryKind::File, hash) => Content::File(hash.clone().unwrap_or_default()),
        }
    }
}

/// A path found in the library folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found {
    pub folder: bool,
    pub size: u64,
    /// Modified, nanoseconds since 1970.
    pub mtime: u64,
}

impl Found {
    pub fn at(path: &Path) -> Option<Self> {
        let meta = fs::symlink_metadata(path).ok()?;
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64);
        match (meta.is_dir(), meta.is_file()) {
            (true, _) => Some(Found { folder: true, size: 0, mtime: 0 }),
            (_, true) => Some(Found { folder: false, size: meta.len(), mtime }),
            // Links and the like aren't synced.
            _ => None,
        }
    }

    pub fn modified(&self) -> SystemTime {
        UNIX_EPOCH + std::time::Duration::from_nanos(self.mtime)
    }
}

/// Whether a file or folder name is synced: not hidden (the manifest, the
/// Trash, settings, the account) and not a temporary file being written.
pub fn synced_name(name: &str) -> bool {
    !name.starts_with('.') && !name.ends_with(".tmp")
}

/// Everything synced in the library folder, by library path.
pub fn scan(root: &Path) -> BTreeMap<String, Found> {
    let mut out = BTreeMap::new();
    let mut folders = vec![String::new()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = fs::read_dir(root.join(&folder)) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !synced_name(&name) {
                continue;
            }
            let path = if folder.is_empty() { name } else { format!("{folder}/{name}") };
            let Some(found) = Found::at(&entry.path()) else { continue };
            if found.folder {
                folders.push(path.clone());
            }
            out.insert(path, found);
        }
    }
    out
}

/// SHA-256 of a file, hex.
pub fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 1 << 16];
    loop {
        match file.read(&mut buf)? {
            0 => break,
            n => hasher.update(&buf[..n]),
        }
    }
    Ok(hex(&hasher.finalize()))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A path as it was when last in step with the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Base {
    /// The server's `rev` for it (0: the server never had it).
    pub rev: i64,
    pub folder: bool,
    pub deleted: bool,
    /// Files: the contents' hash, and the size and modified time the file
    /// had then, so an untouched file isn't read again to tell.
    #[serde(default)]
    pub hash: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub mtime: u64,
}

impl Base {
    pub fn content(&self) -> Content {
        match (self.deleted, self.folder) {
            (true, _) => Content::None,
            (false, true) => Content::Folder,
            (false, false) => Content::File(self.hash.clone()),
        }
    }

    /// The base for `entry`, which the library now matches (`found`).
    pub fn from_entry(entry: &SyncEntry, found: Option<Found>) -> Self {
        Base {
            rev: entry.rev,
            folder: entry.kind == EntryKind::Folder,
            deleted: entry.deleted,
            hash: entry.hash.clone().unwrap_or_default(),
            size: found.map_or(0, |f| f.size),
            mtime: found.map_or(0, |f| f.mtime),
        }
    }
}

/// What sync knows of the library, kept in [`MANIFEST`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Manifest {
    /// Whose library this is in step with: `<api>|<user id>`. Another
    /// account starts over.
    pub account: String,
    /// The newest server change seen.
    pub rev: i64,
    /// Each path as it was when last in step with the server.
    pub paths: BTreeMap<String, Base>,
    /// Server changes not applied yet: the path was open in an app, or was
    /// pushed and refused as a conflict. Settled on a later pass.
    pub pending: BTreeMap<String, SyncEntry>,
}

impl Manifest {
    pub fn load(root: &Path) -> Self {
        fs::read(root.join(MANIFEST)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Written to a temporary file and renamed, so a crash never leaves half of one.
    pub fn save(&self, root: &Path) -> io::Result<()> {
        let tmp = root.join(".sync.tmp");
        fs::write(&tmp, serde_json::to_vec(self).map_err(io::Error::other)?)?;
        fs::rename(tmp, root.join(MANIFEST))
    }

    /// Start over for another account (or a server whose library was reset):
    /// everything here is new to it.
    pub fn reset(&mut self, account: &str) {
        *self = Manifest { account: account.to_string(), ..Default::default() };
    }
}

/// A free name next to `path` for a copy of it: `Notebook (Paper Pro copy).ink`,
/// then `Notebook (Paper Pro copy 2).ink`, ... A sidecar's copy is named after
/// its file's: `doc (Paper Pro copy).pdf.nib`.
pub fn copy_name(root: &Path, path: &str, device: &str) -> String {
    let (folder, name) = path.rsplit_once('/').map_or(("", path), |(f, n)| (f, n));
    let (main, sidecar) = name.strip_suffix(SIDECAR).map_or((name, ""), |m| (m, SIDECAR));
    let (stem, ext) = match main.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (main, String::new()),
    };
    let who = if device.is_empty() { "conflicted".to_string() } else { device.to_string() };
    (1..)
        .map(|n| {
            let tag = if n == 1 { format!("{who} copy") } else { format!("{who} copy {n}") };
            let name = format!("{stem} ({tag}){ext}");
            let path = if folder.is_empty() { name } else { format!("{folder}/{name}") };
            (format!("{path}{sidecar}"), path)
        })
        // Neither the copy nor, for a sidecar, its file may be taken.
        .find(|(copy, file)| !root.join(copy).exists() && (sidecar.is_empty() || !root.join(file).exists()))
        .map(|(copy, _)| copy)
        .expect("some name is free")
}

/// Where library path `path` is on disk.
pub fn on_disk(root: &Path, path: &str) -> PathBuf {
    path.split('/').fold(root.to_path_buf(), |p, part| p.join(part))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nib-sync-local-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn scans_skip_hidden_and_temporary_files() {
        let root = temp("scan");
        fs::create_dir_all(root.join("Work/Sub")).unwrap();
        fs::create_dir_all(root.join(".trash/1")).unwrap();
        fs::write(root.join("Work/a.ink"), b"ink").unwrap();
        fs::write(root.join("Work/a.ink.tmp"), b"half").unwrap();
        fs::write(root.join(".settings"), b"x=1").unwrap();
        fs::write(root.join(".trash/1/b.ink"), b"gone").unwrap();
        let found = scan(&root);
        let paths: Vec<_> = found.keys().map(String::as_str).collect();
        assert_eq!(paths, ["Work", "Work/Sub", "Work/a.ink"]);
        assert!(found["Work"].folder && !found["Work/a.ink"].folder);
        assert_eq!(found["Work/a.ink"].size, 3);
        assert_eq!(hash_file(&root.join("Work/a.ink")).unwrap(), hex(&Sha256::digest(b"ink")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn copies_get_free_names() {
        let root = temp("names");
        assert_eq!(copy_name(&root, "Work/Notebook 1.ink", "Paper Pro"), "Work/Notebook 1 (Paper Pro copy).ink");
        assert_eq!(copy_name(&root, "doc.pdf.nib", "Paper Pro"), "doc (Paper Pro copy).pdf.nib");
        assert_eq!(copy_name(&root, "README", ""), "README (conflicted copy)");
        assert_eq!(copy_name(&root, ".hidden", "x"), ".hidden (x copy)");
        fs::write(root.join("n (x copy).ink"), b"").unwrap();
        assert_eq!(copy_name(&root, "n.ink", "x"), "n (x copy 2).ink");
        // A sidecar's copy needs its file's name free too.
        fs::write(root.join("d (x copy).pdf"), b"").unwrap();
        assert_eq!(copy_name(&root, "d.pdf.nib", "x"), "d (x copy 2).pdf.nib");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn manifests_round_trip() {
        let root = temp("manifest");
        assert_eq!(Manifest::load(&root).rev, 0);
        let mut m = Manifest { account: "a".into(), rev: 7, ..Default::default() };
        m.paths.insert("a.ink".into(), Base { rev: 7, folder: false, deleted: false, hash: "h".into(), size: 1, mtime: 2 });
        m.save(&root).unwrap();
        let back = Manifest::load(&root);
        assert_eq!((back.account.as_str(), back.rev, back.paths["a.ink"].clone()), ("a", 7, m.paths["a.ink"].clone()));
        assert!(!synced_name(MANIFEST));
        fs::remove_dir_all(root).unwrap();
    }
}
