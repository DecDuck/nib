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
