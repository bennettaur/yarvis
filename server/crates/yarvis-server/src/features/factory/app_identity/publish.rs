//! Publishing a builder's work as the app: one commit per hand-off, made with
//! GitHub's `createCommitOnBranch`, which GitHub signs as the bot. The repo
//! requires signed commits and an app can't register a signing key, so this
//! is the only way the bot's commits are signed.
//!
//! The session controls its worktree, including the `.git` file saying where
//! its git data lives, so git never discovers the repo from there: every
//! command runs against the main clone's git directory
//! ([`yarvis_git::git_pinned_bytes`]), reads the builder's branch ref from
//! it, and uses plumbing only. Sessions in every workspace on the repo can
//! write the clone's shared object store, so every commit, tree and blob the
//! publish reads is hashed again and compared with its id. What the API
//! can't carry (an executable bit, a symlink, a submodule, a file over the
//! caps, anything under `.github/workflows/`) is refused.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use sha1::Digest;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_forge::github::{CommitOnBranch, GithubClient, NewPullRequest};
use yarvis_git::{
    GitError, NETWORK_TIMEOUT, default_git_runner, git, git_pinned, git_pinned_bytes,
    git_pinned_capped, symlink_refusal,
};

use crate::features::workspaces::integrity::{check_before_write, describe_findings};

use super::container_build::{self, ContainerSource};
use super::{app_bot_login, claim_ticket, engine_client, release_ticket};
use crate::AppState;
use crate::factory_lines::BuilderIsolation;
use crate::features::factory::publish_scan::{HeldSecrets, scan, scan_changed};
use crate::features::factory::store::{
    FactoryRun, build_key_sql, get_ticket_run, record_ticket_event,
};

/// The most files one hand-off may change.
pub const MAX_FILES: usize = 300;
/// The largest file one hand-off may add or change. GitHub takes a commit's
/// contents in one GraphQL request, base64-encoded.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// The most content one hand-off may carry, before encoding.
pub const MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024;
/// The most builder commits whose subjects make up the published message.
const MAX_SUBJECTS: usize = 50;
/// The most a listing of the builder's history (its log, its new objects,
/// its changed paths) may be. The builder decides their size, and one past
/// this is far bigger than any change that fits [`MAX_FILES`].
const MAX_LISTING_BYTES: usize = 4 * 1024 * 1024;
const MAX_HEADLINE_CHARS: usize = 200;
/// The longest file name a message to the user shows before cutting it.
const MAX_SHOWN_PATH_CHARS: usize = 200;
/// How long a publish may hold its run. A publish that takes longer loses
/// its claim, and GitHub's `expectedHeadOid` still keeps a second one from
/// landing on top.
const PUBLISH_CLAIM_SECONDS: i32 = 600;

/// The only file mode `createCommitOnBranch` writes.
const REGULAR_FILE: &str = "100644";
const EXECUTABLE_FILE: &str = "100755";
const SYMLINK: &str = "120000";
const GITLINK: &str = "160000";

/// Markers in a commit message that tell GitHub Actions or other CI to skip
/// the commit. Dropped, so a builder can't land a commit no check ran on.
const SKIP_CI_MARKERS: [&str; 5] = [
    "[skip ci]",
    "[ci skip]",
    "[no ci]",
    "[skip actions]",
    "[actions skip]",
];

/// A closing keyword followed by an issue reference, which would close that
/// issue when the squash commit lands on the default branch. The PR body
/// already closes the run's own ticket.
static CLOSING_REFERENCE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(
        r"(?i)\b(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?)\b(\s*:?\s*)(#|gh-|[\w.-]+/[\w.-]+#|https?://)",
    )
    .expect("the closing-keyword pattern compiles")
});

#[derive(Debug, PartialEq, Eq)]
pub enum PublishError {
    /// The change has something the API can't carry or the engine won't
    /// publish. The words can quote file names from the build.
    Refused(String),
    /// The builder's branch has no commits past the fork point.
    NothingNew,
    /// The builder's branch doesn't build on the commit the engine last
    /// published, which it holds: its local branch was never moved there.
    NotOnPublished(String),
    /// The user paused the run, so nothing goes to GitHub until they resume it.
    Paused,
    /// Another report for the run is publishing.
    Busy,
    /// git, GitHub or the app's token failed. The words can quote git's
    /// output.
    Failed(String),
}

impl PublishError {
    pub fn message(&self) -> String {
        match self {
            Self::Refused(why) | Self::Failed(why) => why.clone(),
            Self::NothingNew => "the builder's branch has no new commits to publish".into(),
            Self::Busy => "another report for this run is publishing".into(),
            Self::Paused => "the run is paused".into(),
            Self::NotOnPublished(published) => {
                format!("the builder's branch doesn't build on the published commit {published}")
            }
        }
    }
}

pub(super) fn failed(e: impl std::fmt::Display) -> PublishError {
    PublishError::Failed(e.to_string())
}

/// A file name from the build as a message shows it: control characters
/// escaped and long names cut, so a name can't forge lines of the message.
pub fn shown(path: &str) -> String {
    let mut out: String = path
        .chars()
        .take(MAX_SHOWN_PATH_CHARS)
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect();
    if path.chars().count() > MAX_SHOWN_PATH_CHARS {
        out.push('…');
    }
    out
}

/// What a publish left on GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    /// The commit GitHub made and signed.
    pub head: String,
    pub pr_number: i32,
    pub pr_url: String,
}

/// Where a run's build lives and where it goes.
pub(super) struct Target {
    clone: PathBuf,
    /// The builder's worktree, which the integrity check looks at with the
    /// clone.
    worktree: PathBuf,
    owner: String,
    pub(super) repo: String,
    /// The builder's local branch, and the PR branch on GitHub.
    pub(super) branch: String,
    pub(super) base_branch: String,
    /// The run's quarantine repo, which every read of the build goes to
    /// ([`quarantine_repo`]).
    pub(super) quarantine: PathBuf,
    /// The private ref the PR branch is fetched into.
    fetched_ref: String,
    /// The app's bot account, `<slug>[bot]`, which authors the engine's
    /// commits and PRs.
    bot_login: String,
    /// Set for a run built in a container, whose work is read from there
    /// rather than from the clone and worktree.
    container: Option<ContainerSource>,
}

async fn load_target(db: &PgPool, run: &FactoryRun) -> Result<Target, PublishError> {
    let workspace_id = run
        .ticket
        .workspace_id
        .ok_or_else(|| failed("the run has no build workspace"))?;
    type Row = (String, String, String, String, String, String, String);
    let row: Option<Row> = sqlx::query_as(
        "SELECT r.primary_clone_path, wr.worktree_path, r.owner, r.repo, wr.branch, wr.base_branch,
                r.clone_url
         FROM workspace_repos wr JOIN repos r ON r.id = wr.repo_id
         WHERE wr.workspace_id = $1 AND wr.repo_id = $2",
    )
    .bind(workspace_id)
    .bind(run.ticket.repo_id)
    .fetch_optional(db)
    .await
    .map_err(failed)?;
    let (clone, worktree, owner, repo, branch, base_branch, remote_url) =
        row.ok_or_else(|| failed("the build workspace has no checkout of the run's repo"))?;
    let container = (run.ticket.builder_isolation.as_deref()
        == Some(BuilderIsolation::Container.as_str()))
    .then_some(ContainerSource {
        repo_id: run.ticket.repo_id,
        remote_url,
    });
    Ok(Target {
        clone: PathBuf::from(clone),
        worktree: PathBuf::from(worktree),
        owner,
        repo,
        branch,
        base_branch,
        quarantine: PathBuf::new(),
        fetched_ref: format!("refs/yarvis/factory-published/{}", run.build_key()),
        bot_login: String::new(),
        container,
    })
}

