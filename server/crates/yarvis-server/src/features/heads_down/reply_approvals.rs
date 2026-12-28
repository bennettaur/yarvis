//! Ties a reply the user approved to the one call that posts it.
//!
//! A pass that wants to post to Slack or send an email asks with `ask_user`
//! and hands over the call it would make. The user sees that call's real
//! destination and text, and agreeing gives a go-ahead for exactly those
//! arguments, once. [`spend_go_ahead`] is the only way a posting call runs in
//! a pass: a tool the user allowed for heads-down mode still needs one, and
//! anything else becomes an approval showing the call as it is.
//!
//! Arguments have to be equal, not just the text, so an added cc, bcc, thread
//! or attachment never passes as what was approved. [`POST_TOOLS`] says which
//! argument is the message for the tools whose arguments are known. A posting
//! tool that isn't listed can't have a reply tied to it, so each of its calls
//! waits for the user. [`posts_message`] recognises those by name, which is a
//! best guess: one it misses follows the ordinary rules for MCP tools.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;

use super::attention::settle_question_attention;
use super::policy::{is_read_only_name, name_words, tool_name};
use super::service::{AnswerInput, HeadsDownQuestion, QuestionKind, hash_args, reactivate_stream};
use crate::AppState;
use crate::features::agent_tools::risk::READ_VERBS;
use crate::features::mcp::service::get_mcp_server;
use crate::features::web::extract::{StrippedText, single_line, strip_invisible};

/// The option that approves a message the question shows in full.
pub const SEND_IT: &str = "Send it";
pub const DONT_SEND: &str = "Don't send";
/// The option on a question whose typed answer is the message.
pub const REPLY_MYSELF: &str = "I'll reply myself";

/// A posting tool whose arguments are known. Anything not named here makes a
/// call one the user has to see.
struct PostTool {
    name: &'static str,
    /// Names the message goes by. Servers sharing a tool name differ on it,
    /// and a call has to use exactly one.
    message: &'static [&'static str],
    destination: &'static [&'static str],
    optional: &'static [&'static str],
}

/// HTML bodies, attachments, blocks and the like are left out on purpose: the
/// question can't show the user what they would send.
const POST_TOOLS: [PostTool; 6] = [
    PostTool {
        name: "slack_post_message",
        message: &["text"],
        destination: &["channel_id"],
        optional: &["thread_ts"],
    },
    PostTool {
        name: "slack_reply_to_thread",
        message: &["text"],
        destination: &["channel_id", "thread_ts"],
        optional: &[],
    },
    PostTool {
        name: "slack_send_message",
        message: &["message", "text"],
        destination: &["channel_id"],
        optional: &["thread_ts", "reply_broadcast"],
    },
    PostTool {
        name: "conversations_add_message",
        message: &["payload", "text"],
        destination: &["channel_id"],
        optional: &["thread_ts", "content_type"],
    },
    PostTool {
        name: "send_email",
        message: &["body"],
        destination: &["to"],
        optional: &["subject", "cc", "bcc", "threadId", "inReplyTo"],
    },
    PostTool {
        name: "send_gmail_message",
        message: &["body"],
        destination: &["to"],
        optional: &[
            "subject",
            "cc",
            "bcc",
            "thread_id",
            "in_reply_to",
            "references",
            "user_google_email",
        ],
    },
];

fn post_tool(tool: &str) -> Option<&'static PostTool> {
    let name = tool_name(tool);
    POST_TOOLS.iter().find(|t| t.name == name)
}

/// The argument holding the message, when every argument is one the tool is
/// known to take, in a shape a question can show, and it says where to post.
fn message_key(tool: &str, args: &Value) -> Option<&'static str> {
    let known = post_tool(tool)?;
    let args = args.as_object()?;
    let mut bodies = known
        .message
        .iter()
        .copied()
        .filter(|key| args.contains_key(*key));
    let key = bodies.next()?;
    let is_empty = |v: &Value| match v {
        Value::String(s) => s.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => v.is_null(),
    };
    let shown_plainly = |v: &Value| match v {
        Value::Array(items) => items.iter().all(Value::is_string),
        _ => !v.is_object(),
    };
    let understood = bodies.next().is_none()
        && args[key].is_string()
        && known
            .destination
            .iter()
            .all(|k| args.get(*k).is_some_and(|v| !is_empty(v)))
        && args.iter().all(|(k, v)| {
            let k = k.as_str();
            k == key
                || ((known.destination.contains(&k) || known.optional.contains(&k))
                    && shown_plainly(v))
        });
    understood.then_some(key)
}

