//! The best-effort JIRA side effects of starting work on a ticket, and the
//! transition choices start-work and closing need. The workspace and issue
//! link are the source of truth, so each JIRA write here degrades to a warning
//! rather than aborting, the mirror of GitHub's assign and label in
//! `issues::service`.
//! Ported from `sidecar/src/jira/service.ts`.

use std::fmt::Display;

use yarvis_forge::jira::JiraClient;
use yarvis_forge::jira::types::{JiraStatusCategory, JiraTransition};

use crate::features::issues::status_names::{is_in_progress_name, names_exactly};

/// The slice of the JIRA client the side effects use, so tests can fake it.
pub trait JiraStartWorkClient {
    type Error: Display;
    fn my_account_id(&self) -> impl Future<Output = Result<String, Self::Error>> + Send;
    fn assign(
        &self,
        key: &str,
        account_id: Option<&str>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
    fn transitions(
        &self,
        key: &str,
    ) -> impl Future<Output = Result<Vec<JiraTransition>, Self::Error>> + Send;
    fn transition_issue(
        &self,
        key: &str,
        transition_id: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

impl JiraStartWorkClient for JiraClient {
    type Error = yarvis_forge::jira::ClientError;

    async fn my_account_id(&self) -> Result<String, Self::Error> {
        Ok(self.myself().await?.account_id)
    }

    async fn assign(&self, key: &str, account_id: Option<&str>) -> Result<(), Self::Error> {
        JiraClient::assign(self, key, account_id).await
    }

    async fn transitions(&self, key: &str) -> Result<Vec<JiraTransition>, Self::Error> {
        JiraClient::transitions(self, key).await
    }

    async fn transition_issue(&self, key: &str, transition_id: &str) -> Result<(), Self::Error> {
        JiraClient::transition_issue(self, key, transition_id).await
    }
}

#[derive(Debug, Clone, Default)]
pub struct JiraStartWorkOptions {
    pub assign_self: bool,
    pub transition_to_in_progress: bool,
    /// A transition the user picked in the Start Work dialog, overriding the
    /// in-progress heuristic, since which status means "started" varies by
    /// workflow.
    pub transition_id: Option<String>,
}

/// The transition to apply when starting work. An explicit `transition_id`
/// wins. Otherwise the best in-progress match: the in-progress category also
/// covers statuses like "Blocked", so a status named "In Progress" comes
/// first, then any whose name contains "progress", then the first
/// in-progress-category one.
pub fn pick_start_work_transition<'a>(
    transitions: &'a [JiraTransition],
    transition_id: Option<&str>,
) -> Option<&'a JiraTransition> {
    if let Some(id) = transition_id {
        return transitions.iter().find(|t| t.id == id);
    }
    let in_progress: Vec<_> = transitions
        .iter()
        .filter(|t| t.to_status_category == JiraStatusCategory::InProgress)
        .collect();
    in_progress
        .iter()
        .find(|t| is_in_progress_name(&t.to_status_name))
        .or_else(|| {
            in_progress
                .iter()
                .find(|t| t.to_status_name.to_lowercase().contains("progress"))
        })
        .or_else(|| in_progress.first())
        .copied()
}

/// Assigns the issue to the viewer and moves it to a started status (JIRA's
/// version of GitHub's assign and "in progress" label). When no target status
/// resolves, which some workflows gate, that is a warning, not a failure.
pub async fn apply_jira_start_work_side_effects<C: JiraStartWorkClient>(
    jira: &C,
    key: &str,
    opts: &JiraStartWorkOptions,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if opts.assign_self {
        let assigned = async {
            let account_id = jira.my_account_id().await?;
            jira.assign(key, Some(&account_id)).await
        };
        if let Err(e) = assigned.await {
            warnings.push(format!("could not assign issue: {e}"));
        }
    }
    if opts.transition_to_in_progress {
        let moved = async {
            let transitions = jira.transitions(key).await?;
            match pick_start_work_transition(&transitions, opts.transition_id.as_deref()) {
                Some(target) => jira.transition_issue(key, &target.id).await.map(|()| true),
                None => Ok(false),
            }
        };
        match moved.await {
            Ok(true) => {}
            Ok(false) => {
                warnings.push("no in-progress transition available from the current status".into())
            }
            Err(e) => warnings.push(format!("could not transition issue: {e}")),
        }
    }
    warnings
}

/// The transition that closes an issue: a done-category one, preferring a
/// status named "Done" over others such as "Won't Do".
pub fn pick_close_transition(transitions: &[JiraTransition]) -> Option<&JiraTransition> {
    let done: Vec<_> = transitions
        .iter()
        .filter(|t| t.to_status_category == JiraStatusCategory::Done)
        .collect();
    done.iter()
        .find(|t| names_exactly(&t.to_status_name, "done"))
        .or_else(|| done.first())
        .copied()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn transition(id: &str, name: &str, to: &str, category: JiraStatusCategory) -> JiraTransition {
        JiraTransition {
            id: id.into(),
            name: name.into(),
            to_status_name: to.into(),
            to_status_category: category,
        }
    }

    fn in_progress() -> JiraTransition {
        transition(
            "21",
            "Start Progress",
            "In Progress",
            JiraStatusCategory::InProgress,
        )
    }

    fn done() -> JiraTransition {
        transition("31", "Done", "Done", JiraStatusCategory::Done)
    }

    // JIRA puts "Blocked" in the in-progress category too, so it must not be
    // picked ahead of a real "In Progress".
    fn blocked() -> JiraTransition {
        transition("11", "Block", "Blocked", JiraStatusCategory::InProgress)
    }

    #[derive(Default)]
    struct Recorded {
        assigned: Option<Option<String>>,
        transition_id: Option<String>,
    }

    #[derive(Default)]
    struct FakeJira {
        transitions: Vec<JiraTransition>,
        fail_assign: bool,
        fail_transitions: bool,
        recorded: Mutex<Recorded>,
    }

    impl JiraStartWorkClient for FakeJira {
        type Error = String;

        async fn my_account_id(&self) -> Result<String, String> {
            Ok("acc-me".into())
        }

        async fn assign(&self, _: &str, account_id: Option<&str>) -> Result<(), String> {
            if self.fail_assign {
                return Err("assign failed".into());
            }
            self.recorded.lock().unwrap().assigned = Some(account_id.map(str::to_string));
            Ok(())
        }

        async fn transitions(&self, _: &str) -> Result<Vec<JiraTransition>, String> {
            if self.fail_transitions {
                return Err("transitions failed".into());
            }
            Ok(self.transitions.clone())
        }

        async fn transition_issue(&self, _: &str, id: &str) -> Result<(), String> {
            self.recorded.lock().unwrap().transition_id = Some(id.into());
            Ok(())
        }
    }

    fn fake(transitions: Vec<JiraTransition>) -> FakeJira {
        FakeJira {
            transitions,
            ..FakeJira::default()
        }
    }

    fn opts(assign_self: bool, transition: bool) -> JiraStartWorkOptions {
        JiraStartWorkOptions {
            assign_self,
            transition_to_in_progress: transition,
            transition_id: None,
        }
    }

    mod pick_start_work_transition {
        use super::*;

        #[test]
        fn prefers_a_status_named_in_progress_over_other_in_progress_category_statuses() {
            let list = [blocked(), in_progress()];
            assert_eq!(pick_start_work_transition(&list, None).unwrap().id, "21");
        }

        #[test]
        fn honours_an_explicit_transition_id_ignoring_the_heuristic() {
            let list = [blocked(), in_progress()];
            assert_eq!(
                pick_start_work_transition(&list, Some("11")).unwrap().id,
                "11"
            );
        }

        #[test]
        fn falls_back_to_the_first_in_progress_category_transition_when_none_is_named_progress() {
            let list = [blocked(), done()];
            assert_eq!(pick_start_work_transition(&list, None).unwrap().id, "11");
        }

        #[test]
        fn returns_null_when_no_in_progress_transition_exists() {
            assert!(pick_start_work_transition(&[done()], None).is_none());
        }
    }

    mod apply_jira_start_work_side_effects {
        use super::*;

        #[tokio::test]
        async fn assigns_self_and_transitions_to_the_first_in_progress_status() {
            let jira = fake(vec![done(), in_progress()]);
            let warnings =
                apply_jira_start_work_side_effects(&jira, "PROJ-1", &opts(true, true)).await;
            assert!(warnings.is_empty());
            let recorded = jira.recorded.lock().unwrap();
            assert_eq!(recorded.assigned, Some(Some("acc-me".into())));
            assert_eq!(recorded.transition_id.as_deref(), Some("21"));
        }

        #[tokio::test]
        async fn does_not_transition_to_blocked_when_an_in_progress_status_is_available() {
            let jira = fake(vec![blocked(), in_progress()]);
            apply_jira_start_work_side_effects(&jira, "PROJ-1", &opts(false, true)).await;
            assert_eq!(
                jira.recorded.lock().unwrap().transition_id.as_deref(),
                Some("21")
            );
        }

        #[tokio::test]
        async fn applies_an_explicit_transition_id_when_provided() {
            let jira = fake(vec![blocked(), in_progress()]);
            let options = JiraStartWorkOptions {
                transition_id: Some("11".into()),
                ..opts(false, true)
            };
            apply_jira_start_work_side_effects(&jira, "PROJ-1", &options).await;
            assert_eq!(
                jira.recorded.lock().unwrap().transition_id.as_deref(),
                Some("11")
            );
        }

        #[tokio::test]
        async fn skips_both_side_effects_when_the_options_are_off() {
            let jira = fake(vec![in_progress()]);
            let warnings =
                apply_jira_start_work_side_effects(&jira, "PROJ-1", &opts(false, false)).await;
            assert!(warnings.is_empty());
            let recorded = jira.recorded.lock().unwrap();
            assert!(recorded.assigned.is_none());
            assert!(recorded.transition_id.is_none());
        }

        #[tokio::test]
        async fn warns_without_failing_when_no_in_progress_transition_is_available() {
            let jira = fake(vec![done()]);
            let warnings =
                apply_jira_start_work_side_effects(&jira, "PROJ-1", &opts(false, true)).await;
            assert!(jira.recorded.lock().unwrap().transition_id.is_none());
            assert_eq!(warnings.len(), 1);
            assert!(warnings[0].contains("no in-progress transition"));
        }

        #[tokio::test]
        async fn degrades_a_failed_assign_to_a_warning_and_still_attempts_the_transition() {
            let jira = FakeJira {
                fail_assign: true,
                ..fake(vec![in_progress()])
            };
            let warnings =
                apply_jira_start_work_side_effects(&jira, "PROJ-1", &opts(true, true)).await;
            assert_eq!(warnings.len(), 1);
            assert!(warnings[0].contains("could not assign issue"));
            assert_eq!(
                jira.recorded.lock().unwrap().transition_id.as_deref(),
                Some("21")
            );
        }

        #[tokio::test]
        async fn degrades_a_failed_transitions_lookup_to_a_warning() {
            let jira = FakeJira {
                fail_transitions: true,
                ..FakeJira::default()
            };
            let warnings =
                apply_jira_start_work_side_effects(&jira, "PROJ-1", &opts(false, true)).await;
            assert_eq!(warnings.len(), 1);
            assert!(warnings[0].contains("could not transition issue"));
        }
    }

    mod pick_close_transition {
        use super::*;

        #[test]
        fn prefers_a_status_named_done_over_other_done_statuses() {
            let wont_do = transition("41", "Won't Do", "Won't Do", JiraStatusCategory::Done);
            let list = [in_progress(), wont_do, done()];
            assert_eq!(pick_close_transition(&list).unwrap().id, "31");
        }

        #[test]
        fn matches_the_whole_status_name_done() {
            let to_done =
                |id: &str, name: &str| transition(id, name, name, JiraStatusCategory::Done);
            let list = [
                to_done("1", "Not Done"),
                to_done("2", "Done Later"),
                to_done("3", " Done "),
            ];
            assert_eq!(pick_close_transition(&list).unwrap().id, "3");
        }

        #[test]
        fn returns_null_when_no_transition_reaches_a_done_status() {
            assert!(pick_close_transition(&[in_progress(), blocked()]).is_none());
        }
    }
}
