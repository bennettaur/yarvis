//! Moves runs along. Code decides every step: which run starts next, when a
//! build is done and when it failed. The builder session only does the work.

use std::sync::LazyLock;

use chrono::Utc;
use sqlx::PgPool;
use tokio::sync::Mutex;
use yarvis_forge::types::pr::PrRef;

use super::config::get_factory_config;
use super::store::{
    self, BuildProgress, FactoryRun, building_progress, claim_next, count_building, fail_run,
    finish_with_pr, record_event, set_workspace,
};
use crate::AppState;
use crate::features::attention::nav_target::pr_nav_target;
use crate::features::attention::raise::{RaisableKind, RaiseAttention, raise_attention};
use crate::features::attention::service::AttentionCategory;
use crate::features::issues::service::{
    IssuePromptInput, UpsertLinkInput, build_issue_prompt, upsert_link,
};
use crate::features::workspaces::service::{
    CreateWorkspaceInput, create_workspace, start_kick_off,
};

/// How long a claimed run may go without a workspace before it counts as
/// lost. Creating the workspace row takes a moment, so only a server that died
/// in between leaves a run like that.
const WORKSPACE_GRACE: chrono::Duration = chrono::Duration::minutes(10);

/// One tick at a time in this process, so two ticks can't both see a free
/// slot and start one build each past the limit. Only the instance running
/// background workers ticks, so a lock per process is enough.
static TICK_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TickSummary {
    pub started: usize,
    pub pr_open: usize,
    pub failed: usize,
}

impl TickSummary {
    pub fn is_empty(&self) -> bool {
        self.started == 0 && self.pr_open == 0 && self.failed == 0
    }
}

/// Settles building runs, then starts queued ones while there is room.
pub async fn tick(state: &AppState) -> Result<TickSummary, String> {
    let _guard = TICK_LOCK.lock().await;
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let mut summary = TickSummary::default();
    for progress in building_progress(db).await.map_err(|e| e.to_string())? {
        match settle(db, &progress).await.map_err(|e| e.to_string())? {
            Settled::PrOpen => summary.pr_open += 1,
            Settled::Failed => summary.failed += 1,
            Settled::StillBuilding => {}
        }
    }
    let config = get_factory_config(state).await?;
    if config.paused {
        return Ok(summary);
    }
    let limit = i64::from(config.max_in_flight.max(1));
    while count_building(db).await.map_err(|e| e.to_string())? < limit {
        let Some(run) = claim_next(db).await.map_err(|e| e.to_string())? else {
            break;
        };
        match start_build(state, &run).await {
            Ok(()) => summary.started += 1,
            Err(e) => {
                tracing::warn!("[factory] couldn't start run {}: {e}", run.id);
                fail_run(db, run.id, &e).await.map_err(|e| e.to_string())?;
                summary.failed += 1;
            }
        }
    }
    Ok(summary)
}

#[derive(Debug, PartialEq, Eq)]
enum Settled {
    PrOpen,
    Failed,
    StillBuilding,
}

