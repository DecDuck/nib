//! Browser sessions in an httpOnly cookie, for the web UI.
//!
//! `POST /session` signs in with an email and password like `POST
//! /auth/login`, but the token goes into the `nib_session` cookie, which page
//! scripts can't read, instead of the response. `DELETE /session` signs out
//! and clears it. [`CurrentUser`] takes the cookie as well as a bearer token.
//!
//! A cookie goes with every request to the site, also from forms on other
//! sites. SameSite=Lax already keeps it off their POSTs; on top of that, a
//! request signed in by the cookie that changes anything must carry the
//! `X-Nib-Csrf` header, which a form can't send and a script on another
//! origin can't add without CORS, which nib-server doesn't allow.
//!
//! Not in the API spec: the spec's clients (the tablet, scripts) use bearer
//! tokens.

use axum::Json;
use axum::extract::State;
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::auth::{self, CurrentUser};
use crate::error::ApiError;
use crate::state::AppState;
use crate::users;

pub const COOKIE_NAME: &str = "nib_session";
/// Required on changing requests signed in by the cookie (any value).
pub const CSRF_HEADER: &str = "x-nib-csrf";

#[derive(Deserialize)]
pub struct SessionRequest {
    pub email: String,
    pub password: String,
}

/// The session token from the `Cookie` header, if there is one.
pub fn from_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(COOKIE_NAME)?.strip_prefix('='))
        .filter(|t| !t.is_empty())
}

/// The `Set-Cookie` value: `token`, or clearing it when `None`.
fn cookie(state: &AppState, token: Option<&str>) -> HeaderValue {
    let secure = if state.public_url.starts_with("https://") { "; Secure" } else { "" };
    let (value, age) = match token {
        Some(t) => (t, auth::SESSION_DAYS * 24 * 60 * 60),
        None => ("", 0),
    };
    let s = format!("{COOKIE_NAME}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={age}{secure}");
    HeaderValue::from_str(&s).expect("tokens are hex")
}

/// Sign in: the user in the body, the token in the cookie.
pub async fn create_session(State(state): State<AppState>, Json(req): Json<SessionRequest>) -> Response {
    let result = async {
        let user = users::sign_in(&state.db, &req.email, &req.password).await?;
        let token = auth::issue_token(&state.db, user.id, "session", "web", Some(auth::session_expiry())).await?;
        Ok::<_, ApiError>((user, token))
    }
    .await;
    match result {
        Ok((user, token)) => ([(SET_COOKIE, cookie(&state, Some(&token)))], Json(user)).into_response(),
        Err(e) => e.into_response(),
    }
}

/// Sign out: revoke the session, if there is one, and clear the cookie.
pub async fn delete_session(State(state): State<AppState>, me: Result<CurrentUser, ApiError>) -> Response {
    if let Ok(me) = me
        && let Err(e) = sqlx::query!("delete from tokens where id = $1", me.token_id).execute(&state.db).await
    {
        return ApiError::from(e).into_response();
    }
    ([(SET_COOKIE, cookie(&state, None))], Json(serde_json::json!({ "revoked": true }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_session_among_other_cookies() {
        let mut h = HeaderMap::new();
        assert_eq!(from_cookie(&h), None);
        h.insert(COOKIE, HeaderValue::from_static("a=1; nib_session=nib_abc; b=2"));
        assert_eq!(from_cookie(&h), Some("nib_abc"));
        h.insert(COOKIE, HeaderValue::from_static("nib_session_old=x; nib_session="));
        assert_eq!(from_cookie(&h), None);
    }
}
