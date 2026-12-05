use std::sync::{Arc, Mutex};

use super::decisions::PendingQuestions;

/// Questions the memory tools asked the user and are waiting on. Shared by
/// every turn of every chat, so an answer recorded in one turn can match a
/// question asked in an earlier one.
#[derive(Clone, Default)]
pub struct State {
    pub questions: Arc<Mutex<PendingQuestions>>,
}
