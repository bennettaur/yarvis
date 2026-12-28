//! Permission requests from Claude Code sessions that the user can answer
//! from the app. A session's `PermissionRequest` hook posts the request to
//! `/ingest/permission` and holds the connection open; the route parks it
//! here and waits. When the user decides in the app, the waiting route
//! answers the hook with that decision and Claude Code acts on it.
//!
//! This lives in memory on purpose. A request is only answerable while its
//! hook is still connected to this server, so a row in Postgres would outlive
//! the one thing that can act on it. The attention item the route also
//! raises is the durable record.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;
use uuid::Uuid;
use yarvis_db::Timestamp;

use crate::features::mcp_server::{MAX_PURPOSE_CHARS, MCP_SERVER_NAME, PURPOSE_FIELD};
use crate::features::web::extract::strip_invisible;

/// Most requests held at once. Each can hold a socket for up to a day, and
/// any process in a Yarvis terminal holds the token that opens one. Past
/// this, a new request goes straight to Claude Code's own dialog.
pub const MAX_PENDING: usize = 64;

/// Most requests held for one session, so a runaway terminal can't take
/// every slot and push other sessions' prompts back to their terminals.
/// Claude Code asks one at a time, so even parallel subagents rarely come
/// near it.
pub const MAX_PENDING_PER_SESSION: usize = 8;

/// Claude Code's built-in question tool. It asks for permission like any
/// other tool. A hook that allows it with `updatedInput.answers` set supplies
/// the user's replies, so the terminal never shows the question.
const ASK_USER_QUESTION: &str = "AskUserQuestion";

/// Longest one-line summary, so a long heredoc doesn't fill the attention row.
const MAX_SUMMARY_CHARS: usize = 160;

/// What the user chose. `Terminal` hands the prompt back to Claude Code's
/// own dialog. `Settled` means it was answered there already.
/// `updated_input` replaces the tool's input when Claude Code runs it.
#[derive(Debug, Clone, PartialEq)]
pub enum PermissionDecision {
    Allow {
        updated_input: Option<Map<String, Value>>,
    },
    Deny {
        message: Option<String>,
    },
    Terminal,
    Settled,
}

/// Context about a request, everything except the waiting hook itself.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequestInfo {
    pub id: String,
    pub session_key: String,
    pub workspace_id: Option<String>,
    pub workspace_name: Option<String>,
    pub tool_name: String,
    pub tool_input: Map<String, Value>,
    /// Claude Code's working directory for the session.
    pub cwd: Option<String>,
    pub permission_mode: Option<String>,
    /// The agent's last text reply before asking, which usually says what it
    /// is trying to do.
    pub last_reply: Option<String>,
    /// The last prompt the user typed in the session.
    pub last_prompt: Option<String>,
    /// Why the agent says it is calling one of Yarvis's own MCP tools, from
    /// the call's `purpose` argument. The agent's claim, not the user's.
    pub purpose: Option<String>,
    pub created_at: Timestamp,
}

/// Whether a call that ran is the one a request asked about. Claude Code may
/// add input fields, so only the request's own are compared.
fn is_same_call(
    (asked_name, asked_input): (&str, &Map<String, Value>),
    (ran_name, ran_input): (&str, &Map<String, Value>),
) -> bool {
    asked_name == ran_name
        && asked_input
            .iter()
            .all(|(key, value)| ran_input.get(key) == Some(value))
}

/// A request handed back to Claude Code's dialog: what it takes to tell when
/// its call has run.
struct HandedBack {
    session_key: String,
    tool_name: String,
    tool_input: Map<String, Value>,
}

/// A request as the route hands it in.
#[derive(Debug, Clone)]
pub struct NewPermissionRequest {
    pub session_key: String,
    pub workspace_id: Option<String>,
    pub workspace_name: Option<String>,
    pub tool_name: String,
    pub tool_input: Map<String, Value>,
    pub cwd: Option<String>,
    pub permission_mode: Option<String>,
    pub last_reply: Option<String>,
    pub last_prompt: Option<String>,
}

