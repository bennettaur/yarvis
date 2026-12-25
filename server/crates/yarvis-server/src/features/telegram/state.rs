use std::sync::{Arc, Mutex};

use super::security_log::{SecurityEvent, SecurityEventType, SecurityLog};
use super::tailscale::Tailscale;

#[derive(Clone, Default)]
pub struct State {
    /// Written by the bot, read by `/security-events`.
    security_log: Arc<Mutex<SecurityLog>>,
    pub tailscale: Tailscale,
}

impl State {
    fn log(&self) -> std::sync::MutexGuard<'_, SecurityLog> {
        self.security_log.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn log_security(&self, kind: SecurityEventType, chat_id: i64, ts: i64) {
        self.log().add(kind, chat_id, ts);
    }

    pub fn security_events_since(&self, seq: f64) -> Vec<SecurityEvent> {
        self.log().since(seq)
    }
}
