//! What a workspace's coding-agent session was last doing, read from the
//! Claude Code transcripts under `~/.claude/projects` and recapped by a
//! low-tier model.
//!
//! Read on demand when the chat agent asks, rather than swept on a schedule
//! like the transcript digest, and kept out of memory: the answer is only true
//! until the session's next turn.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use yarvis_llm::error::redact_secrets;

use crate::AppState;
use crate::features::agents::run::{RunSpecialist, run_specialist};
use crate::features::cc::{
    ActivityTurn, RecentActivity, cc_project_dir_for, latest_session_file, read_session_activity,
};
use crate::features::factory::publish_scan::HeldSecrets;

/// Prompts handed to the recap; enough to show the thread without the whole session.
const PROMPTS_PER_RECAP: usize = 5;

/// Each prompt is cut to this, so one pasted log can't crowd out the rest.
const MAX_PROMPT_CHARS: usize = 2_000;

/// The agent's reply is cut to its end, which is where it says how things stand.
const MAX_REPLY_CHARS: usize = 3_000;

/// The prompt asks for a few sentences; this holds a model that ignores it to
/// a size that can't flood the chat agent's context once per workspace.
const MAX_RECAP_CHARS: usize = 1_000;

/// Bounds the recap cache. Each entry is a few sentences.
const MAX_CACHED_RECAPS: usize = 100;

fn format_prompt(prompt: &ActivityTurn, index: usize) -> String {
    let text = if prompt.text.chars().count() > MAX_PROMPT_CHARS {
        let cut: String = prompt.text.chars().take(MAX_PROMPT_CHARS).collect();
        format!("{cut}…")
    } else {
        prompt.text.clone()
    };
    let at = prompt
        .timestamp
        .as_ref()
        .map(|t| format!(" ({t})"))
        .unwrap_or_default();
    format!("Prompt {}{at}:\n{text}", index + 1)
}

fn format_reply(reply: Option<&ActivityTurn>) -> String {
    let Some(reply) = reply else {
        return "The agent has not replied yet.".into();
    };
    let chars = reply.text.chars().count();
    let text = if chars > MAX_REPLY_CHARS {
        let tail: String = reply.text.chars().skip(chars - MAX_REPLY_CHARS).collect();
        format!("…{tail}")
    } else {
        reply.text.clone()
    };
    let at = reply
        .timestamp
        .as_ref()
        .map(|t| format!(" ({t})"))
        .unwrap_or_default();
    format!("Agent's latest reply{at}:\n{text}")
}

/// Renders a session's recent activity as material for the recap. Credential
/// shapes are scrubbed first: people paste tokens into prompts, and the low
/// tier can be a different provider from the one the session used.
pub fn activity_material(activity: &RecentActivity) -> String {
    let mut parts: Vec<String> = activity
        .prompts
        .iter()
        .enumerate()
        .map(|(i, p)| format_prompt(p, i))
        .collect();
    parts.push(format_reply(activity.last_reply.as_ref()));
    redact_secrets(&parts.join("\n\n"))
}

/// `activity` with every secret the server holds masked. Done before the
/// material is cut, since half a token no longer looks like one.
fn masked(activity: &RecentActivity, held: &HeldSecrets) -> RecentActivity {
    let mut out = activity.clone();
    for turn in out.prompts.iter_mut().chain(&mut out.last_reply) {
        turn.text = held.mask(&turn.text);
    }
    out
}