/// One line of `diff-tree -r -z --raw`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawChange {
    pub src_mode: String,
    pub dst_mode: String,
    pub src_sha: String,
    pub dst_sha: String,
    /// `A`, `M`, `D` or `T` (renames and copies are off).
    pub status: char,
    pub path: String,
}

/// Parses `diff-tree -r -z --raw --no-renames`: each change is
/// `:<src mode> <dst mode> <src sha> <dst sha> <status>` then its path, each
/// ending in a NUL.
pub fn parse_raw_diff(out: &[u8]) -> Result<Vec<RawChange>, PublishError> {
    let mut fields = out.split(|b| *b == 0).filter(|f| !f.is_empty());
    let mut changes = Vec::new();
    while let Some(meta) = fields.next() {
        let meta = std::str::from_utf8(meta).map_err(|_| failed("git's diff wasn't text"))?;
        let parts: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let [src_mode, dst_mode, src_sha, dst_sha, status] = parts[..] else {
            return Err(failed(format!(
                "git's diff had an odd line: {}",
                shown(meta)
            )));
        };
        let path = fields
            .next()
            .ok_or_else(|| failed("git's diff ended without a path"))?;
        let path = std::str::from_utf8(path)
            .map_err(|_| PublishError::Refused("a changed file's name isn't UTF-8".into()))?;
        changes.push(RawChange {
            src_mode: src_mode.to_string(),
            dst_mode: dst_mode.to_string(),
            src_sha: src_sha.to_string(),
            dst_sha: dst_sha.to_string(),
            status: status.chars().next().unwrap_or('?'),
            path: path.to_string(),
        });
    }
    Ok(changes)
}

fn mode_problem(mode: &str, path: &str) -> Option<String> {
    let path = shown(path);
    match mode {
        REGULAR_FILE => None,
        EXECUTABLE_FILE => Some(format!("{path} has the executable bit set")),
        SYMLINK => Some(format!("{path} is a symlink")),
        GITLINK => Some(format!("{path} is a submodule")),
        other => Some(format!("{path} has file mode {}", shown(other))),
    }
}

/// Why a file name can't go into a published commit, if it can't: an empty,
/// `.` or `..` segment, a `.git` segment in any case, a backslash, or a
/// control character. git can hold such names; a checkout of them can
/// write outside the worktree or into its git data.
pub fn path_problem(path: &str) -> Option<String> {
    let bad_segment = path.split('/').any(|segment| {
        segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.eq_ignore_ascii_case(".git")
    });
    if bad_segment || path.contains('\\') || path.chars().any(char::is_control) {
        return Some(format!(
            "the file name {} isn't one the factory publishes",
            shown(path)
        ));
    }
    None
}

fn is_workflow(path: &str) -> bool {
    path.to_ascii_lowercase().starts_with(".github/workflows/")
}

/// Refuses a change `createCommitOnBranch` can't carry, before reading any
/// content. It only adds and deletes file contents, always as mode 100644, so
/// it can't set or keep an executable bit, write a symlink or a submodule,
/// and the engine's token can't write workflows.
pub fn check_changes(changes: &[RawChange]) -> Result<(), PublishError> {
    if changes.len() > MAX_FILES {
        return Err(PublishError::Refused(format!(
            "it changes {} files; the factory publishes at most {MAX_FILES} at a time",
            changes.len()
        )));
    }
    for change in changes {
        let path = &change.path;
        if let Some(problem) = path_problem(path) {
            return Err(PublishError::Refused(problem));
        }
        if is_workflow(path) {
            return Err(PublishError::Refused(format!(
                "it changes {}, and the factory's GitHub App token can't write workflows",
                shown(path)
            )));
        }
        let problem = match change.status {
            'D' if change.src_mode == GITLINK => mode_problem(GITLINK, path),
            'D' => None,
            'A' => mode_problem(&change.dst_mode, path),
            'M' | 'T' => mode_problem(&change.src_mode, path)
                .or_else(|| mode_problem(&change.dst_mode, path)),
            other => Some(format!(
                "{} has a change git calls \"{}\"",
                shown(path),
                shown(&other.to_string())
            )),
        };
        if let Some(problem) = problem {
            return Err(PublishError::Refused(format!(
                "{problem}, which a commit made through GitHub's API can't carry"
            )));
        }
    }
    Ok(())
}

/// Matches a line a commit message ends with that says something on the
/// builder's behalf: a trailer such as `Co-authored-by:` or
/// `Signed-off-by:`, or `skip-checks:`, which tells GitHub not to run checks.
fn is_trailer(line: &str) -> bool {
    let Some((key, _)) = line.split_once(':') else {
        return false;
    };
    let key = key.trim().to_ascii_lowercase();
    !key.is_empty()
        && (key.ends_with("-by") || key == "skip-checks")
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `subject` without CI skip markers, and with each closing keyword before
/// an issue reference turned into `refs`, so the reference stays and closes
/// nothing.
fn defuse(subject: &str) -> String {
    let mut out = subject.to_string();
    for marker in SKIP_CI_MARKERS {
        while let Some(at) = out.to_ascii_lowercase().find(marker) {
            out.replace_range(at..at + marker.len(), "");
        }
    }
    CLOSING_REFERENCE.replace_all(&out, "refs$1$2").into_owned()
}

/// The published commit's headline and body from the builder's commit
/// subjects, oldest first. Trailers are dropped, so the bot doesn't vouch
/// for names the builder wrote, and so are CI skip markers and closing
/// keywords ([`defuse`]). `fallback` is the headline when no subject is left.
pub fn commit_message(subjects: &[String], fallback: &str) -> (String, String) {
    let clean = |s: &str| -> String {
        let printable: String = s.chars().filter(|c| !c.is_control()).collect();
        defuse(&printable).trim().to_string()
    };
    let kept: Vec<String> = subjects
        .iter()
        .map(|s| clean(s))
        .filter(|s| !s.is_empty() && !is_trailer(s))
        .take(MAX_SUBJECTS)
        .collect();
    let headline_of = |s: &str| s.chars().take(MAX_HEADLINE_CHARS).collect::<String>();
    match kept.split_first() {
        None => (headline_of(&clean(fallback)), String::new()),
        Some((first, rest)) => (
            headline_of(first),
            rest.iter()
                .map(|s| format!("- {s}"))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    }
}

/// The bot's PR title: the ticket's title, defused as commit subjects are
/// ([`defuse`]), since GitHub reads the title into the squash commit.
pub fn pr_title(run: &FactoryRun) -> String {
    let printable: String = run
        .build_title()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let title = defuse(&printable)
        .trim()
        .chars()
        .take(MAX_HEADLINE_CHARS)
        .collect::<String>();
    if !title.is_empty() {
        return title;
    }
    match run.source_number {
        Some(number) => format!("Factory build of #{number}"),
        None => "Factory build".into(),
    }
}

/// How a PR names the issue it is for. One of several tickets doesn't close
/// it, since the others' work would still be missing.
fn issue_line(run: &FactoryRun) -> Option<String> {
    let number = run.source_number?;
    Some(if run.is_split() {
        format!("Part of #{number}")
    } else {
        format!("Closes #{number}")
    })
}

/// The squash commit's headline and body when the engine merges PR
/// `number`: the defused title with the PR number, then [`issue_line`],
/// and the defused subjects of the PR's commits. Given
/// explicitly, so GitHub doesn't build the message from text the build wrote.
pub fn merge_message(run: &FactoryRun, number: i64, subjects: &[String]) -> (String, String) {
    let headline = format!("{} (#{number})", pr_title(run));
    let (first, rest) = commit_message(subjects, "");
    let mut body = issue_line(run).unwrap_or_default();
    let listed: Vec<String> = std::iter::once(first)
        .filter(|s| !s.is_empty())
        .map(|s| format!("- {s}"))
        .chain(rest.lines().map(str::to_string).filter(|l| !l.is_empty()))
        .collect();
    if !listed.is_empty() {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&listed.join("\n"));
    }
    (headline, body)
}
/// A Markdown code fence longer than any run of backticks in `text`, so
/// words from the build show as text: no mentions, links or formatting.
pub fn fenced(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}text\n{text}\n{fence}")
}

