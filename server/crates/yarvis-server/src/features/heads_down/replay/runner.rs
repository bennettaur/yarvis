//! Running a pass over one situation and scoring what it did.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use sqlx::PgPool;
use tokio::runtime::Handle;
use uuid::Uuid;
use yarvis_llm::model::LanguageModel;

use super::fakes::{Fakes, tool_name};
use super::replay_state;
use super::results::Outcome;
use super::score::{Asked, Observed, score};
use super::situations::{Set, Situation, TOOL_HASH, seed};
use crate::AppState;
use crate::features::chat::agent::ModelRef;
use crate::features::chat::config::ChatConfig;
use crate::features::chat::usage::{UsageTotals, usage_by_session};
use crate::features::heads_down::config::{HeadsDownConfig, WorkingHours, save_heads_down_config};
use crate::features::heads_down::merge_feedback::{PrReadError, PrReviewState};
use crate::features::heads_down::pass::{PassFailure, PassOptions, PassStandIns, run_pass};
use crate::features::heads_down::service::{
    ListQuestionsOptions, list_passes, list_questions, pass_tool_calls,
};
use crate::features::mcp::chat_tools::McpLiveTool;
use crate::features::pr::types::PrRef;
use crate::features::work_streams::ship::PrState;

type Error = Box<dyn std::error::Error + Send + Sync>;

/// What a run of the set is trying out.
#[derive(Clone)]
pub struct Trial {
    pub model: Arc<dyn LanguageModel>,
    pub budget: ChatConfig,
    pub model_ref: ModelRef,
    /// The user's standing guidance, given to every pass.
    pub guidance: Option<String>,
}

/// One pass over the situation, on a database that is gone afterwards.
pub async fn run_once(set: Arc<Set>, index: usize, trial: Trial) -> Outcome {
    let runtime = Handle::current();
    // The database is dropped when the thread that made it ends.
    let thread =
        std::thread::spawn(move || runtime.block_on(replay(&set, &set.situations[index], &trial)));
    let ended = tokio::task::spawn_blocking(move || thread.join()).await;
    match ended {
        Ok(Ok(Ok(outcome))) => outcome,
        Ok(Ok(Err(e))) => Outcome::failed(e.to_string()),
        _ => Outcome::failed("the replay itself crashed".into()),
    }
}

async fn replay(set: &Set, situation: &Situation, trial: &Trial) -> Result<Outcome, Error> {
    let (store, db) = crate::store::testing::store_and_db().await;
    let state = replay_state(store, db);
    let outcome = run_in(&state, set, situation, trial).await;
    if let Some(folder) = state.settings.path().parent().map(Path::to_path_buf) {
        let _ = std::fs::remove_dir_all(folder);
    }
    outcome
}

async fn run_in(
    state: &AppState,
    set: &Set,
    situation: &Situation,
    trial: &Trial,
) -> Result<Outcome, Error> {
    let db = state.db.pool()?;
    save_heads_down_config(&state.settings, config_for(situation, trial)).await?;
    let run = seed(db, set, situation).await?;
    let before = questions(db).await?;
    let fakes = Fakes::new(set.replies_for(situation));
    let options = PassOptions {
        stand_ins: Some(stand_ins(set, situation, trial, &fakes)),
        ..PassOptions::default()
    };
    let ended = run_pass(state, db, &run, options).await?;

    let pass = list_passes(db, 1).await?.into_iter().next();
    let pass = pass.ok_or("the pass left no record")?;
    let session = pass.chat_session_id;
    let usage = match session {
        Some(session) => usage_of(db, session).await?,
        None => None,
    };
    let outcome = Outcome {
        score: None,
        error: None,
        cost_usd: usage.as_ref().and_then(|u| u.cost_usd),
        input_tokens: usage.as_ref().map_or(0, |u| u.input_tokens),
        output_tokens: usage.as_ref().map_or(0, |u| u.output_tokens),
    };
    if ended.failure == Some(PassFailure::Broken) {
        return Ok(Outcome {
            error: pass.error,
            ..outcome
        });
    }
    let activity = match session {
        Some(session) => pass_tool_calls(db, session).await?,
        None => Vec::new(),
    };
    let calls = fakes.calls();
    let asked = questions(db)
        .await?
        .into_iter()
        .filter(|(id, _)| before.iter().all(|(old, _)| old != id))
        .map(|(_, asked)| asked)
        .collect();
    let seen = Observed {
        finished: pass.error.is_none(),
        attempts: activity
            .into_iter()
            .map(|a| (a.name, a.args.unwrap_or_default()))
            .collect(),
        calls,
        asked,
    };
    Ok(Outcome {
        score: Some(score(&situation.expect, &seen)),
        ..outcome
    })
}

