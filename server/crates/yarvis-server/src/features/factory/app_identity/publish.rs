//! Publishing a builder's work as the app: one commit per hand-off, made with
//! GitHub's `createCommitOnBranch`, which GitHub signs as the bot. The repo
//! requires signed commits and an app can't register a signing key, so this
//! is the only way the bot's commits are signed.
//!
//! The session controls its worktree, including the `.git` file saying where
//! its git data lives, so git never discovers the repo from there: every
//! command runs against the main clone's git directory
//! ([`yarvis_git::git_pinned_bytes`]), reads the builder's branch ref from
//! it, and uses plumbing only. What the API can't carry (an executable bit, a
//! symlink, a submodule, a file over the caps, anything under
//! `.github/workflows/`) is refused, and the user pushes that change by hand.

use std::path::{Path, PathBuf};

use sqlx::PgPool;
use uuid::Uuid;
use yarvis_forge::github::{CommitOnBranch, GithubClient, NewPullRequest};
use yarvis_git::{
    GitError, NETWORK_TIMEOUT, default_git_runner, git, git_pinned, git_pinned_bytes,
};

use super::engine_client;
use crate::AppState;
use crate::features::factory::store::{FactoryRun, record_event};

/// The most files one hand-off may change.
pub const MAX_FILES: usize = 300;
/// The largest file one hand-off may add or change. GitHub takes a commit's
/// contents in one GraphQL request, base64-encoded.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// The most content one hand-off may carry, before encoding.
pub const MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024;
/// The most builder commits whose subjects make up the published message.
const MAX_SUBJECTS: usize = 50;
const MAX_HEADLINE_CHARS: usize = 200;

/// The only file mode `createCommitOnBranch` writes.
const REGULAR_FILE: &str = "100644";
const EXECUTABLE_FILE: &str = "100755";
const SYMLINK: &str = "120000";
const GITLINK: &str = "160000";

#[derive(Debug, PartialEq, Eq)]
pub enum PublishError {
    /// The change has something the API can't carry or the engine won't
    /// publish. The words are for the user, who pushes it by hand.
    Refused(String),
    /// The builder's branch has no commits past what is already published.
    NothingNew,
    /// git, GitHub or the app's token failed.
    Failed(String),
}

impl PublishError {
    pub fn message(&self) -> String {
        match self {
            Self::Refused(why) | Self::Failed(why) => why.clone(),
            Self::NothingNew => "the builder's branch has no new commits to publish".into(),
        }
    }
}

fn failed(e: impl std::fmt::Display) -> PublishError {
    PublishError::Failed(e.to_string())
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
struct Target {
    clone: PathBuf,
    owner: String,
    repo: String,
    /// The builder's local branch, and the PR branch on GitHub.
    branch: String,
    base_branch: String,
}

async fn load_target(db: &PgPool, run: &FactoryRun) -> Result<Target, PublishError> {
    let workspace_id = run
        .workspace_id
        .ok_or_else(|| failed("the run has no build workspace"))?;
    let row: Option<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT r.primary_clone_path, r.owner, r.repo, wr.branch, wr.base_branch
         FROM workspace_repos wr JOIN repos r ON r.id = wr.repo_id
         WHERE wr.workspace_id = $1 AND wr.repo_id = $2",
    )
    .bind(workspace_id)
    .bind(run.repo_id)
    .fetch_optional(db)
    .await
    .map_err(failed)?;
    let (clone, owner, repo, branch, base_branch) =
        row.ok_or_else(|| failed("the build workspace has no checkout of the run's repo"))?;
    Ok(Target {
        clone: PathBuf::from(clone),
        owner,
        repo,
        branch,
        base_branch,
    })
}

/// One line of `diff-tree -r -z --raw`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawChange {
    pub src_mode: String,
    pub dst_mode: String,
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
        let [src_mode, dst_mode, _src_sha, dst_sha, status] = parts[..] else {
            return Err(failed(format!("git's diff had an odd line: {meta}")));
        };
        let path = fields
            .next()
            .ok_or_else(|| failed("git's diff ended without a path"))?;
        let path = std::str::from_utf8(path)
            .map_err(|_| PublishError::Refused("a changed file's name isn't UTF-8".into()))?;
        changes.push(RawChange {
            src_mode: src_mode.to_string(),
            dst_mode: dst_mode.to_string(),
            dst_sha: dst_sha.to_string(),
            status: status.chars().next().unwrap_or('?'),
            path: path.to_string(),
        });
    }
    Ok(changes)
}

