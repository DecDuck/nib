//! Pictures of files for the web UI, drawn by nib-render, the code the
//! tablet draws with. Plain axum where they are images (not in the spec).
//!
//! - `GET /files/preview?path=`: a file card's picture. A notebook's first
//!   page, ruled if it is, its ink in colour; a map, all of it; a PDF's page it was left at
//!   (from its notes, `<file>.nib`); an EPUB's cover, or its first page.
//! - `GET /files/export?path=&scale=`: a map as a PNG download, all of it at
//!   `scale` (1: as the tablet shows it at 100 %).
//! - `GET /files/view?path=` (in the spec) and `GET /files/page?path=&page=&width=`:
//!   the viewer. A notebook is one page, all of it; a document's pages are
//!   laid out as the tablet's reader lays them out, with the notes' ink on.
//!
//! PDFs and EPUBs need the `documents` feature (MuPDF); without it they have
//! no pictures, like any other file (404).
//!
//! A picture is named by what it is drawn from (the file's hash, and its
//! notes' when they show): that is its `ETag`, so a browser asks again every
//! time (`no-cache`) and gets 304 until the file changes. Drawn ones are kept
//! in memory for a while, and so are the files they were drawn from (a
//! viewer asks for page after page of one), and only a few are drawn at once.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::Mutex;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_NONE_MATCH};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use oasgen::oasgen;
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::auth::CurrentUser;
use crate::error::ApiError;
use crate::models::{FileView, PageQuery, PathQuery, ViewKind};
use crate::state::AppState;
use crate::sync::hex;

/// Preview size in pixels: 4:5, like the tablet's file cards, and big
/// enough for the web UI's cards on a high-density screen.
pub const SIZE: (u32, u32) = (360, 450);
/// The widths viewer pages are drawn at: a request is rounded up to one.
pub const WIDTHS: [u32; 5] = [480, 800, 1200, 1600, 2000];
/// Bumped whenever pictures are drawn differently, so browsers don't keep
/// old ones.
const VERSION: u32 = 4;
/// Pictures kept in memory, in PNG bytes.
const KEEP: usize = 96 << 20;
/// Files kept in memory, to draw more pages of.
const KEEP_FILES: usize = 192 << 20;
/// Pictures drawn at once. A document is read whole into memory to draw it.
const AT_ONCE: usize = 2;
/// A document's notes: `<file>.nib`.
const SIDECAR: &str = ".nib";

/// What a file is drawn as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Notebook,
    /// A story map (the tablet's Maps app).
    Map,
    Pdf,
    Epub,
    /// A picture (its extension): MuPDF opens it as a one-page document.
    Image(&'static str),
}

/// The pictures shown, as the tablet's reader opens them.
const IMAGES: [&str; 7] = ["png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff"];

impl Kind {
    fn of(path: &str) -> Option<Kind> {
        match path.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
            "ink" => Some(Kind::Notebook),
            "map" => Some(Kind::Map),
            "pdf" if cfg!(feature = "documents") => Some(Kind::Pdf),
            "epub" if cfg!(feature = "documents") => Some(Kind::Epub),
            ext if cfg!(feature = "documents") => IMAGES.iter().find(|i| **i == ext).map(|i| Kind::Image(*i)),
            _ => None,
        }
    }

    #[cfg_attr(not(feature = "documents"), allow(dead_code))]
    fn ext(self) -> &'static str {
        match self {
            Kind::Notebook => "ink",
            Kind::Map => "map",
            Kind::Pdf => "pdf",
            Kind::Epub => "epub",
            Kind::Image(ext) => ext,
        }
    }

    fn view(self) -> ViewKind {
        match self {
            Kind::Notebook => ViewKind::Notebook,
            Kind::Map => ViewKind::Map,
            Kind::Pdf => ViewKind::Pdf,
            Kind::Epub => ViewKind::Epub,
            Kind::Image(_) => ViewKind::Image,
        }
    }
}

/// Drawn pictures, files read to draw them, pages counted, and the limit on
/// drawing.
pub struct Previews {
    png: Mutex<Kept<(Uuid, String)>>,
    files: Mutex<Kept<(Uuid, Vec<u8>)>>,
    views: Mutex<HashMap<(Uuid, String), FileView>>,
    drawing: Semaphore,
    /// Map exports: one at a time, and not in `drawing`'s way (a large one
    /// takes minutes).
    exports: std::sync::Arc<Semaphore>,
}