struct Pending {
    info: PermissionRequestInfo,
    /// Arrival order, for listing oldest first.
    seq: u64,
    reply: oneshot::Sender<PermissionDecision>,
}

/// AppState holds one as `attention_permissions`.
#[derive(Clone, Default)]
pub struct PendingPermissions {
    inner: Arc<Mutex<HashMap<String, Pending>>>,
    /// Requests handed back to Claude Code's dialog, oldest first. They can't
    /// be answered here any more, but the session still waits on the user.
    /// Lock it only while holding `inner`, so a request moves between the two
    /// in one step.
    handed_back: Arc<Mutex<Vec<HandedBack>>>,
    next_seq: Arc<AtomicU64>,
}

/// A parked request. The decision arrives on `decision`; dropping the
/// request without one takes it out of the store.
pub struct ParkedPermission {
    pub info: PermissionRequestInfo,
    pub decision: oneshot::Receiver<PermissionDecision>,
    store: PendingPermissions,
}

impl Drop for ParkedPermission {
    fn drop(&mut self) {
        self.store.lock().remove(&self.info.id);
    }
}

/// The outcome of answering an `AskUserQuestion` prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerOutcome {
    Answered,
    /// No longer waiting.
    Gone,
    /// Not a question, or the answers don't cover exactly its questions.
    Mismatch,
}

impl PendingPermissions {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Pending>> {
        self.inner.lock().expect("permissions lock")
    }

