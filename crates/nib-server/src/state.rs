use std::sync::Arc;

use sqlx::PgPool;

use crate::ai::Ai;
use crate::handwriting::MyScript;
use crate::live::Hub;
use crate::outline::Outline;
use crate::previews::Previews;
use crate::updates::Updates;

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    /// Where people reach nib: the web UI's address (e.g.
    /// `https://nib.example.com`). The tablet shows `<public_url>/link` next
    /// to its sign-in code.
    pub public_url: String,
    /// The tablet build: what install links put on a tablet and signed-in
    /// tablets update to (`updates.rs`). Without one, install links only sign
    /// an installed nib in.
    pub updates: Arc<Updates>,
    /// The language models the notebook's Ask brush can use (`NIB_AI_CONFIG`).
    pub ai: Arc<Ai>,
    /// The Outline wiki the tablet reads and models look things up in
    /// (`OUTLINE_URL`, `OUTLINE_API_KEY`; `outline.rs`).
    pub outline: Option<Arc<Outline>>,
    /// MyScript's handwriting recognition (`MYSCRIPT_*`; `handwriting.rs`).
    pub myscript: Option<Arc<MyScript>>,
    /// The live connections on this process (`live.rs`).
    pub live: Arc<Hub>,
    /// File previews drawn on this process (`previews.rs`).
    pub previews: Arc<Previews>,
}

impl AppState {
    pub fn new(db: PgPool, public_url: impl Into<String>) -> Self {
        Self {
            live: Hub::new(db.clone()),
            db,
            public_url: public_url.into().trim_end_matches('/').to_string(),
            updates: Arc::default(),
            ai: Arc::new(Ai::default()),
            outline: None,
            myscript: None,
            previews: Arc::default(),
        }
    }
}