impl Default for Previews {
    fn default() -> Self {
        Previews {
            png: Mutex::new(Kept::new(KEEP)),
            files: Mutex::new(Kept::new(KEEP_FILES)),
            views: Mutex::default(),
            drawing: Semaphore::new(AT_ONCE),
            exports: std::sync::Arc::new(Semaphore::new(1)),
        }
    }
}

/// Bytes by key, oldest first out once over `limit`.
struct Kept<K> {
    limit: usize,
    bytes: HashMap<K, Bytes>,
    order: VecDeque<K>,
    total: usize,
}

impl<K: Eq + Hash + Clone> Kept<K> {
    fn new(limit: usize) -> Self {
        Kept { limit, bytes: HashMap::new(), order: VecDeque::new(), total: 0 }
    }

    fn get(&self, key: &K) -> Option<Bytes> {
        self.bytes.get(key).cloned()
    }

    fn keep(&mut self, key: K, data: Bytes) {
        if data.len() > self.limit || self.bytes.contains_key(&key) {
            return;
        }
        self.total += data.len();
        self.bytes.insert(key.clone(), data);
        self.order.push_back(key);
        while self.total > self.limit {
            let Some(old) = self.order.pop_front() else { break };
            if let Some(gone) = self.bytes.remove(&old) {
                self.total -= gone.len();
            }
        }
    }
}

impl Previews {
    fn get(&self, user: Uuid, etag: &str) -> Option<Bytes> {
        self.png.lock().unwrap().get(&(user, etag.to_string()))
    }

    fn keep(&self, user: Uuid, etag: &str, png: Bytes) {
        self.png.lock().unwrap().keep((user, etag.to_string()), png);
    }

    /// A file's contents, from memory or the database.
    async fn file(&self, db: &sqlx::PgPool, user: Uuid, hash: &[u8]) -> Result<Bytes, ApiError> {
        let key = (user, hash.to_vec());
        if let Some(data) = self.files.lock().unwrap().get(&key) {
            return Ok(data);
        }
        let data = Bytes::from(
            sqlx::query_scalar!("select data from sync_blobs where user_id = $1 and hash = $2", user, hash)
                .fetch_one(db)
                .await?,
        );
        self.files.lock().unwrap().keep(key, data.clone());
        Ok(data)
    }
}

/// Whether `If-None-Match` names `etag`.
fn matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|t| t.trim().trim_start_matches("W/"))
        .any(|t| t == etag || t == "*")
}

/// A file to draw: what it is, its contents' hash, and its notes' (a
/// document's, when it has some and they were asked for).
struct Found {
    kind: Kind,
    hash: Vec<u8>,
    notes: Option<Vec<u8>>,
}

async fn hash_of(state: &AppState, user: Uuid, path: &str) -> Result<Option<Vec<u8>>, ApiError> {
    Ok(sqlx::query_scalar!(
        "select hash from sync_entries where user_id = $1 and path = $2 and kind = 'file' and not deleted",
        user,
        path,
    )
    .fetch_optional(&state.db)
    .await?
    .flatten())
}

/// The file at `path`, with its notes if `with_notes` says so for its kind.
async fn find(state: &AppState, user: Uuid, path: &str, with_notes: fn(Kind) -> bool) -> Result<Found, ApiError> {
    let kind = Kind::of(path).ok_or_else(|| ApiError::NotFound(format!("There's no picture of {path}.")))?;
    let hash = hash_of(state, user, path).await?.ok_or_else(|| ApiError::NotFound(format!("{path} isn't there any more.")))?;
    let notes = if with_notes(kind) { hash_of(state, user, &format!("{path}{SIDECAR}")).await? } else { None };
    Ok(Found { kind, hash, notes })
}

/// A PNG reply named `etag` (a 304 when `png` is `None`).
fn reply(status: StatusCode, etag: &str, png: Option<Bytes>) -> Response {
    let head = [(ETAG, etag.to_string()), (CACHE_CONTROL, "private, no-cache".to_string())];
    match png {
        Some(png) => (status, head, [(CONTENT_TYPE, "image/png")], png).into_response(),
        None => (status, head).into_response(),
    }
}