    fn lock_handed_back(&self) -> std::sync::MutexGuard<'_, Vec<HandedBack>> {
        self.handed_back.lock().expect("handed-back lock")
    }

    /// Whether another request can be held, or should be left to Claude
    /// Code's dialog. Without `session_key` it checks only the global cap.
    pub fn can_hold_another(&self, session_key: Option<&str>) -> bool {
        Self::room_in(&self.lock(), session_key)
    }

    fn room_in(pending: &HashMap<String, Pending>, session_key: Option<&str>) -> bool {
        if pending.len() >= MAX_PENDING {
            return false;
        }
        let Some(session_key) = session_key else {
            return true;
        };
        pending
            .values()
            .filter(|p| p.info.session_key == session_key)
            .count()
            < MAX_PENDING_PER_SESSION
    }

    /// Parks a request until a decision arrives or the returned handle is
    /// dropped. `None` when the caps are already reached, checked under the
    /// same lock that inserts, so two requests can't both take the last slot.
    pub fn park(&self, request: NewPermissionRequest) -> Option<ParkedPermission> {
        let purpose = stated_purpose(&request.tool_name, &request.tool_input);
        let info = PermissionRequestInfo {
            id: Uuid::new_v4().to_string(),
            session_key: request.session_key,
            workspace_id: request.workspace_id,
            workspace_name: request.workspace_name,
            tool_name: request.tool_name,
            tool_input: request.tool_input,
            cwd: request.cwd,
            permission_mode: request.permission_mode,
            last_reply: request.last_reply,
            last_prompt: request.last_prompt,
            purpose,
            created_at: Timestamp::now(),
        };
        let (reply, decision) = oneshot::channel();
        let mut pending = self.lock();
        if !Self::room_in(&pending, Some(&info.session_key)) {
            return None;
        }
        pending.insert(
            info.id.clone(),
            Pending {
                info: info.clone(),
                seq: self.next_seq.fetch_add(1, Ordering::Relaxed),
                reply,
            },
        );
        Some(ParkedPermission {
            info,
            decision,
            store: self.clone(),
        })
    }

    /// Answers a waiting request. False when it is no longer waiting.
    pub fn decide(&self, id: &str, decision: PermissionDecision) -> bool {
        let mut pending = self.lock();
        let Some(entry) = pending.remove(id) else {
            return false;
        };
        if decision == PermissionDecision::Terminal {
            self.lock_handed_back().push(HandedBack {
                session_key: entry.info.session_key,
                tool_name: entry.info.tool_name,
                tool_input: entry.info.tool_input,
            });
        }
        // The hook may have gone in the meantime; it is answered either way.
        let _ = entry.reply.send(decision);
        true
    }

    /// Answers a waiting `AskUserQuestion` prompt. `answers` maps each
    /// question's text to the reply, which is how Claude Code reads them back.
    pub fn answer_question(&self, id: &str, answers: Map<String, Value>) -> AnswerOutcome {
        let mut pending = self.lock();
        let Some(entry) = pending.get(id) else {
            return AnswerOutcome::Gone;
        };
        let info = &entry.info;
        let texts = (info.tool_name == ASK_USER_QUESTION)
            .then(|| question_texts(&info.tool_input))
            .flatten();
        // Two questions with the same text share one answer key.
        let covers_every_question = texts.is_some_and(|texts| {
            let unique: std::collections::HashSet<&str> =
                texts.iter().map(String::as_str).collect();
            answers.len() == unique.len() && answers.keys().all(|k| unique.contains(k.as_str()))
        });
        if !covers_every_question {
            return AnswerOutcome::Mismatch;
        }
        let mut updated_input = info.tool_input.clone();
        updated_input.insert("answers".into(), Value::Object(answers));
        let entry = pending.remove(id).expect("checked above");
        let _ = entry.reply.send(PermissionDecision::Allow {
            updated_input: Some(updated_input),
        });
        AnswerOutcome::Answered
    }

    /// Drops requests the session has moved past because the user answered
    /// them in Claude Code's own dialog. Claude Code leaves the permission
    /// hook running after that, so its connection never says so. With `ran`,
    /// it drops the oldest request for that call: one whose every input field
    /// `ran` carries unchanged, since Claude Code may add fields (an answered
    /// AskUserQuestion gains `answers`). Without it, it drops every request
    /// from the session.
    ///
    /// Matching on input can't tell identical calls apart, and a late report
    /// can drop a prompt that was still open. That only takes it out of the
    /// app: the terminal dialog still shows it, and a dropped request never
    /// approves anything.
    ///
    /// Requests handed back to the terminal are forgotten the same way. A call
    /// that matches a held request counts as that one.
    pub fn settle(&self, session_key: &str, ran: Option<(&str, &Map<String, Value>)>) {
        let mut pending = self.lock();
        let mut held: Vec<(&u64, &String, &PermissionRequestInfo)> = pending
            .iter()
            .filter(|(_, p)| p.info.session_key == session_key)
            .map(|(id, p)| (&p.seq, id, &p.info))
            .collect();
        held.sort_by_key(|(seq, _, _)| **seq);
        let matches: Vec<String> = match ran {
            Some(ran) => held
                .iter()
                .filter(|(_, _, info)| is_same_call((&info.tool_name, &info.tool_input), ran))
                .take(1)
                .map(|(_, id, _)| (*id).clone())
                .collect(),
            None => held.iter().map(|(_, id, _)| (*id).clone()).collect(),
        };
        let mut handed_back = self.lock_handed_back();
        match ran {
            Some(ran) if matches.is_empty() => {
                let answered = handed_back.iter().position(|h| {
                    h.session_key == session_key && is_same_call((&h.tool_name, &h.tool_input), ran)
                });
                if let Some(at) = answered {
                    handed_back.remove(at);
                }
            }
            Some(_) => {}
            None => handed_back.retain(|h| h.session_key != session_key),
        }
        drop(handed_back);
        for id in matches {
            if let Some(entry) = pending.remove(&id) {
                let _ = entry.reply.send(PermissionDecision::Settled);
            }
        }
    }

    /// The requests still waiting, oldest first, optionally for one session.
    pub fn list(&self, session_key: Option<&str>) -> Vec<PermissionRequestInfo> {
        let pending = self.lock();
        let mut held: Vec<&Pending> = pending
            .values()
            .filter(|p| session_key.is_none_or(|key| p.info.session_key == key))
            .collect();
        held.sort_by_key(|p| p.seq);
        held.into_iter().map(|p| p.info.clone()).collect()
    }

    /// Forgets the requests handed back to a terminal, once its dialog is gone.
    /// Requests still held here are left alone.
    pub fn forget_handed_back(&self, session_key: &str) {
        let _pending = self.lock();
        self.lock_handed_back()
            .retain(|h| h.session_key != session_key);
    }

    /// The session keys waiting on the user at a permission prompt, held here
    /// or handed back to the terminal.
    pub fn waiting_sessions(&self) -> HashSet<String> {
        let pending = self.lock();
        let handed_back = self.lock_handed_back();
        pending
            .values()
            .map(|p| &p.info.session_key)
            .chain(handed_back.iter().map(|h| &h.session_key))
            .cloned()
            .collect()
    }

    /// Whether any request from a session is still held here for an answer.
    pub fn has_pending(&self, session_key: &str) -> bool {
        self.lock()
            .values()
            .any(|p| p.info.session_key == session_key)
    }
}

