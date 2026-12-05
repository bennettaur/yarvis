//! The best-effort side effects of starting work on an Azure Boards work item
//! (assign it to the viewer, move it to a started state) and the state choices
//! start-work and closing need. The workspace and issue link are the source of
//! truth, so each write here degrades to a warning, as in `jira::service`.
//! Ported from `sidecar/src/azureBoards/service.ts`.

use std::fmt::Display;

use yarvis_forge::azure_boards::types::{BoardsState, BoardsStateCategory};
use yarvis_forge::azure_boards::{AzureBoardsClient, BoardsStateInfo};

use crate::features::issues::status_names::{is_in_progress_name, names_exactly};

/// The slice of the Boards client the side effects use, so tests can fake it.
pub trait BoardsStartWorkClient {
    type Error: Display;
    fn viewer_unique_name(&self) -> impl Future<Output = Result<String, Self::Error>> + Send;
    fn assign(
        &self,
        id: i64,
        unique_name: Option<&str>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
    fn state_info(
        &self,
        id: i64,
    ) -> impl Future<Output = Result<BoardsStateInfo, Self::Error>> + Send;
    fn set_state(
        &self,
        id: i64,
        state: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

impl BoardsStartWorkClient for AzureBoardsClient {
    type Error = yarvis_forge::azure_boards::ClientError;

    async fn viewer_unique_name(&self) -> Result<String, Self::Error> {
        Ok(self.viewer().await?.unique_name)
    }

    async fn assign(&self, id: i64, unique_name: Option<&str>) -> Result<(), Self::Error> {
        AzureBoardsClient::assign(self, id, unique_name).await
    }

    async fn state_info(&self, id: i64) -> Result<BoardsStateInfo, Self::Error> {
        AzureBoardsClient::state_info(self, id).await
    }

    async fn set_state(&self, id: i64, state: &str) -> Result<(), Self::Error> {
        AzureBoardsClient::set_state(self, id, state).await
    }
}

#[derive(Debug, Clone, Default)]
pub struct BoardsStartWorkOptions {
    pub assign_self: bool,
    pub move_to_in_progress: bool,
    /// A state the user picked in the Start Work dialog, overriding the default.
    pub state: Option<String>,
}

/// The state to move to when starting work. A `requested` state wins when the
/// type allows it. Otherwise the best in-progress match: "In Progress", then
/// "Active" (the Agile and CMMI name), then any in-progress-category state.
pub fn pick_start_work_state<'a>(
    states: &'a [BoardsState],
    requested: Option<&str>,
) -> Option<&'a BoardsState> {
    if let Some(requested) = requested {
        return states.iter().find(|s| s.name == requested);
    }
    let in_progress: Vec<_> = states
        .iter()
        .filter(|s| s.category == BoardsStateCategory::InProgress)
        .collect();
    in_progress
        .iter()
        .find(|s| is_in_progress_name(&s.name))
        .or_else(|| {
            in_progress
                .iter()
                .find(|s| names_exactly(&s.name, "active"))
        })
        .or_else(|| in_progress.first())
        .copied()
}

pub async fn apply_boards_start_work_side_effects<C: BoardsStartWorkClient>(
    boards: &C,
    id: i64,
    opts: &BoardsStartWorkOptions,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if opts.assign_self {
        let assigned = async {
            let unique_name = boards.viewer_unique_name().await?;
            boards.assign(id, Some(&unique_name)).await
        };
        if let Err(e) = assigned.await {
            warnings.push(format!("could not assign work item: {e}"));
        }
    }
    if opts.move_to_in_progress {
        let moved = async {
            let info = boards.state_info(id).await?;
            match pick_start_work_state(&info.states, opts.state.as_deref()) {
                None => Ok(false),
                Some(target) if target.name == info.state => Ok(true),
                Some(target) => boards.set_state(id, &target.name).await.map(|()| true),
            }
        };
        match moved.await {
            Ok(true) => {}
            Ok(false) => warnings.push(match &opts.state {
                Some(state) => format!("\"{state}\" is not a state this work item type allows"),
                None => "no in-progress state available for this work item type".into(),
            }),
            Err(e) => warnings.push(format!("could not change state: {e}")),
        }
    }
    warnings
}

/// The state that closes a work item. "Removed" shares the done category but
/// means the work was dropped, so it is never picked.
pub fn pick_close_state(states: &[BoardsState]) -> Option<&BoardsState> {
    let done: Vec<_> = states
        .iter()
        .filter(|s| s.category == BoardsStateCategory::Done && !names_exactly(&s.name, "removed"))
        .collect();
    done.iter()
        .find(|s| names_exactly(&s.name, "done"))
        .or_else(|| done.iter().find(|s| names_exactly(&s.name, "closed")))
        .or_else(|| done.first())
        .copied()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn state(name: &str, category: BoardsStateCategory) -> BoardsState {
        BoardsState {
            name: name.into(),
            category,
        }
    }

    fn agile() -> Vec<BoardsState> {
        vec![
            state("New", BoardsStateCategory::Todo),
            state("Active", BoardsStateCategory::InProgress),
            state("Resolved", BoardsStateCategory::Done),
            state("Closed", BoardsStateCategory::Done),
        ]
    }

    mod pick_start_work_state {
        use super::*;

        #[test]
        fn prefers_a_state_named_in_progress_over_other_in_progress_states() {
            let states = [
                state("Blocked", BoardsStateCategory::InProgress),
                state("In Progress", BoardsStateCategory::InProgress),
            ];
            assert_eq!(
                pick_start_work_state(&states, None).unwrap().name,
                "In Progress"
            );
        }

        #[test]
        fn picks_active_in_the_agile_process() {
            assert_eq!(
                pick_start_work_state(&agile(), None).unwrap().name,
                "Active"
            );
        }

        #[test]
        fn uses_the_requested_state_when_the_type_allows_it_and_nothing_otherwise() {
            assert_eq!(
                pick_start_work_state(&agile(), Some("Resolved"))
                    .unwrap()
                    .name,
                "Resolved"
            );
            assert!(pick_start_work_state(&agile(), Some("Doing")).is_none());
        }

        #[test]
        fn returns_null_when_no_state_is_in_progress() {
            assert!(
                pick_start_work_state(&[state("To Do", BoardsStateCategory::Todo)], None).is_none()
            );
        }
    }

    /// Records the writes start-work makes; any step can fail.
    struct Stub {
        current: &'static str,
        states: Vec<BoardsState>,
        fail_viewer: bool,
        fail_set_state: bool,
        calls: Mutex<Vec<String>>,
    }

    impl Default for Stub {
        fn default() -> Self {
            Self {
                current: "New",
                states: agile(),
                fail_viewer: false,
                fail_set_state: false,
                calls: Mutex::default(),
            }
        }
    }

    impl Stub {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl BoardsStartWorkClient for Stub {
        type Error = String;

        async fn viewer_unique_name(&self) -> Result<String, String> {
            if self.fail_viewer {
                return Err("401".into());
            }
            Ok("jane@acme.com".into())
        }

        async fn assign(&self, id: i64, who: Option<&str>) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("assign {id} {}", who.unwrap_or("null")));
            Ok(())
        }

        async fn state_info(&self, _: i64) -> Result<BoardsStateInfo, String> {
            Ok(BoardsStateInfo {
                state: self.current.into(),
                states: self.states.clone(),
            })
        }

        async fn set_state(&self, id: i64, state: &str) -> Result<(), String> {
            if self.fail_set_state {
                return Err("400".into());
            }
            self.calls
                .lock()
                .unwrap()
                .push(format!("state {id} {state}"));
            Ok(())
        }
    }