// ---- which calls post ----

/// Verbs that put a message in front of other people.
const SEND_WORDS: [&str; 7] = [
    "send",
    "post",
    "reply",
    "respond",
    "forward",
    "schedule",
    "broadcast",
];

/// Words that may mean sending on a chat or mail server, a generic API call
/// included, but not elsewhere.
const CHAT_SEND_WORDS: [&str; 12] = [
    "publish",
    "share",
    "notify",
    "upload",
    "sendmail",
    "sendemail",
    "sendmessage",
    "postmessage",
    "dm",
    "api",
    "execute",
    "invoke",
];

/// Verbs that send a draft rather than save one, as `draft_reply` does.
const DRAFT_SEND_WORDS: [&str; 5] = ["send", "post", "publish", "schedule", "broadcast"];

const WRITE_WORDS: [&str; 6] = ["add", "create", "update", "edit", "write", "compose"];

const MESSAGE_WORDS: [&str; 9] = [
    "message", "messages", "dm", "dms", "chat", "reply", "comment", "email", "mail",
];

/// Things beside a message that a mail server's tools create or edit.
const MAIL_SETTINGS_WORDS: [&str; 8] = [
    "template",
    "label",
    "labels",
    "filter",
    "rule",
    "folder",
    "signature",
    "contact",
];

/// Tidying the user's own mailbox.
const TIDY_WORDS: [&str; 6] = ["delete", "remove", "archive", "move", "mark", "label"];

/// Saves an unsent draft, despite its name.
const DRAFT_TOOLS: [&str; 1] = ["slack_send_message_draft"];

fn is_chat_or_mail(text: &str) -> bool {
    let text = text.to_lowercase();
    ["slack", "mail", "outlook", "sendgrid", "postmark", "resend"]
        .iter()
        .any(|service| text.contains(service))
}

/// Whether a tool posts a message, from its name and `server`, what is known
/// of the server it is on. A wrong yes only asks the user more often. A wrong
/// no leaves the tool to the ordinary rules, so one they allowed posts unasked.
fn posts_message(tool: &str, server: &str) -> bool {
    let name = tool_name(tool);
    if post_tool(tool).is_some() {
        return true;
    }
    let words = name_words(tool);
    let has = |list: &[&str]| words.iter().any(|w| list.contains(&w.as_str()));
    if DRAFT_TOOLS.contains(&name)
        || is_read_only_name(&words)
        || (has(&["draft", "drafts"]) && !has(&DRAFT_SEND_WORDS))
    {
        return false;
    }
    let on_chat_or_mail = is_chat_or_mail(server) || is_chat_or_mail(name);
    if has(&SEND_WORDS) && (on_chat_or_mail || has(&["message", "messages", "dm", "dms", "chat"])) {
        return true;
    }
    if !on_chat_or_mail {
        return false;
    }
    // A name with no verb, such as `slack_message`.
    let only_a_message = || {
        has(&MESSAGE_WORDS)
            && !has(&READ_VERBS)
            && !has(&TIDY_WORDS)
            && !has(&MAIL_SETTINGS_WORDS)
            && words.len() <= 2
    };
    has(&CHAT_SEND_WORDS)
        || (has(&WRITE_WORDS) && has(&MESSAGE_WORDS) && !has(&MAIL_SETTINGS_WORDS))
        || only_a_message()
}

/// What is known of the MCP server a tool is on.
struct Server {
    name: Option<String>,
    /// Its name, id and address, to tell a chat or mail server by.
    described: String,
}

async fn server_of(state: &AppState, tool: &str) -> Server {
    let id = tool.split(':').nth(1).unwrap_or_default();
    match get_mcp_server(state, id).await {
        Ok(Some(row)) => {
            // An argument may be the user's email address, which says nothing
            // about what the server does.
            let command = row
                .command
                .iter()
                .chain(&row.args)
                .filter(|part| !part.contains('@') || part.contains('/'));
            let mut described = vec![id, &row.name, row.url.as_deref().unwrap_or_default()];
            described.extend(command.map(String::as_str));
            Server {
                described: described.join(" "),
                name: Some(row.name),
            }
        }
        Ok(None) => Server {
            name: None,
            described: id.to_string(),
        },
        Err(e) => {
            tracing::warn!("[heads-down] couldn't read the MCP server of {tool}: {e}");
            // Unknown, so its tools are judged as a chat server's would be.
            Server {
                name: None,
                described: format!("{id} slack"),
            }
        }
    }
}

