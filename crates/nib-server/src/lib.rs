pub mod error;
pub mod models;
pub mod routes;
pub mod state;

use axum::Router;
use oasgen::{OpenAPI, Server};

use crate::state::AppState;

/// Build the OpenAPI spec and the stateless Axum router together.
// oasgen's axum `Router` wrapper is not publicly nameable, so the server cannot be returned.
fn build() -> (OpenAPI, Router<AppState>) {
    let mut server = Server::axum()
        .get("/health", routes::health)
        .get("/notebooks", routes::list_notebooks)
        .post("/notebooks", routes::create_notebook)
        .get("/notebooks/{id}", routes::get_notebook)
        .delete("/notebooks/{id}", routes::delete_notebook)
        .route_json_spec("/openapi.json");

    server.openapi.info.title = "Nib API".to_string();
    server.openapi.info.version = env!("CARGO_PKG_VERSION").to_string();
    let spec = server.openapi.clone();
    (spec, server.freeze().into_router())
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

/// Build the runnable Axum router with the given application state.
pub fn router(state: AppState) -> Router {
    build().1.with_state(state)
}
