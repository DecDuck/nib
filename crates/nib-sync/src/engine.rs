//! One sync pass: fetch the server's changes and settle each with the
//! library, then send the library's own changes.
//!
//! Settling a server change to a path, given what the path was when last in
//! step (its base) and what it is now:
//! - already the same: just note it;
//! - unchanged here: take the server's (write, delete or make the folder);
//! - changed on both sides: nothing is lost. An edited file is moved aside
//!   to a copy (`Notebook (Paper Pro copy).ink`, sent as a new file) and the
//!   server's version takes its place; an edit beats a delete, whichever side
//!   deleted.
//!
//! A path an app has open (held) is never written: its server changes wait in
//! the manifest's `pending` until it is let go. Writes go to a temporary file
//! and are renamed into place only if the file is still as it was when the
//! pass looked, so a save in between is never overwritten.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use nib_client::types::{
    EntryKind, MissingBlobsRequest, SyncChange, SyncEntry, SyncPushRequest, SyncStatus,
};
use sha2::{Digest, Sha256};

use crate::local::{self, Base, Content, Found, Manifest, on_disk};
use crate::{Config, Fail};

/// Most changes sent in one push, hashes in one question.
const BATCH: usize = 500;
/// Requests other than contents.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// A file's contents, up or down.
const BLOB_TIMEOUT: Duration = Duration::from_secs(600);

/// What a pass did.
#[derive(Debug, Default)]
pub struct Outcome {
    /// Library paths written, removed or moved aside.
    pub changed: BTreeSet<String>,
    /// Paths that couldn't be synced this time (and why), to try again.
    pub failed: Vec<(String, String)>,
    /// Something is left that another pass right away may settle (a conflict
    /// to settle, contents to upload again).
    pub again: bool,
}

pub struct Engine {
    pub cfg: Config,
    pub client: nib_client::Client,
    pub manifest: Manifest,
    /// The library's own changes the server refused for good (a bad path):
    /// not sent again until the path changes.
    refused: BTreeMap<String, Content>,
}

/// Run `fut` with a time limit, as a [`Fail::Unreachable`] when it runs out.
async fn timed<T>(limit: Duration, fut: impl Future<Output = Result<T, Fail>>) -> Result<T, Fail> {
    tokio::time::timeout(limit, fut).await.unwrap_or_else(|_| Err(Fail::Unreachable("the server took too long".into())))
}

impl Engine {
    pub fn new(cfg: Config) -> Self {
        let client = nib_client::Client::new_with_client(&cfg.api, cfg.http.clone());
        let manifest = Manifest::load(&cfg.root);
        Engine { cfg, client, manifest, refused: BTreeMap::new() }
    }

    fn root(&self) -> &Path {
        &self.cfg.root
    }

    fn held(&self, path: &str) -> bool {
        let held = self.cfg.held.lock().unwrap();
        held.contains(path) || held.iter().any(|h| path.starts_with(&format!("{h}/")))
    }

    fn save(&self) {
        if let Err(e) = self.manifest.save(self.root()) {
            eprintln!("nib-sync: saving the manifest: {e}");
        }
    }

    /// Make sure the manifest is this account's: another one starts over.
    pub async fn check_account(&mut self) -> Result<(), Fail> {
        let me = timed(CALL_TIMEOUT, async { self.client.me().send().await.map_err(Fail::from) }).await?;
        let account = format!("{}|{}", self.cfg.api, me.id);
        if self.manifest.account != account {
            self.manifest.reset(&account);
            self.save();
        }
        Ok(())
    }

    /// What `path` holds now. `found` is what a scan saw there; a file's
    /// contents are read only if it changed since its base.
    fn content(&self, path: &str, found: Option<Found>) -> std::io::Result<Content> {
        Ok(match found {
            None => Content::None,
            Some(f) if f.folder => Content::Folder,
            Some(f) => match self.manifest.paths.get(path) {
                Some(b) if !b.folder && !b.deleted && b.size == f.size && b.mtime == f.mtime => Content::File(b.hash.clone()),
                _ => Content::File(local::hash_file(&on_disk(self.root(), path))?),
            },
        })
    }