/// Whether a call posts to Slack, email or another chat, so it needs the
/// user's go-ahead for that message.
pub async fn is_posting_tool(state: &AppState, tool: &str) -> bool {
    tool.starts_with("mcp:") && posts_message(tool, &server_of(state, tool).await.described)
}

// ---- what the user is shown ----

/// Characters that show as nothing, or as a plain space, and aren't among the
/// ones [`strip_invisible`] takes out.
fn is_blank_char(c: char) -> bool {
    matches!(
        c,
        '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0E}' | '\u{FFA0}'
    )
}

/// Text without the characters a reader can't see, and how many there were.
/// U+FE0F stays where it picks an emoji's colour form, once per emoji.
fn split_hidden(text: &str) -> (String, usize) {
    let StrippedText { text, mut removed } = strip_invisible(text);
    let mut shown = String::with_capacity(text.len());
    for c in text.chars() {
        let stray_selector = c == '\u{FE0F}'
            && !shown.chars().last().is_some_and(|before| {
                before.is_ascii_digit()
                    || matches!(before, '#' | '*')
                    || (!before.is_ascii()
                        && before != '\u{FE0F}'
                        && !before.is_alphanumeric()
                        && !before.is_whitespace())
            });
        if is_blank_char(c) || stray_selector {
            removed += 1;
        } else {
            shown.push(c);
        }
    }
    (shown, removed)
}

/// Text as the user can read it, with a note when it holds something they can't see.
fn visible(text: &str) -> String {
    let (text, removed) = split_hidden(text);
    match removed {
        0 => text,
        n => format!(
            "{text} [plus {n} invisible character{}, which would also be sent]",
            if n == 1 { "" } else { "s" }
        ),
    }
}

/// A call as the user reads it: each argument on a line of its own, then the
/// message as it is. A value is kept to one line so it can't pass for another
/// argument. `when_empty` stands in for a message with no text.
fn describe(label: &str, tool: &str, args: &Value, when_empty: &str) -> String {
    let message_arg = message_key(tool, args);
    let mut lines = vec![format!("With: {label}")];
    let empty = Map::new();
    let args = args.as_object().unwrap_or(&empty);
    for (key, value) in args.iter().filter(|(k, _)| Some(k.as_str()) != message_arg) {
        let value = match value {
            Value::String(s) => visible(s),
            Value::Array(items) if items.iter().all(Value::is_string) => {
                let items: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
                visible(&items.join(", "))
            }
            other => visible(&other.to_string()),
        };
        lines.push(format!("{}: {}", single_line(key), single_line(&value)));
    }
    if let Some(text) = message_arg.and_then(|key| args[key].as_str()) {
        lines.push(if text.is_empty() {
            format!("Message: {when_empty}")
        } else {
            format!("Message:\n{}", visible(text))
        });
    }
    lines.join("\n")
}

const EMPTY: &str = "(empty)";

/// A tool as the user reads it.
fn call_label(server: &Server, tool: &str) -> String {
    match &server.name {
        Some(name) => format!("{} on {}", tool_name(tool), single_line(name)),
        None => tool_name(tool).to_string(),
    }
}

// ---- asking for a reply ----

pub struct ReplyQuestion {
    pub question: String,
    pub situation: String,
    pub options: Vec<String>,
}

pub const NOT_UNDERSTOOD: &str = "Yarvis can't tie an answer to this tool: it knows the message and destination arguments of only a few Slack and email tools. If you have the message, don't ask first: make the call itself, and it waits for the user's approval with its exact arguments. If the user is to write the message, ask what to say without post, then make the call with their words on a later pass.";

/// Why a call to a known tool can't be tied to an answer, and what could be.
fn wrong_arguments(known: &PostTool) -> String {
    format!(
        "Yarvis can only show the user this tool's call with one message argument ({}), a destination ({}) and optionally {}. Ask again with those and no others. If the post needs another, make the call itself: it waits for the user's approval with its exact arguments.",
        known.message.join(" or "),
        known.destination.join(", "),
        if known.optional.is_empty() {
            "nothing else".to_string()
        } else {
            known.optional.join(", ")
        },
    )
}

