//! Reports a chat turn's steps to the Agent Field page as they happen.
//! Ported from `sidecar/src/activity/agentTurn.ts`. The sidecar wrapped the
//! turn's event stream; here the turn's driver calls one method per event, so
//! this module needn't know the chat module's event type.

use std::collections::HashMap;

use super::classify::yarvis_tool_type;
use super::state::{ActivityHub, ActivityType};

/// One turn's reporter. `source` is the surface the turn came from, so each
/// surface orbits as its own node.
pub struct TurnActivity {
    hub: ActivityHub,
    source: String,
    tool_names: HashMap<String, String>,
}

impl TurnActivity {
    /// Starts reporting a turn, which reports its prompt.
    pub fn start(hub: &ActivityHub, source: &str) -> Self {
        let turn = Self {
            hub: hub.clone(),
            source: source.to_string(),
            tool_names: HashMap::new(),
        };
        turn.report(ActivityType::Prompt, &format!("{source} turn"));
        turn
    }

    fn report(&self, kind: ActivityType, label: &str) {
        self.hub.report_yarvis(&self.source, kind, label);
    }

    pub fn tool_call(&mut self, id: &str, name: &str) {
        self.tool_names.insert(id.to_string(), name.to_string());
        self.report(yarvis_tool_type(name), name);
    }

    pub fn tool_result(&self, id: &str, failed: bool) {
        if failed {
            let name = self.tool_names.get(id).map_or("tool", String::as_str);
            self.report(ActivityType::Error, &format!("{name} failed"));
        }
    }

    /// The turn failed. A turn the user stopped isn't a failure worth a red
    /// flash, so pass `stopped` when the user cancelled it.
    pub fn error(&self, stopped: bool) {
        if !stopped {
            self.report(ActivityType::Error, "turn failed");
        }
    }

    pub fn done(&self) {
        self.report(ActivityType::Done, "turn complete");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::activity::state::{ActivityEvent, ActivityOrigin};

    fn drain(rx: &mut tokio::sync::broadcast::Receiver<ActivityEvent>) -> Vec<ActivityEvent> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn reports_the_prompt_each_tool_a_failed_tool_and_the_end_of_the_turn() {
        let hub = ActivityHub::default();
        let mut rx = hub.subscribe();
        let mut turn = TurnActivity::start(&hub, "voice");
        turn.tool_call("1", "list_tasks");
        turn.tool_result("1", false);
        turn.tool_call("2", "create_task");
        turn.tool_result("2", true);
        turn.done();
        let seen = drain(&mut rx);
        let steps: Vec<(ActivityType, &str)> =
            seen.iter().map(|e| (e.kind, e.label.as_str())).collect();
        assert_eq!(
            steps,
            vec![
                (ActivityType::Prompt, "voice turn"),
                (ActivityType::Read, "list_tasks"),
                (ActivityType::Edit, "create_task"),
                (ActivityType::Error, "create_task failed"),
                (ActivityType::Done, "turn complete"),
            ]
        );
        assert!(
            seen.iter()
                .all(|e| e.origin == ActivityOrigin::Yarvis && e.source == "voice")
        );
    }

    #[test]
    fn reports_a_turn_that_failed_on_its_own_as_an_error() {
        let hub = ActivityHub::default();
        let mut rx = hub.subscribe();
        TurnActivity::start(&hub, "chat").error(false);
        let kinds: Vec<_> = drain(&mut rx)
            .iter()
            .map(|e| (e.kind, e.label.clone()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (ActivityType::Prompt, "chat turn".to_string()),
                (ActivityType::Error, "turn failed".to_string()),
            ]
        );
    }

    #[test]
    fn doesnt_report_a_turn_the_user_stopped_as_a_failure() {
        let hub = ActivityHub::default();
        let mut rx = hub.subscribe();
        TurnActivity::start(&hub, "chat").error(true);
        let kinds: Vec<_> = drain(&mut rx).iter().map(|e| e.kind).collect();
        assert_eq!(kinds, vec![ActivityType::Prompt]);
    }
}
