//! Running a heads-down pass over an invented situation, so a change to its
//! prompt, guidance or model can be compared with what it did before. Behind
//! the `testing` feature, so the app the user runs has nothing that starts one.

pub mod cli;
pub mod fakes;
pub mod results;
pub mod runner;
pub mod score;
pub mod situations;

use yarvis_db::Db;

use crate::AppState;
use crate::config::Config;
use crate::store::Store;

/// The app over a throwaway database, with settings, secrets and folders of its
/// own, and embeddings that call no provider.
pub fn replay_state(store: Store, db: Db) -> AppState {
    let mut state = crate::testing::state(Config::default(), store);
    state.db = db;
    state.memory.offline_embeddings = true;
    state
}