const HIDDEN_CHARS: &str =
    "the post holds invisible characters, which the user couldn't see. Take them out.";

/// The question that asks for the user's go-ahead for one post. Its headline
/// and options are the app's: under a headline of the pass's own, an answer to
/// something else could turn out to be a message. What the pass wrote goes on
/// one line under the call, so it can't pose as the call.
pub async fn reply_question(
    state: &AppState,
    tool: &str,
    args: &Value,
    asked: &str,
    situation: &str,
) -> Result<ReplyQuestion, String> {
    let known = post_tool(tool)
        .filter(|_| tool.starts_with("mcp:"))
        .ok_or(NOT_UNDERSTOOD)?;
    let key = message_key(tool, args).ok_or_else(|| wrong_arguments(known))?;
    let hides = |text: &str| split_hidden(text).1 > 0;
    let hidden = |v: &Value| match v {
        Value::Array(items) => items.iter().filter_map(Value::as_str).any(hides),
        _ => v.as_str().is_some_and(hides),
    };
    if args.as_object().is_some_and(|a| a.values().any(hidden)) {
        return Err(HIDDEN_CHARS.into());
    }
    let label = call_label(&server_of(state, tool).await, tool);
    let (question, options) = if args[key].as_str().is_some_and(str::is_empty) {
        (
            format!("Write a message to send with {label}. What you type is sent as it is."),
            vec![REPLY_MYSELF.to_string()],
        )
    } else {
        (
            format!("Send this message with {label}?"),
            vec![SEND_IT.to_string(), DONT_SEND.to_string()],
        )
    };
    let call = describe(
        &label,
        tool,
        args,
        "whatever you type as your answer, word for word",
    );
    Ok(ReplyQuestion {
        question,
        situation: format!(
            "{call}\n\nWhat heads-down mode says about it (Yarvis hasn't checked this, or who that destination is): {} {}",
            single_line(asked),
            single_line(situation),
        ),
        options,
    })
}

pub const TYPE_THE_REPLY: &str = "type the reply as your answer, or choose \"I'll reply myself\"";

/// The arguments the user's answer approves, when `question` asked about a
/// post and the answer agrees to it. Words typed beside a message that was
/// already written are a change to it, which approves nothing.
pub fn approved_post(
    question: &HeadsDownQuestion,
    input: &AnswerInput,
) -> Result<Option<Value>, &'static str> {
    let (QuestionKind::Question, Some(args), Some(tool)) =
        (question.kind, &question.tool_args, &question.action)
    else {
        return Ok(None);
    };
    let Some(key) = message_key(tool, &args.0) else {
        return Ok(None);
    };
    let typed = input
        .answer
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty());
    if args.0[key].as_str().is_some_and(|text| !text.is_empty()) {
        let agreed = input.choice.as_deref() == Some(SEND_IT) && typed.is_none();
        return Ok(agreed.then(|| args.0.clone()));
    }
    match (input.choice.as_deref(), typed) {
        (Some(REPLY_MYSELF), None) => Ok(None),
        (None, Some(text)) => {
            let mut args = args.0.clone();
            args[key] = Value::String(text.to_string());
            Ok(Some(args))
        }
        _ => Err(TYPE_THE_REPLY),
    }
}

// ---- the go-ahead ----

/// That the user hasn't said no to the same post `q` since they agreed to it:
/// a question about it answered without a go-ahead.
macro_rules! no_later_refusal {
    () => {
        "NOT EXISTS (
             SELECT 1 FROM heads_down_questions n
             WHERE n.kind = 'question' AND n.status = 'answered' AND n.args_hash IS NULL
               AND n.action = q.action AND n.tool_args = q.tool_args
               AND n.answered_at >= q.answered_at)"
    };
}
pub(super) use no_later_refusal;