/// Drawing a picture, once its file is read: run off the async workers.
type Draw = Box<dyn FnOnce() -> Result<Vec<u8>, String> + Send>;

/// Answer from what the browser or this server already has, or get the
/// drawing from `prepare` (which reads what it needs), run it a few at a
/// time, and keep what it drew.
async fn picture(
    state: &AppState,
    user: Uuid,
    etag: &str,
    headers: &HeaderMap,
    what: &str,
    prepare: impl AsyncFnOnce() -> Result<Draw, ApiError>,
) -> Result<Response, ApiError> {
    if matches(headers, etag) {
        return Ok(reply(StatusCode::NOT_MODIFIED, etag, None));
    }
    if let Some(png) = state.previews.get(user, etag) {
        return Ok(reply(StatusCode::OK, etag, Some(png)));
    }
    let _drawing = state.previews.drawing.acquire().await.map_err(|e| ApiError::Internal(e.to_string()))?;
    // Drawn by another request while this one waited.
    if let Some(png) = state.previews.get(user, etag) {
        return Ok(reply(StatusCode::OK, etag, Some(png)));
    }
    let draw = prepare().await?;
    let drawn = tokio::task::spawn_blocking(draw).await.map_err(|e| ApiError::Internal(e.to_string()))?;
    let png = Bytes::from(drawn.map_err(|e| {
        eprintln!("nib-server: no picture of {what}: {e}");
        ApiError::NotFound(format!("There's no picture of {what}."))
    })?);
    state.previews.keep(user, etag, png.clone());
    Ok(reply(StatusCode::OK, etag, Some(png)))
}

fn notes_tag(notes: &Option<Vec<u8>>) -> String {
    notes.as_deref().map_or_else(|| "0".to_string(), |n| hex(&n[..8]))
}

/// A preview of the file at `path`, as a PNG.
pub async fn preview(
    State(state): State<AppState>,
    me: CurrentUser,
    Query(q): Query<PathQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let user = me.user.id;
    // A PDF shows the page it was left at: its notes are part of the name.
    let found = find(&state, user, &q.path, |k| k == Kind::Pdf).await?;
    let etag = format!("\"v{VERSION}-{}x{}-{}-{}\"", SIZE.0, SIZE.1, hex(&found.hash), notes_tag(&found.notes));
    picture(&state, user, &etag, &headers, &q.path, async || {
        let data = state.previews.file(&state.db, user, &found.hash).await?;
        let page = match &found.notes {
            // Only the head of the notes says the page.
            Some(notes) => {
                let head = sqlx::query_scalar!(
                    "select substring(data from 1 for $3) from sync_blobs where user_id = $1 and hash = $2",
                    user,
                    notes,
                    nib_render::notes::HEAD as i32,
                )
                .fetch_one(&state.db)
                .await?
                .unwrap_or_default();
                nib_render::notes::page(&head)
            }
            None => 0,
        };
        let kind = found.kind;
        Ok(Box::new(move || draw_preview(kind, &data, page)) as Draw)
    })
    .await
}

/// A document's notes, decoded (empty: no notes, or notes it can't read).
async fn notes(state: &AppState, user: Uuid, found: &Found) -> Result<nib_render::notes::Notes, ApiError> {
    let Some(hash) = &found.notes else { return Ok(Default::default()) };
    let data = state.previews.file(&state.db, user, hash).await?;
    Ok(nib_render::notes::decode(&data).unwrap_or_default())
}

/// How many pages a file has, for the viewer. 404 for a file it can't show.
#[oasgen(operation_id = "file_view", tags("files"))]
pub async fn view(State(state): State<AppState>, me: CurrentUser, Query(q): Query<PathQuery>) -> Result<Json<FileView>, ApiError> {
    let user = me.user.id;
    let found = find(&state, user, &q.path, |k| !matches!(k, Kind::Notebook | Kind::Map)).await?;
    // The notes' font size lays an EPUB out, so they are part of the key.
    let key = (user, format!("{}-{}", hex(&found.hash), notes_tag(&found.notes)));
    if let Some(view) = state.previews.views.lock().unwrap().get(&key) {
        return Ok(Json(view.clone()));
    }
    let data = state.previews.file(&state.db, user, &found.hash).await?;
    let font_size = notes(&state, user, &found).await?.font_size;
    let kind = found.kind;
    let counted = {
        let _drawing = state.previews.drawing.acquire().await.map_err(|e| ApiError::Internal(e.to_string()))?;
        tokio::task::spawn_blocking(move || count(kind, &data, font_size))
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?
    };
    let counted = counted.map_err(|e| {
        eprintln!("nib-server: can't show {}: {e}", q.path);
        ApiError::NotFound(format!("{} can't be shown.", q.path))
    })?;
    let mut views = state.previews.views.lock().unwrap();
    if views.len() > 4096 {
        views.clear();
    }
    views.insert(key, counted.clone());
    Ok(Json(counted))
}