/// The bot's PR description: the app's words, with the builder's summary
/// fenced and labelled as its own.
pub fn pr_body(run: &FactoryRun, summary: &str) -> String {
    let source = match run.source_number {
        Some(number) => format!(
            "{}\n\nThe Yarvis factory built this from {}/{}#{number}.",
            issue_line(run).unwrap_or_default(),
            run.ticket.repo_owner,
            run.ticket.repo_name
        ),
        None => "The Yarvis factory built this from a description queued in Yarvis.".into(),
    };
    let mut body = format!(
        "{source} It merges only after the user approves it in Yarvis.\n\n\
         **The builder's summary** (its own words):\n\n{summary}\n",
        summary = fenced(summary),
    );
    let criteria = run.criteria();
    if !criteria.is_empty() {
        let list: String = criteria
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{}. {c}\n", i + 1))
            .collect();
        body.push_str(&format!(
            "\n**Acceptance criteria** (written by the planner):\n\n{}\n",
            fenced(list.trim_end())
        ));
    }
    body
}

pub(super) async fn rev_parse(clone: &Path, rev: &str) -> Result<String, PublishError> {
    let out = git_pinned(clone, &["rev-parse", "--verify", "--end-of-options", rev])
        .await
        .map_err(failed)?;
    Ok(out.trim().to_string())
}

/// Whether the clone has commit `sha`.
async fn has_commit(clone: &Path, sha: &str) -> bool {
    git_pinned(clone, &["cat-file", "-e", &format!("{sha}^{{commit}}")])
        .await
        .is_ok()
}

/// Whether `ancestor` is `descendant` or one of its ancestors.
async fn is_ancestor(clone: &Path, ancestor: &str, descendant: &str) -> Result<bool, PublishError> {
    match git_pinned(
        clone,
        &["merge-base", "--is-ancestor", ancestor, descendant],
    )
    .await
    {
        Ok(_) => Ok(true),
        Err(GitError::Failed { code: 1, .. }) => Ok(false),
        Err(e) => Err(failed(e)),
    }
}

/// Fetches the PR branch from GitHub into the run's private ref and returns
/// the commit it points at. A private ref rather than `FETCH_HEAD`, which
/// any other fetch in the clone overwrites.
async fn fetch_pr_branch(target: &Target) -> Result<String, GitError> {
    let refspec = format!("+refs/heads/{}:{}", target.branch, target.fetched_ref);
    git(
        default_git_runner(),
        &["fetch", "--no-tags", "origin", &refspec],
        Some(&target.clone),
        Some(NETWORK_TIMEOUT),
        None,
    )
    .await?;
    let fetched = git_pinned(
        &target.clone,
        &["rev-parse", "--verify", &target.fetched_ref],
    )
    .await?;
    Ok(fetched.trim().to_string())
}

/// How long filling a run's quarantine repo may take. The first fill copies
/// the repo's whole history out of the local clone.
const QUARANTINE_FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8 * 60);

/// The server-owned bare repo a build's publish reads, beside `settings.json`
/// like the PR reviewer's snapshot repos. Every workspace session can write
/// the shared clone's object store, and git doesn't re-hash an object it
/// reads there, so publishing reads nothing from it directly: the builder's
/// branch is fetched in, which makes `index-pack` hash every object again.
/// The repo is in no sandbox grant and no workspace folder, and borrows no
/// objects. Each publish fills it afresh and removes it when done, and the
/// tick sweeps any a crash left ([`sweep_quarantine`]).
pub fn quarantine_repo(state: &AppState, build_key: Uuid) -> PathBuf {
    state
        .settings
        .path()
        .parent()
        .unwrap_or(Path::new("."))
        .join("factory")
        .join("quarantine")
        .join(build_key.to_string())
}

/// Removes the quarantine repo of every ticket that isn't being built, so a
/// publish cut short by a crash, or a ticket that ended mid-publish, leaves
/// nothing behind. A building ticket's repo may be in use by a publish.
pub async fn sweep_quarantine(state: &AppState, db: &PgPool) -> Result<(), String> {
    let root = quarantine_repo(state, Uuid::nil())
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let building: Vec<Uuid> = sqlx::query_scalar(concat!(
        "SELECT ",
        build_key_sql!(),
        " FROM factory_tickets t WHERE t.status IN ('build', 'pr_review')"
    ))
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let keep = entry
            .file_name()
            .to_str()
            .and_then(|name| Uuid::parse_str(name).ok())
            .is_some_and(|id| building.contains(&id));
        if keep {
            continue;
        }
        if let Err(e) = std::fs::remove_dir_all(entry.path()) {
            tracing::warn!(
                "[factory] couldn't remove the quarantine repo {}: {e}",
                entry.path().display()
            );
        }
    }
    Ok(())
}

/// Makes `target.quarantine` afresh and fetches into it, from the shared
/// clone, the builder's branch (`refs/factory/build`), the base branch as
/// the clone last fetched it (`refs/factory/base`) and, when the run has
/// published, the PR branch as just fetched from GitHub
/// (`refs/factory/published`). The transfer goes through `upload-pack`, so a
/// rewritten object fails the fetch rather than arriving; it is never a
/// local clone, which would hardlink the clone's objects unchecked. Returns
/// the builder's head.
async fn fill_quarantine(target: &Target, published: bool) -> Result<String, PublishError> {
    let dir = &target.quarantine;
    fresh_quarantine(dir).await?;
    let clone = target
        .clone
        .to_str()
        .filter(|path| path.starts_with('/'))
        .ok_or_else(|| failed("the clone's path can't be given to git"))?;
    let mut refspecs = vec![
        format!("+refs/heads/{}:refs/factory/build", target.branch),
        format!(
            "+{}:refs/factory/base",
            yarvis_git::remote_ref(&target.base_branch)
        ),
    ];
    if published {
        refspecs.push(format!("+{}:refs/factory/published", target.fetched_ref));
    }
    let mut args = vec![
        "-c",
        "protocol.file.allow=always",
        "fetch",
        "--no-tags",
        "--no-recurse-submodules",
        "--no-write-fetch-head",
        "--",
        clone,
    ];
    args.extend(refspecs.iter().map(String::as_str));
    git_pinned_bytes(dir, &args, None, Some(QUARANTINE_FETCH_TIMEOUT))
        .await
        .map_err(|e| {
            failed(format!(
                "couldn't copy the build into the quarantine repo: {e}"
            ))
        })?;
    rev_parse(dir, "refs/factory/build^{commit}").await
}