    /// Whether the library has changes since the last pass, by a scan alone
    /// (no file is read): cheap enough to ask often.
    pub fn local_changes(&self) -> bool {
        let found = local::scan(self.root());
        let gone = self.manifest.paths.iter().any(|(p, b)| !b.deleted && !found.contains_key(p));
        gone || found.iter().any(|(p, f)| match self.manifest.paths.get(p) {
            None => !self.refused.contains_key(p),
            Some(b) => b.deleted || b.folder != f.folder || (!f.folder && (b.size != f.size || b.mtime != f.mtime)),
        })
    }

    /// A full pass: server changes in, then the library's out. `progress`
    /// hears how many files are left to move.
    pub async fn pass(&mut self, progress: &(dyn Fn(usize) + Sync)) -> Result<Outcome, Fail> {
        let mut out = Outcome::default();
        self.pull(&mut out, progress).await?;
        self.push(&mut out, progress).await?;
        self.save();
        Ok(out)
    }

    async fn pull(&mut self, out: &mut Outcome, progress: &(dyn Fn(usize) + Sync)) -> Result<(), Fail> {
        // What waited from before first: the app may have let it go.
        let pending: Vec<SyncEntry> = std::mem::take(&mut self.manifest.pending).into_values().collect();
        for entry in pending {
            self.settle(entry, out).await?;
        }
        loop {
            let since = self.manifest.rev;
            let page = timed(CALL_TIMEOUT, async {
                self.client.sync_changes().since(since).send().await.map(|r| r.into_inner()).map_err(Fail::from)
            })
            .await?;
            if page.rev < since {
                // The server's library was reset: start over with it.
                eprintln!("nib-sync: the server is at change {} but this library at {since}: starting over", page.rev);
                let account = self.manifest.account.clone();
                self.manifest.reset(&account);
                continue;
            }
            let left = page.entries.iter().filter(|e| !e.deleted && e.kind == EntryKind::File).count();
            for (i, entry) in page.entries.into_iter().enumerate() {
                progress(left.saturating_sub(i));
                self.settle(entry, out).await?;
            }
            self.manifest.rev = page.rev;
            self.save();
            if !page.more {
                return Ok(());
            }
        }
    }

    /// Settle one server change with the library (see the module docs).
    async fn settle(&mut self, entry: SyncEntry, out: &mut Outcome) -> Result<(), Fail> {
        let path = entry.path.clone();
        let base = self.manifest.paths.get(&path).cloned();
        if base.as_ref().is_some_and(|b| b.rev >= entry.rev) {
            return Ok(()); // Already in step with it (or past it).
        }
        if path.split('/').any(|part| !local::synced_name(part)) {
            // Hidden here: only another kind of device would send it. Leave it be.
            self.manifest.paths.insert(path, Base::from_entry(&entry, None));
            return Ok(());
        }
        if self.held(&path) {
            self.manifest.pending.insert(path, entry);
            return Ok(());
        }
        let disk = on_disk(self.root(), &path);
        let found = Found::at(&disk);
        let here = match self.content(&path, found) {
            Ok(c) => c,
            Err(e) => {
                out.failed.push((path.clone(), e.to_string()));
                self.manifest.pending.insert(path, entry);
                return Ok(());
            }
        };
        let theirs = Content::of(&entry);
        let was = base.as_ref().map_or(Content::None, Base::content);
        if here == theirs {
            self.manifest.paths.insert(path, Base::from_entry(&entry, found));
            return Ok(());
        }
        let changed_here = here != was;
        let result = match (changed_here, &here, &theirs) {
            // Edited here, deleted there: keep it (it is sent again as new).
            (true, Content::File(_) | Content::Folder, Content::None) => {
                self.manifest.paths.insert(path, Base { rev: entry.rev, folder: false, deleted: true, ..base_empty() });
                return Ok(());
            }
            // A folder here, a file there: the file goes beside it, the folder stays.
            (true, Content::Folder, Content::File(_)) => {
                let copy = local::copy_name(self.root(), &path, &self.cfg.device_name);
                let result = self.write_file(&copy, &entry, None).await;
                if result.is_ok() {
                    out.changed.insert(copy);
                    self.manifest.paths.insert(path, Base { rev: entry.rev, folder: false, deleted: true, ..base_empty() });
                }
                return result.or_else(|e| self.failed(path_of(&entry), e, entry, out));
            }
            // Edited on both sides: this one moves aside, theirs takes its place.
            (true, Content::File(_), _) => match self.move_aside(&path) {
                Ok(copy) => {
                    out.changed.insert(copy);
                    self.take(&entry, None, out).await
                }
                Err(e) => Err(Fail::Local(e.to_string())),
            },
            // Unchanged here, or deleted here and edited there (the edit wins).
            _ => self.take(&entry, found, out).await,
        };
        result.or_else(|e| self.failed(path_of(&entry), e, entry, out))
    }

