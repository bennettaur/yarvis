//! A ring buffer of recent Telegram auth events. The bot appends to it, and
//! `GET /api/telegram/security-events` serves it to the desktop app, which
//! polls it and raises OS notifications so the user sees unlock and lockout
//! activity they didn't start. It resets on restart, like the unlock state.

use std::collections::VecDeque;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SecurityEventType {
    Unlock,
    Lock,
    Failed,
    Lockout,
    /// A valid code asked for the server to be published on the tailnet.
    Tailscale,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecurityEvent {
    /// Per-process sequence number, used as the poll cursor. A timestamp
    /// would drop one of two events landing in the same millisecond across a
    /// poll boundary, which is exactly the failed-then-lockout burst the
    /// alerts exist to show.
    pub seq: u64,
    /// Epoch millis, for display only.
    pub ts: i64,
    #[serde(rename = "type")]
    pub kind: SecurityEventType,
    pub chat_id: i64,
}

const MAX_EVENTS: usize = 100;

#[derive(Debug)]
pub struct SecurityLog {
    events: VecDeque<SecurityEvent>,
    next_seq: u64,
}

impl Default for SecurityLog {
    fn default() -> Self {
        Self {
            events: VecDeque::with_capacity(MAX_EVENTS),
            next_seq: 1,
        }
    }
}

impl SecurityLog {
    pub fn add(&mut self, kind: SecurityEventType, chat_id: i64, ts: i64) {
        self.events.push_back(SecurityEvent {
            seq: self.next_seq,
            ts,
            kind,
            chat_id,
        });
        self.next_seq += 1;
        if self.events.len() > MAX_EVENTS {
            self.events.pop_front();
        }
    }

    /// Events with a sequence strictly greater than `seq`, oldest first.
    /// A float because the route passes the query through as JavaScript's
    /// `Number` read it.
    pub fn since(&self, seq: f64) -> Vec<SecurityEvent> {
        self.events
            .iter()
            .filter(|e| e.seq as f64 > seq)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SecurityEventType::*;

    fn kinds(events: &[SecurityEvent]) -> Vec<SecurityEventType> {
        events.iter().map(|e| e.kind).collect()
    }

    #[test]
    fn assigns_monotonic_sequence_numbers() {
        let mut log = SecurityLog::default();
        log.add(Unlock, 1, 1000);
        log.add(Failed, 1, 1000); // same ts on purpose
        let events = log.since(0.0);
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(kinds(&events), [Unlock, Failed]);
    }

    #[test]
    fn returns_only_events_with_a_sequence_strictly_greater_than_since() {
        let mut log = SecurityLog::default();
        log.add(Unlock, 1, 1000);
        log.add(Failed, 1, 1001);
        assert_eq!(kinds(&log.since(1.0)), [Failed]);
        assert!(log.since(2.0).is_empty());
    }

    #[test]
    fn does_not_drop_same_millisecond_events_across_a_cursor_advance() {
        let mut log = SecurityLog::default();
        log.add(Failed, 1, 5000);
        let cursor = log.since(0.0).iter().map(|e| e.seq).max().unwrap();
        log.add(Lockout, 1, 5000); // same ts as the prior event
        assert_eq!(kinds(&log.since(cursor as f64)), [Lockout]);
    }

    #[test]
    fn evicts_oldest_events_past_the_cap_but_keeps_sequence_numbers_advancing() {
        let mut log = SecurityLog::default();
        for i in 0..105 {
            log.add(Failed, 1, i);
        }
        let events = log.since(0.0);
        assert_eq!(events.len(), 100);
        // Oldest five (seq 1-5) evicted; newest retained with its high seq.
        assert_eq!(events[0].seq, 6);
        assert_eq!(events.last().unwrap().seq, 105);
    }

    #[test]
    fn serializes_as_the_desktop_app_reads_it() {
        let mut log = SecurityLog::default();
        log.add(Lockout, 42, 7);
        assert_eq!(
            serde_json::to_value(&log.since(0.0)[0]).unwrap(),
            serde_json::json!({ "seq": 1, "ts": 7, "type": "lockout", "chatId": 42 })
        );
    }
}