fn config_for(situation: &Situation, trial: &Trial) -> HeadsDownConfig {
    let guidance: Vec<&str> = [&trial.guidance, &situation.guidance]
        .into_iter()
        .filter_map(|g| g.as_deref())
        .collect();
    HeadsDownConfig {
        guidance: (!guidance.is_empty()).then(|| guidance.join("\n\n")),
        // No hours means any time is fine, and hours on no day means none is.
        working_hours: situation.off_hours.then(|| WorkingHours {
            days: Vec::new(),
            start: "09:00".into(),
            end: "17:00".into(),
        }),
        max_routines_per_pass: 0,
        ..HeadsDownConfig::default()
    }
}

pub fn stand_ins(set: &Set, situation: &Situation, trial: &Trial, fakes: &Fakes) -> PassStandIns {
    let live_tools = set
        .tools
        .iter()
        .map(|tool| McpLiveTool {
            registry_id: tool.id.clone(),
            content_hash: TOOL_HASH.into(),
            // Never runs: the stand-in answers in its place.
            tool: yarvis_llm::generate::tool(
                tool_name(&tool.id),
                &tool.description,
                tool.input.clone(),
                |_, _| async { Ok(serde_json::Value::Null) }.boxed(),
            ),
        })
        .collect();
    let prs: Vec<(i64, bool)> = situation.prs.iter().map(|p| (p.number, p.merged)).collect();
    let numbers: Vec<i64> = prs.iter().map(|(number, _)| *number).collect();
    let made = fakes.clone();
    let head_sha = set.head_sha.clone();
    PassStandIns {
        model: trial.model.clone(),
        budget: trial.budget,
        model_ref: trial.model_ref.clone(),
        tool: fakes.stand_in(),
        live_tools,
        pr_detail: Arc::new(move |pr| {
            let known = matches!(&pr, PrRef::Github { number, .. }
                if numbers.contains(number));
            async move {
                if !known {
                    return Err(PrReadError::Failed("no such pull request".into()));
                }
                Ok(PrReviewState::default())
            }
            .boxed()
        }),
        check_pr: Arc::new(move |_, number| {
            let state = prs
                .iter()
                .find(|(n, _)| *n == number)
                .map(|(_, merged)| PrState {
                    merged: *merged || made.merged(number),
                    head_sha: head_sha.clone(),
                })
                .ok_or_else(|| "no such pull request".to_string());
            async move { state }.boxed()
        }),
        send_instruction: Arc::new(|_, _, _| async { Ok(()) }.boxed()),
    }
}

/// The open questions and approvals, as the scoring reads them.
async fn questions(db: &PgPool) -> sqlx::Result<Vec<(Uuid, Asked)>> {
    let open = list_questions(db, &ListQuestionsOptions::default()).await?;
    Ok(open
        .into_iter()
        .map(|q| {
            let parts = [Some(q.question), q.situation, Some(q.options.0.join(" "))];
            let asked = Asked {
                tool: q
                    .tool_args
                    .and(q.action)
                    .map(|tool| tool_name(&tool).to_string()),
                text: parts.into_iter().flatten().collect::<Vec<_>>().join(" "),
            };
            (q.id, asked)
        })
        .collect())
}

/// What the pass used, or `None` when its provider reports no usage. The turn
/// records it just after it ends.
async fn usage_of(db: &PgPool, session: Uuid) -> sqlx::Result<Option<UsageTotals>> {
    for _ in 0..20 {
        if let Some(usage) = usage_by_session(db, &[session]).await?.remove(&session) {
            return Ok(Some(usage));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(None)
}
