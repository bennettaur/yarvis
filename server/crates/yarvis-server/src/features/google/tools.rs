//! Calendar tools. Reading the user's week is what makes "we need a demo by
//! the review on Thursday" actionable; creating an event is the one write,
//! and there is deliberately no tool to move or cancel one: an agent putting
//! something on a calendar is recoverable, an agent silently cancelling a
//! meeting is not.

use std::sync::Arc;

use chrono::{Duration, Utc};
use futures_util::FutureExt;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use yarvis_db::Timestamp;
use yarvis_llm::generate::Tool;
use yarvis_llm::schema::typed_tool;

use super::{
    ListOptions, NewCalendarEvent, get_stored_token, get_valid_access_token, scope_satisfied,
    tool_client,
};
use crate::AppState;
use crate::features::chat::tool_family::{Confirm, FamilyTool, ToolDeps, ToolFamily, ToolPolicy};
use crate::features::events::{EventType, NewEvent, record_event};
use crate::features::fencing::{fence, new_nonce, untrusted_warning};
use crate::features::issues::service::sanitize_issue_text;

const CALENDAR_TEXT_TAG: &str = "calendar-text";

/// Cap on events returned, so a busy week can't fill the context.
const MAX_EVENTS: i64 = 50;

/// zod's `.email()` pattern, which it emitted beside `format: email`.
const EMAIL_PATTERN: &str = r"^(?:[A-Za-z0-9_'+\-]+\.)*[A-Za-z0-9_'+\-]*[A-Za-z0-9_+-]@(?:[A-Za-z0-9][A-Za-z0-9\-]*\.)+[A-Za-z]{2,}$";

const NOT_CONFIGURED: &str = "Google Calendar is not configured in Settings";

pub fn tools(deps: &ToolDeps) -> ToolFamily {
    let state = &deps.state;
    ToolFamily {
        tools: vec![
            FamilyTool {
                scheduled_task_ok: true,
                ..FamilyTool::plain(list(state.clone()))
            },
            FamilyTool {
                confirm: Confirm::Always,
                ..FamilyTool::plain(create(state.clone()))
            },
        ],
        ..ToolFamily::empty("calendar", ToolPolicy::Search)
    }
}