    fn opts(assign_self: bool, move_to_in_progress: bool) -> BoardsStartWorkOptions {
        BoardsStartWorkOptions {
            assign_self,
            move_to_in_progress,
            state: None,
        }
    }

    mod apply_boards_start_work_side_effects {
        use super::*;

        #[tokio::test]
        async fn assigns_the_viewer_and_moves_the_item_to_its_in_progress_state() {
            let stub = Stub::default();
            let warnings = apply_boards_start_work_side_effects(&stub, 7, &opts(true, true)).await;
            assert!(warnings.is_empty());
            assert_eq!(stub.calls(), ["assign 7 jane@acme.com", "state 7 Active"]);
        }

        #[tokio::test]
        async fn skips_the_state_write_when_the_item_is_already_there() {
            let stub = Stub {
                current: "Active",
                ..Stub::default()
            };
            apply_boards_start_work_side_effects(&stub, 7, &opts(false, true)).await;
            assert!(stub.calls().is_empty());
        }

        #[tokio::test]
        async fn turns_a_failed_assign_into_a_warning_instead_of_throwing() {
            let stub = Stub {
                fail_viewer: true,
                ..Stub::default()
            };
            let warnings = apply_boards_start_work_side_effects(&stub, 7, &opts(true, false)).await;
            assert_eq!(warnings, ["could not assign work item: 401"]);
        }