/// Recaps a session through the `workspace-recap` specialist.
pub async fn recap_activity(
    state: &AppState,
    activity: &RecentActivity,
    cancel: Option<CancellationToken>,
) -> Result<String, String> {
    let held = HeldSecrets::read_shared(state).await?;
    let run = run_specialist(
        state,
        RunSpecialist {
            // No workspace name here: it can come from an issue title, and the
            // task line sits outside the material's fence.
            material: Some(activity_material(&masked(activity, &held))),
            cancel,
            ..RunSpecialist::new(
                "workspace-recap",
                "Recap where this coding-agent session stands.",
            )
        },
    )
    .await?;
    Ok(run.text.trim().chars().take(MAX_RECAP_CHARS).collect())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSessionRecap {
    pub session_id: String,
    pub last_activity_at: Option<String>,
    /// `None` when there was nothing to recap (no typed prompts yet) or the
    /// model returned nothing.
    pub recap: Option<String>,
}

type RecapFuture = Shared<BoxFuture<'static, Result<WorkspaceSessionRecap, String>>>;

/// Keyed by transcript and modification time: an unchanged file needs neither
/// a second read nor a second model call, and a session that moved on is
/// recapped afresh. Holds the future so two asks while a recap runs share it.
#[derive(Default)]
struct RecapCache {
    entries: HashMap<String, RecapFuture>,
    order: VecDeque<String>,
}

fn cache() -> &'static Mutex<RecapCache> {
    static CACHE: OnceLock<Mutex<RecapCache>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

/// The latest agent session at a workspace's root and a recap of it, or
/// `None` when no Claude Code session has run there.
pub async fn recap_workspace_session(
    state: &AppState,
    root_path: &str,
    cancel: Option<CancellationToken>,
) -> Result<Option<WorkspaceSessionRecap>, String> {
    let recap_state = state.clone();
    recap_workspace_session_with(&state.claude_home, root_path, move |activity| async move {
        recap_activity(&recap_state, &activity, cancel).await
    })
    .await
}

/// [`recap_workspace_session`] with the recap injected. `recapper` runs only
/// when no recap of this transcript as it stands is cached or running.
pub async fn recap_workspace_session_with<F, Fut>(
    home: &Path,
    root_path: &str,
    recapper: F,
) -> Result<Option<WorkspaceSessionRecap>, String>
where
    F: FnOnce(RecentActivity) -> Fut + Send + 'static,
    Fut: Future<Output = Result<String, String>> + Send + 'static,
{
    let project = cc_project_dir_for(root_path);
    let Some(session) = latest_session_file(home, &project)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let key = format!(
        "{}:{}:{}:{}",
        home.display(),
        project,
        session.session_id,
        session.mtime_ms
    );

    let recap = {
        let mut cache = cache().lock().unwrap_or_else(|e| e.into_inner());
        match cache.entries.get(&key) {
            Some(running) => running.clone(),
            None => {
                let home: PathBuf = home.to_path_buf();
                let load = async move {
                    let activity =
                        read_session_activity(&home, &project, &session, PROMPTS_PER_RECAP)
                            .await
                            .map_err(|e| e.to_string())?;
                    let mut result = WorkspaceSessionRecap {
                        session_id: session.session_id.clone(),
                        last_activity_at: activity.last_activity_at.clone(),
                        recap: None,
                    };
                    if !activity.prompts.is_empty() {
                        let text = recapper(activity).await?;
                        result.recap = (!text.is_empty()).then_some(text);
                    }
                    Ok(result)
                }
                .boxed()
                .shared();
                cache.entries.insert(key.clone(), load.clone());
                cache.order.push_back(key.clone());
                if cache.order.len() > MAX_CACHED_RECAPS
                    && let Some(oldest) = cache.order.pop_front()
                {
                    cache.entries.remove(&oldest);
                }
                load
            }
        }
    };

    let result = recap.await;
    if result.is_err() {
        // A failure isn't kept, so the next ask tries again.
        let mut cache = cache().lock().unwrap_or_else(|e| e.into_inner());
        cache.entries.remove(&key);
        cache.order.retain(|k| k != &key);
    }
    result.map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(text: &str, timestamp: Option<&str>) -> ActivityTurn {
        ActivityTurn {
            text: text.into(),
            timestamp: timestamp.map(str::to_string),
        }
    }

    #[test]
    fn numbers_the_prompts_and_keeps_the_end_of_a_long_reply() {
        let material = activity_material(&RecentActivity {
            last_activity_at: None,
            prompts: vec![turn("first", None)],
            last_reply: Some(turn(&format!("{}THE END", "a".repeat(5_000)), None)),
        });
        assert!(material.starts_with("Prompt 1:\nfirst"));
        assert!(material.ends_with("THE END"));
    }

    #[test]
    fn says_when_the_agent_hasnt_replied_and_cuts_a_long_prompt() {
        let material = activity_material(&RecentActivity {
            last_activity_at: None,
            prompts: vec![turn(&"p".repeat(3_000), Some("2026-05-01T10:00:00Z"))],
            last_reply: None,
        });
        assert!(material.starts_with("Prompt 1 (2026-05-01T10:00:00Z):\n"));
        assert!(material.contains(&format!("{}…", "p".repeat(2_000))));
        assert!(!material.contains(&"p".repeat(2_001)));
        assert!(material.ends_with("The agent has not replied yet."));
    }

    #[test]
    fn scrubs_credentials_pasted_into_a_prompt() {
        let material = activity_material(&RecentActivity {
            last_activity_at: None,
            prompts: vec![turn("use ghp_abcdefghijklmnopqrstuvwxyz0123", None)],
            last_reply: None,
        });
        assert!(!material.contains("ghp_abcdefghijklmnopqrstuvwxyz0123"));
        assert!(material.contains("[redacted-token]"));
    }
}
