//! Sync: every device signed in to an account has the same library.
//!
//! The server keeps each user's library as entries by path (`sync_entries`:
//! a file with the SHA-256 of its contents, a folder, or a tombstone for a
//! deleted one) and the contents by hash (`sync_blobs`). Every change takes
//! the user's next change number (`users.sync_rev`), so a device keeps one
//! number, the last change it has seen, and asks for what came after it.
//!
//! - `GET /sync/changes?since=N`: entries changed after N, oldest first, a
//!   page at a time.
//! - `POST /sync/blobs/missing`: which of these hashes the server lacks.
//!   `PUT /sync/blobs/{hash}` uploads one (the body must hash to it),
//!   `GET /sync/blobs/{hash}` downloads one. Plain axum, not in the spec:
//!   they are raw bytes.
//! - `POST /sync/push`: changes from the device. Each names the `rev` it was
//!   made to (`base_rev`); if the path changed since, it is a conflict, and
//!   the device gets what the server has to settle it with. Nothing is ever
//!   overwritten unseen. A change to what the server already has is taken
//!   whatever its `base_rev`.
//!
//! Pushed changes are announced on the live connection (`live.rs`), so other
//! devices fetch them at once. Contents no entry uses any more are deleted a
//! day later ([`collect_garbage`]), so a file deleted and restored within the
//! day isn't uploaded again.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use oasgen::oasgen;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::CurrentUser;
use crate::error::ApiError;
use crate::live::{self, Event};
use crate::models::{
    EntryKind, MissingBlobsRequest, MissingBlobsResponse, SyncChange, SyncChanges, SyncChangesQuery, SyncEntry,
    SyncPushRequest, SyncPushResponse, SyncResult, SyncStatus,
};
use crate::state::AppState;

/// Largest file synced.
pub const MAX_BLOB: usize = 256 << 20;
/// Entries per page of changes.
const PAGE: i64 = 500;
/// Most changes or hashes in one request.
const MAX_BATCH: usize = 1000;
/// Longest path, in bytes.
const MAX_PATH: usize = 1024;

/// 64 hex digits → 32 bytes.
pub fn parse_hash(hex: &str) -> Option<Vec<u8>> {
    if hex.len() != 64 {
        return None;
    }
    (0..32).map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()).collect()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A path the server keeps: relative, `/`-separated, no empty, `.` or `..`
/// parts, no backslashes or control characters.
pub fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH
        && !path.chars().any(|c| c == '\\' || c.is_control())
        && path.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

/// A row of `sync_entries`, as the API shows it.
pub(crate) struct Row {
    pub(crate) path: String,
    pub(crate) kind: String,
    pub(crate) hash: Option<Vec<u8>>,
    pub(crate) size: i64,
    pub(crate) deleted: bool,
    pub(crate) rev: i64,
    pub(crate) modified: DateTime<Utc>,
    pub(crate) device_id: Option<Uuid>,
}

impl From<Row> for SyncEntry {
    fn from(r: Row) -> Self {
        SyncEntry {
            path: r.path,
            kind: EntryKind::parse(&r.kind),
            hash: r.hash.as_deref().map(hex),
            size: r.size,
            deleted: r.deleted,
            rev: r.rev,
            modified: r.modified,
            device: r.device_id,
        }
    }
}

/// What changed in your library after `since`, oldest first.
#[oasgen(operation_id = "sync_changes", tags("sync"))]
pub async fn changes(
    State(state): State<AppState>,
    me: CurrentUser,
    Query(q): Query<SyncChangesQuery>,
) -> Result<Json<SyncChanges>, ApiError> {
    let mut rows = sqlx::query_as!(
        Row,
        "select path, kind, hash, size, deleted, rev, modified, device_id from sync_entries
         where user_id = $1 and rev > $2 order by rev limit $3",
        me.user.id,
        q.since,
        PAGE + 1,
    )
    .fetch_all(&state.db)
    .await?;
    let more = rows.len() as i64 > PAGE;
    rows.truncate(PAGE as usize);
    let rev = match rows.last() {
        Some(r) => r.rev,
        // Nothing new: the newest change (lower than `since` if the server's
        // library was reset, which tells the device to start over).
        None => sqlx::query_scalar!("select sync_rev from users where id = $1", me.user.id).fetch_one(&state.db).await?,
    };
    Ok(Json(SyncChanges { entries: rows.into_iter().map(Into::into).collect(), rev, more }))
}

/// Which of these contents the server doesn't have. Those it has are kept
/// for at least another day, so they can be pushed without uploading.
#[oasgen(operation_id = "sync_missing_blobs", tags("sync"))]
pub async fn missing_blobs(
    State(state): State<AppState>,
    me: CurrentUser,
    Json(req): Json<MissingBlobsRequest>,
) -> Result<Json<MissingBlobsResponse>, ApiError> {
    if req.hashes.len() > MAX_BATCH {
        return Err(ApiError::BadRequest(format!("at most {MAX_BATCH} hashes at a time")));
    }
    let hashes = req
        .hashes
        .iter()
        .map(|h| parse_hash(h).ok_or_else(|| ApiError::BadRequest(format!("{h} isn't a SHA-256 hash"))))
        .collect::<Result<Vec<_>, _>>()?;
    let found = sqlx::query_scalar!(
        "update sync_blobs set created_at = now() where user_id = $1 and hash = any($2) returning hash",
        me.user.id,
        &hashes,
    )
    .fetch_all(&state.db)
    .await?;
    let missing = hashes.iter().filter(|h| !found.contains(h)).map(|h| hex(h)).collect();
    Ok(Json(MissingBlobsResponse { missing }))
}

