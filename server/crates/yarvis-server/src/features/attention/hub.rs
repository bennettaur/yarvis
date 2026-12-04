//! Live attention updates, fed by Postgres rather than by the code that
//! wrote the row.
//!
//! The `attention_items_notify_change` trigger (yarvis-db migration 3) sends
//! the id of every inserted or updated row on `yarvis_attention_items`, which
//! [`crate::db_notify`] hears. One task per process reads the changed rows
//! back and fans each stream frame out to every open `/api/attention/stream`.
//! So a row the Bun sidecar writes reaches the UI the same way as one written
//! here, and a write here is delivered once, through the trigger, with no
//! second in-process publish.
//!
//! The database stays the durable record. Whenever a change may have gone
//! unsent, the hub ends every open stream: on `DbNotice::Resync` (the listener
//! reconnected, so changes in the gap were never notified) and when it falls
//! behind `db_notify`'s queue. A stream that falls behind the hub's own buffer
//! ends the same way, alone. The web UI and the native apps reconnect when a
//! stream ends and re-read `GET /api/attention` first, so they catch up.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::Serialize;
use sqlx::PgPool;
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use uuid::Uuid;
use yarvis_db::Db;

use super::service::AttentionItem;
use crate::db_notify::{DbNotice, DbNotify};
use crate::features::parse_uuid;

/// The channel the trigger notifies on.
pub const CHANNEL: &str = "yarvis_attention_items";

/// Frames a stream may fall behind by before it is ended, so a client that
/// stops reading can't grow the buffer without limit. Large enough for a
/// workspace clear to reach a client that reads at a normal pace.
const STREAM_BUFFER: usize = 1024;

/// How long opening a stream waits for the listener's `LISTEN`, so a change
/// made right after the stream opens isn't missed. Bounded, so a listener
/// stuck reconnecting doesn't hold the response.
const LISTEN_WAIT: Duration = Duration::from_secs(5);

/// A live delta on the attention stream, as the sidecar's hub sent it.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum StreamEvent<'a> {
    Item { item: &'a AttentionItem },
}

/// What the hub sends each open stream.
#[derive(Clone)]
pub enum HubMessage {
    /// A complete `data` payload, serialized once for every stream.
    Frame(Arc<str>),
    /// Changes may have gone unsent: end the stream so the client re-reads.
    Reset,
}

/// Shared by every clone of the app state.
#[derive(Clone)]
pub struct AttentionHub {
    inner: Arc<Inner>,
}

struct Inner {
    tx: broadcast::Sender<HubMessage>,
    started: OnceLock<()>,
}

impl Default for AttentionHub {
    fn default() -> Self {
        Self {
            inner: Arc::new(Inner {
                tx: broadcast::channel(STREAM_BUFFER).0,
                started: OnceLock::new(),
            }),
        }
    }
}

impl AttentionHub {
    /// Messages for one stream. Starts the fan-out on first use, and waits
    /// briefly for the listener so the stream sees changes made once this
    /// returns.
    pub async fn subscribe(&self, notify: &DbNotify, db: &Db) -> broadcast::Receiver<HubMessage> {
        if self.inner.started.set(()).is_ok() {
            let notices = notify.subscribe(CHANNEL);
            tokio::spawn(fan_out(notices, db.clone(), self.inner.clone()));
        }
        let rx = self.inner.tx.subscribe();
        let _ = tokio::time::timeout(LISTEN_WAIT, notify.listening()).await;
        rx
    }
}

async fn fan_out(mut notices: broadcast::Receiver<DbNotice>, db: Db, hub: Arc<Inner>) {
    let mut ids = Vec::new();
    loop {
        let mut reset = false;
        match notices.recv().await {
            Ok(notice) => reset |= collect(notice, &mut ids),
            Err(RecvError::Lagged(n)) => {
                tracing::warn!("[attention] fell {n} changes behind; ending open streams");
                reset = true;
            }
            Err(RecvError::Closed) => return,
        }
        // One statement can change many rows, each its own notice: take what
        // is already queued and read it all in one query.
        loop {
            match notices.try_recv() {
                Ok(notice) => reset |= collect(notice, &mut ids),
                Err(TryRecvError::Lagged(n)) => {
                    tracing::warn!("[attention] fell {n} changes behind; ending open streams");
                    reset = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Closed) => return,
            }
        }
        if reset {
            // Every stream ends, so the frames for these ids would go nowhere.
            let _ = hub.tx.send(HubMessage::Reset);
            ids.clear();
            continue;
        }
        if ids.is_empty() || hub.tx.receiver_count() == 0 {
            ids.clear();
            continue;
        }
        let read = match db.pool() {
            Ok(pool) => frames_for(pool, &ids).await.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        match read {
            Ok(frames) => {
                for frame in frames {
                    let _ = hub.tx.send(HubMessage::Frame(frame));
                }
            }
            Err(e) => {
                tracing::warn!("[attention] couldn't read {} changed items: {e}", ids.len());
                let _ = hub.tx.send(HubMessage::Reset);
            }
        }
        ids.clear();
    }
}

/// Adds a changed row's id to `ids`, keeping arrival order. Returns true for
/// a `Resync`, after which open streams must re-read.
fn collect(notice: DbNotice, ids: &mut Vec<Uuid>) -> bool {
    match notice {
        DbNotice::RowChanged(id) => {
            if let Some(id) = parse_uuid(&id) {
                ids.push(id);
            }
            false
        }
        DbNotice::Resync => true,
        // The trigger on attention_items always names the row.
        DbNotice::Changed => false,
    }
}

/// The frames for `ids`, in commit order, one per row. A row that changed
/// more than once in the batch is sent once, where it last changed, with
/// its latest state.
async fn frames_for(pool: &PgPool, ids: &[Uuid]) -> sqlx::Result<Vec<Arc<str>>> {
    let last: HashMap<Uuid, usize> = ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    let unique: Vec<Uuid> = last.keys().copied().collect();
    let mut items: Vec<AttentionItem> =
        sqlx::query_as("SELECT * FROM attention_items WHERE id = ANY($1)")
            .bind(&unique)
            .fetch_all(pool)
            .await?;
    items.sort_by_key(|item| last[&item.id]);
    Ok(items
        .iter()
        .map(|item| {
            serde_json::to_string(&StreamEvent::Item { item })
                .expect("an attention item always serializes")
                .into()
        })
        .collect())
}
