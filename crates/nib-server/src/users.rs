//! Signing in and out, and managing users (admins only).

use axum::Json;
use axum::extract::{Path, State};
use oasgen::oasgen;
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{self, Admin, CurrentUser};
use crate::error::{ApiError, is_unique_violation};
use crate::models::{
    ChangePasswordRequest, CreateUserRequest, ListUsersResponse, LoginRequest, LoginResponse, PasswordChanged, Revoked,
    Role, SetPasswordRequest, User,
};
use crate::state::AppState;

pub const MIN_PASSWORD: usize = 8;

/// Add a user. Shared by the API and `nib-server add-user`.
pub async fn create(db: &PgPool, email: &str, name: &str, password: &str, role: Role) -> Result<User, ApiError> {
    let email = email.trim().to_lowercase();
    let name = name.trim();
    if !email.contains('@') {
        return Err(ApiError::BadRequest("email must be an address".into()));
    }
    if name.is_empty() {
        return Err(ApiError::BadRequest("name is required".into()));
    }
    check_new_password(password)?;
    let hash = auth::hash_password(password.to_string()).await?;
    sqlx::query_as!(
        User,
        r#"insert into users (id, email, name, password_hash, role) values ($1, $2, $3, $4, $5)
           returning id, email, name, role as "role: Role", created_at"#,
        Uuid::new_v4(),
        email,
        name,
        hash,
        role as Role,
    )
    .fetch_one(db)
    .await
    .map_err(|e| match is_unique_violation(&e) {
        true => ApiError::Conflict(format!("{email} already has an account")),
        false => e.into(),
    })
}

fn check_new_password(password: &str) -> Result<(), ApiError> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(ApiError::BadRequest(format!("password must be at least {MIN_PASSWORD} characters")));
    }
    Ok(())
}

/// Give user `id` a new password, and end their password sign-ins but
/// `keep` (the session the change was made from). Devices stay signed in:
/// they never had the password. Clears the email's failed sign-ins, so a
/// reset also lifts the limit. Shared by the API and
/// `nib-server set-password`. The number of sessions ended; `None` when there
/// is no such user.
pub async fn update_password(db: &PgPool, id: Uuid, password: &str, keep: Option<Uuid>) -> Result<Option<i64>, ApiError> {
    check_new_password(password)?;
    let hash = auth::hash_password(password.to_string()).await?;
    let mut tx = db.begin().await?;
    let Some(email) = sqlx::query_scalar!("update users set password_hash = $2 where id = $1 returning email", id, hash)
        .fetch_optional(&mut *tx)
        .await?
    else {
        return Ok(None);
    };
    let ended = sqlx::query!(
        "delete from tokens where user_id = $1 and kind = 'session' and id is distinct from $2",
        id,
        keep,
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    sqlx::query!("delete from login_failures where email = $1", email).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Some(ended as i64))
}

/// The user with this email and password, if they match.
pub async fn check_password(db: &PgPool, email: &str, password: &str) -> Result<Option<User>, ApiError> {
    let row = sqlx::query!(
        r#"select id, email, name, role as "role: Role", created_at, password_hash from users where email = $1"#,
        email.trim().to_lowercase(),
    )
    .fetch_optional(db)
    .await?;
    let Some(row) = row else {
        // As slow as a wrong password, so timing doesn't tell who has an account.
        let _ = auth::hash_password(password.to_string()).await;
        return Ok(None);
    };
    if !auth::verify_password(password.to_string(), row.password_hash).await {
        return Ok(None);
    }
    Ok(Some(User { id: row.id, email: row.email, name: row.name, role: row.role, created_at: row.created_at }))
}

/// Failed password sign-ins allowed per email in [`FAILURE_WINDOW`].
pub const MAX_FAILURES: i64 = 5;
/// As SQL, for the queries below.
pub const FAILURE_WINDOW: &str = "15 minutes";

/// Sign in with a password, at most [`MAX_FAILURES`] wrong ones per email in
/// 15 minutes: after that, 429 until the oldest is out of the window, even
/// with the right password. Per email, not per address: behind a proxy every
/// request can come from one. (So someone can keep a user out by guessing;
/// they can't guess their way in.)
pub async fn sign_in(db: &PgPool, email: &str, password: &str) -> Result<User, ApiError> {
    let email = email.trim().to_lowercase();
    let failures = sqlx::query_scalar!(
        "select count(*) from login_failures where email = $1 and at > now() - interval '15 minutes'",
        email,
    )
    .fetch_one(db)
    .await?
    .unwrap_or(0);
    if failures >= MAX_FAILURES {
        return Err(ApiError::TooManyRequests(format!(
            "too many wrong passwords for {email}: try again in {FAILURE_WINDOW}"
        )));
    }
    match check_password(db, &email, password).await? {
        Some(user) => {
            sqlx::query!("delete from login_failures where email = $1", email).execute(db).await?;
            Ok(user)
        }
        None => {
            sqlx::query!("insert into login_failures (email) values ($1)", email).execute(db).await?;
            sqlx::query!("delete from login_failures where at < now() - interval '1 day'").execute(db).await?;
            Err(ApiError::Unauthorized)
        }
    }
}