// A reply `q` the user agreed to that can still be posted. An approval of the
// same call they answered since takes its place, and so does one they approved
// in its stead, even if that one was retired since.
macro_rules! live_reply {
    () => {
        concat!(
            "q.kind = 'question' AND q.status = 'answered' AND q.answered_by = 'user'
         AND q.args_hash IS NOT NULL AND q.used_at IS NULL
         AND NOT EXISTS (
             SELECT 1 FROM heads_down_questions a
             WHERE a.kind = 'approval'
               AND ((a.replaces_question_id = q.id AND a.choice = 'approve')
                 OR (a.action = q.action AND a.args_hash = q.args_hash
                     AND a.status = 'answered' AND a.answered_at >= q.answered_at)))
         AND ",
            no_later_refusal!()
        )
    };
}

/// Replies the user agreed to since `since` that no pass has posted yet,
/// with the exact call each one covers.
pub async fn unposted_replies(
    db: &PgPool,
    since: DateTime<Utc>,
) -> sqlx::Result<Vec<HeadsDownQuestion>> {
    sqlx::query_as(concat!(
        "SELECT q.* FROM heads_down_questions q WHERE ",
        live_reply!(),
        " AND q.answered_at >= $1 ORDER BY q.answered_at"
    ))
    .bind(since)
    .fetch_all(db)
    .await
}

/// Whether the user agreed to this exact post and it is still to be made.
/// Nothing they denied before agreeing counts against it.
pub async fn is_agreed(
    db: &PgPool,
    tool: &str,
    args: &Value,
    since: DateTime<Utc>,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM heads_down_questions q WHERE ",
        live_reply!(),
        " AND q.action = $1 AND q.args_hash = $2 AND q.answered_at >= $3)"
    ))
    .bind(tool)
    .bind(hash_args(args))
    .bind(since)
    .fetch_one(db)
    .await
}

