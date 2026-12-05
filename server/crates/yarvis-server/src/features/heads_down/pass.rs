//! Ported from `sidecar/src/headsDown/pass.ts`.

use std::time::Duration;

use sqlx::PgPool;

use super::service::{HeadsDownMessage, HeadsDownRun};
use crate::AppState;
use crate::features::chat::tool_review::MAX_REQUEST_CHARS;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassResult {
    pub pass_id: uuid::Uuid,
    pub sleep_minutes: i64,
    pub sleep_reason: String,
}

#[derive(Default)]
pub struct PassOptions {
    pub timeout: Option<Duration>,
}

pub async fn run_pass(
    _state: &AppState,
    _db: &PgPool,
    _run: &HeadsDownRun,
    _options: PassOptions,
) -> Result<PassResult, String> {
    unimplemented!("heads_down: run_pass")
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelSource {
    Saved,
    Default,
}

/// The model passes run on, and whether it was saved or is the default.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PassModelChoice {
    pub provider: String,
    pub model: String,
    pub source: ModelSource,
}

/// The saved model, or the default chat model when none is saved. `None`
/// when no provider is configured.
pub async fn pass_model_choice(
    state: &AppState,
    config: &super::config::HeadsDownConfig,
) -> Result<Option<PassModelChoice>, String> {
    if let (Some(provider), Some(model)) = (&config.provider, &config.model) {
        return Ok(Some(PassModelChoice {
            provider: provider.clone(),
            model: model.clone(),
            source: ModelSource::Saved,
        }));
    }
    let ctx = crate::features::llm::provider_context(&state.secrets, &state.settings)
        .await
        .map_err(|e| e.to_string())?;
    Ok(
        yarvis_llm::registry::default_provider_model(&ctx).map(|d| PassModelChoice {
            provider: d.provider,
            model: d.model,
            source: ModelSource::Default,
        }),
    )
}

/// What the user asked for in this run, in their own words, for the decision
/// model to judge a call against: the focus, their standing guidance, and
/// their messages, oldest first.
pub fn user_request_for(
    run: &HeadsDownRun,
    messages: &[HeadsDownMessage],
    guidance: Option<&str>,
) -> String {
    // The reviewer reads only so much, and keeps the start. The focus and the
    // guidance go first, then as many messages as fit, newest kept: the latest
    // instruction ("stop posting in #billing") is the one that must not be cut.
    let focus = run
        .focus
        .as_deref()
        .filter(|f| !f.is_empty())
        .map(|f| utf16_prefix(f, MAX_REQUEST_CHARS / 2));
    let rules = guidance
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(|g| utf16_prefix(g, MAX_REQUEST_CHARS / 4));
    let mut budget = MAX_REQUEST_CHARS as i64
        - focus.map_or(0, utf16_len) as i64
        - rules.map_or(0, utf16_len) as i64;
    let mut newest_first: Vec<_> = messages.iter().collect();
    newest_first.sort_by_key(|m| std::cmp::Reverse(m.created_at.0));
    let mut kept = Vec::new();
    for message in newest_first {
        let cost = utf16_len(&message.body) as i64 + 2;
        if cost > budget {
            break;
        }
        kept.insert(0, message.body.as_str());
        budget -= cost;
    }
    focus
        .into_iter()
        .chain(rules)
        .chain(kept.into_iter().filter(|m| !m.is_empty()))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The first `max` UTF-16 units of `text`, as the sidecar's `slice` cut it.
fn utf16_prefix(text: &str, max: usize) -> &str {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        units += c.len_utf16();
        if units > max {
            return &text[..i];
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use uuid::Uuid;
    use yarvis_db::Timestamp;

    use super::*;
    use crate::features::heads_down::service::RunStatus;

    fn run(focus: Option<&str>) -> HeadsDownRun {
        HeadsDownRun {
            id: Uuid::nil(),
            focus: focus.map(Into::into),
            status: RunStatus::Active,
            started_at: Timestamp(DateTime::<Utc>::UNIX_EPOCH),
            stopped_at: None,
            paused_at: None,
            stop_at: None,
        }
    }

    fn message(body: &str, minute: i64) -> HeadsDownMessage {
        HeadsDownMessage {
            id: Uuid::nil(),
            body: body.into(),
            created_at: Timestamp(DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::minutes(minute)),
            seen_at: None,
        }
    }

    #[test]
    fn gives_the_focus_then_the_users_messages_oldest_first() {
        assert_eq!(
            user_request_for(
                &run(Some("Ship billing")),
                &[message("second", 2), message("first", 1)],
                None
            ),
            "Ship billing\n\nfirst\n\nsecond"
        );
    }

    #[test]
    fn drops_the_oldest_messages_first_when_they_dont_all_fit() {
        let long = "x".repeat(3990);
        let request = user_request_for(
            &run(Some("Ship billing")),
            &[message(&long, 1), message("stop posting in #billing", 2)],
            None,
        );
        assert!(request.contains("stop posting in #billing"));
        assert!(!request.contains(&long));
    }

    #[test]
    fn works_with_no_focus() {
        assert_eq!(
            user_request_for(&run(None), &[message("only this", 1)], None),
            "only this"
        );
    }

    #[test]
    fn puts_the_standing_guidance_after_the_focus_so_a_rule_like_no_merges_reaches_the_reviewer() {
        assert_eq!(
            user_request_for(
                &run(Some("Ship billing")),
                &[message("go", 1)],
                Some("Don't merge while the market is open")
            ),
            "Ship billing\n\nDon't merge while the market is open\n\ngo"
        );
    }
}
