//! Signing a tablet in with a short code: the OAuth device flow (RFC 8628),
//! simplified.
//!
//! 1. The tablet asks for a code (`POST /devices/codes`) and shows the short
//!    `user_code` and where to type it.
//! 2. The person types it in while signed in (`POST /devices/approve`): the
//!    web UI's `/link` page, which `verification_uri` points at.
//! 3. The tablet polls `POST /devices/token` with its secret `device_code`
//!    until it gets a token. The code then is used up.
//!
//! The tablet never handles a password, and its token can be revoked on its
//! own.

use axum::Json;
use axum::extract::{Path, State};
use chrono::{Duration, Utc};
use oasgen::oasgen;
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{self, CurrentUser};
use crate::error::{ApiError, is_unique_violation};
use crate::models::{
    ApproveDeviceRequest, CreateDeviceCodeRequest, Device, DeviceApproval, DeviceCode, DeviceStatus,
    DeviceTokenRequest, DeviceTokenResponse, ListDevicesResponse, Revoked, Role, User,
};
use crate::state::AppState;

/// How long a code can wait to be typed in.
pub const CODE_MINUTES: i64 = 10;
/// Seconds the tablet waits between polls.
pub const POLL_SECONDS: u32 = 5;

/// Letters a user code is made of: no vowels (so no words), no 0/O or 1/I.
const ALPHABET: &[u8; 20] = b"BCDFGHJKLMNPQRSTVWXZ";
const CODE_LEN: usize = 8;

/// A random user code, e.g. "BCDFGHJK" (shown as "BCDF-GHJK").
fn user_code() -> String {
    let mut code = String::with_capacity(CODE_LEN);
    let mut byte = [0u8; 1];
    while code.len() < CODE_LEN {
        getrandom::fill(&mut byte).expect("system RNG failed");
        // 240 = 12 * 20: anything above would make some letters likelier.
        if byte[0] < 240 {
            code.push(ALPHABET[(byte[0] % 20) as usize] as char);
        }
    }
    code
}

/// A code as typed: case, spaces and the dash don't matter.
pub fn normalize(code: &str) -> String {
    code.chars().map(|c| c.to_ascii_uppercase()).filter(|c| ALPHABET.contains(&(*c as u8))).collect()
}

/// "BCDFGHJK" → "BCDF-GHJK".
pub fn display(code: &str) -> String {
    match code.len() {
        CODE_LEN => format!("{}-{}", &code[..4], &code[4..]),
        _ => code.to_string(),
    }
}

/// Approve the pending sign-in with this user code for `user_id`. Returns
/// the device's label.
pub async fn approve(db: &PgPool, user_id: Uuid, code: &str) -> Result<String, ApiError> {
    let label = sqlx::query_scalar!(
        "update device_codes set user_id = $1
         where user_code = $2 and user_id is null and expires_at > now()
         returning label",
        user_id,
        normalize(code),
    )
    .fetch_optional(db)
    .await?;
    label.ok_or_else(|| ApiError::NotFound("no device is waiting with that code (it may have expired)".into()))
}

/// Start signing a device in: returns the code to show and the secret to poll with.
#[oasgen(operation_id = "create_device_code", tags("devices"))]
pub async fn create_device_code(
    State(state): State<AppState>,
    Json(req): Json<CreateDeviceCodeRequest>,
) -> Result<Json<DeviceCode>, ApiError> {
    let label = req.label.trim();
    if label.is_empty() || label.chars().count() > 64 {
        return Err(ApiError::BadRequest("label must be 1 to 64 characters".into()));
    }
    let (device_code, code) = insert_code(&state.db, label, None).await?;
    let verification_uri = format!("{}/link", state.public_url);
    Ok(Json(DeviceCode {
        device_code,
        verification_uri_complete: format!("{verification_uri}?code={}", display(&code)),
        user_code: display(&code),
        verification_uri,
        expires_in: (CODE_MINUTES * 60) as u32,
        interval: POLL_SECONDS,
    }))
}