/// Makes the quarantine repo at `dir` afresh: empty, bare and with no
/// template.
pub(super) async fn fresh_quarantine(dir: &Path) -> Result<(), PublishError> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(failed(format!("couldn't clear the quarantine repo: {e}"))),
    }
    std::fs::create_dir_all(dir)
        .map_err(|e| failed(format!("couldn't make the quarantine repo: {e}")))?;
    git_pinned(dir, &["init", "--bare", "--quiet", "--template="])
        .await
        .map_err(failed)?;
    Ok(())
}

/// The commit the change goes on: the head the engine last published, or,
/// on the first hand-off, where the builder's branch left the base branch,
/// once GitHub confirms that commit is on the base branch.
async fn parent_of(
    github: &GithubClient,
    target: &Target,
    run: &FactoryRun,
    head: &str,
) -> Result<String, PublishError> {
    if let Some(published) = &run.ticket.published_head_sha {
        // GitHub made that commit; the quarantine repo has it from the PR
        // branch fetched before it was filled.
        if !has_commit(&target.quarantine, published).await {
            return Err(failed(
                "the commit the factory last published isn't on the PR branch GitHub has",
            ));
        }
        if !is_ancestor(&target.quarantine, published, head).await? {
            return Err(PublishError::NotOnPublished(published.clone()));
        }
        return Ok(published.clone());
    }
    let base_ref = "refs/factory/base";
    let fork = git_pinned(&target.quarantine, &["merge-base", head, base_ref])
        .await
        .map_err(failed)?
        .trim()
        .to_string();
    let compared = github
        .commits_since(&target.owner, &target.repo, &fork, &target.base_branch)
        .await
        .map_err(failed)?;
    if !compared.exists || compared.rewritten {
        return Err(PublishError::Refused(format!(
            "the builder's branch doesn't start from {} as GitHub has it",
            target.base_branch
        )));
    }
    Ok(fork)
}

/// The id git gives an object of `kind` holding `content`: SHA-1, or SHA-256
/// for an id of that length.
fn object_id(kind: &str, content: &[u8], like: &str) -> String {
    let header = format!("{kind} {}\0", content.len());
    if like.len() == 64 {
        let mut hasher = sha2::Sha256::new();
        hasher.update(header.as_bytes());
        hasher.update(content);
        crate::features::hex(&hasher.finalize())
    } else {
        let mut hasher = sha1::Sha1::new();
        hasher.update(header.as_bytes());
        hasher.update(content);
        crate::features::hex(&hasher.finalize())
    }
}

/// One object from `cat-file --batch`.
struct BatchObject<'a> {
    sha: &'a str,
    kind: &'a str,
    content: &'a [u8],
}

/// Splits `cat-file --batch` output: per object a `<sha> <type> <size>` line,
/// then exactly that many bytes, then a newline. Each object is hashed again
/// and must match its id, so an object rewritten in the shared store fails
/// here rather than being published.
fn split_batch(out: &[u8]) -> Result<Vec<BatchObject<'_>>, PublishError> {
    let mut rest = out;
    let mut objects = Vec::new();
    while !rest.is_empty() {
        let newline = rest
            .iter()
            .position(|b| *b == b'\n')
            .ok_or_else(|| failed("git's object output ended early"))?;
        let header = std::str::from_utf8(&rest[..newline])
            .map_err(|_| failed("git's object output wasn't text"))?;
        let [sha, kind, size] = header.split(' ').collect::<Vec<_>>()[..] else {
            return Err(failed(format!("git couldn't read {}", shown(header))));
        };
        let size: usize = size
            .parse()
            .map_err(|_| failed(format!("git couldn't read {}", shown(sha))))?;
        let start = newline + 1;
        let end = start + size;
        if rest.len() < end + 1 {
            return Err(failed("git's object output ended early"));
        }
        let content = &rest[start..end];
        if object_id(kind, content, sha) != sha {
            return Err(PublishError::Refused(format!(
                "the object {} in the clone doesn't match its id, so something rewrote it",
                shown(sha)
            )));
        }
        objects.push(BatchObject { sha, kind, content });
        rest = &rest[end + 1..];
    }
    Ok(objects)
}

/// Hashes again every commit and tree the diff read: the commits and trees
/// new in `parent..head`, and `parent` with its root tree. An object in the
/// shared store that another workspace's session rewrote fails the publish.
async fn verify_history(clone: &Path, parent: &str, head: &str) -> Result<(), PublishError> {
    let listed = git_pinned_capped(
        clone,
        &[
            "rev-list",
            "--objects",
            "--no-object-names",
            head,
            "--not",
            parent,
            "--",
        ],
        MAX_LISTING_BYTES,
        None,
    )
    .await
    .map_err(failed)?;
    let listed = String::from_utf8_lossy(&listed);
    let parent_tree = rev_parse(clone, &format!("{parent}^{{tree}}")).await?;
    let mut ids: Vec<String> = listed.lines().map(str::to_string).collect();
    ids.push(parent.to_string());
    ids.push(parent_tree);
    let list: String = ids.iter().map(|id| format!("{id}\n")).collect();
    let checked = git_pinned_bytes(
        clone,
        &["cat-file", "--batch-check=%(objectname) %(objecttype)"],
        Some(list.into_bytes()),
        None,
    )
    .await
    .map_err(failed)?;
    let structure: String = String::from_utf8_lossy(&checked)
        .lines()
        .filter_map(|line| match line.split_once(' ') {
            Some((id, "commit" | "tree")) => Some(format!("{id}\n")),
            _ => None,
        })
        .collect();
    let out = git_pinned_bytes(
        clone,
        &["cat-file", "--batch"],
        Some(structure.into_bytes()),
        None,
    )
    .await
    .map_err(failed)?;
    split_batch(&out).map(|_| ())
}

/// The full contents of every added or changed file. The caps are checked
/// against the sizes git reports before anything is read, and again on what
/// was read.
async fn read_contents(
    clone: &Path,
    changes: &[RawChange],
) -> Result<Vec<(String, Vec<u8>)>, PublishError> {
    let wanted: Vec<&RawChange> = changes.iter().filter(|c| c.status != 'D').collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let list: String = wanted.iter().map(|c| format!("{}\n", c.dst_sha)).collect();
    let checked = git_pinned_bytes(
        clone,
        &["cat-file", "--batch-check"],
        Some(list.clone().into_bytes()),
        None,
    )
    .await
    .map_err(failed)?;
    let sizes: Vec<u64> = String::from_utf8_lossy(&checked)
        .lines()
        .zip(&wanted)
        .map(|(line, change)| {
            line.split(' ')
                .nth(2)
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| failed(format!("git couldn't read {}", shown(&change.path))))
        })
        .collect::<Result<_, _>>()?;
    check_sizes(
        wanted
            .iter()
            .zip(&sizes)
            .map(|(c, s)| (c.path.as_str(), *s)),
    )?;
    let out = git_pinned_bytes(
        clone,
        &["cat-file", "--batch"],
        Some(list.into_bytes()),
        None,
    )
    .await
    .map_err(failed)?;
    parse_batch(&out, &wanted)
}

