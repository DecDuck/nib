use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use sqlx::PgPool;
use uuid::Uuid;

use crate::models::Notebook;

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    /// Where people reach nib: the web UI's address (e.g.
    /// `https://nib.example.com`). The tablet shows `<public_url>/link` next
    /// to its sign-in code.
    pub public_url: String,
    /// The tablet bundle install links put on the tablet (a .tar.gz of
    /// nib-tablet, libquill.so and run-nib.sh): `NIB_TABLET_BUNDLE`. Without
    /// one, install links only sign an installed nib in.
    pub tablet_bundle: Option<PathBuf>,
    pub notebooks: Arc<RwLock<HashMap<Uuid, Notebook>>>,
}

impl AppState {
    pub fn new(db: PgPool, public_url: impl Into<String>) -> Self {
        Self {
            db,
            public_url: public_url.into().trim_end_matches('/').to_string(),
            tablet_bundle: None,
            notebooks: Arc::default(),
        }
    }
}
