use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use uuid::Uuid;

use crate::models::Notebook;

#[derive(Clone, Default)]
pub struct AppState {
    pub notebooks: Arc<RwLock<HashMap<Uuid, Notebook>>>,
}

impl AppState {
    pub fn new() -> Self {
        Self::default()
    }
}