/// One page of a file for the viewer, as a PNG.
pub async fn page(
    State(state): State<AppState>,
    me: CurrentUser,
    Query(q): Query<PageQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let user = me.user.id;
    let found = find(&state, user, &q.path, |k| !matches!(k, Kind::Notebook | Kind::Map)).await?;
    let width = WIDTHS.iter().copied().find(|w| *w >= q.width).unwrap_or(WIDTHS[WIDTHS.len() - 1]);
    let etag = format!("\"v{VERSION}-p{}-w{width}-{}-{}\"", q.page, hex(&found.hash), notes_tag(&found.notes));
    let what = format!("page {} of {}", q.page + 1, q.path);
    picture(&state, user, &etag, &headers, &what, async || {
        let data = state.previews.file(&state.db, user, &found.hash).await?;
        let notes = notes(&state, user, &found).await?;
        let (kind, page) = (found.kind, q.page as usize);
        Ok(Box::new(move || draw_page(kind, &data, &notes, page, width)) as Draw)
    })
    .await
}

/// A map export: the map and the scale to draw it at.
#[derive(Debug, serde::Deserialize)]
pub struct ExportQuery {
    pub path: String,
    #[serde(default = "one")]
    pub scale: f32,
}

fn one() -> f32 {
    1.0
}

/// The scales a map is exported at.
pub const EXPORT_SCALES: [f32; 3] = [1.0, 2.0, 4.0];

/// All of a map as a PNG download (`<name>.png`), drawn at `scale` (one of
/// [`EXPORT_SCALES`]). Streamed as it is drawn, a strip at a time, so a large
/// one (up to `EXPORT_MAX` pixels across) is never all in memory; one export
/// at a time, apart from the previews. Not kept: rare, and can be large.
pub async fn export(State(state): State<AppState>, me: CurrentUser, Query(q): Query<ExportQuery>) -> Result<Response, ApiError> {
    let user = me.user.id;
    if !EXPORT_SCALES.contains(&q.scale) {
        return Err(ApiError::BadRequest(format!("A map is exported at 1x, 2x or 4x, not {}x.", q.scale)));
    }
    let found = find(&state, user, &q.path, |_| false).await?;
    if found.kind != Kind::Map {
        return Err(ApiError::BadRequest(format!("{} isn't a map.", q.path)));
    }
    let data = state.previews.file(&state.db, user, &found.hash).await?;
    let scale = q.scale;
    let map = tokio::task::spawn_blocking(move || nib_render::map::decode(&data))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map_err(|_| ApiError::NotFound(format!("{} can't be read as a map.", q.path)))?;
    // Refused before anything is sent: once the PNG streams, it can't be.
    let (w, h) = nib_render::map::picture_size(&map, scale);
    if w.max(h) > nib_render::map::EXPORT_MAX {
        let max = nib_render::map::EXPORT_MAX;
        return Err(ApiError::BadRequest(format!("{} at {scale}x would be {w} x {h} pixels, more than {max} across.", q.path)));
    }
    let turn = state.previews.exports.clone().acquire_owned().await.map_err(|e| ApiError::Internal(e.to_string()))?;
    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(4);
    let what = q.path.clone();
    tokio::task::spawn_blocking(move || {
        let _turn = turn;
        let mut out = std::io::BufWriter::with_capacity(1 << 20, Chunks(tx.clone()));
        let drawn = nib_render::map::export_png(&map, scale, &mut out).and_then(|_| std::io::Write::flush(&mut out));
        if let Err(e) = drawn {
            // Gone (the browser left) or failed: the download stops short.
            if e.kind() != std::io::ErrorKind::BrokenPipe {
                eprintln!("nib-server: export of {what} failed: {e}");
                let _ = tx.blocking_send(Err(e));
            }
        }
    });
    let body = axum::body::Body::from_stream(futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|c| (c, rx)) }));
    let file = q.path.rsplit('/').next().unwrap_or(&q.path);
    let name = format!("{}.png", file.strip_suffix(".map").unwrap_or(file));
    let disposition = crate::files::disposition(&name);
    Ok(([(CONTENT_TYPE, "image/png".to_string()), (axum::http::header::CONTENT_DISPOSITION, disposition)], body).into_response())
}