/// The contents before the change of each modified file, by path, for the
/// secret scan. A file past [`MAX_FILE_BYTES`] before is left out, so every
/// line of its new version is scanned.
async fn read_old_contents(
    clone: &Path,
    changes: &[RawChange],
) -> Result<HashMap<String, Vec<u8>>, PublishError> {
    let modified: Vec<&RawChange> = changes
        .iter()
        .filter(|c| {
            matches!(c.status, 'M' | 'T')
                && [REGULAR_FILE, EXECUTABLE_FILE].contains(&c.src_mode.as_str())
        })
        .collect();
    if modified.is_empty() {
        return Ok(HashMap::new());
    }
    let list: String = modified
        .iter()
        .map(|c| format!("{}\n", c.src_sha))
        .collect();
    let checked = git_pinned_bytes(
        clone,
        &["cat-file", "--batch-check"],
        Some(list.into_bytes()),
        None,
    )
    .await
    .map_err(failed)?;
    let small: Vec<&RawChange> = String::from_utf8_lossy(&checked)
        .lines()
        .zip(&modified)
        .filter(|(line, _)| {
            line.split(' ')
                .nth(2)
                .and_then(|s| s.parse::<u64>().ok())
                .is_some_and(|size| size <= MAX_FILE_BYTES)
        })
        .map(|(_, change)| *change)
        .collect();
    if small.is_empty() {
        return Ok(HashMap::new());
    }
    let list: String = small.iter().map(|c| format!("{}\n", c.src_sha)).collect();
    let out = git_pinned_bytes(
        clone,
        &["cat-file", "--batch"],
        Some(list.into_bytes()),
        None,
    )
    .await
    .map_err(failed)?;
    let objects = split_batch(&out)?;
    if objects.len() != small.len() {
        return Err(failed(
            "git gave a different number of files than asked for",
        ));
    }
    let mut old = HashMap::new();
    for (object, change) in objects.iter().zip(&small) {
        if object.sha != change.src_sha || object.kind != "blob" {
            return Err(failed(format!(
                "git gave the wrong object for {}",
                shown(&change.path)
            )));
        }
        old.insert(change.path.clone(), object.content.to_vec());
    }
    Ok(old)
}

/// Refuses the publish when a commit's files or message carry a credential.
fn check_for_secrets(
    additions: &[(String, Vec<u8>)],
    old: &HashMap<String, Vec<u8>>,
    message: &[(&str, &str)],
    held: &HeldSecrets,
) -> Result<(), PublishError> {
    let finding = additions
        .iter()
        .find_map(|(path, content)| {
            scan_changed(
                &shown(path),
                content,
                old.get(path).map(Vec::as_slice),
                held,
            )
        })
        .or_else(|| {
            message
                .iter()
                .find_map(|(place, text)| scan(place, text.as_bytes(), held))
        });
    match finding {
        Some(finding) => Err(PublishError::Refused(finding.message())),
        None => Ok(()),
    }
}

/// Refuses a file over [`MAX_FILE_BYTES`] or a total over
/// [`MAX_TOTAL_BYTES`].
fn check_sizes<'a>(files: impl Iterator<Item = (&'a str, u64)>) -> Result<(), PublishError> {
    let mut total = 0u64;
    for (path, size) in files {
        if size > MAX_FILE_BYTES {
            return Err(PublishError::Refused(format!(
                "{} is {size} bytes; the factory publishes files of at most {MAX_FILE_BYTES}",
                shown(path)
            )));
        }
        total += size;
    }
    if total > MAX_TOTAL_BYTES {
        return Err(PublishError::Refused(format!(
            "it carries {total} bytes; the factory publishes at most {MAX_TOTAL_BYTES} at a time"
        )));
    }
    Ok(())
}

/// The blobs `cat-file --batch` gave for `wanted`, in order, each hashed
/// again against the id the diff named, with the caps checked again on what
/// was read: the store can change between the size check and the read.
fn parse_batch(out: &[u8], wanted: &[&RawChange]) -> Result<Vec<(String, Vec<u8>)>, PublishError> {
    let objects = split_batch(out)?;
    if objects.len() != wanted.len() {
        return Err(failed(
            "git gave a different number of files than asked for",
        ));
    }
    let mut files = Vec::with_capacity(wanted.len());
    for (object, change) in objects.iter().zip(wanted) {
        if object.sha != change.dst_sha || object.kind != "blob" {
            return Err(failed(format!(
                "git gave the wrong object for {}",
                shown(&change.path)
            )));
        }
        files.push((change.path.clone(), object.content.to_vec()));
    }
    check_sizes(
        files
            .iter()
            .map(|(path, content)| (path.as_str(), content.len() as u64)),
    )?;
    Ok(files)
}

/// Moves the builder's local branch onto the commit GitHub made, so the next
/// step starts from what's on GitHub. Its tree is the builder's own, so the
/// worktree's files and index already match. Logged when it can't: the next
/// hand-off then fails its ancestry check and asks the user.
async fn follow_published(
    target: &Target,
    run: &FactoryRun,
    db: &PgPool,
    built: &str,
    published: &str,
) {
    let synced = async {
        let fetched = fetch_pr_branch(target).await?;
        if fetched != published {
            return Err(GitError::Refused(
                "the fetched branch isn't the published commit".into(),
            ));
        }
        let local = format!("refs/heads/{}", target.branch);
        git_pinned(&target.clone, &["update-ref", &local, published, built]).await?;
        Ok::<_, GitError>(())
    }
    .await;
    if let Err(e) = synced {
        tracing::warn!("[factory] couldn't move the builder's branch to the published commit: {e}");
        let _ = record_ticket_event(db, run, "local_sync_failed", Some(&e.to_string())).await;
    }
}

/// Whether `remote`, the PR branch's head on GitHub, is a commit an earlier
/// publish made for this change but never recorded: its only parent is
/// `parent`, its tree is the builder's head tree, and it is the app's own,
/// authored by its bot and signed by GitHub, as a commit the engine makes
/// through the API is. A matching tree pushed by anyone else isn't adopted,
/// since the engine would then vouch for a commit it didn't make.
async fn is_unrecorded_publish(
    github: &GithubClient,
    target: &Target,
    remote: &str,
    parent: &str,
    head: &str,
) -> Result<bool, PublishError> {
    let commit = github
        .git_commit(&target.owner, &target.repo, remote)
        .await
        .map_err(failed)?;
    let head_tree = rev_parse(&target.quarantine, &format!("{head}^{{tree}}")).await?;
    let by_the_bot = commit.author_email.as_deref().is_some_and(|email| {
        email.ends_with(&format!("+{}@users.noreply.github.com", target.bot_login))
    });
    let signed_by_github =
        commit.verified && commit.committer_email.as_deref() == Some("noreply@github.com");
    Ok(commit.parents == [parent.to_string()]
        && commit.tree == head_tree
        && by_the_bot
        && signed_by_github)
}

