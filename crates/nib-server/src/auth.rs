//! Passwords, bearer tokens, and the extractors that check them.
//!
//! Tokens are opaque random strings, not JWTs: the server keeps a SHA-256 of
//! each, so any one can be revoked (a lost tablet) and a leaked database
//! signs no one in. Passwords are Argon2id.

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use chrono::{DateTime, Duration, Utc};
use oasgen::OaParameter;
use sha2::{Digest, Sha256};
use sqlx::PgExecutor;
use uuid::Uuid;

use crate::error::ApiError;
use crate::models::{Role, User};
use crate::session;
use crate::state::AppState;

/// How long a password sign-in lasts. Devices don't expire.
pub const SESSION_DAYS: i64 = 30;

/// A new random secret: `prefix` and 32 random bytes in hex.
pub fn secret(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("system RNG failed");
    let mut out = String::with_capacity(prefix.len() + 64);
    out.push_str(prefix);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// What is stored for a token or device code.
pub fn digest(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

/// Argon2 is deliberately slow, so it runs off the async workers.
pub async fn hash_password(password: String) -> Result<String, ApiError> {
    tokio::task::spawn_blocking(move || {
        Argon2::default().hash_password(password.as_bytes()).map(|h| h.to_string())
    })
    .await
    .map_err(|e| ApiError::Internal(format!("hashing task: {e}")))?
    .map_err(|e| ApiError::Internal(format!("hashing: {e}")))
}

/// Whether `password` matches `hash`. A malformed hash never matches.
pub async fn verify_password(password: String, hash: String) -> bool {
    tokio::task::spawn_blocking(move || {
        PasswordHash::new(&hash).is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
    })
    .await
    .unwrap_or(false)
}

/// Make a token for `user_id` and return it. Only its digest is stored.
pub async fn issue_token(
    db: impl PgExecutor<'_>,
    user_id: Uuid,
    kind: &str,
    label: &str,
    expires_at: Option<DateTime<Utc>>,
) -> Result<String, ApiError> {
    let token = secret("nib_");
    sqlx::query!(
        "insert into tokens (id, user_id, hash, kind, label, expires_at) values ($1, $2, $3, $4, $5, $6)",
        Uuid::new_v4(),
        user_id,
        digest(&token),
        kind,
        label,
        expires_at,
    )
    .execute(db)
    .await?;
    Ok(token)
}

pub fn session_expiry() -> DateTime<Utc> {
    Utc::now() + Duration::days(SESSION_DAYS)
}

/// The signed-in caller, from `Authorization: Bearer <token>` or the web
/// UI's session cookie (`session.rs`). Rejects with 401 when the token is
/// missing, unknown or expired, and with 403 a changing request signed in by
/// the cookie without the CSRF header.
pub struct CurrentUser {
    pub user: User,
    /// The token this request came with (signing out revokes it).
    pub token_id: Uuid,
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let bearer = parts.headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
        let token = match bearer {
            Some(t) => t,
            None => {
                let t = session::from_cookie(&parts.headers).ok_or(ApiError::Unauthorized)?;
                if !parts.method.is_safe() && !parts.headers.contains_key(session::CSRF_HEADER) {
                    return Err(ApiError::Forbidden);
                }
                t
            }
        };
        let row = sqlx::query!(
            r#"update tokens t set last_used_at = now()
               from users u
               where t.hash = $1 and u.id = t.user_id and (t.expires_at is null or t.expires_at > now())
               returning t.id as token_id, u.id, u.email, u.name, u.role as "role: Role", u.created_at"#,
            digest(token.trim()),
        )
        .fetch_optional(&state.db)
        .await?
        .ok_or(ApiError::Unauthorized)?;
        Ok(CurrentUser {
            user: User { id: row.id, email: row.email, name: row.name, role: row.role, created_at: row.created_at },
            token_id: row.token_id,
        })
    }
}

/// A signed-in admin. Rejects with 401 when not signed in, 403 when not an admin.
pub struct Admin(pub User);

impl FromRequestParts<AppState> for Admin {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let CurrentUser { user, .. } = CurrentUser::from_request_parts(parts, state).await?;
        match user.role {
            Role::Admin => Ok(Admin(user)),
            Role::User => Err(ApiError::Forbidden),
        }
    }
}

// They add nothing to an operation's parameters: the spec marks which
// operations need a token (see `lib.rs`).
impl OaParameter for CurrentUser {}
impl OaParameter for Admin {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_random_and_prefixed() {
        let (a, b) = (secret("nib_"), secret("nib_"));
        assert!(a.starts_with("nib_") && a.len() == 4 + 64);
        assert_ne!(a, b);
        assert_eq!(digest(&a), digest(&a));
        assert_ne!(digest(&a), digest(&b));
    }

    #[tokio::test]
    async fn passwords_verify() {
        let hash = hash_password("hunter2".into()).await.unwrap();
        assert!(verify_password("hunter2".into(), hash.clone()).await);
        assert!(!verify_password("hunter3".into(), hash).await);
        assert!(!verify_password("hunter2".into(), "not a hash".into()).await);
    }
}