fn error(message: impl Into<String>) -> Value {
    json!({ "error": message.into() })
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ListInput {
    /// How far ahead to look, in days (default 7)
    #[schemars(range(min = 1, max = 60))]
    days: Option<i64>,
    /// Also include events that ended up to this many days ago (default 0)
    // At most a week: enough for yesterday's meetings and a long weekend.
    #[schemars(range(min = 0, max = 7))]
    past_days: Option<i64>,
    #[schemars(range(min = 1, max = MAX_EVENTS))]
    limit: Option<i64>,
}

fn list(state: AppState) -> Arc<dyn Tool> {
    typed_tool::<ListInput, _>(
        "list_calendar_events",
        "The user's upcoming calendar events (primary calendar), soonest first. Use it when a request depends on their schedule — what meetings are coming, when a deadline actually lands, whether there is room for something. Each event carries the user's own RSVP (response, null when the event has no guests), whether their attendance is optional, and its attached files (such as meeting notes). Meetings in progress are always included; set pastDays to include ones that ended in the last few days.",
        move |input, _| {
            let state = state.clone();
            async move { Ok(list_events(&state, input).await.unwrap_or_else(error)) }.boxed()
        },
    )
}

async fn list_events(state: &AppState, input: ListInput) -> Result<Value, String> {
    let Some(client) = tool_client(state).await? else {
        return Err(NOT_CONFIGURED.into());
    };
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let now = Utc::now();
    let time_min = Timestamp(now - Duration::days(input.past_days.unwrap_or(0)));
    let time_max = Timestamp(now + Duration::days(input.days.unwrap_or(7)));
    let token = get_valid_access_token(db, &client).await?;
    let events = client
        .list_events(
            &token,
            ListOptions {
                time_min: Some(time_min.to_js_string()),
                time_max: Some(time_max.to_js_string()),
                max_results: Some(input.limit.unwrap_or(20) as u32),
            },
        )
        .await?;
    // Whoever sends an invite writes all of its text, links included. Sanitized
    // as ticket text is, since an invite can carry the same hidden characters.
    let nonce = new_nonce();
    let fenced = |text: &str| fence(&sanitize_issue_text(text), &nonce, CALENDAR_TEXT_TAG);
    let events: Vec<Value> = events
        .into_iter()
        .map(|e| {
            let attachments: Vec<Value> = e
                .attachments
                .iter()
                .map(
                    |a| json!({ "title": fenced(&a.title), "url": fenced(&a.url), "mimeType": a.mime_type }),
                )
                .collect();
            json!({
                "id": e.id,
                "title": fenced(&e.title),
                "start": e.start,
                "end": e.end,
                "allDay": e.all_day,
                "location": e.location.as_deref().map(fenced),
                "meetLink": e.meet_link.as_deref().map(fenced),
                "response": e.response,
                "optional": e.optional,
                "attachments": attachments,
            })
        })
        .collect();
    Ok(json!({
        "note": untrusted_warning(&nonce, CALENDAR_TEXT_TAG),
        "events": events,
    }))
}

// The schema of a zod `.email()` string.
#[derive(JsonSchema)]
#[schemars(extend("format" = "email", "pattern" = EMAIL_PATTERN))]
#[allow(dead_code)]
struct EmailString(String);

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct CreateInput {
    #[schemars(length(min = 1, max = 300))]
    title: String,
    /// ISO timestamp for the start, or a YYYY-MM-DD date for an all-day event
    start: String,
    /// ISO timestamp for the end, or the date for an all-day event
    end: String,
    all_day: Option<bool>,
    #[schemars(length(max = 4000))]
    description: Option<String>,
    #[schemars(length(max = 500))]
    location: Option<String>,
    /// Email addresses to invite; each one gets a Google notification
    #[schemars(length(max = 25), with = "Option<Vec<EmailString>>")]
    attendees: Option<Vec<String>>,
    /// Ask Google to attach a Meet link
    conference_link: Option<bool>,
}

fn create(state: AppState) -> Arc<dyn Tool> {
    typed_tool::<CreateInput, _>(
        "create_calendar_event",
        "Put an event on the user's primary calendar. Only when they asked for it — inviting attendees sends them mail. There is no way to move or cancel an event afterwards, so confirm the time before calling this.",
        move |input, _| {
            let state = state.clone();
            async move { Ok(create_event(&state, input).await.unwrap_or_else(error)) }.boxed()
        },
    )
}

async fn create_event(state: &AppState, input: CreateInput) -> Result<Value, String> {
    let Some(client) = tool_client(state).await? else {
        return Err(NOT_CONFIGURED.into());
    };
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let Some(stored) = get_stored_token(db).await.map_err(|e| e.to_string())? else {
        return Err("Google Calendar is not connected".into());
    };
    if !scope_satisfied(stored.scope.as_deref()) {
        return Err("Calendar is connected read-only. The user needs to reconnect it in Settings to allow creating events.".into());
    }
    let token = get_valid_access_token(db, &client).await?;
    let event = client
        .create_event(
            &token,
            &NewCalendarEvent {
                title: input.title,
                start: input.start,
                end: input.end,
                all_day: input.all_day,
                description: input.description,
                location: input.location,
                attendees: input.attendees,
                conference_link: input.conference_link,
            },
        )
        .await?;
    record_event(
        db,
        &NewEvent {
            kind: EventType::CalendarEventCreated,
            source: Some("chat"),
            payload: Some(
                json!({ "eventId": event.id, "title": event.title, "start": event.start }),
            ),
            occurred_at: None,
            external_id: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(json!({
        "id": event.id,
        "title": event.title,
        "start": event.start,
        "end": event.end,
        "meetLink": event.meet_link,
        "htmlLink": event.html_link,
    }))
}