/// Store a new code for `label`, approved for `user_id` already if given (an
/// install link). Returns the secret device code and the user code. Expired
/// codes are cleared on the way.
pub async fn insert_code(db: &PgPool, label: &str, user_id: Option<Uuid>) -> Result<(String, String), ApiError> {
    sqlx::query!("delete from device_codes where expires_at < now()").execute(db).await?;
    let expires_at = Utc::now() + Duration::minutes(CODE_MINUTES);
    // A clash between live codes is very unlikely, but possible.
    for _ in 0..5 {
        let (device_code, code) = (auth::secret("nibdev_"), user_code());
        let inserted = sqlx::query!(
            "insert into device_codes (id, device_hash, user_code, label, user_id, expires_at) values ($1, $2, $3, $4, $5, $6)",
            Uuid::new_v4(),
            auth::digest(&device_code),
            code,
            label,
            user_id,
            expires_at,
        )
        .execute(db)
        .await;
        match inserted {
            Ok(_) => return Ok((device_code, code)),
            Err(e) if is_unique_violation(&e) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(ApiError::Internal("no free user code after 5 tries".into()))
}

/// Take an approved, unexpired code and make its device token (once: the code
/// is used up). Returns the token, the user and the device label.
pub async fn redeem(db: &PgPool, device_code: &str) -> Result<Option<(String, User, String)>, ApiError> {
    let mut tx = db.begin().await?;
    let approved = sqlx::query!(
        "delete from device_codes where device_hash = $1 and user_id is not null and expires_at > now()
         returning user_id, label",
        auth::digest(device_code),
    )
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = approved else { return Ok(None) };
    let user_id = row.user_id.expect("approved codes have a user");
    let token = auth::issue_token(&mut *tx, user_id, "device", &row.label, None).await?;
    let user = sqlx::query_as!(
        User,
        r#"select id, email, name, role as "role: Role", created_at from users where id = $1"#,
        user_id
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some((token, user, row.label)))
}

/// Approve a waiting device by the code it shows, signing it in as the caller.
#[oasgen(operation_id = "approve_device", tags("devices"))]
pub async fn approve_device(
    State(state): State<AppState>,
    me: CurrentUser,
    Json(req): Json<ApproveDeviceRequest>,
) -> Result<Json<DeviceApproval>, ApiError> {
    let label = approve(&state.db, me.user.id, &req.user_code).await?;
    Ok(Json(DeviceApproval { label }))
}

/// Poll a device sign-in. Once approved, returns the device's token (once).
#[oasgen(operation_id = "device_token", tags("devices"))]
pub async fn device_token(
    State(state): State<AppState>,
    Json(req): Json<DeviceTokenRequest>,
) -> Result<Json<DeviceTokenResponse>, ApiError> {
    if let Some((token, user, _)) = redeem(&state.db, &req.device_code).await? {
        return Ok(Json(DeviceTokenResponse { status: DeviceStatus::Approved, token: Some(token), user: Some(user) }));
    }
    let hash = auth::digest(&req.device_code);
    let waiting = sqlx::query_scalar!(r#"select expires_at > now() as "live!" from device_codes where device_hash = $1"#, hash)
        .fetch_optional(&state.db)
        .await?;
    let status = match waiting {
        Some(true) => DeviceStatus::Pending,
        Some(false) => DeviceStatus::Expired,
        None => return Err(ApiError::NotFound("unknown device code".into())),
    };
    Ok(Json(DeviceTokenResponse { status, token: None, user: None }))
}

/// The devices signed in to the caller's account, newest first.
#[oasgen(operation_id = "list_devices", tags("devices"))]
pub async fn list_devices(State(state): State<AppState>, me: CurrentUser) -> Result<Json<ListDevicesResponse>, ApiError> {
    let devices = sqlx::query_as!(
        Device,
        "select id, label, created_at, last_used_at from tokens
         where user_id = $1 and kind = 'device' order by created_at desc",
        me.user.id
    )
    .fetch_all(&state.db)
    .await?;
    Ok(Json(ListDevicesResponse { devices }))
}

/// Sign one of the caller's devices out.
#[oasgen(operation_id = "revoke_device", tags("devices"))]
pub async fn revoke_device(
    State(state): State<AppState>,
    me: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Revoked>, ApiError> {
    let done = sqlx::query!("delete from tokens where id = $1 and user_id = $2 and kind = 'device'", id, me.user.id)
        .execute(&state.db)
        .await?;
    match done.rows_affected() {
        0 => Err(ApiError::NotFound(format!("device {id} not found"))),
        _ => Ok(Json(Revoked { revoked: true })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_codes_are_typeable() {
        for _ in 0..100 {
            let code = user_code();
            assert_eq!(code.len(), CODE_LEN);
            assert_eq!(normalize(&display(&code).to_lowercase()), code);
        }
        assert_eq!(display("BCDFGHJK"), "BCDF-GHJK");
        assert_eq!(normalize(" bcdf-ghjk "), "BCDFGHJK");
    }
}
