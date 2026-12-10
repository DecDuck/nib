use chrono::{DateTime, Utc};
use oasgen::OaSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct HealthResponse {
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct Notebook {
    pub id: Uuid,
    pub title: String,
    pub page_count: u32,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct CreateNotebookRequest {
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct ListNotebooksQuery {
    pub search: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct ListNotebooksResponse {
    pub notebooks: Vec<Notebook>,
}

#[derive(Debug, Clone, Serialize, Deserialize, OaSchema)]
pub struct DeleteNotebookResponse {
    pub deleted: bool,
}
