use chrono::{DateTime, Utc};
use oasgen::OaSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct HealthResponse {
    pub status: String,
}

/// What a user may do. Admins manage users; everyone else only themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, OaSchema, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "role", rename_all = "lowercase")]
pub enum Role {
    Admin,
    User,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct User {
    pub id: Uuid,
    pub email: String,
    pub name: String,
    pub role: Role,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
    /// What is signing in, e.g. "laptop"; shown in the list of sign-ins.
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct LoginResponse {
    /// Send as `Authorization: Bearer <token>`.
    pub token: String,
    pub user: User,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct Revoked {
    pub revoked: bool,
}

/// Change your own password.
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

/// Set another user's password. Admins only.
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct SetPasswordRequest {
    pub new_password: String,
}

/// A language model the server is set up to ask (`NIB_AI_CONFIG`).
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct AiModel {
    /// `<provider>/<model>`, e.g. `anthropic/claude-opus-5-5`.
    pub id: String,
    pub label: String,
}

/// The models the Ask brush can use, and which one you use.
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct AiModels {
    /// Empty when the server has none set up: the Ask brush then can't answer.
    pub models: Vec<AiModel>,
    /// Used when you haven't picked one.
    pub default: Option<String>,
    /// Your pick; null = the default.
    pub selected: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct SetModelRequest {
    /// One of `AiModels.models`, or null for the default.
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct PasswordChanged {
    /// Password sign-ins ended by the change (devices stay signed in).
    pub sessions_ended: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct ListUsersResponse {
    pub users: Vec<User>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct CreateUserRequest {
    pub email: String,
    pub name: String,
    pub password: String,
    /// Defaults to `user`.
    pub role: Option<Role>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct CreateDeviceCodeRequest {
    /// The device's name, shown when approving it and in the list of devices.
    pub label: String,
}

/// A pending tablet sign-in. The tablet shows `user_code` and
/// `verification_uri`, then polls `/devices/token` with `device_code` every
/// `interval` seconds until it is approved or `expires_in` seconds pass.
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct DeviceCode {
    /// Secret: only the device knows it.
    pub device_code: String,
    /// Short, for a person to type, e.g. "BCDF-GHJK".
    pub user_code: String,
    pub verification_uri: String,
    /// `verification_uri` with the code filled in: for a QR code.
    pub verification_uri_complete: String,
    pub expires_in: u32,
    pub interval: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct ApproveDeviceRequest {
    /// As shown on the device; case and the dash don't matter.
    pub user_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct DeviceApproval {
    /// The device that was signed in.
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct DeviceTokenRequest {
    pub device_code: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, OaSchema)]
#[serde(rename_all = "lowercase")]
pub enum DeviceStatus {
    /// Not approved yet: poll again after `interval`.
    Pending,
    /// Signed in: `token` and `user` are set. The code is used up.
    Approved,
    /// Nobody approved it in time: ask for a new code.
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct DeviceTokenResponse {
    pub status: DeviceStatus,
    pub token: Option<String>,
    pub user: Option<User>,
}

/// A device signed in to the caller's account.
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct Device {
    pub id: Uuid,
    pub label: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct ListDevicesResponse {
    pub devices: Vec<Device>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct InstallRequest {
    /// The tablet's name, shown in the list of devices. Defaults to "Paper Pro".
    pub label: Option<String>,
}

/// A single-use link that sets a tablet up over USB (see `install.rs`).
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct InstallLink {
    pub url: String,
    /// For macOS and Linux (and PowerShell 7).
    pub command: String,
    /// For Windows: the same through cmd, whose pipe keeps the bytes intact.
    pub command_windows: String,
    pub expires_in: u32,
    /// Whether the script installs nib too, or only signs an installed nib in.
    pub installs_nib: bool,
}

/// The nib build tablets can install from this server (see `updates.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, OaSchema)]
pub struct TabletUpdate {
    /// The build's name, as nib shows it in Settings > About: a commit and
    /// when it was built, e.g. `0e55c4a 2026-12-14 01:30`.
    pub version: String,
    /// SHA-256 of the bundle, in hex: what `/updates/tablet/bundle` sends.
    pub sha256: String,
    /// The bundle's size in bytes.
    pub size: u64,
    pub published_at: DateTime<Utc>,
}

/// What a synced path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, OaSchema)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    File,
    Folder,
}

impl EntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EntryKind::File => "file",
            EntryKind::Folder => "folder",
        }
    }

    pub fn parse(s: &str) -> Self {
        if s == "folder" { EntryKind::Folder } else { EntryKind::File }
    }
}

/// One path in your library as the server has it: a file, a folder, or a
/// deleted one (so devices learn of the delete).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, OaSchema)]
pub struct SyncEntry {
    /// Relative to the library root, `/`-separated.
    pub path: String,
    pub kind: EntryKind,
    /// SHA-256 of the contents, 64 hex digits. Files only, and not once deleted.
    pub hash: Option<String>,
    pub size: i64,
    pub deleted: bool,
    /// The change that left it this way: send it back as `base_rev` to change it again.
    pub rev: i64,
    /// When the device says it changed.
    pub modified: DateTime<Utc>,
    /// The device that changed it; null for one since signed out.
    pub device: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct SyncChangesQuery {
    /// Changes after this one (left out or 0: everything).
    #[serde(default)]
    pub since: i64,
}

/// What changed in your library, oldest change first.
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct SyncChanges {
    pub entries: Vec<SyncEntry>,
    /// Ask from here next time.
    pub rev: i64,
    /// More changes are waiting: ask again from `rev`.
    pub more: bool,
}

/// A path changed on a device.
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct SyncChange {
    pub path: String,
    pub kind: EntryKind,
    /// The contents' SHA-256 (hex), uploaded first. Files only, not when deleted.
    pub hash: Option<String>,
    pub size: i64,
    pub deleted: bool,
    pub modified: DateTime<Utc>,
    /// The `rev` of the entry this change was made to; 0 for a path the device
    /// hasn't had from the server.
    pub base_rev: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct SyncPushRequest {
    pub changes: Vec<SyncChange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, OaSchema)]
#[serde(rename_all = "lowercase")]
pub enum SyncStatus {
    /// Taken: `entry` is the path as it is now.
    Applied,
    /// The path changed since `base_rev`: `entry` is what the server has.
    /// Settle it with what you have, then push again.
    Conflict,
    /// The server doesn't have the contents: upload them, then push again.
    Missing,
    /// Not a path the server keeps (empty, `..`, too long, a folder with
    /// files in it being deleted).
    Refused,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct SyncResult {
    pub path: String,
    pub status: SyncStatus,
    pub entry: Option<SyncEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct SyncPushResponse {
    /// One per change, in order.
    pub results: Vec<SyncResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct MissingBlobsRequest {
    /// SHA-256 hashes, hex.
    pub hashes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct MissingBlobsResponse {
    /// The ones the server doesn't have: upload them with `PUT /sync/blobs/{hash}`.
    pub missing: Vec<String>,
}

/// Your library as it is now: every file and folder (not deleted ones).
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct FileList {
    /// By path.
    pub entries: Vec<SyncEntry>,
    /// The newest change: the live connection's `sync` events carry the same number.
    pub rev: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct NewFolderRequest {
    /// The new folder's path; its parent must exist.
    pub path: String,
}

/// Move or rename a file or folder (with everything in it, and a file's notes).
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct MoveRequest {
    pub from: String,
    /// The whole new path; its folder must exist and the name be free.
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct DeleteRequest {
    /// Files and folders (with everything in them, and a file's notes).
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct FilesChanged {
    /// Paths changed, notes and what was in folders included.
    pub changed: i64,
}

/// A library path, for a query string.
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct PathQuery {
    pub path: String,
}

/// What the web UI's viewer shows of a file (`previews.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, OaSchema)]
#[serde(rename_all = "lowercase")]
pub enum ViewKind {
    Notebook,
    Map,
    Pdf,
    Epub,
    Image,
}

/// A file's pages, for the viewer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, OaSchema)]
pub struct FileView {
    pub kind: ViewKind,
    /// A notebook is one page, as tall as what is written on it.
    pub pages: u32,
    /// The first page's height over its width, to make room for pages
    /// before they arrive.
    pub aspect: f32,
}

/// One page of a file, `width` pixels wide (rounded up to one of a few
/// widths, so pages are drawn once for many screens).
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct PageQuery {
    pub path: String,
    /// From 0.
    #[serde(default)]
    pub page: u32,
    #[serde(default)]
    pub width: u32,
}

/// An Outline collection (`outline.rs`).
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct OutlineCollection {
    pub id: String,
    pub name: String,
    /// Its description's first line, as plain text.
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct OutlineCollections {
    /// By name.
    pub collections: Vec<OutlineCollection>,
}

/// A document in a collection's list.
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct OutlineEntry {
    pub id: String,
    pub title: String,
    /// How deep it nests under other documents: 0 at the top.
    pub depth: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct OutlineTree {
    /// The collection's name.
    pub collection: String,
    /// In the collection's order, each followed by the documents under it.
    pub documents: Vec<OutlineEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct OutlineSearchQuery {
    pub query: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct OutlineHit {
    pub id: String,
    pub title: String,
    /// The collection's name.
    pub collection: String,
    /// Text around the match, plain.
    pub context: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct OutlineHits {
    /// Best first.
    pub hits: Vec<OutlineHit>,
}

/// A piece of a document: plain text, and what kind of piece it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, OaSchema)]
pub struct OutlineBlock {
    /// h1, h2, h3, p, item, quote, code, row (of a table, cells joined by
    /// " · ") or rule (no text).
    pub kind: String,
    /// May hold line breaks.
    pub text: String,
    /// Items: how deep the list nests, from 0.
    pub depth: i32,
    /// Items: "•", "3." (ordered), or "todo" / "done" (a check box).
    pub mark: String,
}

/// A link to another document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, OaSchema)]
pub struct OutlineLink {
    /// For `GET /outline/documents/{id}`.
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct OutlineDocument {
    pub id: String,
    pub title: String,
    /// The collection's name.
    pub collection: String,
    /// When it last changed: YYYY-MM-DD.
    pub updated: String,
    pub blocks: Vec<OutlineBlock>,
    /// The documents it links to, in order, each once.
    pub links: Vec<OutlineLink>,
}

/// One stroke of the pen: its points, in the tablet's pixels.
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct HandwritingStroke {
    pub x: Vec<f32>,
    pub y: Vec<f32>,
    /// When each point was made, in milliseconds since 1970 (or empty).
    #[serde(default)]
    pub t: Vec<i64>,
}

/// Handwriting to read (`handwriting.rs`).
#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct HandwritingRequest {
    pub strokes: Vec<HandwritingStroke>,
    /// The tablet's pixels to the inch.
    pub dpi: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct HandwritingText {
    /// What was written, on one line.
    pub text: String,
    /// What read it: `myscript`, or the model's id.
    pub engine: String,
}
