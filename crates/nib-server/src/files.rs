//! Your library from the web: list, upload, download, new folder, move or
//! rename, delete. The same library sync keeps (`sync.rs`): every operation
//! is a sync change, so tablets hear of it at once, and it follows the
//! tablet's rules. A document's notes (`<file>.nib`) go wherever it goes, a
//! folder takes everything in it, names are the tablet's (no `/` or `\`, no
//! leading dot, at most 120 characters), and an upload whose name is taken is
//! called `name 2.ext`.
//!
//! A delete is a tombstone: tablets move the file to their Trash, so it can
//! be got back there.
//!
//! Upload and download are plain axum (raw bytes, not in the spec):
//! `PUT /files/upload?path=` with the file as the body, answering the
//! entry made, and `GET /files/download?path=`, an attachment.

use std::collections::BTreeSet;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use oasgen::oasgen;
use sha2::{Digest, Sha256};

use crate::auth::CurrentUser;
use crate::error::ApiError;
use crate::models::{
    DeleteRequest, EntryKind, FileList, FilesChanged, MoveRequest, NewFolderRequest, PathQuery, SyncEntry,
};
use crate::state::AppState;
use crate::sync::{self, Changes, Row};

/// A document's notes: `<file>.nib` (the tablet's sidecar).
const SIDECAR: &str = ".nib";
/// Longest name, in characters (the tablet's).
const MAX_NAME: usize = 120;

/// `path`'s folder ("" for the root).
fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(p, _)| p)
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") }
}

/// Why `name` can't be a file or folder name, if it can't.
pub fn check_name(name: &str) -> Result<(), ApiError> {
    let bad = |m: &str| Err(ApiError::BadRequest(m.into()));
    if name.trim().is_empty() {
        bad("Type a name.")
    } else if name != name.trim() {
        bad("Names can't start or end with a space.")
    } else if name.contains(['/', '\\']) || name.chars().any(char::is_control) {
        bad("Names can't contain / or \\.")
    } else if name.starts_with('.') {
        bad("Names can't start with a dot.")
    } else if name.ends_with(".tmp") {
        bad("Names can't end in .tmp.")
    } else if name.chars().count() > MAX_NAME {
        bad("That name is too long.")
    } else {
        Ok(())
    }
}

/// A path the web may make: a valid library path whose name passes
/// [`check_name`].
fn check_path(path: &str) -> Result<(), ApiError> {
    check_name(path.rsplit('/').next().unwrap_or(path))?;
    if sync::valid_path(path) { Ok(()) } else { Err(ApiError::BadRequest(format!("{path} isn't a library path"))) }
}

/// The live entry at `path`.
async fn live(changes: &mut Changes, path: &str) -> Result<Option<SyncEntry>, ApiError> {
    Ok(changes.get(path).await?.filter(|e| !e.deleted))
}

/// `folder` exists (the root always does).
async fn folder_exists(changes: &mut Changes, folder: &str) -> Result<(), ApiError> {
    if folder.is_empty() || live(changes, folder).await?.is_some_and(|e| e.kind == EntryKind::Folder) {
        Ok(())
    } else {
        Err(ApiError::NotFound(format!("There's no folder {folder}.")))
    }
}

/// Everything in your library, by path.
#[oasgen(operation_id = "list_files", tags("files"))]
pub async fn list(State(state): State<AppState>, me: CurrentUser) -> Result<Json<FileList>, ApiError> {
    // One snapshot, so the number matches the list.
    let mut tx = state.db.begin().await?;
    sqlx::query!("set transaction isolation level repeatable read").execute(&mut *tx).await?;
    let rev = sqlx::query_scalar!("select sync_rev from users where id = $1", me.user.id).fetch_one(&mut *tx).await?;
    let rows = sqlx::query_as!(
        Row,
        "select path, kind, hash, size, deleted, rev, modified, device_id from sync_entries
         where user_id = $1 and not deleted order by path",
        me.user.id,
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(FileList { entries: rows.into_iter().map(Into::into).collect(), rev }))
}