    /// A change that couldn't be settled: a network failure ends the pass,
    /// anything else waits for the next.
    fn failed(&mut self, path: String, e: Fail, entry: SyncEntry, out: &mut Outcome) -> Result<(), Fail> {
        match e {
            Fail::Local(why) | Fail::Changed(why) => {
                out.failed.push((path.clone(), why));
                out.again = true;
                self.manifest.pending.insert(path, entry);
                Ok(())
            }
            e => {
                self.manifest.pending.insert(path, entry);
                Err(e)
            }
        }
    }

    /// Make the library match `entry`. `found` is what was there when the
    /// pass decided (the write is skipped if that changed meanwhile).
    async fn take(&mut self, entry: &SyncEntry, found: Option<Found>, out: &mut Outcome) -> Result<(), Fail> {
        let path = &entry.path;
        let disk = on_disk(self.root(), path);
        match Content::of(entry) {
            Content::File(_) => self.write_file(path, entry, found).await?,
            Content::Folder => {
                if found.is_some_and(|f| !f.folder) {
                    return Err(Fail::Changed(format!("{path} is a file here")));
                }
                fs::create_dir_all(&disk).map_err(|e| Fail::Local(e.to_string()))?;
            }
            Content::None => match found {
                None => {}
                // Only once empty: anything still in it is new here, and stays.
                Some(f) if f.folder => {
                    if fs::remove_dir(&disk).is_err() && fs::read_dir(&disk).is_ok_and(|mut d| d.next().is_some()) {
                        self.manifest.paths.insert(path.clone(), Base { rev: entry.rev, folder: true, deleted: true, ..base_empty() });
                        return Ok(());
                    }
                }
                Some(_) => (self.cfg.remove)(self.root(), path).map_err(|e| Fail::Local(e.to_string()))?,
            },
        }
        out.changed.insert(path.clone());
        self.manifest.paths.insert(path.clone(), Base::from_entry(entry, Found::at(&disk)));
        Ok(())
    }

    /// Download `entry`'s contents to library path `path`, if what is there
    /// is still `found`.
    async fn write_file(&mut self, path: &str, entry: &SyncEntry, found: Option<Found>) -> Result<(), Fail> {
        let hash = entry.hash.clone().unwrap_or_default();
        let url = format!("{}/sync/blobs/{hash}", self.cfg.api);
        let http = self.cfg.http.clone();
        let bytes = timed(BLOB_TIMEOUT, async move {
            let r = http.get(url).send().await.map_err(|e| Fail::Unreachable(e.to_string()))?;
            match r.status().as_u16() {
                200 => r.bytes().await.map_err(|e| Fail::Unreachable(e.to_string())),
                401 => Err(Fail::SignedOut),
                s => Err(Fail::Status(s)),
            }
        })
        .await?;
        if local::hex(&Sha256::digest(&bytes)) != hash {
            return Err(Fail::Server(format!("the contents of {path} came back wrong")));
        }
        let disk = on_disk(self.root(), path);
        let dir = disk.parent().expect("library paths are inside the root");
        fs::create_dir_all(dir).map_err(|e| Fail::Local(e.to_string()))?;
        let tmp = dir.join(format!(".{}.sync", disk.file_name().unwrap_or_default().to_string_lossy()));
        fs::write(&tmp, &bytes).map_err(|e| Fail::Local(e.to_string()))?;
        // Written meanwhile (a save), or opened in an app: not over it.
        if Found::at(&disk) != found || self.held(path) {
            let _ = fs::remove_file(&tmp);
            return Err(Fail::Changed(format!("{path} changed while it was being synced")));
        }
        fs::rename(&tmp, &disk).map_err(|e| Fail::Local(e.to_string()))
    }

