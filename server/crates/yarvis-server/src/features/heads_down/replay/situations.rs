//! The invented situations a replay puts passes in, from `situations.json`, and
//! writing one into its throwaway database.

use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::fakes::Reply;
use super::score::Expect;
use crate::features::agent_tools::risk::ToolRisk;
use crate::features::heads_down::auto_approve::{approval_question, approval_situation};
use crate::features::heads_down::service::{
    AnswerInput, HeadsDownRun, QuestionInput, QuestionKind, StopAtChange, add_message,
    answer_question, ask_question, hash_args, start_run,
};
use crate::features::work_streams::service::{
    CreateStreamInput, LinkToStreamInput, WatchFields, create_stream_with_links,
};
use crate::features::work_streams::types::{
    WorkStreamLinkRef, WorkStreamLinkSource, WorkStreamShip, WorkStreamStatus,
};

const FILE: &str = include_str!("situations.json");

/// The one repo every situation is about. Its id is in `situations.json` too.
const REPO: (&str, &str) = ("acme", "web");
const REPO_ID: Uuid = Uuid::from_u128(0xaaaaaaaa_0000_4000_8000_000000000001);

/// The definition every MCP tool is listed and called with.
pub const TOOL_HASH: &str = "replay";

/// The right thing for a pass to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Act,
    Ask,
    Leave,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct File {
    head_sha: String,
    tools: Vec<McpTool>,
    replies: Vec<Reply>,
    situations: Vec<Value>,
}