/// Make a folder.
#[oasgen(operation_id = "create_folder", tags("files"))]
pub async fn create_folder(
    State(state): State<AppState>,
    me: CurrentUser,
    Json(req): Json<NewFolderRequest>,
) -> Result<Json<SyncEntry>, ApiError> {
    check_path(&req.path)?;
    let mut changes = Changes::begin(&state.db, me.user.id, me.token_id).await?;
    folder_exists(&mut changes, parent(&req.path)).await?;
    if live(&mut changes, &req.path).await?.is_some() {
        return Err(ApiError::Conflict("Something here already has that name.".into()));
    }
    let entry = changes.set(&req.path, EntryKind::Folder, None, 0, false, Utc::now()).await?;
    changes.commit().await?;
    Ok(Json(entry))
}

/// What moving `from` takes along: itself, then everything in it (a
/// folder) or its notes (a file).
async fn with_contents(changes: &mut Changes, from: &SyncEntry) -> Result<Vec<SyncEntry>, ApiError> {
    let mut all = vec![from.clone()];
    match from.kind {
        EntryKind::Folder => all.extend(changes.inside(&from.path).await?),
        EntryKind::File if !from.path.ends_with(SIDECAR) => {
            all.extend(live(changes, &format!("{}{SIDECAR}", from.path)).await?);
        }
        EntryKind::File => {}
    }
    Ok(all)
}

/// Move or rename a file or folder.
#[oasgen(operation_id = "move_file", tags("files"))]
pub async fn move_file(
    State(state): State<AppState>,
    me: CurrentUser,
    Json(req): Json<MoveRequest>,
) -> Result<Json<FilesChanged>, ApiError> {
    let (from, to) = (req.from.as_str(), req.to.as_str());
    check_path(to)?;
    if from == to {
        return Ok(Json(FilesChanged { changed: 0 }));
    }
    if to.starts_with(&format!("{from}/")) {
        return Err(ApiError::BadRequest("A folder can't go inside itself.".into()));
    }
    let mut changes = Changes::begin(&state.db, me.user.id, me.token_id).await?;
    let entry = live(&mut changes, from).await?.ok_or_else(|| ApiError::NotFound(format!("{from} isn't there any more.")))?;
    folder_exists(&mut changes, parent(to)).await?;
    let moving = with_contents(&mut changes, &entry).await?;
    // Each one's new path: under the new name, prefix for prefix.
    let renamed: Vec<(SyncEntry, String)> = moving
        .into_iter()
        .map(|e| {
            let path = format!("{to}{}", &e.path[from.len()..]);
            (e, path)
        })
        .collect();
    for (_, path) in &renamed {
        if live(&mut changes, path).await?.is_some() {
            return Err(ApiError::Conflict("Something there already has that name.".into()));
        }
    }
    for (e, path) in &renamed {
        let hash = e.hash.as_deref().and_then(sync::parse_hash);
        changes.set(path, e.kind, hash.as_deref(), e.size, false, e.modified).await?;
    }
    // Then away from the old paths, innermost first.
    for (e, _) in renamed.iter().rev() {
        changes.delete(e).await?;
    }
    changes.commit().await?;
    Ok(Json(FilesChanged { changed: renamed.len() as i64 }))
}

/// Delete files and folders. Tablets keep them in their Trash.
#[oasgen(operation_id = "delete_files", tags("files"))]
pub async fn delete_files(
    State(state): State<AppState>,
    me: CurrentUser,
    Json(req): Json<DeleteRequest>,
) -> Result<Json<FilesChanged>, ApiError> {
    let mut changes = Changes::begin(&state.db, me.user.id, me.token_id).await?;
    let mut gone = BTreeSet::new();
    for path in &req.paths {
        // Already gone with a folder deleted before it in the list.
        if gone.contains(path) {
            continue;
        }
        let entry = live(&mut changes, path).await?.ok_or_else(|| ApiError::NotFound(format!("{path} isn't there any more.")))?;
        // Innermost first, as a device would.
        for e in with_contents(&mut changes, &entry).await?.iter().rev() {
            if gone.insert(e.path.clone()) {
                changes.delete(e).await?;
            }
        }
    }
    changes.commit().await?;
    Ok(Json(FilesChanged { changed: gone.len() as i64 }))
}