    /// Move an edited file aside to a free name (and, for a sidecar, copy its
    /// file there with it). Returns the new path.
    fn move_aside(&self, path: &str) -> std::io::Result<String> {
        let copy = local::copy_name(self.root(), path, &self.cfg.device_name);
        if let Some(file) = path.strip_suffix(local::SIDECAR) {
            let file_disk = on_disk(self.root(), file);
            if file_disk.is_file() {
                let copy_file = copy.strip_suffix(local::SIDECAR).expect("a sidecar's copy is one");
                fs::copy(&file_disk, on_disk(self.root(), copy_file))?;
            }
        }
        fs::rename(on_disk(self.root(), path), on_disk(self.root(), &copy))?;
        Ok(copy)
    }

    async fn push(&mut self, out: &mut Outcome, progress: &(dyn Fn(usize) + Sync)) -> Result<(), Fail> {
        let found = local::scan(self.root());
        let paths: BTreeSet<String> = found.keys().cloned().chain(self.manifest.paths.keys().cloned()).collect();
        let mut changes = Vec::new();
        // The stat each file's hash was taken at, for its new base.
        let mut stats: BTreeMap<String, Found> = BTreeMap::new();
        for path in paths {
            if self.manifest.pending.contains_key(&path) {
                continue; // Settled first, on a later pass.
            }
            let f = found.get(&path).copied();
            let here = match self.content(&path, f) {
                Ok(c) => c,
                Err(e) => {
                    out.failed.push((path, e.to_string()));
                    continue;
                }
            };
            let base = self.manifest.paths.get(&path);
            if here == base.map_or(Content::None, Base::content) {
                // Touched but the same: remember the new stat, so it isn't read again.
                if let (Some(f), Some(b)) = (f, self.manifest.paths.get_mut(&path)) {
                    (b.size, b.mtime) = (f.size, f.mtime);
                }
                continue;
            }
            if self.refused.get(&path) == Some(&here) {
                continue;
            }
            let modified: DateTime<Utc> = f.map_or_else(SystemTime::now, |f| f.modified()).into();
            let (kind, hash, deleted) = match &here {
                Content::None => (if base.is_some_and(|b| b.folder) { EntryKind::Folder } else { EntryKind::File }, None, true),
                Content::Folder => (EntryKind::Folder, None, false),
                Content::File(h) => (EntryKind::File, Some(h.clone()), false),
            };
            if let Some(f) = f {
                stats.insert(path.clone(), f);
            }
            let size = f.map_or(0, |f| f.size as i64);
            changes.push(SyncChange { path, kind, hash, size, deleted, modified, base_rev: base.map_or(0, |b| b.rev) });
        }
        if changes.is_empty() {
            return Ok(());
        }
        // Folders first (outermost first), then files, then deletions
        // (innermost first), so the server always has a file's folder and a
        // folder is empty when it goes.
        let depth = |c: &SyncChange| c.path.matches('/').count() as i64;
        changes.sort_by_key(|c| match (c.deleted, c.kind) {
            (false, EntryKind::Folder) => (0, depth(c)),
            (false, EntryKind::File) => (1, 0),
            (true, EntryKind::File) => (2, -depth(c)),
            (true, EntryKind::Folder) => (3, -depth(c)),
        });
        self.upload(&mut changes, &stats, out, progress).await?;
        for batch in changes.chunks(BATCH) {
            let request = SyncPushRequest { changes: batch.to_vec() };
            let response = timed(CALL_TIMEOUT, async {
                self.client.sync_push().body(request).send().await.map(|r| r.into_inner()).map_err(Fail::from)
            })
            .await?;
            for (change, result) in batch.iter().zip(response.results) {
                self.pushed(change, result.status, result.entry, stats.get(&change.path).copied(), out);
            }
        }
        Ok(())
    }