/// Records `published` as the run's published head, if it still has the
/// head `run` was read with. False when another publish recorded first.
async fn record_published(
    db: &PgPool,
    run: &FactoryRun,
    target: &Target,
    published: &str,
) -> Result<bool, PublishError> {
    let recorded = sqlx::query(
        "UPDATE factory_tickets SET published_head_sha = $2, pr_branch = $3, updated_at = now()
         WHERE id = $1 AND published_head_sha IS NOT DISTINCT FROM $4",
    )
    .bind(run.ticket.id)
    .bind(published)
    .bind(&target.branch)
    .bind(&run.ticket.published_head_sha)
    .execute(db)
    .await
    .map_err(failed)?
    .rows_affected();
    if recorded == 1
        && let Err(e) = record_ticket_event(db, run, "published", Some(published)).await
    {
        tracing::warn!("[factory] couldn't record the publish: {e}");
    }
    Ok(recorded == 1)
}

/// What another publish of the run left, when it recorded a head after
/// `run` was read: that publish's head, and its PR, opened here if it isn't
/// yet.
async fn published_meanwhile(
    db: &PgPool,
    github: &GithubClient,
    target: &Target,
    run: &FactoryRun,
    summary: &str,
) -> Result<Option<Published>, PublishError> {
    let fresh = get_ticket_run(db, run.ticket.id)
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("the run no longer exists"))?;
    match &fresh.ticket.published_head_sha {
        Some(head) if fresh.ticket.published_head_sha != run.ticket.published_head_sha => {
            let (pr_number, pr_url) = ensure_pr(db, github, target, &fresh, summary).await?;
            Ok(Some(Published {
                head: head.clone(),
                pr_number,
                pr_url,
            }))
        }
        _ => Ok(None),
    }
}

/// Publishes the builder's committed work on its branch as one signed
/// commit on the PR branch, and opens the PR as the bot on the first
/// hand-off. Holds the run's claim throughout, so a second done report for
/// the run gets [`PublishError::Busy`]. GitHub's `expectedHeadOid` and the
/// guarded write after the commit back that up across a lapsed claim.
pub async fn publish_build(
    state: &AppState,
    run: &FactoryRun,
    summary: &str,
) -> Result<Published, PublishError> {
    let db = state.db.pool().map_err(failed)?;
    let Some(until) = claim_ticket(db, run.ticket.id, "build", PUBLISH_CLAIM_SECONDS)
        .await
        .map_err(failed)?
    else {
        // The claim passes over a paused run.
        let paused = get_ticket_run(db, run.ticket.id)
            .await
            .map_err(failed)?
            .is_some_and(|r| r.paused_at.is_some());
        return Err(if paused {
            PublishError::Paused
        } else {
            PublishError::Busy
        });
    };
    let published = match get_ticket_run(db, run.ticket.id).await {
        Ok(Some(fresh)) => publish_claimed(state, db, &fresh, summary).await,
        Ok(None) => Err(failed("the run no longer exists")),
        Err(e) => Err(failed(e)),
    };
    // Filled afresh by each publish, so nothing is kept between them.
    if let Err(e) = std::fs::remove_dir_all(quarantine_repo(state, run.build_key()))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(
            "[factory] couldn't remove run {}'s quarantine repo: {e}",
            run.id
        );
    }
    release_ticket(db, run.ticket.id, until).await;
    published
}

/// [`publish_build`] once the run is claimed, on the run as read after the
/// claim.
async fn publish_claimed(
    state: &AppState,
    db: &PgPool,
    run: &FactoryRun,
    summary: &str,
) -> Result<Published, PublishError> {
    let mut target = load_target(db, run).await?;
    // Checked before anything goes to GitHub, since every path below can
    // open the PR.
    let held = HeldSecrets::read(state, run)
        .await
        .map_err(PublishError::Failed)?;
    check_for_secrets(
        &[],
        &HashMap::new(),
        &[
            ("the PR title", &pr_title(run)),
            ("the PR body", &pr_body(run, summary)),
        ],
        &held,
    )?;
    target.bot_login = app_bot_login(state, &target.owner, &target.repo)
        .await
        .map_err(PublishError::Failed)?;
    let github = engine_client(state, &target.owner, &target.repo)
        .await
        .map_err(PublishError::Failed)?;
    target.quarantine = quarantine_repo(state, run.build_key());
    let head = match &target.container {
        // A container build never touches the clone.
        Some(source) => container_build::fill_quarantine(state, &target, source, run).await?,
        None => {
            // Every git below reads the clone outside the sandbox, so a clone
            // whose git data holds a link, or the traces a tampering session
            // leaves, stops the publish before the first one.
            if let Some(why) = symlink_refusal(Some(&target.clone)) {
                return Err(failed(why));
            }
            let findings =
                check_before_write(default_git_runner(), &target.clone, &target.worktree).await;
            if !findings.is_empty() {
                return Err(failed(format!(
                    "the build's checkout shows signs of tampering: {}",
                    describe_findings(&findings)
                )));
            }
            // GitHub made the published commit, so the clone has it only once
            // it fetched the PR branch, and the quarantine repo only from there.
            if run.ticket.published_head_sha.is_some() {
                fetch_pr_branch(&target).await.map_err(failed)?;
            }
            fill_quarantine(&target, run.ticket.published_head_sha.is_some()).await?
        }
    };
    let parent = parent_of(&github, &target, run, &head).await?;
    if parent == head {
        // Everything is on GitHub already. A retry after the commit landed
        // but the PR didn't open, or after the PR opened but the step didn't
        // finish, ends here.
        return match &run.ticket.published_head_sha {
            Some(published) => {
                let (pr_number, pr_url) = ensure_pr(db, &github, &target, run, summary).await?;
                Ok(Published {
                    head: published.clone(),
                    pr_number,
                    pr_url,
                })
            }
            None => Err(PublishError::NothingNew),
        };
    }
    let raw = git_pinned_capped(
        &target.quarantine,
        &[
            "diff-tree",
            "-r",
            "-z",
            "--raw",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            &parent,
            &head,
        ],
        MAX_LISTING_BYTES,
        None,
    )
    .await
    .map_err(failed)?;
    let changes = parse_raw_diff(&raw)?;
    if changes.is_empty() {
        return Err(PublishError::NothingNew);
    }
    check_changes(&changes)?;
    verify_history(&target.quarantine, &parent, &head).await?;

    let additions = read_contents(&target.quarantine, &changes).await?;
    let deletions: Vec<String> = changes
        .iter()
        .filter(|c| c.status == 'D')
        .map(|c| c.path.clone())
        .collect();
    let range = format!("{parent}..{head}");
    let max = format!("--max-count={MAX_SUBJECTS}");
    let log = git_pinned_capped(
        &target.quarantine,
        &["log", "--format=%s%x00", "--reverse", &max, &range],
        MAX_LISTING_BYTES,
        None,
    )
    .await
    .map_err(failed)?;
    let subjects: Vec<String> = log
        .split(|b| *b == 0)
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    let (headline, body) = commit_message(&subjects, run.build_title());
    let old = read_old_contents(&target.quarantine, &changes).await?;
    check_for_secrets(
        &additions,
        &old,
        &[
            ("the commit message", &headline),
            ("the commit message", &body),
        ],
        &held,
    )?;

    // The first hand-off creates the PR branch at the fork point. A branch
    // somewhere else is either an earlier publish that wasn't recorded, or
    // someone else's commits.
    let expected = run.ticket.published_head_sha.as_deref().unwrap_or(&parent);
    let remote = github
        .branch_head(&target.owner, &target.repo, &target.branch)
        .await
        .map_err(failed)?;
    match remote.as_deref() {
        None if run.ticket.published_head_sha.is_none() => github
            .create_branch(&target.owner, &target.repo, &target.branch, &parent)
            .await
            .map_err(failed)?,
        None => {
            return Err(PublishError::Refused(format!(
                "the PR branch {} is gone from GitHub",
                shown(&target.branch)
            )));
        }
        Some(remote) if remote != expected => {
            if !is_unrecorded_publish(&github, &target, remote, &parent, &head).await? {
                return Err(PublishError::Refused(format!(
                    "the branch {} on GitHub has commits the factory didn't publish",
                    shown(&target.branch)
                )));
            }
            return finish_publish(state, &github, &target, run, summary, &head, remote).await;
        }
        Some(_) => {}
    }

    let committed = github
        .create_commit_on_branch(&CommitOnBranch {
            owner: target.owner.clone(),
            repo: target.repo.clone(),
            branch: target.branch.clone(),
            expected_head: expected.to_string(),
            headline,
            body,
            additions,
            deletions,
        })
        .await;
    let published = match committed {
        Ok(published) => published,
        Err(e) => {
            if let Some(done) = published_meanwhile(db, &github, &target, run, summary).await? {
                return Ok(done);
            }
            return Err(PublishError::Failed(format!(
                "GitHub refused the commit (if someone pushed to {} meanwhile, that is why): {e}",
                shown(&target.branch)
            )));
        }
    };
    finish_publish(state, &github, &target, run, summary, &head, &published).await
}