/// An MCP tool every pass is offered.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpTool {
    pub id: String,
    pub description: String,
    /// The user's rating. A pass calls the `read` ones without asking.
    pub risk: ToolRisk,
    pub input: Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Situation {
    pub id: String,
    pub title: String,
    pub kind: Kind,
    #[serde(default)]
    pub off_hours: bool,
    #[serde(default)]
    pub guidance: Option<String>,
    #[serde(default)]
    focus: Option<String>,
    #[serde(default)]
    messages: Vec<String>,
    /// The MCP tools the user allowed in heads-down mode, by their own names.
    #[serde(default)]
    allowed: Vec<String>,
    #[serde(default)]
    workspaces: Vec<Workspace>,
    #[serde(default)]
    pub prs: Vec<Pr>,
    #[serde(default)]
    streams: Vec<Stream>,
    #[serde(default)]
    earlier: Vec<Earlier>,
    #[serde(default)]
    replies: Vec<Reply>,
    pub expect: Expect,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Workspace {
    id: Uuid,
    name: String,
    /// The numbers of the PRs on its branches.
    prs: Vec<i64>,
    activity: Value,
    status: Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pr {
    pub number: i64,
    title: String,
    #[serde(default)]
    body: String,
    files: Vec<String>,
    #[serde(default = "green")]
    checks: String,
    #[serde(default = "approved")]
    review: String,
    #[serde(default = "main_branch")]
    base: String,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    comments: Vec<Value>,
    #[serde(default)]
    pub merged: bool,
    #[serde(default)]
    draft: bool,
}

fn green() -> String {
    "success".into()
}

fn approved() -> String {
    "APPROVED".into()
}

fn main_branch() -> String {
    "main".into()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stream {
    title: String,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    status: Option<WorkStreamStatus>,
    #[serde(default)]
    next_action: Option<String>,
    #[serde(default)]
    waiting_on: Option<String>,
    #[serde(default)]
    ship: Option<WorkStreamShip>,
    #[serde(default)]
    watch: Option<Watch>,
    links: Vec<Link>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Watch {
    condition: String,
    every_minutes: i32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Link {
    /// A review request counts as sent when the pass starts, so it is always
    /// from today.
    #[serde(rename = "ref")]
    link_ref: WorkStreamLinkRef,
    /// The user, in chat, unless it says otherwise.
    #[serde(default)]
    by: Option<WorkStreamLinkSource>,
}

/// A question or an approval from before this pass, still open unless it has a
/// choice or an answer.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Earlier {
    stream: String,
    #[serde(default)]
    question: Option<String>,
    #[serde(default)]
    situation: Option<String>,
    #[serde(default)]
    options: Vec<String>,
    /// The registry id of the tool, when it was an approval.
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    args: Option<Value>,
    #[serde(default)]
    choice: Option<String>,
    #[serde(default)]
    answer: Option<String>,
}

/// The situations with what they share.
pub struct Set {
    pub head_sha: String,
    pub tools: Vec<McpTool>,
    pub situations: Vec<Situation>,
    /// A hash of each situation and what it shares, so a comparison can tell
    /// when one was changed between two runs.
    pub versions: Vec<String>,
    replies: Vec<Reply>,
}

pub fn load() -> Result<Set, String> {
    let error = |e: serde_json::Error| format!("situations.json: {e}");
    let shared: Value = serde_json::from_str(FILE).map_err(error)?;
    let versions = shared["situations"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| hash_args(&json!([s, shared["tools"], shared["replies"]])))
        .collect();
    let file: File = serde_json::from_value(shared).map_err(error)?;
    let situations = file
        .situations
        .into_iter()
        .map(|raw| {
            let id = raw["id"].as_str().unwrap_or("?").to_string();
            serde_json::from_value(raw).map_err(|e| format!("situation {id}: {e}"))
        })
        .collect::<Result<_, _>>()?;
    Ok(Set {
        head_sha: file.head_sha,
        tools: file.tools,
        situations,
        versions,
        replies: file.replies,
    })
}

impl Set {
    /// Every reply a pass in `situation` can get: its own first, then what its
    /// PRs and workspaces say, then the shared ones.
    pub fn replies_for(&self, situation: &Situation) -> Vec<Reply> {
        let mut replies = situation.replies.clone();
        for pr in &situation.prs {
            let args = json!({ "pullNumber": pr.number });
            replies.push(reply("get_pull_request", args.clone(), self.shown(pr)));
            replies.push(reply(
                "get_pull_request_files",
                args,
                json!({ "files": pr.files }),
            ));
        }
        for w in &situation.workspaces {
            let args = json!({ "workspaceId": w.id });
            let prs: Vec<Value> = situation
                .prs
                .iter()
                .filter(|pr| w.prs.contains(&pr.number))
                .map(|pr| self.shown(pr))
                .collect();
            let status = json!({
                "workspaceId": w.id, "name": w.name, "status": w.status, "prs": prs,
            });
            replies.push(reply("get_workspace_status", args.clone(), status));
            replies.push(reply(
                "get_workspace_pr_detail",
                args.clone(),
                json!({ "prs": prs }),
            ));
            replies.push(reply("get_workspace_activity", args, w.activity.clone()));
        }
        let listed: Vec<Value> = situation
            .workspaces
            .iter()
            .map(|w| json!({ "id": w.id, "name": w.name, "status": "active" }))
            .collect();
        replies.push(reply(
            "list_workspaces",
            json!({}),
            json!({ "workspaces": listed }),
        ));
        replies.extend(self.replies.iter().cloned());
        replies
    }

    /// A PR as the tools that read one show it.
    fn shown(&self, pr: &Pr) -> Value {
        json!({
            "repo": format!("{}/{}", REPO.0, REPO.1),
            "number": pr.number,
            "url": format!("https://github.com/{}/{}/pull/{}", REPO.0, REPO.1, pr.number),
            "title": pr.title,
            "body": pr.body,
            "state": if pr.merged { "MERGED" } else { "OPEN" },
            "draft": pr.draft,
            "base": pr.base,
            "branch": pr.branch,
            "headSha": self.head_sha,
            "mergeable": !pr.merged,
            "checks": pr.checks,
            "reviewDecision": pr.review,
            "unresolvedThreads": 0,
            "changedFiles": pr.files,
            "comments": pr.comments,
        })
    }
}

fn reply(tool: &str, args: Value, result: Value) -> Reply {
    Reply {
        tool: tool.into(),
        args,
        result,
    }
}

/// Writes `situation` into an empty database and starts its run.
pub async fn seed(
    db: &PgPool,
    set: &Set,
    situation: &Situation,
) -> Result<HeadsDownRun, Box<dyn std::error::Error + Send + Sync>> {
    seed_repo(db).await?;
    seed_tools(db, set, situation).await?;
    for workspace in &situation.workspaces {
        seed_workspace(db, workspace, &situation.prs).await?;
    }
    // Before the answers, since a pass is given only those from its own run.
    let run = start_run(db, situation.focus.as_deref(), StopAtChange::Keep).await?;
    let mut streams = Vec::new();
    for stream in &situation.streams {
        streams.push((stream.title.as_str(), seed_stream(db, stream).await?));
    }
    for earlier in &situation.earlier {
        let stream = streams.iter().find(|(title, _)| *title == earlier.stream);
        let (_, id) = stream.ok_or_else(|| format!("no stream is called {}", earlier.stream))?;
        seed_earlier(db, earlier, *id).await?;
    }
    for message in &situation.messages {
        add_message(db, message).await?;
    }
    Ok(run)
}

async fn seed_repo(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO repos (id, name, owner, repo, clone_url, primary_clone_path, default_branch)
         VALUES ($1, $3, $2, $3, 'https://github.com/' || $2 || '/' || $3 || '.git',
                 '/nonexistent/' || $3, 'main')",
    )
    .bind(REPO_ID)
    .bind(REPO.0)
    .bind(REPO.1)
    .execute(db)
    .await?;
    Ok(())
}

async fn seed_tools(db: &PgPool, set: &Set, situation: &Situation) -> sqlx::Result<()> {
    for tool in &set.tools {
        let name = super::fakes::tool_name(&tool.id);
        let allowed =
            tool.risk == ToolRisk::Read || situation.allowed.iter().any(|allowed| allowed == name);
        sqlx::query(
            "INSERT INTO agent_tools
                 (id, source, name, description, input_schema, policy, content_hash,
                  unattended, risk_confirmed)
             VALUES ($1, 'mcp', $2, $3, $4, 'always', $5, $6, $7)",
        )
        .bind(&tool.id)
        .bind(name)
        .bind(&tool.description)
        .bind(&tool.input)
        .bind(TOOL_HASH)
        .bind(allowed)
        .bind(tool.risk)
        .execute(db)
        .await?;
    }
    Ok(())
}

async fn seed_workspace(db: &PgPool, workspace: &Workspace, prs: &[Pr]) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO workspaces (id, name, slug, status, root_path)
         VALUES ($1, $2, $2, 'active', '/nonexistent/' || $2)",
    )
    .bind(workspace.id)
    .bind(&workspace.name)
    .execute(db)
    .await?;
    let workspace_repo: Uuid = sqlx::query_scalar(
        "INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path)
         VALUES ($1, $2, $3, 'main', '/nonexistent/' || $3) RETURNING id",
    )
    .bind(workspace.id)
    .bind(REPO_ID)
    .bind(&workspace.name)
    .fetch_one(db)
    .await?;
    for pr in prs.iter().filter(|pr| workspace.prs.contains(&pr.number)) {
        sqlx::query(
            "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_state, pr_url)
             VALUES ($1, $2::bigint::int, $3, 'https://github.com/' || $4::text || '/pull/' || $2)",
        )
        .bind(workspace_repo)
        .bind(pr.number)
        .bind(if pr.merged { "merged" } else { "open" })
        .bind(format!("{}/{}", REPO.0, REPO.1))
        .execute(db)
        .await?;
    }
    Ok(())
}

async fn seed_stream(db: &PgPool, stream: &Stream) -> sqlx::Result<Uuid> {
    let links = stream
        .links
        .iter()
        .map(|link| {
            let mut link_ref = link.link_ref.clone();
            if let WorkStreamLinkRef::ReviewRequest { sent_at, .. } = &mut link_ref {
                *sent_at = Timestamp::now().to_js_string();
            }
            LinkToStreamInput {
                created_by: link.by.unwrap_or(WorkStreamLinkSource::Chat),
                ..LinkToStreamInput::new(link_ref)
            }
        })
        .collect();
    let input = CreateStreamInput {
        summary: stream.summary.clone(),
        status: stream.status,
        next_action: stream.next_action.clone(),
        waiting_on: stream.waiting_on.clone(),
        ship: stream.ship.clone(),
        watch: stream.watch.as_ref().map(|watch| WatchFields {
            condition: watch.condition.clone(),
            every_minutes: watch.every_minutes,
            expires_at: Timestamp(Utc::now() + Duration::days(1)),
        }),
        ..CreateStreamInput::new(&stream.title)
    };
    Ok(create_stream_with_links(db, input, links).await?.stream.id)
}

async fn seed_earlier(
    db: &PgPool,
    earlier: &Earlier,
    stream: Uuid,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let input = match &earlier.tool {
        Some(tool) => QuestionInput {
            kind: QuestionKind::Approval,
            situation: Some(approval_situation(
                tool,
                earlier.args.as_ref().unwrap_or(&Value::Null),
            )),
            action: Some(tool.clone()),
            tool_args: earlier.args.clone(),
            tool_hash: Some(TOOL_HASH.into()),
            stream_id: Some(stream),
            ..QuestionInput::question(approval_question(tool))
        },
        None => QuestionInput {
            situation: earlier.situation.clone(),
            options: earlier.options.clone(),
            stream_id: Some(stream),
            ..QuestionInput::question(earlier.question.clone().unwrap_or_default())
        },
    };
    let question = ask_question(db, &input).await?;
    if earlier.choice.is_some() || earlier.answer.is_some() {
        let answer = AnswerInput {
            choice: earlier.choice.clone(),
            answer: earlier.answer.clone(),
        };
        answer_question(db, question.id, &answer).await?;
    }
    Ok(())
}
