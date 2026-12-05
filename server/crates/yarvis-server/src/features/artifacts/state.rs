//! Tells open artifact panes that an artifact changed, so the user can watch
//! the agent write it. Process-local, like the activity hub: a change nobody
//! is watching is dropped, and a pane fetches the artifact itself on each
//! signal.
//!
//! A second app instance sharing the database has its own hub, so a pane
//! there won't hear about writes made here until it reopens the artifact.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

/// Signals a pane may fall behind by. A pane only ever needs the latest one,
/// and a delete is the last signal an artifact gets, so a lagging receiver
/// still sees it.
const BUFFER: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactChange {
    Updated,
    Deleted,
}

impl ArtifactChange {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Updated => "updated",
            Self::Deleted => "deleted",
        }
    }
}

/// Live updates per artifact, for the pages that have it open.
#[derive(Clone, Default)]
pub struct ArtifactsHub {
    channels: Arc<Mutex<HashMap<String, broadcast::Sender<ArtifactChange>>>>,
}

impl ArtifactsHub {
    /// Never fails the write that triggered it.
    pub fn publish(&self, id: &str, change: ArtifactChange) {
        let channels = self.channels.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sender) = channels.get(id) {
            let _ = sender.send(change);
        }
    }

    /// Follows one artifact until the subscription is dropped.
    pub fn subscribe(&self, id: &str) -> ArtifactSubscription {
        let mut channels = self.channels.lock().unwrap_or_else(|e| e.into_inner());
        let receiver = channels
            .entry(id.to_string())
            .or_insert_with(|| broadcast::channel(BUFFER).0)
            .subscribe();
        ArtifactSubscription {
            hub: self.clone(),
            id: id.to_string(),
            receiver: Some(receiver),
        }
    }

    /// How many panes follow an artifact, so a test can see a closed one let go.
    pub fn listener_count(&self, id: &str) -> usize {
        let channels = self.channels.lock().unwrap_or_else(|e| e.into_inner());
        channels.get(id).map_or(0, |s| s.receiver_count())
    }
}

pub struct ArtifactSubscription {
    hub: ArtifactsHub,
    id: String,
    receiver: Option<broadcast::Receiver<ArtifactChange>>,
}

impl ArtifactSubscription {
    /// The next signal, or `None` once the hub is gone. A pane that fell
    /// behind skips to what is still buffered.
    pub async fn recv(&mut self) -> Option<ArtifactChange> {
        let receiver = self.receiver.as_mut()?;
        loop {
            match receiver.recv().await {
                Ok(change) => return Some(change),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }

    /// A signal already waiting, without blocking.
    pub fn try_recv(&mut self) -> Option<ArtifactChange> {
        let receiver = self.receiver.as_mut()?;
        loop {
            match receiver.try_recv() {
                Ok(change) => return Some(change),
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => return None,
            }
        }
    }
}

/// The sender goes with its last receiver, so the map doesn't keep one per
/// artifact ever opened.
impl Drop for ArtifactSubscription {
    fn drop(&mut self) {
        let mut channels = self.hub.channels.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.receiver.take());
        if channels
            .get(&self.id)
            .is_some_and(|s| s.receiver_count() == 0)
        {
            channels.remove(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(sub: &mut ArtifactSubscription) -> Vec<ArtifactChange> {
        std::iter::from_fn(|| sub.try_recv()).collect()
    }

    #[test]
    fn tells_every_open_pane_and_stops_telling_one_once_it_unsubscribes() {
        let hub = ArtifactsHub::default();
        let mut a = hub.subscribe("one");
        let mut b = hub.subscribe("one");
        hub.publish("one", ArtifactChange::Updated);
        let seen_a = drain(&mut a);
        drop(a);
        hub.publish("one", ArtifactChange::Deleted);
        let seen_b = drain(&mut b);
        drop(b);
        hub.publish("one", ArtifactChange::Updated);
        assert_eq!(seen_a, [ArtifactChange::Updated]);
        assert_eq!(seen_b, [ArtifactChange::Updated, ArtifactChange::Deleted]);
        assert_eq!(hub.listener_count("one"), 0);
    }

    #[test]
    fn keeps_a_closed_pane_from_stopping_the_write_or_the_others() {
        let hub = ArtifactsHub::default();
        let closed = hub.subscribe("two");
        let mut open = hub.subscribe("two");
        drop(closed);
        hub.publish("two", ArtifactChange::Updated);
        assert_eq!(drain(&mut open), [ArtifactChange::Updated]);
    }

    #[test]
    fn only_tells_listeners_of_the_artifact_that_changed() {
        let hub = ArtifactsHub::default();
        let mut sub = hub.subscribe("three");
        hub.publish("other", ArtifactChange::Updated);
        assert!(drain(&mut sub).is_empty());
    }
}
