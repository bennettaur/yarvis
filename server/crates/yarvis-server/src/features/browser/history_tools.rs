//! The chat tool that reads the recorded browsing history.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use chrono::{DateTime, Duration, Local, Utc};
use futures_util::FutureExt;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use yarvis_llm::generate::{Tool, ToolError};
use yarvis_llm::schema::typed_tool;

use super::history::{Visit, VisitSearch, search_visits};
use crate::features::chat::tool_family::{Confirm, FamilyTool, ToolDeps, ToolFamily, ToolPolicy};
use crate::features::fencing::{fence, new_nonce, untrusted_warning};
use crate::features::memory::validity::parse_instant;

const TAG: &str = "browsing-history";
const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 300;
/// Shorter than what is stored, since a long path is rarely worth its room.
const MAX_SHOWN_URL_CHARS: usize = 300;
/// So a window full of long addresses can't fill the context.
const MAX_RESULT_CHARS: usize = 40_000;

const NOTHING_FOUND: &str = "No recorded pages match. Recording is off until the user turns it on in the Yarvis extension's popup, in each Chrome profile, and it leaves out excluded sites and incognito windows. Say so rather than guessing what they were doing.";

/// Empty where the user isn't at the app (Telegram, a scheduled task, a
/// heads-down pass, a specialist): browsing history is read only when the
/// user asks, and never sent through another service.
pub fn tools(deps: &ToolDeps) -> ToolFamily {
    let mut family = ToolFamily::empty("browserHistory", ToolPolicy::Search);
    if deps.at_the_app {
        family.tools.push(FamilyTool {
            tool: search_browsing_history(deps),
            // The turn holds someone else's words, so the request may be
            // theirs rather than the user's.
            confirm: Confirm::When(Arc::new(|input| {
                input.reads.message_is_meeting
                    || input.reads.has_read_browser_page.load(Ordering::Relaxed)
                    || input.reads.any_besides_browsing_history()
            })),
            scheduled_task_ok: false,
        });
    }
    family
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct SearchInput {
    /// Text to find in the page title, address or Chrome profile name
    #[schemars(length(max = 200))]
    query: Option<String>,
    /// Start of the window, an ISO 8601 date and time; without an offset it is the user's local time. Defaults to 24 hours ago
    since: Option<String>,
    /// End of the window, in the same form. Defaults to now
    until: Option<String>,
    /// How many visits to return, newest first. Defaults to 100
    #[schemars(range(min = 1, max = 300))]
    limit: Option<i64>,
}

fn instant(
    raw: Option<&str>,
    field: &str,
    default: DateTime<Utc>,
) -> Result<DateTime<Utc>, ToolError> {
    raw.map_or(Some(default), parse_instant).ok_or_else(|| {
        ToolError::InvalidInput(format!(
            "{field} must be an ISO 8601 date and time, like 2026-03-02T09:00"
        ))
    })
}

fn time_in_front(seconds: i32) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{} min", (seconds + 30) / 60)
    }
}

fn shown_url(url: &str) -> String {
    match url.char_indices().nth(MAX_SHOWN_URL_CHARS) {
        Some((end, _)) => format!("{}…", &url[..end]),
        None => url.to_string(),
    }
}

/// `2026-03-02 09:00, 12 min, [work] "Title" https://…`. The title is quoted
/// as JSON, so it can't start a line that reads as another visit.
fn visit_line(visit: &Visit) -> String {
    format!(
        "{}, {}, [{}] {} {}",
        visit
            .started_at
            .0
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M"),
        time_in_front(visit.seconds),
        visit.profile_name,
        json!(visit.title),
        shown_url(&visit.url),
    )
}

fn search_browsing_history(deps: &ToolDeps) -> Arc<dyn Tool> {
    let (state, reads, web) = (
        deps.state.clone(),
        deps.untrusted_reads.clone(),
        deps.web.clone(),
    );
    typed_tool::<SearchInput, _>(
        "search_browsing_history",
        "Look up the pages the user viewed in Chrome: when, for how long the page was in front, its title and address. Only for when the user asks what they were doing, or about a page they had open. It is private, so never look at it for any other reason, and never put it in a memory, a task, a message or a URL unless they ask. It holds no page content. The result gives the current local time, for working out a window such as 'this morning'.",
        move |input, _| {
            let (state, reads, web) = (state.clone(), reads.clone(), web.clone());
            async move {
                let now = Utc::now();
                let since = instant(input.since.as_deref(), "since", now - Duration::hours(24))?;
                let until = instant(input.until.as_deref(), "until", now)?;
                let limit = input.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
                let mut visits = search_visits(
                    &state,
                    VisitSearch {
                        text: input
                            .query
                            .as_deref()
                            .map(str::trim)
                            .filter(|q| !q.is_empty()),
                        since,
                        until,
                        // One extra shows whether there are more.
                        limit: limit + 1,
                    },
                )
                .await
                .map_err(|e| {
                    tracing::error!("[browser-history] search failed: {e:?}");
                    ToolError::Failed("Couldn't read the browsing history.".into())
                })?;
                let mut more = visits.len() as i64 > limit;
                visits.truncate(limit as usize);
                let mut out = json!({
                    "now": Local::now().format("%Y-%m-%dT%H:%M:%S%:z").to_string(),
                });
                if visits.is_empty() {
                    out["note"] = json!(NOTHING_FOUND);
                    return Ok(out);
                }
                reads
                    .has_read_browsing_history
                    .store(true, Ordering::Relaxed);
                // A web search sent after this could carry what was found.
                web.mark_signed_in_page_read();
                let nonce = new_nonce();
                let mut lines = Vec::new();
                let mut chars = 0;
                for line in visits.iter().map(visit_line) {
                    chars += line.len();
                    if chars > MAX_RESULT_CHARS {
                        more = true;
                        break;
                    }
                    lines.push(line);
                }
                out["notice"] = json!(untrusted_warning(&nonce, TAG));
                out["visits"] = json!(fence(&lines.join("\n"), &nonce, TAG));
                if more {
                    out["more"] =
                        json!("There are older visits in this window. Narrow it, or raise limit.");
                }
                Ok(out)
            }
            .boxed()
        },
    )
}