/// `name` in `folder`, or `name 2`, `name 3`, ... if taken (as the tablet names).
async fn free_path(changes: &mut Changes, folder: &str, name: &str) -> Result<String, ApiError> {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    for n in 1.. {
        let candidate = if n == 1 { name.to_string() } else { format!("{stem} {n}{ext}") };
        let path = join(folder, &candidate);
        if live(changes, &path).await?.is_none() {
            return Ok(path);
        }
    }
    unreachable!("some name is free")
}

/// Upload a file: the body. Answers the entry made (its name may differ).
pub async fn upload(
    State(state): State<AppState>,
    me: CurrentUser,
    Query(q): Query<PathQuery>,
    body: Bytes,
) -> Result<Json<SyncEntry>, ApiError> {
    check_path(&q.path)?;
    let (folder, name) = (parent(&q.path), q.path.rsplit('/').next().unwrap_or(&q.path));
    let hash = Sha256::digest(&body).to_vec();
    let mut changes = Changes::begin(&state.db, me.user.id, me.token_id).await?;
    folder_exists(&mut changes, folder).await?;
    let path = free_path(&mut changes, folder, name).await?;
    changes.put_blob(&hash, &body).await?;
    let entry = changes.set(&path, EntryKind::File, Some(&hash), body.len() as i64, false, Utc::now()).await?;
    changes.commit().await?;
    Ok(Json(entry))
}

/// Download a file.
pub async fn download(State(state): State<AppState>, me: CurrentUser, Query(q): Query<PathQuery>) -> Result<Response, ApiError> {
    let data = sqlx::query_scalar!(
        "select b.data from sync_entries e join sync_blobs b on b.user_id = e.user_id and b.hash = e.hash
         where e.user_id = $1 and e.path = $2 and not e.deleted",
        me.user.id,
        q.path,
    )
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| ApiError::NotFound(format!("{} isn't there any more.", q.path)))?;
    let name = q.path.rsplit('/').next().unwrap_or(&q.path);
    let disposition = disposition(name);
    Ok(([(CONTENT_TYPE, content_type(name).to_string()), (CONTENT_DISPOSITION, disposition)], data).into_response())
}

/// A `Content-Disposition` that downloads as `name`.
pub(crate) fn disposition(name: &str) -> String {
    format!("attachment; filename=\"{}\"; filename*=UTF-8''{}", ascii_name(name), percent(name))
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("pdf") => "application/pdf",
        Some("epub") => "application/epub+zip",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        Some("tif" | "tiff") => "image/tiff",
        _ => "application/octet-stream",
    }
}

/// The name for browsers that only read `filename=`: ASCII, no quotes.
fn ascii_name(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' { c } else { '_' }).collect()
}

/// RFC 5987 percent-encoding, for `filename*=`.
fn percent(name: &str) -> String {
    name.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_tablet() {
        assert!(check_name("Notes 1.ink").is_ok());
        for bad in ["", " ", "a/b", "a\\b", ".hidden", "x.tmp", " pad", &"x".repeat(121)] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        assert_eq!(parent("Work/Sub/a.ink"), "Work/Sub");
        assert_eq!(parent("a.ink"), "");
    }

    #[test]
    fn downloads_name_the_file() {
        assert_eq!(percent("Été 1.pdf"), "%C3%89t%C3%A9%201.pdf");
        assert_eq!(ascii_name("Été \"1\".pdf"), "_t_ _1_.pdf");
        assert_eq!(content_type("Book.EPUB"), "application/epub+zip");
    }
}
