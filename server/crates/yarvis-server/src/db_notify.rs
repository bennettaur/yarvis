//! Live updates from the app database, for changes another process makes.
//!
//! While the port runs, the sidecar (and a second server instance) write the
//! same tables this server serves, and an in-process channel never hears of
//! those writes. So a watched table has a trigger (`notify_change()` in
//! `yarvis-db/migrations/`) that sends a Postgres `NOTIFY` on the channel
//! `yarvis_<table>`, with the table's schema as the payload. The prefix keeps
//! the channels apart from other apps' on a shared Postgres. A table whose
//! subscribers need to know which row changed uses `notify_row_change()`
//! instead, which sends `<schema>:<id>`. [`DbNotify`] holds one `LISTEN`
//! connection for the whole server and fans each notice out to its
//! subscribers. The server's own writes come back the same way, so a
//! subscriber hears of every change once, whoever made it.
//!
//! Notices from other schemas are dropped: instances and test schemas can
//! share one database.
//!
//! Each time the `LISTEN` starts, the first time included, subscribers get
//! [`DbNotice::Resync`] and should re-read what they show: whatever changed
//! before then, or while the connection was down, was never notified.
//!
//! The listener holds one connection from the app pool for as long as it
//! runs; `MAX_CONNECTIONS` in `yarvis-db` counts it.
//!
//! To watch another table: add the trigger to it in a migration and its
//! channel to the ones [`crate::AppState::new`] passes to [`DbNotify::new`].

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use sqlx::postgres::PgListener;
use tokio::sync::{broadcast, watch};

/// What a subscriber hears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbNotice {
    /// A row in the table changed (`notify_change()`).
    Changed,
    /// This row changed (`notify_row_change()`): its id, as text.
    RowChanged(Arc<str>),
    /// Notices may have been missed while the connection was down: re-read.
    Resync,
}

/// How many notices a slow subscriber can fall behind before it sees
/// `Lagged`. A subscriber that lags should re-read, as for a resync. Room
/// for a 1000-row statement on a table that notifies per row.
const QUEUE: usize = 1024;

/// Reconnect backoff after the listener fails.
const FIRST_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(30);

/// The server's `LISTEN` connection and one broadcast channel per watched
/// table. Cheap to clone. Does nothing until [`DbNotify::spawn`].
#[derive(Clone)]
pub struct DbNotify {
    channels: Arc<HashMap<&'static str, broadcast::Sender<DbNotice>>>,
    /// True while a `LISTEN` is in place.
    listening: watch::Sender<bool>,
    /// The listening connection's backend pid, 0 while not listening.
    listener_pid: Arc<AtomicI32>,
}

impl DbNotify {
    /// Watches `channels`, each one a trigger sends on (`yarvis_<table>`).
    pub fn new(channels: &[&'static str]) -> Self {
        let channels = channels
            .iter()
            .map(|channel| (*channel, broadcast::channel(QUEUE).0))
            .collect();
        Self {
            channels: Arc::new(channels),
            listening: watch::channel(false).0,
            listener_pid: Arc::default(),
        }
    }

    /// Notices on `channel`. Panics for a channel not passed to
    /// [`DbNotify::new`], since a subscriber to it would never hear anything.
    pub fn subscribe(&self, channel: &str) -> broadcast::Receiver<DbNotice> {
        self.channels
            .get(channel)
            .unwrap_or_else(|| panic!("db_notify doesn't watch `{channel}`"))
            .subscribe()
    }

    /// Listens on `db` until the process exits, reconnecting with backoff.
    /// Call once, after `db` is migrated.
    pub fn spawn(&self, db: yarvis_db::Db) -> tokio::task::JoinHandle<()> {
        tokio::spawn(self.clone().run(db))
    }

    /// Waits until the `LISTEN` is in place, so a change made after this
    /// returns is heard. For tests and for callers that must not miss one.
    pub async fn listening(&self) {
        let mut rx = self.listening.subscribe();
        // Only fails once `self.listening` is dropped, which `self` prevents.
        let _ = rx.wait_for(|on| *on).await;
    }

    /// The listening connection's backend pid, for diagnostics and for tests
    /// that cut it with `pg_terminate_backend`. `None` while not listening.
    pub fn listener_pid(&self) -> Option<i32> {
        Some(self.listener_pid.load(Ordering::Relaxed)).filter(|pid| *pid != 0)
    }

    async fn run(self, db: yarvis_db::Db) {
        let mut retry = FIRST_RETRY;
        loop {
            let err = self.listen(&db, &mut retry).await;
            self.listening.send_replace(false);
            self.listener_pid.store(0, Ordering::Relaxed);
            tracing::warn!("[db_notify] listening stopped: {err}; retrying in {retry:?}");
            tokio::time::sleep(retry).await;
            retry = (retry * 2).min(MAX_RETRY);
        }
    }

    /// One connection's worth of listening. Returns only on an error. Resets
    /// `retry` once it is listening.
    async fn listen(&self, db: &yarvis_db::Db, retry: &mut Duration) -> String {
        let pool = match db.pool() {
            Ok(pool) => pool,
            Err(e) => return e.to_string(),
        };
        let mut listener = match PgListener::connect_with(pool).await {
            Ok(listener) => listener,
            Err(e) => return e.to_string(),
        };
        let channels: Vec<&str> = self.channels.keys().copied().collect();
        if let Err(e) = listener.listen_all(channels).await {
            return e.to_string();
        }
        if let Err(e) = self.record_pid(&mut listener).await {
            return e.to_string();
        }
        self.listening.send_replace(true);
        *retry = FIRST_RETRY;
        // The first LISTEN too: a subscriber may have read its state before it.
        self.resync();
        loop {
            match listener.try_recv().await {
                Ok(Some(notice)) => {
                    let Some(change) = parse(notice.payload(), db.schema()) else {
                        continue;
                    };
                    if let Some(tx) = self.channels.get(notice.channel()) {
                        // No receivers is fine: nobody is watching that table.
                        let _ = tx.send(change);
                    }
                }
                // The connection dropped and was re-established, with the
                // LISTENs; whatever came in between is gone.
                Ok(None) => {
                    tracing::warn!("[db_notify] lost the connection; reconnected");
                    if let Err(e) = self.record_pid(&mut listener).await {
                        return e.to_string();
                    }
                    self.resync();
                }
                Err(e) => return e.to_string(),
            }
        }
    }

    async fn record_pid(&self, listener: &mut PgListener) -> sqlx::Result<()> {
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(listener)
            .await?;
        self.listener_pid.store(pid, Ordering::Relaxed);
        Ok(())
    }

    fn resync(&self) {
        for tx in self.channels.values() {
            let _ = tx.send(DbNotice::Resync);
        }
    }
}

/// The notice a payload stands for, or `None` for another schema's. The id
/// goes last and never holds a `:`, so the schema is everything before the
/// last one.
fn parse(payload: &str, schema: &str) -> Option<DbNotice> {
    if payload == schema {
        return Some(DbNotice::Changed);
    }
    let (from, id) = payload.rsplit_once(':')?;
    (from == schema).then(|| DbNotice::RowChanged(id.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_schema_or_a_schema_and_row() {
        assert_eq!(parse("public", "public"), Some(DbNotice::Changed));
        assert_eq!(
            parse("public:abc", "public"),
            Some(DbNotice::RowChanged("abc".into()))
        );
        assert_eq!(parse("other", "public"), None);
        assert_eq!(parse("other:abc", "public"), None);
        assert_eq!(parse("publicx:abc", "public"), None);
    }
}
