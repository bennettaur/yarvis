//! Live attention updates, fed by Postgres rather than by the code that
//! wrote the row.
//!
//! The `attention_items_notify_change` trigger (yarvis-db migration 3) sends
//! the id of every inserted or updated row on `yarvis_attention_items`, which
//! [`crate::db_notify`] hears. One task per process reads the changed rows
//! back and fans each stream frame out to every open `/api/attention/stream`.
//! So a row written by another process reaches the UI the same way as one written
//! here, and a write here is delivered once, through the trigger, with no
//! second in-process publish.
//!
//! The database stays the durable record. Whenever a change may have gone
//! unsent, the hub ends every open stream: on `DbNotice::Resync` (the listener
//! reconnected, so changes in the gap were never notified) and when it falls
//! behind `db_notify`'s queue. A stream that falls behind the hub's own buffer
//! ends the same way, alone. The web UI and the native apps reconnect when a
//! stream ends and re-read `GET /api/attention` first, so they catch up.
//!
//! The hub is also where attention triage starts ([`super::triage`]), since
//! it hears of every new item and knows whether anyone is there to notify.
//! With triage on, a new item is sent at once marked `deciding`, and sent
//! again when the decision is in or has run out of time.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use sqlx::PgPool;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;
use yarvis_llm::decision::DecisionMode;

use super::service::AttentionItem;
use super::triage::{may_triage, triage};
use crate::AppState;
use crate::db_notify::DbNotice;
use crate::features::agents::decide::decision_model_config;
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

/// A live delta on the attention stream.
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
    /// Items this server is asking the decision model about.
    deciding: Mutex<HashSet<Uuid>>,
}

impl Inner {
    fn deciding(&self) -> std::sync::MutexGuard<'_, HashSet<Uuid>> {
        self.deciding.lock().expect("attention deciding lock")
    }

    fn mark_deciding(&self, items: &mut [AttentionItem]) {
        let deciding = self.deciding();
        for item in items {
            item.deciding = deciding.contains(&item.id);
        }
    }
}

impl Default for AttentionHub {
    fn default() -> Self {
        Self {
            inner: Arc::new(Inner {
                tx: broadcast::channel(STREAM_BUFFER).0,
                started: OnceLock::new(),
                deciding: Mutex::default(),
            }),
        }
    }
}

impl AttentionHub {
    /// Messages for one stream. Starts the fan-out on first use, and waits
    /// briefly for the listener so the stream sees changes made once this
    /// returns.
    pub async fn subscribe(&self, state: &AppState) -> broadcast::Receiver<HubMessage> {
        let notify = &state.db_notify;
        if self.inner.started.set(()).is_ok() {
            let notices = notify.subscribe(CHANNEL);
            tokio::spawn(fan_out(notices, state.clone(), self.inner.clone()));
        }
        let rx = self.inner.tx.subscribe();
        let _ = tokio::time::timeout(LISTEN_WAIT, notify.listening()).await;
        rx
    }

    /// The items a decision is still coming for.
    pub fn deciding(&self) -> HashSet<Uuid> {
        self.inner.deciding().clone()
    }

    /// Flags the items a decision is still coming for, so a client that reads
    /// the list meanwhile doesn't notify early.
    pub fn mark_deciding(&self, items: &mut [AttentionItem]) {
        self.inner.mark_deciding(items);
    }
}

async fn fan_out(mut notices: broadcast::Receiver<DbNotice>, state: AppState, hub: Arc<Inner>) {
    let mut ids = Vec::new();
    // Decided items come back here so this loop does all the reading and
    // sending, and an older read can't arrive after a newer one.
    let (decided_tx, mut decided) = mpsc::unbounded_channel::<Uuid>();
    loop {
        let mut reset = false;
        // Not judged a second time when its frame goes out again.
        let mut just_decided = None;
        tokio::select! {
            notice = notices.recv() => match notice {
                Ok(notice) => reset |= collect(notice, &mut ids),
                Err(RecvError::Lagged(n)) => {
                    tracing::warn!("[attention] fell {n} changes behind; ending open streams");
                    reset = true;
                }
                Err(RecvError::Closed) => return,
            },
            Some(id) = decided.recv() => {
                hub.deciding().remove(&id);
                ids.push(id);
                just_decided = Some(id);
            }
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
        let read = match state.db.pool() {
            Ok(pool) => changed_items(pool, &ids).await.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        match read {
            Ok(mut items) => {
                start_triage(&state, &hub, &items, just_decided, &decided_tx).await;
                hub.mark_deciding(&mut items);
                for item in &items {
                    let _ = hub.tx.send(HubMessage::Frame(frame_for(item)));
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

/// Asks the decision model about the new items it may judge, if the user
/// switched that on. Only `on` marks them `deciding`: a trial changes nothing
/// the user sees.
async fn start_triage(
    state: &AppState,
    hub: &Arc<Inner>,
    items: &[AttentionItem],
    just_decided: Option<Uuid>,
    decided: &mpsc::UnboundedSender<Uuid>,
) {
    let new: Vec<&AttentionItem> = {
        let deciding = hub.deciding();
        items
            .iter()
            .filter(|item| {
                may_triage(item) && just_decided != Some(item.id) && !deciding.contains(&item.id)
            })
            .collect()
    };
    if new.is_empty() {
        return;
    }
    let config = decision_model_config(state).await;
    if config.triage_attention == DecisionMode::Off || config.model.is_none() {
        return;
    }
    for item in new {
        let holds_notification = config.triage_attention == DecisionMode::On;
        if holds_notification {
            hub.deciding().insert(item.id);
        }
        let (state, config, item) = (state.clone(), config.clone(), item.clone());
        // Dropped however the task ends, so a panic can't leave the item
        // waiting for a decision that never comes.
        let release = holds_notification.then(|| Release {
            id: item.id,
            decided: decided.clone(),
        });
        tokio::spawn(async move {
            let _release = release;
            triage(&state, &config, &item).await;
        });
    }
}

/// Reports an item decided when dropped.
struct Release {
    id: Uuid,
    decided: mpsc::UnboundedSender<Uuid>,
}

impl Drop for Release {
    fn drop(&mut self) {
        let _ = self.decided.send(self.id);
    }
}

/// The rows for `ids`, in commit order. A row that changed more than once in
/// the batch comes once, where it last changed, with its latest state.
async fn changed_items(pool: &PgPool, ids: &[Uuid]) -> sqlx::Result<Vec<AttentionItem>> {
    let last: HashMap<Uuid, usize> = ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    let unique: Vec<Uuid> = last.keys().copied().collect();
    let mut items: Vec<AttentionItem> =
        sqlx::query_as("SELECT * FROM attention_items WHERE id = ANY($1)")
            .bind(&unique)
            .fetch_all(pool)
            .await?;
    items.sort_by_key(|item| last[&item.id]);
    Ok(items)
}

fn frame_for(item: &AttentionItem) -> Arc<str> {
    serde_json::to_string(&StreamEvent::Item { item })
        .expect("an attention item always serializes")
        .into()
}