/// Upload contents: the body, which must hash to `hash`.
pub async fn put_blob(
    State(state): State<AppState>,
    me: CurrentUser,
    Path(hash): Path<String>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let want = parse_hash(&hash).ok_or_else(|| ApiError::BadRequest(format!("{hash} isn't a SHA-256 hash")))?;
    if Sha256::digest(&body).as_slice() != want.as_slice() {
        return Err(ApiError::BadRequest("the contents don't match the hash (did the file change?)".into()));
    }
    store_blob(&state.db, me.user.id, &want, &body).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Store contents for `user` (they must hash to `hash`).
pub async fn store_blob(db: impl sqlx::PgExecutor<'_>, user: Uuid, hash: &[u8], data: &[u8]) -> Result<(), ApiError> {
    sqlx::query!(
        "insert into sync_blobs (user_id, hash, size, data) values ($1, $2, $3, $4)
         on conflict (user_id, hash) do update set created_at = now()",
        user,
        hash,
        data.len() as i64,
        data,
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Download contents.
pub async fn get_blob(State(state): State<AppState>, me: CurrentUser, Path(hash): Path<String>) -> Result<Response, ApiError> {
    let want = parse_hash(&hash).ok_or_else(|| ApiError::BadRequest(format!("{hash} isn't a SHA-256 hash")))?;
    let data = sqlx::query_scalar!("select data from sync_blobs where user_id = $1 and hash = $2", me.user.id, want)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("no contents {hash}")))?;
    Ok(([(CONTENT_TYPE, "application/octet-stream")], data).into_response())
}

/// Changes to one user's library, in one transaction. The user's change
/// counter stays locked from [`begin`](Self::begin) to
/// [`commit`](Self::commit), so one user's changes go one at a time and
/// become visible in order; `commit` announces them on the live connection.
pub struct Changes {
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    user: Uuid,
    device: Uuid,
    start: i64,
    rev: i64,
}

impl Changes {
    /// Changes by `device` (a token) to `user`'s library.
    pub async fn begin(db: &PgPool, user: Uuid, device: Uuid) -> Result<Self, ApiError> {
        let mut tx = db.begin().await?;
        let start = sqlx::query_scalar!("select sync_rev from users where id = $1 for update", user).fetch_one(&mut *tx).await?;
        Ok(Changes { tx, user, device, start, rev: start })
    }

    /// The entry at `path`, locked until commit.
    pub async fn get(&mut self, path: &str) -> Result<Option<SyncEntry>, ApiError> {
        let row = sqlx::query_as!(
            Row,
            "select path, kind, hash, size, deleted, rev, modified, device_id from sync_entries
             where user_id = $1 and path = $2 for update",
            self.user,
            path,
        )
        .fetch_optional(&mut *self.tx)
        .await?;
        Ok(row.map(Into::into))
    }

    /// The live (not deleted) entries inside folder `folder`, at any depth,
    /// locked until commit. Outermost first.
    pub async fn inside(&mut self, folder: &str) -> Result<Vec<SyncEntry>, ApiError> {
        let rows = sqlx::query_as!(
            Row,
            "select path, kind, hash, size, deleted, rev, modified, device_id from sync_entries
             where user_id = $1 and starts_with(path, $2) and not deleted order by path for update",
            self.user,
            format!("{folder}/"),
        )
        .fetch_all(&mut *self.tx)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    /// The size of contents the server has, kept from being deleted until commit.
    pub async fn blob_size(&mut self, hash: &[u8]) -> Result<Option<i64>, ApiError> {
        let size = sqlx::query_scalar!("select size from sync_blobs where user_id = $1 and hash = $2 for key share", self.user, hash)
            .fetch_optional(&mut *self.tx)
            .await?;
        Ok(size)
    }

    /// Store contents (they must hash to `hash`).
    pub async fn put_blob(&mut self, hash: &[u8], data: &[u8]) -> Result<(), ApiError> {
        store_blob(&mut *self.tx, self.user, hash, data).await
    }

    /// Make `path` this, as the next change. A file's contents must be on the
    /// server (see [`blob_size`](Self::blob_size)).
    #[allow(clippy::too_many_arguments)]
    pub async fn set(
        &mut self,
        path: &str,
        kind: EntryKind,
        hash: Option<&[u8]>,
        size: i64,
        deleted: bool,
        modified: DateTime<Utc>,
    ) -> Result<SyncEntry, ApiError> {
        self.rev += 1;
        let entry = sqlx::query_as!(
            Row,
            "insert into sync_entries (user_id, path, kind, hash, size, deleted, rev, modified, device_id)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             on conflict (user_id, path) do update set kind = excluded.kind, hash = excluded.hash, size = excluded.size,
                 deleted = excluded.deleted, rev = excluded.rev, modified = excluded.modified, device_id = excluded.device_id
             returning path, kind, hash, size, deleted, rev, modified, device_id",
            self.user,
            path,
            kind.as_str(),
            hash,
            size,
            deleted,
            self.rev,
            modified,
            self.device,
        )
        .fetch_one(&mut *self.tx)
        .await?;
        Ok(entry.into())
    }

    /// Delete `path` (a tombstone, so devices hear of it).
    pub async fn delete(&mut self, entry: &SyncEntry) -> Result<SyncEntry, ApiError> {
        self.set(&entry.path, entry.kind, None, 0, true, Utc::now()).await
    }

    /// Keep the changes and tell the user's devices.
    pub async fn commit(mut self) -> Result<(), ApiError> {
        if self.rev != self.start {
            sqlx::query!("update users set sync_rev = $1 where id = $2", self.rev, self.user).execute(&mut *self.tx).await?;
            live::publish(&mut *self.tx, self.user, Event::Sync { rev: self.rev, device: Some(self.device) }).await?;
        }
        self.tx.commit().await?;
        Ok(())
    }
}

/// Changes from a device, each taken or not on its own: see the module docs.
#[oasgen(operation_id = "sync_push", tags("sync"))]
pub async fn push(
    State(state): State<AppState>,
    me: CurrentUser,
    Json(req): Json<SyncPushRequest>,
) -> Result<Json<SyncPushResponse>, ApiError> {
    if req.changes.len() > MAX_BATCH {
        return Err(ApiError::BadRequest(format!("at most {MAX_BATCH} changes at a time")));
    }
    let mut changes = Changes::begin(&state.db, me.user.id, me.token_id).await?;
    let mut results = Vec::with_capacity(req.changes.len());
    for change in req.changes {
        results.push(apply(&mut changes, change).await?);
    }
    changes.commit().await?;
    Ok(Json(SyncPushResponse { results }))
}

async fn apply(changes: &mut Changes, c: SyncChange) -> Result<SyncResult, ApiError> {
    let result = |status, entry: Option<SyncEntry>| SyncResult { path: c.path.clone(), status, entry };
    let is_file = c.kind == EntryKind::File && !c.deleted;
    let hash = match (&c.hash, is_file) {
        (Some(h), true) => parse_hash(h),
        (None, false) => None,
        _ => return Ok(result(SyncStatus::Refused, None)),
    };
    if !valid_path(&c.path) || (is_file && hash.is_none()) {
        return Ok(result(SyncStatus::Refused, None));
    }
    let current = changes.get(&c.path).await?;
    // Already so: nothing to change, whatever it was based on.
    let same = match &current {
        Some(e) => e.deleted == c.deleted && (c.deleted || (e.kind == c.kind && e.hash == c.hash)),
        None => c.deleted,
    };
    if same {
        return Ok(result(SyncStatus::Applied, current));
    }
    if c.base_rev != current.as_ref().map_or(0, |e| e.rev) {
        return Ok(result(SyncStatus::Conflict, current));
    }
    // A folder goes only once everything in it has.
    if c.kind == EntryKind::Folder && c.deleted && !changes.inside(&c.path).await?.is_empty() {
        return Ok(result(SyncStatus::Conflict, current));
    }
    let mut size = 0;
    if let Some(hash) = &hash {
        let Some(s) = changes.blob_size(hash).await? else { return Ok(result(SyncStatus::Missing, None)) };
        size = s;
    }
    let entry = changes.set(&c.path, c.kind, hash.as_deref(), size, c.deleted, c.modified).await?;
    Ok(result(SyncStatus::Applied, Some(entry)))
}

/// Delete contents no entry has used for a day. Returns how many went.
pub async fn collect_garbage(db: &PgPool) -> Result<u64, sqlx::Error> {
    let done = sqlx::query!(
        "delete from sync_blobs b where created_at < now() - interval '1 day'
         and not exists (select 1 from sync_entries e where e.user_id = b.user_id and e.hash = b.hash)"
    )
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_round_trip() {
        let h = hex(&Sha256::digest(b"ink"));
        assert_eq!(h.len(), 64);
        assert_eq!(parse_hash(&h).map(|b| hex(&b)), Some(h));
        assert!(parse_hash("abc").is_none());
        assert!(parse_hash(&"g".repeat(64)).is_none());
    }

    #[test]
    fn paths_stay_inside_the_library() {
        for ok in ["a.ink", "Work/Notebook 1.ink", "Work/doc.pdf.nib", ".hidden"] {
            assert!(valid_path(ok), "{ok}");
        }
        for bad in ["", "/a", "a/", "a//b", "../a", "a/./b", "a\\b", "a\nb"] {
            assert!(!valid_path(bad), "{bad:?}");
        }
    }
}