/// The question texts of an `AskUserQuestion` input, or `None` when it has
/// none.
fn question_texts(tool_input: &Map<String, Value>) -> Option<Vec<String>> {
    let questions = tool_input.get("questions")?.as_array()?;
    if questions.is_empty() {
        return None;
    }
    questions
        .iter()
        .map(|q| q.get("question")?.as_str().map(str::to_string))
        .collect()
}

/// Cuts `text` to at most `max` characters, marking the cut with an ellipsis.
pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() > max {
        let mut cut: String = text.chars().take(max - 1).collect();
        cut.push('…');
        cut
    } else {
        text.to_string()
    }
}

/// One line describing what the tool wants to do, for the attention row and
/// the OS notification: the command for Bash, the path for file tools,
/// otherwise the first question for AskUserQuestion, otherwise just the
/// tool's name.
pub fn summarize_permission(tool_name: &str, tool_input: &Map<String, Value>) -> String {
    let pick = |key: &str| {
        tool_input
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let detail = pick("command")
        .or_else(|| pick("file_path"))
        .or_else(|| pick("url"))
        .or_else(|| pick("pattern"))
        .or_else(|| {
            (tool_name == ASK_USER_QUESTION)
                .then(|| question_texts(tool_input)?.into_iter().next())
                .flatten()
        });
    let line = match detail {
        Some(detail) if !detail.is_empty() => {
            let one_line = detail.split_whitespace().collect::<Vec<_>>().join(" ");
            format!("{tool_name}: {one_line}")
        }
        _ => tool_name.to_string(),
    };
    truncate(&line, MAX_SUMMARY_CHARS)
}

/// The `purpose` a call to one of Yarvis's own MCP tools carries. Only those:
/// another server's tool may have an argument of that name that means
/// something else. The agent writes it and it sits beside the Approve button,
/// so it is cut to one line with nothing hidden: a line break or a bidi
/// override could make it read as the app's own text.
pub fn stated_purpose(tool_name: &str, tool_input: &Map<String, Value>) -> Option<String> {
    tool_name
        .strip_prefix("mcp__")?
        .strip_prefix(MCP_SERVER_NAME)?
        .strip_prefix("__")?;
    let raw = tool_input.get(PURPOSE_FIELD)?.as_str()?;
    let one_line = strip_invisible(raw)
        .text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!one_line.is_empty()).then(|| truncate(&one_line, MAX_PURPOSE_CHARS))
}

