pub mod ai;
pub mod ask;
pub mod auth;
pub mod devices;
pub mod error;
pub mod files;
pub mod handwriting;
pub mod install;
pub mod live;
pub mod models;
pub mod outline;
pub mod previews;
pub mod routes;
pub mod session;
pub mod state;
pub mod sync;
pub mod updates;
pub mod users;

use axum::Router;
use oasgen::{OpenAPI, ParameterKind, RefOr, SecurityScheme, Server};
use sqlx::migrate::Migrator;

use crate::state::AppState;

/// The database schema (`migrations/`), applied at startup and by tests.
pub static MIGRATOR: Migrator = sqlx::migrate!();

/// Where the API is served. Everything is under it, so a reverse proxy in
/// front of the web UI can send this one prefix here unchanged.
pub const BASE: &str = "/api";

/// Operations anyone may call. Every other one needs a bearer token.
const PUBLIC: &[&str] = &["health", "login", "create_device_code", "device_token"];

/// Build the OpenAPI spec and the stateless Axum router together.
// oasgen's axum `Router` wrapper is not publicly nameable, so the server cannot be returned.
fn build() -> (OpenAPI, Router<AppState>) {
    let mut server = Server::axum()
        .get("/health", routes::health)
        .post("/auth/login", users::login)
        .post("/auth/logout", users::logout)
        .get("/me", users::me)
        .post("/me/password", users::change_password)
        .get("/users", users::list_users)
        .post("/users", users::create_user)
        .delete("/users/{id}", users::delete_user)
        .put("/users/{id}/password", users::set_password)
        .post("/devices/codes", devices::create_device_code)
        .post("/devices/approve", devices::approve_device)
        .post("/devices/token", devices::device_token)
        .get("/devices", devices::list_devices)
        .delete("/devices/{id}", devices::revoke_device)
        .post("/devices/install", install::create_install_link)
        .get("/ai/models", ask::ai_models)
        .put("/me/model", ask::set_model)
        .get("/sync/changes", sync::changes)
        .post("/sync/push", sync::push)
        .post("/sync/blobs/missing", sync::missing_blobs)
        .get("/files", files::list)
        .post("/files/folder", files::create_folder)
        .post("/files/move", files::move_file)
        .post("/files/delete", files::delete_files)
        .get("/files/view", previews::view)
        .get("/updates/tablet", updates::tablet_update)
        .post("/handwriting", handwriting::read)
        .get("/outline/collections", outline::collections)
        .get("/outline/collections/{id}", outline::collection)
        .get("/outline/search", outline::search)
        .get("/outline/documents/{id}", outline::document)
        .route_json_spec("/openapi.json");

    server.openapi.info.title = "Nib API".to_string();
    server.openapi.info.version = env!("CARGO_PKG_VERSION").to_string();
    finish_spec(&mut server.openapi);
    let spec = server.openapi.clone();
    // Not in the spec: shell, the web UI's cookie sessions, a stream, raw
    // bytes, images and the live WebSocket.
    let plain = Router::new()
        .route("/install/{secret}", axum::routing::get(install::install_script))
        .route(
            "/ask",
            axum::routing::post(ask::ask).layer(axum::extract::DefaultBodyLimit::max(ask::MAX_IMAGE + (64 << 10))),
        )
        .route("/outline/ask", axum::routing::post(outline::ask))
        .route(
            "/sync/blobs/{hash}",
            axum::routing::put(sync::put_blob)
                .get(sync::get_blob)
                .layer(axum::extract::DefaultBodyLimit::max(sync::MAX_BLOB)),
        )
        .route(
            "/files/upload",
            axum::routing::put(files::upload).layer(axum::extract::DefaultBodyLimit::max(sync::MAX_BLOB)),
        )
        .route(
            "/updates/tablet",
            axum::routing::put(updates::publish).layer(axum::extract::DefaultBodyLimit::max(updates::MAX_BUNDLE)),
        )
        .route("/updates/tablet/bundle", axum::routing::get(updates::bundle))
        .route("/files/download", axum::routing::get(files::download))
        .route("/files/preview", axum::routing::get(previews::preview))
        .route("/files/page", axum::routing::get(previews::page))
        .route("/files/export", axum::routing::get(previews::export))
        .route("/live", axum::routing::get(live::live))
        .route("/session", axum::routing::post(session::create_session).delete(session::delete_session));
    (spec, server.freeze().into_router().merge(plain))
}

/// What oasgen leaves out of the spec.
fn finish_spec(spec: &mut OpenAPI) {
    // Paths in the spec are relative to BASE.
    spec.servers = vec![serde_json::from_value(serde_json::json!({ "url": BASE })).expect("valid server object")];
    spec.components.security_schemes.insert(
        "bearer".to_string(),
        RefOr::Item(SecurityScheme::HTTP {
            scheme: "bearer".into(),
            bearer_format: None,
            description: Some("A token from /auth/login or /devices/token.".into()),
        }),
    );
    for (_, item) in spec.paths.paths.iter_mut() {
        let Some(item) = item.as_mut() else { continue };
        for (_, op) in item.iter_mut() {
            // OpenAPI requires path parameters to be marked required (and
            // progenitor won't generate a client without it).
            for param in op.parameters.iter_mut() {
                if let RefOr::Item(p) = param
                    && matches!(p.kind, ParameterKind::Path { .. })
                {
                    p.data.required = true;
                }
            }
            if !op.operation_id.as_deref().is_some_and(|id| PUBLIC.contains(&id)) {
                op.security = Some(vec![[("bearer".to_string(), Vec::new())].into_iter().collect()]);
            }
        }
    }
}

/// Return the generated OpenAPI 3.0 specification.
pub fn openapi_spec() -> OpenAPI {
    build().0
}

/// Serialize the OpenAPI 3.0 specification as pretty-printed JSON with a trailing newline.
pub fn openapi_json() -> String {
    let mut json =
        serde_json::to_string_pretty(&openapi_spec()).expect("failed to serialize OpenAPI spec");
    json.push('\n');
    json
}

/// Build the runnable Axum router with the given application state: the API
/// under [`BASE`].
pub fn router(state: AppState) -> Router {
    Router::new().nest(BASE, build().1).with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_marks_auth_and_path_params() {
        let spec = openapi_spec();
        let op = |path: &str, get: bool| {
            let item = spec.paths.paths[path].as_item().unwrap();
            if get { item.get.clone() } else { item.post.clone().or(item.delete.clone()) }.unwrap()
        };
        assert!(op("/health", true).security.is_none());
        assert!(op("/devices/token", false).security.is_none());
        assert!(op("/me", true).security.is_some());
        assert!(op("/users/{id}", false).security.is_some());
        let param = op("/users/{id}", false).parameters[0].as_item().cloned().unwrap();
        assert!(matches!(param.kind, ParameterKind::Path { .. }) && param.data.required);
    }
}
