use axum::Json;
use oasgen::oasgen;

use crate::models::HealthResponse;

/// Health check endpoint.
#[oasgen(operation_id = "health", tags("system"))]
pub async fn health() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok".to_string() })
}