/// An export's bytes, sent on to the response as they are written. Fails
/// once nobody is listening, which stops the drawing.
struct Chunks(tokio::sync::mpsc::Sender<std::io::Result<Bytes>>);

impl std::io::Write for Chunks {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.blocking_send(Ok(Bytes::copy_from_slice(buf))).map_err(|_| std::io::ErrorKind::BrokenPipe)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Draw a file card's picture ([`SIZE`]) as a PNG; `page` for a PDF.
fn draw_preview(kind: Kind, data: &[u8], page: usize) -> Result<Vec<u8>, String> {
    match kind {
        Kind::Notebook => {
            let notebook = nib_render::notebook::decode(data).map_err(|e| e.to_string())?;
            nib_render::preview::page(&notebook, SIZE).png().map_err(|e| e.to_string())
        }
        Kind::Map => {
            let map = nib_render::map::decode(data).map_err(|e| e.to_string())?;
            nib_render::map::preview(&map, SIZE).png().map_err(|e| e.to_string())
        }
        #[cfg(feature = "documents")]
        Kind::Pdf | Kind::Epub | Kind::Image(_) => {
            use nib_render::document::{Source, thumbnail};
            thumbnail(Source::Bytes(data, kind.ext()), page, SIZE)?.png().map_err(|e| e.to_string())
        }
        #[cfg(not(feature = "documents"))]
        Kind::Pdf | Kind::Epub | Kind::Image(_) => {
            let _ = page;
            Err(NO_DOCUMENTS.into())
        }
    }
}

#[cfg(not(feature = "documents"))]
const NO_DOCUMENTS: &str = "PDF, EPUB and image pictures aren't in this build (the documents feature)";

/// A file's pages, as the viewer shows them.
fn count(kind: Kind, data: &[u8], font_size: f32) -> Result<FileView, String> {
    match kind {
        Kind::Notebook => {
            let notebook = nib_render::notebook::decode(data).map_err(|e| e.to_string())?;
            // Drawn small, for its shape.
            let small = nib_render::preview::whole(&notebook, 100);
            Ok(FileView { kind: kind.view(), pages: 1, aspect: small.height as f32 / small.width as f32 })
        }
        Kind::Map => {
            let map = nib_render::map::decode(data).map_err(|e| e.to_string())?;
            let (w, h) = nib_render::map::picture_size(&map, 1.0);
            Ok(FileView { kind: kind.view(), pages: 1, aspect: h as f32 / w as f32 })
        }
        #[cfg(feature = "documents")]
        Kind::Pdf | Kind::Epub | Kind::Image(_) => {
            use nib_render::document::{Source, info};
            let about = info(Source::Bytes(data, kind.ext()), font_size)?;
            Ok(FileView { kind: kind.view(), pages: about.pages as u32, aspect: about.aspect })
        }
        #[cfg(not(feature = "documents"))]
        Kind::Pdf | Kind::Epub | Kind::Image(_) => {
            let _ = font_size;
            Err(NO_DOCUMENTS.into())
        }
    }
}

/// Draw `page` of a file `width` pixels wide as a PNG, with a document's
/// `notes` on it.
fn draw_page(kind: Kind, data: &[u8], notes: &nib_render::notes::Notes, page: usize, width: u32) -> Result<Vec<u8>, String> {
    match kind {
        Kind::Notebook if page == 0 => {
            let notebook = nib_render::notebook::decode(data).map_err(|e| e.to_string())?;
            nib_render::preview::whole(&notebook, width).png().map_err(|e| e.to_string())
        }
        Kind::Notebook => Err(format!("a notebook has one page, not {}", page + 1)),
        Kind::Map if page == 0 => {
            let map = nib_render::map::decode(data).map_err(|e| e.to_string())?;
            nib_render::map::picture(&map, width).png().map_err(|e| e.to_string())
        }
        Kind::Map => Err(format!("a map has one page, not {}", page + 1)),
        #[cfg(feature = "documents")]
        Kind::Pdf | Kind::Epub | Kind::Image(_) => {
            use nib_render::document::{Source, page_image};
            page_image(Source::Bytes(data, kind.ext()), page, width, notes.font_size, notes.strokes(page), &notes.layers)?
                .png()
                .map_err(|e| e.to_string())
        }
        #[cfg(not(feature = "documents"))]
        Kind::Pdf | Kind::Epub | Kind::Image(_) => {
            let _ = (notes, width);
            Err(NO_DOCUMENTS.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn kinds_by_extension() {
        assert_eq!(Kind::of("Work/Notes.INK"), Some(Kind::Notebook));
        assert_eq!(Kind::of("Campaign/Westmarch.map"), Some(Kind::Map));
        assert_eq!(Kind::of("Book.pdf").is_some(), cfg!(feature = "documents"));
        assert_eq!(Kind::of("Book.pdf.nib"), None);
        assert_eq!(Kind::of("Trip/Coast.JPG").is_some(), cfg!(feature = "documents"));
        assert_eq!(Kind::of("README"), None);
    }

    #[test]
    fn if_none_match_lists_and_weak_tags() {
        let mut headers = HeaderMap::new();
        assert!(!matches(&headers, "\"a\""));
        headers.insert(IF_NONE_MATCH, HeaderValue::from_static("\"b\", W/\"a\""));
        assert!(matches(&headers, "\"a\""));
        assert!(!matches(&headers, "\"c\""));
    }

    #[test]
    fn keeps_the_newest_within_the_limit() {
        let mut kept = Kept::new(100);
        let big = Bytes::from(vec![0u8; 51]);
        kept.keep((Uuid::nil(), "a"), big.clone());
        kept.keep((Uuid::nil(), "b"), big.clone());
        assert!(kept.get(&(Uuid::nil(), "a")).is_none(), "the oldest went");
        assert!(kept.get(&(Uuid::nil(), "b")).is_some());
        assert!(kept.get(&(Uuid::max(), "b")).is_none(), "per user");
        kept.keep((Uuid::nil(), "huge"), Bytes::from(vec![0u8; 101]));
        assert!(kept.get(&(Uuid::nil(), "huge")).is_none(), "too big to keep");
    }

    #[test]
    fn draws_notebooks() {
        let empty = nib_render::notebook::encode(&Default::default());
        let png = draw_preview(Kind::Notebook, &empty, 0).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        assert!(draw_preview(Kind::Notebook, b"not a notebook", 0).is_err());
        let view = count(Kind::Notebook, &empty, 0.0).unwrap();
        assert_eq!((view.kind, view.pages), (ViewKind::Notebook, 1));
        assert!((view.aspect - std::f32::consts::SQRT_2).abs() < 0.02, "an A4 page");
        let notes = Default::default();
        assert!(draw_page(Kind::Notebook, &empty, &notes, 0, 800).unwrap().starts_with(b"\x89PNG"));
        assert!(draw_page(Kind::Notebook, &empty, &notes, 1, 800).is_err());
    }

    #[test]
    fn draws_maps() {
        let mut map = nib_render::map::Map::new(3);
        map.paint_land(0.0, 0.0, 300.0, true);
        let data = nib_render::map::encode(&map);
        assert!(draw_preview(Kind::Map, &data, 0).unwrap().starts_with(b"\x89PNG"));
        assert!(draw_preview(Kind::Map, b"not a map", 0).is_err());
        let view = count(Kind::Map, &data, 0.0).unwrap();
        assert_eq!((view.kind, view.pages), (ViewKind::Map, 1));
        assert!((view.aspect - 1.0).abs() < 0.02, "a round island: {}", view.aspect);
        let notes = Default::default();
        assert!(draw_page(Kind::Map, &data, &notes, 0, 800).unwrap().starts_with(b"\x89PNG"));
        assert!(draw_page(Kind::Map, &data, &notes, 1, 800).is_err());
    }
}