/// What a building run's workspace says about it.
fn judge(progress: &BuildProgress, now: chrono::DateTime<Utc>) -> Judgement {
    if let Some(number) = progress.pr_number {
        return Judgement::PrOpen(number);
    }
    match (progress.workspace_id, progress.workspace_status.as_deref()) {
        (None, _) => {
            let lost = progress
                .started_at
                .as_ref()
                .is_none_or(|at| now - at.0 > WORKSPACE_GRACE);
            if lost {
                Judgement::Failed("the run's workspace is gone".into())
            } else {
                Judgement::StillBuilding
            }
        }
        (Some(_), Some("error")) => Judgement::Failed(format!(
            "the workspace failed to provision: {}",
            progress
                .workspace_error
                .as_deref()
                .unwrap_or("no error recorded")
        )),
        (Some(_), Some("archiving" | "archived") | None) => {
            Judgement::Failed("the workspace was archived before a PR was linked".into())
        }
        (Some(_), Some(_)) => Judgement::StillBuilding,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Judgement {
    PrOpen(i32),
    Failed(String),
    StillBuilding,
}

async fn settle(db: &PgPool, progress: &BuildProgress) -> sqlx::Result<Settled> {
    match judge(progress, Utc::now()) {
        Judgement::StillBuilding => Ok(Settled::StillBuilding),
        Judgement::Failed(error) => {
            fail_run(db, progress.run_id, &error).await?;
            Ok(Settled::Failed)
        }
        Judgement::PrOpen(number) => {
            if !finish_with_pr(db, progress.run_id, number, progress.pr_url.as_deref()).await? {
                return Ok(Settled::StillBuilding);
            }
            if let Some(run) = store::get_run(db, progress.run_id).await? {
                tell_user_pr_is_ready(db, &run, number).await?;
            }
            Ok(Settled::PrOpen)
        }
    }
}

async fn tell_user_pr_is_ready(db: &PgPool, run: &FactoryRun, number: i32) -> sqlx::Result<()> {
    raise_attention(
        db,
        RaiseAttention {
            body: Some(format!(
                "The factory built #{} ({}). The PR is a draft waiting for your review.",
                run.source_number, run.source_title
            )),
            nav_target: Some(pr_nav_target(&PrRef::Github {
                owner: run.repo_owner.clone(),
                repo: run.repo_name.clone(),
                number: i64::from(number),
            })),
            dedupe_key: Some(format!("factory-pr:{}", run.id)),
            ..RaiseAttention::new(
                AttentionCategory::Review,
                RaisableKind::Action,
                format!(
                    "Factory PR ready: {}/{}#{number}",
                    run.repo_owner, run.repo_name
                ),
            )
        },
    )
    .await?;
    Ok(())
}

/// Opens the run's workspace and starts its builder session in the
/// background, the way an issue's "Start work" does.
async fn start_build(state: &AppState, run: &FactoryRun) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let source_key = format!("{}/{}", run.repo_owner, run.repo_name);
    let workspace = create_workspace(
        state,
        CreateWorkspaceInput {
            name: run.source_title.clone(),
            repo_ids: vec![run.repo_id],
            brief: Some(builder_brief(run, &source_key)),
            ..CreateWorkspaceInput::default()
        },
    )
    .await
    .map_err(|e| format!("couldn't create the workspace: {e}"))?;
    set_workspace(db, run.id, workspace.id)
        .await
        .map_err(|e| e.to_string())?;
    upsert_link(
        db,
        &UpsertLinkInput {
            provider: "github".into(),
            source_key,
            external_id: run.source_number.to_string(),
            title: Some(run.source_title.clone()),
            url: Some(run.source_url.clone()),
            workspace_id: workspace.id,
            local_status: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    record_event(db, run.id, "building", Some(&workspace.id.to_string()))
        .await
        .map_err(|e| e.to_string())?;
    start_kick_off(state, workspace.id);
    Ok(())
}

/// How the builder finishes. The PR stays a draft because the user reviews
/// every factory PR, and the factory watches for the linked PR to know the
/// build is done.
const BUILDER_INSTRUCTIONS: &str = "\
## How this run works

The Yarvis factory started this workspace. It works through a queue of
tickets and hands each finished pull request to the user for review.

1. Before writing code, write acceptance criteria for this ticket to
   `.yarvis/criteria.md`: a short checklist of outcomes someone could check.
   If the ticket is too vague to write them, stop and say what is missing.
2. Implement the change, with tests where the repo has them.
3. Run the checks the repo's AGENTS.md lists for what you touched.
4. Commit, push the branch and open a draft pull request that closes the
   ticket. Put the acceptance criteria in its description. Leave it as a
   draft: don't mark it ready, don't run /verify-pr and don't comment
   /approve. The user reviews it.
5. Record the PR with the Yarvis MCP tool `link_pull_request`. The factory
   watches for it to know the build is done.
";

fn builder_brief(run: &FactoryRun, source_key: &str) -> String {
    let ticket = build_issue_prompt(&IssuePromptInput {
        display_id: &format!("#{}", run.source_number),
        title: &run.source_title,
        url: Some(&run.source_url),
        body: &run.source_body,
        source_key,
    });
    format!("{ticket}\n{BUILDER_INSTRUCTIONS}")
}

/// Runs a tick now, in the background, so a queued ticket doesn't wait for
/// the next scheduler minute. Only on the instance that runs background
/// workers, which is the one whose job would tick anyway.
pub fn tick_soon(state: &AppState) {
    if !state.instance.background_workers {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        if let Err(e) = tick(&state).await {
            tracing::warn!("[factory] tick failed: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    use yarvis_db::Timestamp;

    fn progress() -> BuildProgress {
        BuildProgress {
            run_id: Uuid::nil(),
            workspace_id: Some(Uuid::nil()),
            workspace_status: Some("active".into()),
            workspace_error: None,
            pr_number: None,
            pr_url: None,
            started_at: Some(Timestamp(Utc::now())),
        }
    }

    #[test]
    fn a_linked_pr_finishes_the_build() {
        let p = BuildProgress {
            pr_number: Some(12),
            ..progress()
        };
        assert_eq!(judge(&p, Utc::now()), Judgement::PrOpen(12));
    }

    #[test]
    fn an_active_workspace_without_a_pr_is_still_building() {
        assert_eq!(judge(&progress(), Utc::now()), Judgement::StillBuilding);
    }

    #[test]
    fn a_workspace_that_failed_to_provision_fails_the_run() {
        let p = BuildProgress {
            workspace_status: Some("error".into()),
            workspace_error: Some("clone failed".into()),
            ..progress()
        };
        assert_eq!(
            judge(&p, Utc::now()),
            Judgement::Failed("the workspace failed to provision: clone failed".into())
        );
    }

    #[test]
    fn an_archived_workspace_fails_the_run() {
        let p = BuildProgress {
            workspace_status: Some("archived".into()),
            ..progress()
        };
        assert!(matches!(judge(&p, Utc::now()), Judgement::Failed(_)));
    }

    #[test]
    fn a_run_without_a_workspace_waits_out_the_grace_period() {
        let now = Utc::now();
        let p = BuildProgress {
            workspace_id: None,
            workspace_status: None,
            started_at: Some(Timestamp(now - chrono::Duration::minutes(1))),
            ..progress()
        };
        assert_eq!(judge(&p, now), Judgement::StillBuilding);
        let late = BuildProgress {
            started_at: Some(Timestamp(now - chrono::Duration::minutes(11))),
            ..p
        };
        assert!(matches!(judge(&late, now), Judgement::Failed(_)));
    }

    #[test]
    fn the_brief_carries_the_ticket_and_the_finishing_steps() {
        let run = FactoryRun {
            id: Uuid::nil(),
            repo_id: Uuid::nil(),
            repo_owner: "o".into(),
            repo_name: "r".into(),
            source_kind: "github_issue".into(),
            source_number: 7,
            source_title: "Fix the thing".into(),
            source_body: "It is broken.".into(),
            source_url: "https://github.com/o/r/issues/7".into(),
            status: "building".into(),
            priority: 0,
            position: 1.0,
            workspace_id: None,
            pr_number: None,
            pr_url: None,
            error: None,
            created_at: Timestamp(Utc::now()),
            started_at: None,
            finished_at: None,
            updated_at: Timestamp(Utc::now()),
        };
        let brief = builder_brief(&run, "o/r");
        assert!(brief.contains("# Fix the thing"));
        assert!(brief.contains("It is broken."));
        assert!(brief.contains("link_pull_request"));
        assert!(brief.contains(".yarvis/criteria.md"));
    }
}