        #[tokio::test]
        async fn turns_a_failed_state_change_into_a_warning() {
            let stub = Stub {
                fail_set_state: true,
                ..Stub::default()
            };
            let warnings = apply_boards_start_work_side_effects(&stub, 7, &opts(false, true)).await;
            assert_eq!(warnings, ["could not change state: 400"]);
        }

        #[tokio::test]
        async fn warns_when_the_type_has_no_in_progress_state() {
            let stub = Stub {
                states: vec![state("New", BoardsStateCategory::Todo)],
                ..Stub::default()
            };
            let warnings = apply_boards_start_work_side_effects(&stub, 7, &opts(false, true)).await;
            assert_eq!(
                warnings,
                ["no in-progress state available for this work item type"]
            );
        }

        #[tokio::test]
        async fn names_the_requested_state_when_the_type_doesnt_allow_it() {
            let stub = Stub::default();
            let options = BoardsStartWorkOptions {
                state: Some("Doing".into()),
                ..opts(false, true)
            };
            let warnings = apply_boards_start_work_side_effects(&stub, 7, &options).await;
            assert_eq!(
                warnings,
                ["\"Doing\" is not a state this work item type allows"]
            );
            assert!(stub.calls().is_empty());
        }
    }

    mod pick_close_state {
        use super::*;

        fn done(name: &str) -> BoardsState {
            state(name, BoardsStateCategory::Done)
        }

        #[test]
        fn picks_closed_in_the_agile_process() {
            assert_eq!(pick_close_state(&agile()).unwrap().name, "Closed");
        }

        #[test]
        fn never_picks_removed_which_means_the_work_was_dropped() {
            let states = [state("To Do", BoardsStateCategory::Todo), done("Removed")];
            assert!(pick_close_state(&states).is_none());
        }

        #[test]
        fn prefers_done_then_closed_matching_the_whole_name() {
            let name = |states: &[BoardsState]| pick_close_state(states).map(|s| s.name.clone());
            assert_eq!(
                name(&[done("Closed"), done(" Done ")]).as_deref(),
                Some(" Done ")
            );
            assert_eq!(
                name(&[done("Not Done"), done("Done Later"), done("Closed")]).as_deref(),
                Some("Closed")
            );
            assert_eq!(
                name(&[done("Reclosed"), done("Closed Out"), done(" closed")]).as_deref(),
                Some(" closed")
            );
            // Only the state named exactly Removed is ruled out.
            assert_eq!(
                name(&[done("Removed Duplicate")]).as_deref(),
                Some("Removed Duplicate")
            );
            assert_eq!(name(&[done("Unremoved")]).as_deref(), Some("Unremoved"));
            assert_eq!(name(&[done(" Removed ")]), None);
        }
    }
}
