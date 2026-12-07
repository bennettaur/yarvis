use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::Mutex;

use super::catalog::{SpecialistCatalog, default_agents_dir};

/// Where user definitions are read from, and the catalogue loaded from it.
/// Cached so a delegation doesn't re-read the folder every turn; the reload
/// route drops it after the user edits a file.
#[derive(Clone)]
pub struct State {
    pub dir: PathBuf,
    pub(super) cache: Arc<Mutex<Option<Arc<SpecialistCatalog>>>>,
}

impl Default for State {
    fn default() -> Self {
        Self::with_dir(default_agents_dir())
    }
}

impl State {
    /// A catalogue reading user definitions from `dir`, for tests and a
    /// second instance.
    pub fn with_dir(dir: PathBuf) -> Self {
        Self {
            dir,
            cache: Arc::default(),
        }
    }
}
