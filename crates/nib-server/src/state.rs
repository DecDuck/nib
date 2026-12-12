use std::path::PathBuf;
use std::sync::Arc;

use sqlx::PgPool;

use crate::ai::Ai;
use crate::live::Hub;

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
    /// The language models the notebook's Ask brush can use (`NIB_AI_CONFIG`).
    pub ai: Arc<Ai>,
    /// The live connections on this process (`live.rs`).
    pub live: Arc<Hub>,
}

impl AppState {
    pub fn new(db: PgPool, public_url: impl Into<String>) -> Self {
        Self {
            live: Hub::new(db.clone()),
            db,
            public_url: public_url.into().trim_end_matches('/').to_string(),
            tablet_bundle: None,
            ai: Arc::new(Ai::default()),
        }
    }
}