/// Records `published`, moves the builder's branch onto it, and opens the PR
/// if the run has none.
async fn finish_publish(
    state: &AppState,
    github: &GithubClient,
    target: &Target,
    run: &FactoryRun,
    summary: &str,
    head: &str,
    published: &str,
) -> Result<Published, PublishError> {
    // The pool publish_claimed got; asking again can't fail.
    let db = state.db.pool().map_err(failed)?;
    if !record_published(db, run, target, published).await? {
        return published_meanwhile(db, github, target, run, summary)
            .await?
            .ok_or_else(|| failed("another publish for this run landed first"));
    }
    match &target.container {
        Some(source) => {
            container_build::follow_published(state, db, target, source, run, head, published).await
        }
        None => follow_published(target, run, db, head, published).await,
    }
    let (pr_number, pr_url) = ensure_pr(db, github, target, run, summary).await?;
    Ok(Published {
        head: published.to_string(),
        pr_number,
        pr_url,
    })
}

/// The run's PR: the one recorded on it, or one opened as the bot now and
/// recorded straight away, so a retry finds it.
async fn ensure_pr(
    db: &PgPool,
    github: &GithubClient,
    target: &Target,
    run: &FactoryRun,
    summary: &str,
) -> Result<(i32, String), PublishError> {
    if let (Some(number), Some(url)) = (run.ticket.pr_number, &run.ticket.pr_url) {
        return Ok((number, url.clone()));
    }
    let (number, url) = open_pr(github, target, run, summary).await?;
    let recorded = sqlx::query(
        "UPDATE factory_tickets SET pr_number = $2, pr_url = $3, updated_at = now()
         WHERE id = $1 AND (pr_number IS NULL OR pr_number = $2)",
    )
    .bind(run.ticket.id)
    .bind(number)
    .bind(&url)
    .execute(db)
    .await
    .map_err(failed)?
    .rows_affected();
    if recorded != 1 {
        return Err(failed(format!(
            "opened PR #{number}, but the run already records a different PR"
        )));
    }
    Ok((number, url))
}