/// Sign in with an email and password. The token lasts 30 days.
#[oasgen(operation_id = "login", tags("auth"))]
pub async fn login(State(state): State<AppState>, Json(req): Json<LoginRequest>) -> Result<Json<LoginResponse>, ApiError> {
    let user = sign_in(&state.db, &req.email, &req.password).await?;
    let label = req.label.as_deref().map(str::trim).filter(|l| !l.is_empty()).unwrap_or("password sign-in");
    let token = auth::issue_token(&state.db, user.id, "session", label, Some(auth::session_expiry())).await?;
    Ok(Json(LoginResponse { token, user }))
}

/// Sign out: revoke the token this request was made with.
#[oasgen(operation_id = "logout", tags("auth"))]
pub async fn logout(State(state): State<AppState>, me: CurrentUser) -> Result<Json<Revoked>, ApiError> {
    sqlx::query!("delete from tokens where id = $1", me.token_id).execute(&state.db).await?;
    Ok(Json(Revoked { revoked: true }))
}

/// The signed-in user.
#[oasgen(operation_id = "me", tags("auth"))]
pub async fn me(me: CurrentUser) -> Json<User> {
    Json(me.user)
}

/// Change your own password. Needs the current one (and counts against the
/// limit on wrong passwords). Your other password sign-ins end; this one and
/// your devices stay.
#[oasgen(operation_id = "change_password", tags("auth"))]
pub async fn change_password(
    State(state): State<AppState>,
    me: CurrentUser,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<Json<PasswordChanged>, ApiError> {
    check_new_password(&req.new_password)?;
    match sign_in(&state.db, &me.user.email, &req.current_password).await {
        Ok(_) => {}
        // A wrong current password is a bad request, not a lost sign-in.
        Err(ApiError::Unauthorized) => return Err(ApiError::BadRequest("the current password is wrong".into())),
        Err(e) => return Err(e),
    }
    let ended = update_password(&state.db, me.user.id, &req.new_password, Some(me.token_id)).await?;
    Ok(Json(PasswordChanged { sessions_ended: ended.unwrap_or(0) }))
}

/// Every user, oldest first. Admins only.
#[oasgen(operation_id = "list_users", tags("users"))]
pub async fn list_users(State(state): State<AppState>, _admin: Admin) -> Result<Json<ListUsersResponse>, ApiError> {
    let users = sqlx::query_as!(
        User,
        r#"select id, email, name, role as "role: Role", created_at from users order by created_at"#
    )
    .fetch_all(&state.db)
    .await?;
    Ok(Json(ListUsersResponse { users }))
}

/// Add a user. Admins only.
#[oasgen(operation_id = "create_user", tags("users"))]
pub async fn create_user(
    State(state): State<AppState>,
    _admin: Admin,
    Json(req): Json<CreateUserRequest>,
) -> Result<Json<User>, ApiError> {
    let user = create(&state.db, &req.email, &req.name, &req.password, req.role.unwrap_or(Role::User)).await?;
    Ok(Json(user))
}

/// Remove a user, signing out all their devices. Admins only; an admin
/// can't remove themselves (so there is always one left).
#[oasgen(operation_id = "delete_user", tags("users"))]
pub async fn delete_user(
    State(state): State<AppState>,
    Admin(admin): Admin,
    Path(id): Path<Uuid>,
) -> Result<Json<Revoked>, ApiError> {
    if id == admin.id {
        return Err(ApiError::Conflict("you can't remove yourself".into()));
    }
    let done = sqlx::query!("delete from users where id = $1", id).execute(&state.db).await?;
    match done.rows_affected() {
        0 => Err(ApiError::NotFound(format!("user {id} not found"))),
        _ => Ok(Json(Revoked { revoked: true })),
    }
}

/// Set a user's password (they forgot it). Admins only; their password
/// sign-ins end, their devices stay.
#[oasgen(operation_id = "set_password", tags("users"))]
pub async fn set_password(
    State(state): State<AppState>,
    _admin: Admin,
    Path(id): Path<Uuid>,
    Json(req): Json<SetPasswordRequest>,
) -> Result<Json<PasswordChanged>, ApiError> {
    match update_password(&state.db, id, &req.new_password, None).await? {
        Some(ended) => Ok(Json(PasswordChanged { sessions_ended: ended })),
        None => Err(ApiError::NotFound(format!("user {id} not found"))),
    }
}