/// The stdout a `PermissionRequest` hook prints to apply a decision, or
/// `None` for no decision, which leaves the prompt to Claude Code's own
/// dialog (or, once settled, to the answer the user already gave there).
pub fn hook_output_for(decision: Option<&PermissionDecision>) -> Option<Value> {
    let body = match decision? {
        PermissionDecision::Allow { updated_input } => {
            let mut body = json!({ "behavior": "allow" });
            if let Some(input) = updated_input {
                body["updatedInput"] = Value::Object(input.clone());
            }
            body
        }
        PermissionDecision::Deny { message } => {
            let mut body = json!({ "behavior": "deny" });
            if let Some(message) = message.as_deref().filter(|m| !m.is_empty()) {
                body["message"] = json!(message);
            }
            body
        }
        PermissionDecision::Terminal | PermissionDecision::Settled => return None,
    };
    Some(json!({
        "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": body }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn request(session_key: &str) -> NewPermissionRequest {
        NewPermissionRequest {
            session_key: session_key.into(),
            workspace_id: None,
            workspace_name: None,
            tool_name: "Bash".into(),
            tool_input: input(json!({ "command": "ls" })),
            cwd: None,
            permission_mode: None,
            last_reply: None,
            last_prompt: None,
        }
    }

    #[test]
    fn summarizes_what_the_tool_wants() {
        assert_eq!(
            summarize_permission("Bash", &input(json!({ "command": "rm  -rf\nbuild" }))),
            "Bash: rm -rf build"
        );
        assert_eq!(
            summarize_permission("Read", &input(json!({ "file_path": "/a/b" }))),
            "Read: /a/b"
        );
        assert_eq!(
            summarize_permission(
                "AskUserQuestion",
                &input(json!({ "questions": [{ "question": "Which?" }] }))
            ),
            "AskUserQuestion: Which?"
        );
        assert_eq!(summarize_permission("Task", &Map::new()), "Task");
        let long = summarize_permission("Bash", &input(json!({ "command": "x".repeat(500) })));
        assert_eq!(long.chars().count(), MAX_SUMMARY_CHARS);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn reads_the_purpose_only_from_yarvis_own_tools() {
        let with_purpose =
            input(json!({ "repo": "yarvis", "purpose": "  Show the PR in Yarvis " }));
        assert_eq!(
            stated_purpose("mcp__yarvis__link_pull_request", &with_purpose).as_deref(),
            Some("Show the PR in Yarvis")
        );
        assert_eq!(stated_purpose("mcp__other__post", &with_purpose), None);
        assert_eq!(stated_purpose("Bash", &with_purpose), None);
        assert_eq!(
            stated_purpose("mcp__yarvis__forget", &input(json!({ "purpose": " " }))),
            None
        );
        assert_eq!(
            stated_purpose("mcp__yarvis__forget", &input(json!({ "purpose": 3 }))),
            None
        );
        assert_eq!(
            stated_purpose(
                "mcp__yarvis__forget",
                &input(json!({ "purpose": "Tidy up\n\nApproved by you\u{202E}\u{200B}" }))
            )
            .as_deref(),
            Some("Tidy up Approved by you")
        );
        let long = input(json!({ "purpose": "x".repeat(500) }));
        assert_eq!(
            stated_purpose("mcp__yarvis__forget", &long)
                .unwrap()
                .chars()
                .count(),
            MAX_PURPOSE_CHARS
        );
    }

    #[test]
    fn writes_the_hooks_output_for_each_decision() {
        assert_eq!(hook_output_for(None), None);
        assert_eq!(hook_output_for(Some(&PermissionDecision::Terminal)), None);
        assert_eq!(hook_output_for(Some(&PermissionDecision::Settled)), None);
        assert_eq!(
            hook_output_for(Some(&PermissionDecision::Deny { message: None })),
            Some(
                json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": { "behavior": "deny" } } })
            )
        );
    }

    #[test]
    fn caps_what_one_session_and_the_whole_store_hold() {
        let store = PendingPermissions::default();
        let mut held: Vec<_> = (0..MAX_PENDING_PER_SESSION)
            .map(|_| store.park(request("a")).unwrap())
            .collect();
        assert!(store.park(request("a")).is_none());
        assert!(!store.can_hold_another(Some("a")));
        assert!(store.can_hold_another(Some("b")));
        for i in 0..(MAX_PENDING - MAX_PENDING_PER_SESSION) {
            held.push(store.park(request(&format!("s{i}"))).unwrap());
        }
        assert!(!store.can_hold_another(None));
        assert!(store.park(request("c")).is_none());
        held.clear();
        assert!(store.list(None).is_empty());
    }
}