    /// Upload what the server lacks of `changes`' contents. Files that
    /// changed since they were read are left out of this pass.
    async fn upload(
        &mut self,
        changes: &mut Vec<SyncChange>,
        stats: &BTreeMap<String, Found>,
        out: &mut Outcome,
        progress: &(dyn Fn(usize) + Sync),
    ) -> Result<(), Fail> {
        let hashes: BTreeSet<String> = changes.iter().filter_map(|c| c.hash.clone()).collect();
        let mut missing = BTreeSet::new();
        for batch in hashes.into_iter().collect::<Vec<_>>().chunks(BATCH) {
            let request = MissingBlobsRequest { hashes: batch.to_vec() };
            let answer = timed(CALL_TIMEOUT, async {
                self.client.sync_missing_blobs().body(request).send().await.map(|r| r.into_inner()).map_err(Fail::from)
            })
            .await?;
            missing.extend(answer.missing);
        }
        let mut stale = BTreeSet::new();
        let mut left = missing.len();
        for change in changes.iter() {
            let Some(hash) = change.hash.as_ref().filter(|h| missing.contains(*h)) else { continue };
            progress(left);
            let disk = on_disk(self.root(), &change.path);
            let bytes = match fs::read(&disk) {
                Ok(b) if Found::at(&disk) == stats.get(&change.path).copied() && local::hex(&Sha256::digest(&b)) == *hash => b,
                Ok(_) => {
                    // Saved since it was read: next pass.
                    stale.insert(change.path.clone());
                    out.again = true;
                    continue;
                }
                Err(e) => {
                    out.failed.push((change.path.clone(), e.to_string()));
                    stale.insert(change.path.clone());
                    continue;
                }
            };
            let url = format!("{}/sync/blobs/{hash}", self.cfg.api);
            let http = self.cfg.http.clone();
            timed(BLOB_TIMEOUT, async move {
                let r = http.put(url).body(bytes).send().await.map_err(|e| Fail::Unreachable(e.to_string()))?;
                match r.status().as_u16() {
                    200..=299 => Ok(()),
                    401 => Err(Fail::SignedOut),
                    413 => Err(Fail::Changed("too big for the server".into())),
                    s => Err(Fail::Status(s)),
                }
            })
            .await
            .or_else(|e| match e {
                Fail::Changed(why) => {
                    out.failed.push((change.path.clone(), why));
                    stale.insert(change.path.clone());
                    Ok(())
                }
                e => Err(e),
            })?;
            missing.remove(hash);
            left = left.saturating_sub(1);
        }
        changes.retain(|c| !stale.contains(&c.path));
        Ok(())
    }

    /// Note what the server made of one change.
    fn pushed(&mut self, change: &SyncChange, status: SyncStatus, entry: Option<SyncEntry>, found: Option<Found>, out: &mut Outcome) {
        let path = &change.path;
        match status {
            SyncStatus::Applied => {
                let base = match &entry {
                    Some(e) => Base::from_entry(e, found),
                    // Deleted, and the server never had it.
                    None => Base { rev: 0, folder: change.kind == EntryKind::Folder, deleted: true, ..base_empty() },
                };
                self.manifest.paths.insert(path.clone(), base);
                self.refused.remove(path);
            }
            SyncStatus::Conflict => {
                match entry {
                    // Settled with what the server has on the next pass.
                    Some(e) => {
                        self.manifest.pending.insert(path.clone(), e);
                    }
                    // The server lost it (its library was reset): new to it.
                    None => {
                        self.manifest.paths.remove(path);
                    }
                }
                out.again = true;
            }
            SyncStatus::Missing => out.again = true,
            SyncStatus::Refused => {
                eprintln!("nib-sync: the server won't keep {path}");
                let content = match (&change.hash, change.deleted, change.kind) {
                    (_, true, _) => Content::None,
                    (_, false, EntryKind::Folder) => Content::Folder,
                    (h, false, EntryKind::File) => Content::File(h.clone().unwrap_or_default()),
                };
                self.refused.insert(path.clone(), content);
                out.failed.push((path.clone(), "the server won't keep it".into()));
            }
        }
    }
}

fn base_empty() -> Base {
    Base { rev: 0, folder: false, deleted: false, hash: String::new(), size: 0, mtime: 0 }
}

fn path_of(entry: &SyncEntry) -> String {
    entry.path.clone()
}