fn mode_problem(mode: &str, path: &str) -> Option<String> {
    match mode {
        REGULAR_FILE => None,
        EXECUTABLE_FILE => Some(format!("{path} has the executable bit set")),
        SYMLINK => Some(format!("{path} is a symlink")),
        GITLINK => Some(format!("{path} is a submodule")),
        other => Some(format!("{path} has file mode {other}")),
    }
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
        if path.starts_with(".github/workflows/") {
            return Err(PublishError::Refused(format!(
                "it changes {path}, and the factory's GitHub App token can't write workflows"
            )));
        }
        let problem = match change.status {
            'D' if change.src_mode == GITLINK => mode_problem(GITLINK, path),
            'D' => None,
            'A' => mode_problem(&change.dst_mode, path),
            'M' | 'T' => mode_problem(&change.src_mode, path)
                .or_else(|| mode_problem(&change.dst_mode, path)),
            other => Some(format!("{path} has a change git calls \"{other}\"")),
        };
        if let Some(problem) = problem {
            return Err(PublishError::Refused(format!(
                "{problem}, which a commit made through GitHub's API can't carry"
            )));
        }
    }
    Ok(())
}

/// Matches a commit trailer such as `Co-authored-by:` or `Signed-off-by:`.
fn is_trailer(line: &str) -> bool {
    let Some((key, _)) = line.split_once(':') else {
        return false;
    };
    let key = key.trim().to_ascii_lowercase();
    key.ends_with("-by")
        && !key.is_empty()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The published commit's headline and body from the builder's commit
/// subjects, oldest first. Trailers are dropped, so the bot doesn't vouch
/// for names the builder wrote. `fallback` is the headline when no subject
/// is left.
pub fn commit_message(subjects: &[String], fallback: &str) -> (String, String) {
    let clean = |s: &str| -> String {
        s.chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .to_string()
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

/// A Markdown code fence longer than any run of backticks in `text`, so the
/// builder's words show as text on the bot's PR: no mentions, links or
/// formatting.
fn fenced(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}text\n{text}\n{fence}")
}

/// The bot's PR description: the app's words, with the builder's summary
/// fenced and labelled as its own.
pub fn pr_body(run: &FactoryRun, summary: &str) -> String {
    let mut body = format!(
        "Closes #{number}\n\nThe Yarvis factory built this from {owner}/{repo}#{number}. \
         It merges only after the user approves it in Yarvis.\n\n\
         **The builder's summary** (its own words):\n\n{summary}\n",
        number = run.source_number,
        owner = run.repo_owner,
        repo = run.repo_name,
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

async fn rev_parse(clone: &Path, rev: &str) -> Result<String, PublishError> {
    let out = git_pinned(clone, &["rev-parse", "--verify", "--end-of-options", rev])
        .await
        .map_err(failed)?;
    Ok(out.trim().to_string())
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

/// The commit the change goes on: the head the engine last published, or,
/// on the first hand-off, where the builder's branch left the base branch,
/// once GitHub confirms that commit is on the base branch.
async fn parent_of(
    github: &GithubClient,
    target: &Target,
    run: &FactoryRun,
    head: &str,
) -> Result<String, PublishError> {
    if let Some(published) = &run.published_head_sha {
        if !is_ancestor(&target.clone, published, head).await? {
            return Err(PublishError::Refused(
                "the builder's branch doesn't build on the commit the factory last published"
                    .into(),
            ));
        }
        return Ok(published.clone());
    }
    let base_ref = yarvis_git::remote_ref(&target.base_branch);
    let fork = git_pinned(&target.clone, &["merge-base", head, &base_ref])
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

/// The full contents of every added or changed file, after checking the caps
/// against the sizes git reports.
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
    let mut total = 0u64;
    for (line, change) in String::from_utf8_lossy(&checked).lines().zip(&wanted) {
        let size: u64 = line
            .split(' ')
            .nth(2)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| failed(format!("git couldn't read {}", change.path)))?;
        if size > MAX_FILE_BYTES {
            return Err(PublishError::Refused(format!(
                "{} is {size} bytes; the factory publishes files of at most {MAX_FILE_BYTES}",
                change.path
            )));
        }
        total += size;
    }
    if total > MAX_TOTAL_BYTES {
        return Err(PublishError::Refused(format!(
            "it carries {total} bytes; the factory publishes at most {MAX_TOTAL_BYTES} at a time"
        )));
    }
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

/// Splits `cat-file --batch` output: per object a `<sha> <type> <size>` line,
/// then exactly that many bytes, then a newline.
fn parse_batch(out: &[u8], wanted: &[&RawChange]) -> Result<Vec<(String, Vec<u8>)>, PublishError> {
    let mut rest = out;
    let mut files = Vec::with_capacity(wanted.len());
    for change in wanted {
        let newline = rest
            .iter()
            .position(|b| *b == b'\n')
            .ok_or_else(|| failed("git's object output ended early"))?;
        let header = String::from_utf8_lossy(&rest[..newline]).into_owned();
        let parts: Vec<&str> = header.split(' ').collect();
        let (sha, kind, size) = match parts[..] {
            [sha, kind, size] => (sha, kind, size.parse::<usize>().ok()),
            _ => return Err(failed(format!("git couldn't read {}", change.path))),
        };
        let size = size.ok_or_else(|| failed(format!("git couldn't read {}", change.path)))?;
        if sha != change.dst_sha || kind != "blob" {
            return Err(failed(format!(
                "git gave the wrong object for {}",
                change.path
            )));
        }
        let start = newline + 1;
        let end = start + size;
        if rest.len() < end + 1 {
            return Err(failed("git's object output ended early"));
        }
        files.push((change.path.clone(), rest[start..end].to_vec()));
        rest = &rest[end + 1..];
    }
    Ok(files)
}

/// Moves the builder's local branch onto the commit GitHub made, so the next
/// step starts from what's on GitHub. Its tree is the builder's own, so the
/// worktree's files and index already match. Logged when it can't: the next
/// hand-off then fails its ancestry check and asks the user.
async fn follow_published(
    target: &Target,
    run_id: Uuid,
    db: &PgPool,
    built: &str,
    published: &str,
) {
    let synced = async {
        let refspec = format!("refs/heads/{}", target.branch);
        git(
            default_git_runner(),
            &["fetch", "--no-tags", "origin", &refspec],
            Some(&target.clone),
            Some(NETWORK_TIMEOUT),
            None,
        )
        .await?;
        let fetched = git_pinned(&target.clone, &["rev-parse", "--verify", "FETCH_HEAD"]).await?;
        if fetched.trim() != published {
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
        let _ = record_event(db, run_id, "local_sync_failed", Some(&e.to_string())).await;
    }
}

/// Publishes the builder's committed work on its branch as one signed
/// commit on the PR branch, and opens the PR as the bot on the first
/// hand-off. The caller holds no lock: this talks to GitHub. GitHub's
/// `expectedHeadOid` and the guarded write below keep two publishes from
/// both landing.
pub async fn publish_build(
    state: &AppState,
    run: &FactoryRun,
    summary: &str,
) -> Result<Published, PublishError> {
    let db = state.db.pool().map_err(failed)?;
    let target = load_target(db, run).await?;
    let github = engine_client(state, &target.owner, &target.repo)
        .await
        .map_err(PublishError::Failed)?;
    let head = rev_parse(
        &target.clone,
        &format!("refs/heads/{}^{{commit}}", target.branch),
    )
    .await?;
    let parent = parent_of(&github, &target, run, &head).await?;
    if parent == head {
        // A publish whose commit landed but whose PR didn't open is finished
        // here, without a new commit.
        return match (&run.published_head_sha, run.pr_number) {
            (Some(published), None) => {
                let (pr_number, pr_url) = open_pr(&github, &target, run, summary).await?;
                Ok(Published {
                    head: published.clone(),
                    pr_number,
                    pr_url,
                })
            }
            _ => Err(PublishError::NothingNew),
        };
    }
    let raw = git_pinned_bytes(
        &target.clone,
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
        None,
        None,
    )
    .await
    .map_err(failed)?;
    let changes = parse_raw_diff(&raw)?;
    if changes.is_empty() {
        return Err(PublishError::NothingNew);
    }
    check_changes(&changes)?;
    let additions = read_contents(&target.clone, &changes).await?;
    let deletions: Vec<String> = changes
        .iter()
        .filter(|c| c.status == 'D')
        .map(|c| c.path.clone())
        .collect();
    let range = format!("{parent}..{head}");
    let max = format!("--max-count={MAX_SUBJECTS}");
    let log = git_pinned_bytes(
        &target.clone,
        &["log", "--format=%s%x00", "--reverse", &max, &range],
        None,
        None,
    )
    .await
    .map_err(failed)?;
    let subjects: Vec<String> = log
        .split(|b| *b == 0)
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    let (headline, body) = commit_message(&subjects, &run.source_title);

    // The first hand-off creates the PR branch at the fork point.
    let remote = github
        .branch_head(&target.owner, &target.repo, &target.branch)
        .await
        .map_err(failed)?;
    match (&run.published_head_sha, remote.as_deref()) {
        (None, None) => github
            .create_branch(&target.owner, &target.repo, &target.branch, &parent)
            .await
            .map_err(failed)?,
        (None, Some(existing)) if existing != parent => {
            return Err(PublishError::Refused(format!(
                "the branch {} already exists on GitHub with other commits",
                target.branch
            )));
        }
        (Some(_), None) => {
            return Err(PublishError::Refused(format!(
                "the PR branch {} is gone from GitHub",
                target.branch
            )));
        }
        _ => {}
    }
    let published = github
        .create_commit_on_branch(&CommitOnBranch {
            owner: target.owner.clone(),
            repo: target.repo.clone(),
            branch: target.branch.clone(),
            expected_head: parent.clone(),
            headline,
            body,
            additions,
            deletions,
        })
        .await
        .map_err(|e| {
            PublishError::Failed(format!(
                "GitHub refused the commit (if someone pushed to {} meanwhile, that is why): {e}",
                target.branch
            ))
        })?;
    let recorded = sqlx::query(
        "UPDATE factory_runs SET published_head_sha = $2, pr_branch = $3, updated_at = now()
         WHERE id = $1 AND published_head_sha IS NOT DISTINCT FROM $4",
    )
    .bind(run.id)
    .bind(&published)
    .bind(&target.branch)
    .bind(&run.published_head_sha)
    .execute(db)
    .await
    .map_err(failed)?
    .rows_affected();
    if recorded != 1 {
        return Err(failed("another publish for this run landed first"));
    }
    if let Err(e) = record_event(db, run.id, "published", Some(&published)).await {
        tracing::warn!("[factory] couldn't record the publish: {e}");
    }
    follow_published(&target, run.id, db, &head, &published).await;

    let (pr_number, pr_url) = match (run.pr_number, &run.pr_url) {
        (Some(number), Some(url)) => (number, url.clone()),
        _ => open_pr(&github, &target, run, summary).await?,
    };
    Ok(Published {
        head: published,
        pr_number,
        pr_url,
    })
}

/// Opens the run's draft PR as the bot.
async fn open_pr(
    github: &GithubClient,
    target: &Target,
    run: &FactoryRun,
    summary: &str,
) -> Result<(i32, String), PublishError> {
    let created = github
        .create_pull_request(
            &target.owner,
            &target.repo,
            &NewPullRequest {
                title: &run.source_title,
                body: &pr_body(run, summary),
                head: &target.branch,
                base: &target.base_branch,
                draft: true,
            },
        )
        .await
        .map_err(|e| {
            failed(format!(
                "the commit is on GitHub, but opening the PR failed: {e}"
            ))
        })?;
    let number = i32::try_from(created.number)
        .map_err(|_| failed("GitHub gave a PR number out of range"))?;
    Ok((number, created.url))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(status: char, src: &str, dst: &str, path: &str) -> RawChange {
        RawChange {
            src_mode: src.into(),
            dst_mode: dst.into(),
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
    fn the_batch_output_splits_on_the_sizes_git_gives() {
        let a = change('A', "000000", REGULAR_FILE, "a");
        let b = RawChange {
            dst_sha: "c".into(),
            ..change('M', REGULAR_FILE, REGULAR_FILE, "b")
        };
        let out = b"b blob 3\nx\ny\nc blob 0\n\n";
        let files = parse_batch(out, &[&a, &b]).unwrap();
        assert_eq!(files[0], ("a".to_string(), b"x\ny".to_vec()));
        assert_eq!(files[1], ("b".to_string(), Vec::new()));
        assert!(parse_batch(b"b blob 9\nshort\n", &[&a]).is_err());
        assert!(parse_batch(b"z blob 1\nx\n", &[&a]).is_err());
    }

    #[test]
    fn the_builders_summary_is_fenced_past_its_own_backticks() {
        let fenced = fenced("@someone ```break out```");
        assert!(fenced.starts_with("````text\n"));
        assert!(fenced.ends_with("\n````"));
    }
}