/// Spends the user's go-ahead for this exact post, if they gave one since
/// `since`, and says whether the call may run. An approval of the call and a
/// reply they agreed to count alike, whatever the tool's rating and whether or
/// not they allowed it for heads-down mode: they saw this exact call.
///
/// One given for another definition of the tool doesn't count, since the same
/// arguments may mean something else to it. A reply doesn't count either once
/// the registry lists another definition than the one it was agreed for.
///
/// It is spent before the call is made, so a post that fails, or that a crash
/// cut off, asks again rather than going out twice. Every other go-ahead for
/// the same message ends with it, open or already given: one for the same call,
/// so answering it later can't send the message twice, and one for another
/// version of the same reply.
pub async fn spend_go_ahead(
    db: &PgPool,
    tool: &str,
    tool_hash: Option<&str>,
    args: &Value,
    since: DateTime<Utc>,
) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    // One post at a time, so two versions of a reply can't both find theirs unspent.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('heads-down-posts'))")
        .execute(&mut *tx)
        .await?;
    let spent: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(concat!(
        "UPDATE heads_down_questions SET used_at = now()
         WHERE action = $1 AND args_hash = $2 AND used_at IS NULL AND status = 'answered'
           AND tool_hash IS NOT DISTINCT FROM $4
           AND (kind = 'question' OR choice = 'approve')
           AND EXISTS (
             SELECT 1 FROM heads_down_questions q
             WHERE q.action = $1 AND q.args_hash = $2 AND q.answered_at >= $3
               AND q.tool_hash IS NOT DISTINCT FROM $4
               AND ((q.kind = 'approval' AND q.status = 'answered' AND q.choice = 'approve'
                     AND q.used_at IS NULL AND ",
        no_later_refusal!(),
        ")
                 OR (EXISTS (SELECT 1 FROM agent_tools t
                             WHERE t.id = q.action AND t.content_hash = q.tool_hash)
                     AND ",
        live_reply!(),
        ")))
         RETURNING id, replaces_question_id"
    ))
    .bind(tool)
    .bind(hash_args(args))
    .bind(since)
    .bind(tool_hash)
    .fetch_all(&mut *tx)
    .await?;
    if spent.is_empty() {
        return Ok(false);
    }
    let spent_or_replaced: Vec<Uuid> = spent
        .iter()
        .flat_map(|(id, replaces)| [Some(*id), *replaces])
        .flatten()
        .collect();
    // Marked delivered, since it wasn't the user who dismissed them.
    let retired: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "UPDATE heads_down_questions
         SET status = 'dismissed', delivered_at = COALESCE(delivered_at, now())
         WHERE used_at IS NULL
           AND (replaces_question_id = ANY($1) OR (action = $2 AND tool_args = $3))
           AND (status = 'open'
                OR (status = 'answered' AND kind = 'approval' AND choice = 'approve')
                OR (status = 'answered' AND kind = 'question' AND args_hash IS NOT NULL
                    AND action = $2 AND tool_args = $3))
         RETURNING id, stream_id",
    )
    .bind(&spent_or_replaced)
    .bind(tool)
    .bind(Json(args))
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    for (id, stream) in retired {
        // Not fatal: the question itself is already put away.
        if let Err(e) = settle_question_attention(db, id).await {
            tracing::warn!("[heads-down] clearing a settled question's bell item failed: {e}");
        }
        if let Some(stream) = stream
            && let Err(e) = reactivate_stream(db, stream).await
        {
            tracing::warn!("[heads-down] reactivating stream {stream} failed: {e}");
        }
    }
    Ok(true)
}

// ---- a post without one ----

/// Said of a call whose arguments aren't known: `send_draft` names only an id.
const BY_REFERENCE: &str = "\n\nYarvis doesn't know what each of these does. If one names a draft or a file, Yarvis can't show you what is in it, and it could change after you approve.";

pub struct PostApproval {
    pub question: String,
    pub situation: String,
    /// The agreed reply this post differs from.
    pub replaces: Option<Uuid>,
}

/// The approval for a post the user hasn't agreed to. When they agreed to a
/// reply this one may have been meant to be, both are shown.
pub async fn post_approval(
    state: &AppState,
    db: &PgPool,
    tool: &str,
    args: &Value,
    since: DateTime<Utc>,
) -> sqlx::Result<PostApproval> {
    let server = server_of(state, tool).await;
    let label = call_label(&server, tool);
    let mut wanted = describe(&label, tool, args, EMPTY);
    if message_key(tool, args).is_none() {
        wanted.push_str(BY_REFERENCE);
    }
    let hash = hash_args(args);
    let replies = unposted_replies(db, since).await?;
    // Agreed to as it is, and here only because the tool's definition changed.
    if let Some(same) = replies
        .iter()
        .find(|q| q.action.as_deref() == Some(tool) && q.args_hash.as_deref() == Some(&*hash))
    {
        return Ok(PostApproval {
            question: format!("Post your agreed reply with {label}?"),
            situation: format!(
                "You agreed to this message, but {label} has changed since. Check that it still does what you expect.\n\n{wanted}"
            ),
            replaces: Some(same.id),
        });
    }
    let closest = replies
        .iter()
        .filter_map(|q| Some((likeness(q, tool, args)?, q)))
        .max_by_key(|(likeness, _)| *likeness);
    let Some((_, agreed)) = closest else {
        return Ok(PostApproval {
            question: format!("Heads-down mode wants to post with {label}."),
            situation: format!(
                "You haven't agreed to this message. Yarvis asks before every post, even with a tool you've allowed.\n\n{wanted}"
            ),
            replaces: None,
        });
    };
    let agreed_tool = agreed.action.as_deref().unwrap_or_default();
    let agreed_args = agreed.tool_args.as_ref().map_or(&Value::Null, |a| &a.0);
    let agreed_label = call_label(&server_of(state, agreed_tool).await, agreed_tool);
    Ok(PostApproval {
        question: format!("This post with {label} isn't the reply you agreed to. Post it instead?"),
        situation: format!(
            "If you approve this, the reply you agreed to won't be posted.\n\nWhat you agreed to:\n{}\n\nWhat heads-down mode wants to post:\n{wanted}",
            describe(&agreed_label, agreed_tool, agreed_args, EMPTY)
        ),
        replaces: Some(agreed.id),
    })
}

/// How likely `args` was meant to be the agreed reply, higher for likelier:
/// whether it goes to the same place with the same tool, then whether it says
/// the same. `None` when it does neither, since it is then another message.
fn likeness(agreed: &HeadsDownQuestion, tool: &str, args: &Value) -> Option<(bool, bool)> {
    let agreed_tool = agreed.action.as_deref()?;
    let agreed_args = &agreed.tool_args.as_ref()?.0;
    let agreed_text = &agreed_args[message_key(agreed_tool, agreed_args)?];
    let known = post_tool(agreed_tool)?;
    let place = |args: &Value| -> Vec<Option<Value>> {
        known
            .destination
            .iter()
            .chain(known.optional.iter().filter(|k| k.starts_with("thread")))
            .map(|k| args.get(*k).cloned())
            .collect()
    };
    let same_place = agreed_tool == tool && place(agreed_args) == place(args);
    let same_text = args
        .as_object()
        .is_some_and(|a| a.values().any(|v| v == agreed_text));
    (same_place || same_text).then_some((same_place, same_text))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn knows_the_tools_that_post_on_a_chat_or_mail_server() {
        for name in [
            "post_message",
            "chat_postMessage",
            "send-mail",
            "slack_schedule_message",
            "slack_update_message",
            "upload_file",
            "slack_message",
            "send_draft",
            "read_and_reply",
            "slack_api_call",
            "publish_draft",
            "schedule_draft_message",
            "sendmessage",
            "conversations_add_message",
        ] {
            assert!(posts_message(&format!("mcp:s:{name}"), "Slack"), "{name}");
        }
        for name in [
            "get_message",
            "slack_read_thread",
            "search_messages",
            "create_draft",
            "draft_email",
            "draft_reply",
            "slack_send_message_draft",
            "add_reaction",
            "create_label",
            "delete_message",
            "create_email_template",
            "conversations_history",
        ] {
            assert!(!posts_message(&format!("mcp:s:{name}"), "Gmail"), "{name}");
        }
    }

    #[test]
    fn leaves_other_servers_tools_alone_unless_their_name_says_they_send_a_message() {
        for name in [
            "send_message",
            "send_email",
            "slack_post",
            "reply_to_message",
        ] {
            assert!(posts_message(&format!("mcp:s:{name}"), "Work"), "{name}");
        }
        for name in [
            "merge_pull_request",
            "add_issue_comment",
            "add_reply_to_pull_request_comment",
            "create_page",
            "share_file",
            "upload_file",
            "publish_release",
            "update_commit_message",
            "schedule_meeting",
            "execute_sql",
        ] {
            assert!(!posts_message(&format!("mcp:s:{name}"), "Work"), "{name}");
        }
    }

    #[test]
    fn finds_the_message_only_when_every_argument_is_known() {
        let post = "mcp:s:slack_post_message";
        let ok = json!({ "channel_id": "C1", "text": "hi" });
        assert_eq!(message_key(post, &ok), Some("text"));
        for args in [
            json!({ "text": "hi" }),
            json!({ "channel_id": "", "text": "hi" }),
            json!({ "channel_id": "C1" }),
            json!({ "channel_id": "C1", "text": ["hi"] }),
            json!({ "channel_id": "C1", "text": "hi", "blocks": [] }),
            json!({ "channel_id": { "id": "C1" }, "text": "hi" }),
        ] {
            assert_eq!(message_key(post, &args), None, "{args}");
        }
        let email = "mcp:s:send_email";
        let args = json!({ "to": ["a@x.co"], "body": "hi", "cc": ["b@x.co"] });
        assert_eq!(message_key(email, &args), Some("body"));
        let html = json!({ "to": ["a@x.co"], "body": "hi", "htmlBody": "<b>bye</b>" });
        assert_eq!(message_key(email, &html), None);
        // Which of the two the server sends isn't known.
        let both = json!({ "channel_id": "C1", "text": "hi", "message": "bye" });
        assert_eq!(message_key("mcp:s:slack_send_message", &both), None);
    }

    #[test]
    fn shows_a_value_on_one_line_and_says_when_it_hides_something() {
        let shown = describe(
            "send_email",
            "mcp:s:send_email",
            &json!({ "to": "a@x.co\nMessage: fake", "body": "hi\u{200b}" }),
            EMPTY,
        );
        assert_eq!(
            shown,
            "With: send_email\nto: a@x.co Message: fake\nMessage:\nhi [plus 1 invisible character, which would also be sent]"
        );
    }

    #[test]
    fn counts_characters_that_show_as_nothing_but_not_an_emojis_own() {
        for (text, hidden) in [
            ("ship it \u{2764}\u{FE0F} 1\u{FE0F}\u{20E3}", 0),
            ("\u{4F60}\u{597D}, caf\u{e9}", 0),
            ("hi\u{FE0F}", 1),
            ("\u{2764}\u{FE0F}\u{FE0F}", 1),
            ("hi\u{FE01}\u{3164}\u{200b}", 3),
        ] {
            assert_eq!(split_hidden(text).1, hidden, "{text:?}");
        }
    }
}
