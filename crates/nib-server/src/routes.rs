use axum::Json;
use axum::extract::{Path, Query, State};
use chrono::Utc;
use oasgen::oasgen;
use uuid::Uuid;

use crate::error::ApiError;
use crate::models::{
    CreateNotebookRequest, DeleteNotebookResponse, HealthResponse, ListNotebooksQuery,
    ListNotebooksResponse, Notebook,
};
use crate::state::AppState;

/// Health check endpoint.
#[oasgen(operation_id = "health", tags("system"))]
pub async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
    })
}

/// List notebooks, optionally filtering by title substring.
#[oasgen(operation_id = "list_notebooks", tags("notebooks"))]
pub async fn list_notebooks(
    State(state): State<AppState>,
    Query(query): Query<ListNotebooksQuery>,
) -> Json<ListNotebooksResponse> {
    let store = state.notebooks.read().expect("notebooks lock poisoned");
    let mut notebooks: Vec<Notebook> = store
        .values()
        .filter(|nb| match &query.search {
            Some(term) => nb.title.to_lowercase().contains(&term.to_lowercase()),
            None => true,
        })
        .cloned()
        .collect();
    notebooks.sort_by_key(|nb| nb.created_at);
    Json(ListNotebooksResponse { notebooks })
}

/// Create a new notebook.
#[oasgen(operation_id = "create_notebook", tags("notebooks"))]
pub async fn create_notebook(
    State(state): State<AppState>,
    Json(req): Json<CreateNotebookRequest>,
) -> Json<Notebook> {
    let notebook = Notebook {
        id: Uuid::new_v4(),
        title: req.title,
        page_count: 1,
        created_at: Utc::now(),
    };
    state
        .notebooks
        .write()
        .expect("notebooks lock poisoned")
        .insert(notebook.id, notebook.clone());
    Json(notebook)
}

/// Fetch a single notebook by ID.
#[oasgen(operation_id = "get_notebook", tags("notebooks"))]
pub async fn get_notebook(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Notebook>, ApiError> {
    let store = state.notebooks.read().expect("notebooks lock poisoned");
    store
        .get(&id)
        .cloned()
        .map(Json)
        .ok_or_else(|| ApiError::NotFound(format!("notebook {id} not found")))
}

/// Delete a notebook by ID.
#[oasgen(operation_id = "delete_notebook", tags("notebooks"))]
pub async fn delete_notebook(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<DeleteNotebookResponse>, ApiError> {
    let removed = state
        .notebooks
        .write()
        .expect("notebooks lock poisoned")
        .remove(&id)
        .is_some();
    if removed {
        Ok(Json(DeleteNotebookResponse { deleted: true }))
    } else {
        Err(ApiError::NotFound(format!("notebook {id} not found")))
    }
}