/// Opens the run's draft PR as the bot. When GitHub says one is open from
/// the branch already (422), that one is the run's PR, as long as the app's
/// bot opened it.
async fn open_pr(
    github: &GithubClient,
    target: &Target,
    run: &FactoryRun,
    summary: &str,
) -> Result<(i32, String), PublishError> {
    let opened = github
        .create_pull_request(
            &target.owner,
            &target.repo,
            &NewPullRequest {
                title: &pr_title(run),
                body: &pr_body(run, summary),
                head: &target.branch,
                base: &target.base_branch,
                draft: true,
            },
        )
        .await;
    let created = match opened {
        Ok(created) => created,
        Err(e) if e.github().is_some_and(|g| g.status == 422) => github
            .bot_pull_request_for_head(
                &target.owner,
                &target.repo,
                &target.branch,
                &target.base_branch,
                &target.bot_login,
            )
            .await
            .map_err(failed)?
            .ok_or_else(|| {
                failed(format!(
                    "the commit is on GitHub, but opening the PR failed: {e}"
                ))
            })?,
        Err(e) => {
            return Err(failed(format!(
                "the commit is on GitHub, but opening the PR failed: {e}"
            )));
        }
    };
    let number = i32::try_from(created.number)
        .map_err(|_| failed("GitHub gave a PR number out of range"))?;
    Ok((number, created.url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::types::Json;

    use crate::features::factory::store::{SOURCE_DESCRIPTION, TicketSummary};

    fn titled(title: &str) -> FactoryRun {
        let mut run = FactoryRun::for_tests();
        run.source_title = title.into();
        run.source_number = Some(7);
        run
    }

    fn described(title: &str) -> FactoryRun {
        let mut run = titled(title);
        run.source_kind = SOURCE_DESCRIPTION.into();
        run.source_number = None;
        run.source_url = None;
        run
    }

    #[test]
    fn the_pr_title_closes_nothing_and_skips_no_ci() {
        assert_eq!(
            pr_title(&titled("Fix login, closes #9 [skip ci]")),
            "Fix login, refs #9"
        );
        assert_eq!(pr_title(&titled("  \u{7}  ")), "Factory build of #7");
    }

    #[test]
    fn the_merge_commit_is_the_defused_title_and_closes_only_the_ticket() {
        let subjects = [
            "Add the page [skip ci]".to_string(),
            "Fixes #3 too".to_string(),
        ];
        let (headline, body) = merge_message(&titled("Resolves #4: add a page"), 5, &subjects);
        assert_eq!(headline, "refs #4: add a page (#5)");
        assert_eq!(body, "Closes #7\n\n- Add the page\n- refs #3 too");
    }

    #[test]
    fn a_split_run_s_pr_names_the_issue_and_leaves_it_open() {
        let mut run = titled("Add a page");
        run.ticket.number = Some(2);
        run.tickets = Json(vec![
            TicketSummary::for_tests("r"),
            TicketSummary::for_tests("r"),
        ]);
        let (_, merge_body) = merge_message(&run, 5, &["Add the page".to_string()]);
        assert_eq!(merge_body, "Part of #7\n\n- Add the page");
        assert!(!pr_body(&run, "Added it.").contains("Closes"));
    }

    #[test]
    fn a_description_s_pr_closes_no_issue() {
        let run = described("Add a page");
        let (_, merge_body) = merge_message(&run, 5, &["Add the page".to_string()]);
        assert_eq!(merge_body, "- Add the page");
        let body = pr_body(&run, "Added it.");
        assert!(!body.contains("Closes"), "{body}");
        assert!(
            body.starts_with("The Yarvis factory built this from a description"),
            "{body}"
        );
        assert_eq!(pr_title(&described("  ")), "Factory build");
    }

    fn change(status: char, src: &str, dst: &str, path: &str) -> RawChange {
        RawChange {
            src_mode: src.into(),
            dst_mode: dst.into(),
            src_sha: "a".into(),
            dst_sha: "b".into(),
            status,
            path: path.into(),
        }
    }

    #[test]
    fn the_raw_diff_parses_into_one_change_per_path() {
        let out =
            b":000000 100644 0000 aaaa A\0src/new.rs\0:100644 000000 bbbb 0000 D\0old file.txt\0";
        let changes = parse_raw_diff(out).unwrap();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].status, 'A');
        assert_eq!(changes[0].dst_sha, "aaaa");
        assert_eq!(changes[0].path, "src/new.rs");
        assert_eq!(changes[1].status, 'D');
        assert_eq!(changes[1].path, "old file.txt");
    }

    #[test]
    fn only_plain_file_changes_outside_workflows_are_published() {
        assert!(
            check_changes(&[
                change('A', "000000", REGULAR_FILE, "a.rs"),
                change('M', REGULAR_FILE, REGULAR_FILE, "b.rs"),
                change('D', REGULAR_FILE, "000000", "c.rs"),
                change('D', SYMLINK, "000000", "old-link"),
            ])
            .is_ok()
        );
        let refused = [
            change('M', REGULAR_FILE, EXECUTABLE_FILE, "run.sh"),
            change('M', EXECUTABLE_FILE, EXECUTABLE_FILE, "run.sh"),
            change('A', "000000", EXECUTABLE_FILE, "new.sh"),
            change('A', "000000", SYMLINK, "link"),
            change('T', REGULAR_FILE, SYMLINK, "link"),
            change('A', "000000", GITLINK, "vendor/lib"),
            change('D', GITLINK, "000000", "vendor/lib"),
            change('M', REGULAR_FILE, REGULAR_FILE, ".github/workflows/ci.yml"),
        ];
        for bad in refused {
            assert!(
                matches!(
                    check_changes(std::slice::from_ref(&bad)),
                    Err(PublishError::Refused(_))
                ),
                "{bad:?} was accepted"
            );
        }
        let many: Vec<RawChange> = (0..=MAX_FILES)
            .map(|i| change('A', "000000", REGULAR_FILE, &format!("f{i}")))
            .collect();
        assert!(check_changes(&many).is_err());
    }

    #[test]
    fn the_message_is_the_subjects_without_trailers() {
        let subjects = vec![
            "Add the devices page".to_string(),
            "Co-authored-by: Someone <x@example.com>".to_string(),
            "Fix the test\u{7}".to_string(),
            String::new(),
        ];
        let (headline, body) = commit_message(&subjects, "Ticket title");
        assert_eq!(headline, "Add the devices page");
        assert_eq!(body, "- Fix the test");
        let (headline, body) = commit_message(&["Signed-off-by: x".to_string()], "Ticket title");
        assert_eq!(headline, "Ticket title");
        assert!(body.is_empty());
    }

    #[test]
    fn the_batch_output_splits_on_the_sizes_git_gives_and_each_blob_hashes_to_its_id() {
        let x = object_id("blob", b"x\ny", "");
        let empty = object_id("blob", b"", "");
        assert_eq!(empty, "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        let a = RawChange {
            dst_sha: x.clone(),
            ..change('A', "000000", REGULAR_FILE, "a")
        };
        let b = RawChange {
            dst_sha: empty.clone(),
            ..change('M', REGULAR_FILE, REGULAR_FILE, "b")
        };
        let out = format!("{x} blob 3\nx\ny\n{empty} blob 0\n\n");
        let files = parse_batch(out.as_bytes(), &[&a, &b]).unwrap();
        assert_eq!(files[0], ("a".to_string(), b"x\ny".to_vec()));
        assert_eq!(files[1], ("b".to_string(), Vec::new()));
        assert!(parse_batch(format!("{x} blob 9\nshort\n").as_bytes(), &[&a]).is_err());
        assert!(parse_batch(format!("{empty} blob 0\n\n").as_bytes(), &[&a]).is_err());
    }

    #[test]
    fn a_blob_rewritten_in_the_store_fails_its_hash() {
        let x = object_id("blob", b"original", "");
        let a = RawChange {
            dst_sha: x.clone(),
            ..change('A', "000000", REGULAR_FILE, "a")
        };
        let out = format!("{x} blob 8\ntampered\n");
        assert!(matches!(
            parse_batch(out.as_bytes(), &[&a]),
            Err(PublishError::Refused(_))
        ));
    }

    #[test]
    fn a_sha256_id_is_checked_with_sha256() {
        let like = "0".repeat(64);
        let id = object_id("blob", b"", &like);
        assert_eq!(
            id,
            "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813"
        );
    }

    #[test]
    fn the_caps_are_checked_again_on_what_was_read() {
        let big = vec![b'a'; MAX_FILE_BYTES as usize + 1];
        let id = object_id("blob", &big, "");
        let a = RawChange {
            dst_sha: id.clone(),
            ..change('A', "000000", REGULAR_FILE, "big")
        };
        let mut out = format!("{id} blob {}\n", big.len()).into_bytes();
        out.extend_from_slice(&big);
        out.push(b'\n');
        assert!(matches!(
            parse_batch(&out, &[&a]),
            Err(PublishError::Refused(_))
        ));
    }

    #[test]
    fn file_names_that_could_leave_the_worktree_are_refused() {
        for bad in [
            "",
            "a//b",
            "./a",
            "a/../b",
            ".git/config",
            "src/.GIT/hooks/x",
            "a\\b",
            "a\nb",
            ".GitHub/Workflows/ci.yml",
        ] {
            assert!(
                matches!(
                    check_changes(&[change('A', "000000", REGULAR_FILE, bad)]),
                    Err(PublishError::Refused(_))
                ),
                "{bad:?} was accepted"
            );
        }
        assert!(check_changes(&[change('A', "000000", REGULAR_FILE, ".gitignore")]).is_ok());
        assert!(check_changes(&[change('A', "000000", REGULAR_FILE, "a/.github/x")]).is_ok());
    }

    #[test]
    fn a_shown_name_cant_forge_lines_and_is_cut() {
        assert_eq!(shown("a\nb\u{1b}"), "a\\nb\\u{1b}");
        let long = "x".repeat(MAX_SHOWN_PATH_CHARS + 5);
        assert!(shown(&long).ends_with('…'));
        assert_eq!(shown(&long).chars().count(), MAX_SHOWN_PATH_CHARS + 1);
    }

    #[test]
    fn the_message_drops_ci_skips_and_defuses_closing_keywords() {
        let subjects = vec![
            "Add the page [skip ci]".to_string(),
            "[CI SKIP] tidy".to_string(),
            "skip-checks: true".to_string(),
            "Fixes #12 and closes acme/other#3".to_string(),
            "Resolved: https://github.com/acme/widget/issues/4".to_string(),
            "Fix the fixture loader".to_string(),
        ];
        let (headline, body) = commit_message(&subjects, "Ticket");
        assert_eq!(headline, "Add the page");
        assert_eq!(
            body,
            "- tidy\n- refs #12 and refs acme/other#3\n\
             - refs: https://github.com/acme/widget/issues/4\n- Fix the fixture loader"
        );
    }

    #[test]
    fn the_builders_summary_is_fenced_past_its_own_backticks() {
        let fenced = fenced("@someone ```break out```");
        assert!(fenced.starts_with("````text\n"));
        assert!(fenced.ends_with("\n````"));
    }
}
