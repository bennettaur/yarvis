//! Checks a workspace repo for the changes a hijacked session could make to
//! the clone's git data to get code run outside its sandbox, or to change what
//! other workspaces on the clone merge and push. Ported from
//! `sidecar/src/workspaces/integrity.ts`.
//!
//! The sandbox lets a session write the worktree's index and its own refs
//! (`sandbox_paths`), which is enough to stage a fake submodule whose git
//! directory runs a command on the next `git status`. The server's own git is
//! hardened against that (`hardened_git_env`) and names refs in full
//! (`remote_ref`), which is what actually protects it; the user's terminal and
//! Claude Code's are not, so this looks for the traces and Yarvis refuses to
//! push or merge for the workspace while any are there.
//!
//! It is best-effort detection, not a barrier: a session that keeps running
//! can change things after a check, or clean up before the next one.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use yarvis_git::symlink_scan::scan_git_dir_for_symlinks;
use yarvis_git::{GitError, GitRunOptions, GitRunner, canonical_path};

use super::sandbox_paths::resolve_admin_name;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IntegrityFinding {
    /// What was found, for the user.
    pub problem: String,
    /// The path or ref it was found at.
    #[serde(rename = "where")]
    pub location: String,
}

impl IntegrityFinding {
    pub fn new(problem: impl Into<String>, location: impl Into<String>) -> Self {
        Self {
            problem: problem.into(),
            location: location.into(),
        }
    }
}

/// Enough to name what was found without letting one repo fill the attention
/// item.
const MAX_FINDINGS: usize = 20;

fn display(path: &Path) -> String {
    path.display().to_string()
}

/// The path a gitfile (`gitdir: <path>`) names, resolved against its folder.
fn read_git_file(git_file: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(git_file).ok()?;
    let named = text
        .lines()
        .find_map(|line| line.strip_prefix("gitdir: "))
        .filter(|rest| !rest.is_empty())?;
    let folder = git_file.parent()?;
    Some(canonical_path(&folder.join(named.trim())))
}

/// Runs read-only git commands for the check. A non-zero exit answers `None`,
/// and when the check is strict it is also recorded as a finding, since a
/// check that couldn't look must not read as a clean one before a push or
/// merge. A command that couldn't run at all is an error.
struct Reader<'a> {
    runner: &'a dyn GitRunner,
    strict: bool,
    findings: Vec<IntegrityFinding>,
}

impl Reader<'_> {
    async fn read(
        &mut self,
        args: &[&str],
        cwd: &Path,
        what: &str,
    ) -> Result<Option<String>, GitError> {
        let args = args.iter().map(|s| s.to_string()).collect();
        let result = self.runner.run(args, GitRunOptions::in_dir(cwd)).await?;
        if result.exit_code == 0 {
            return Ok(Some(result.stdout));
        }
        if self.strict {
            self.findings.push(IntegrityFinding::new(
                format!("couldn't check {what}"),
                display(cwd),
            ));
        }
        Ok(None)
    }
}

fn lines(out: Option<String>) -> Vec<String> {
    out.unwrap_or_default()
        .split('\n')
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// The paths `.gitmodules` declares submodules at.
async fn declared_submodules(
    reader: &mut Reader<'_>,
    worktree_path: &Path,
) -> Result<HashSet<String>, GitError> {
    if !worktree_path.join(".gitmodules").exists() {
        return Ok(HashSet::new());
    }
    // `config -f` reads only that file: it follows no includes and runs nothing.
    let out = reader
        .read(
            &[
                "config",
                "-f",
                ".gitmodules",
                "--get-regexp",
                r"^submodule\..*\.path$",
            ],
            worktree_path,
            "the declared submodules",
        )
        .await?;
    Ok(lines(out)
        .into_iter()
        .map(|line| match line.split_once(' ') {
            Some((_, path)) => path.to_string(),
            None => line,
        })
        .collect())
}

/// The gitlinks (submodule entries) staged in the worktree's index.
async fn staged_gitlinks(
    reader: &mut Reader<'_>,
    worktree_path: &Path,
) -> Result<Vec<String>, GitError> {
    let out = reader
        .read(
            &["ls-files", "--stage", "-z"],
            worktree_path,
            "the staged submodules",
        )
        .await?;
    Ok(out
        .unwrap_or_default()
        .split('\0')
        .filter(|entry| entry.starts_with("160000 "))
        .map(|entry| match entry.split_once('\t') {
            Some((_, path)) => path.to_string(),
            None => entry.to_string(),
        })
        .collect())
}

/// Refs that change what a short name means. git resolves `origin/main` by
/// trying `refs/origin/main`, then `refs/tags/origin/main`, then
/// `refs/heads/origin/main`, before the remote-tracking ref, and a bare branch
/// name finds a tag before the branch. Yarvis names refs in full, but the
/// user's own commands don't.
fn shadowing_refs(refs: &[String]) -> Vec<IntegrityFinding> {
    let all: HashSet<&str> = refs.iter().map(String::as_str).collect();
    let mut findings = Vec::new();
    for r in refs {
        if let Some(short) = r.strip_prefix("refs/remotes/") {
            for shadow in [
                format!("refs/{short}"),
                format!("refs/tags/{short}"),
                format!("refs/heads/{short}"),
            ] {
                if all.contains(shadow.as_str()) {
                    findings.push(IntegrityFinding::new(
                        format!("a ref that shadows the remote branch {short}"),
                        shadow,
                    ));
                }
            }
        } else if let Some(short) = r.strip_prefix("refs/heads/") {
            for shadow in [format!("refs/{short}"), format!("refs/tags/{short}")] {
                if all.contains(shadow.as_str()) {
                    findings.push(IntegrityFinding::new(
                        format!("a ref that shadows the branch {short}"),
                        shadow,
                    ));
                }
            }
        }
    }
    findings
}

/// The ref a HEAD file points at, or `None` when it holds a commit (a
/// detached HEAD).
fn head_ref(head_file: &Path) -> Option<String> {
    let text = std::fs::read_to_string(head_file).ok()?;
    let rest = text.strip_prefix("ref: ")?;
    let name: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
    (!name.is_empty()).then_some(name)
}

static REBASE_EXEC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*(x|exec)\s").expect("rebase exec pattern"));

/// Problems in the worktree's own admin directory: a HEAD on a branch another
/// worktree has checked out (git never allows that, so it was written by hand,
/// and a merge there would land on the other workspace's branch), and a
/// stopped rebase whose remaining steps run commands on
/// `git rebase --continue`.
fn admin_dir_findings(git_dir: &Path, admin_dir: &Path) -> Vec<IntegrityFinding> {
    let mut findings = Vec::new();
    if let Some(ours) = head_ref(&admin_dir.join("HEAD")) {
        let mut others = vec![git_dir.join("HEAD")];
        if let Ok(entries) = std::fs::read_dir(git_dir.join("worktrees")) {
            let own = canonical_path(admin_dir);
            for entry in entries.filter_map(Result::ok) {
                let dir = entry.path();
                if canonical_path(&dir) != own {
                    others.push(dir.join("HEAD"));
                }
            }
        }
        if others
            .iter()
            .any(|head| head_ref(head).as_deref() == Some(ours.as_str()))
        {
            findings.push(IntegrityFinding::new(
                format!("the worktree is on {ours}, which another worktree has checked out"),
                display(&admin_dir.join("HEAD")),
            ));
        }
    }
    let todo_file = admin_dir.join("rebase-merge").join("git-rebase-todo");
    if let Ok(todo) = std::fs::read_to_string(&todo_file)
        && REBASE_EXEC.is_match(&todo)
    {
        findings.push(IntegrityFinding::new(
            "a stopped rebase has steps that run commands (if you started it with --exec, finish or abort it)",
            display(&todo_file),
        ));
    }
    findings
}

/// Inspects one workspace repo. `runner` must be hardened (the default runner
/// is), since the point is that what it inspects may have been tampered with.
/// `strict` counts a git command that fails as a finding; use
/// [`check_before_write`] before a push or merge, which also counts a check
/// that errors.
pub async fn check_repo_integrity(
    runner: &dyn GitRunner,
    clone_path: &Path,
    worktree_path: &Path,
    strict: bool,
) -> Result<Vec<IntegrityFinding>, GitError> {
    let mut reader = Reader {
        runner,
        strict,
        findings: Vec::new(),
    };
    // No clone yet (a repo still provisioning) means no git data to tamper with.
    if !clone_path.join(".git").exists() {
        return Ok(reader.findings);
    }
    // First, because the server's runner refuses a clone with any, so the git
    // reads below would only report that they couldn't run.
    reader.findings.extend(
        scan_git_dir_for_symlinks(&clone_path.join(".git"))
            .into_iter()
            .map(|f| IntegrityFinding::new(f.problem, display(&f.path))),
    );
    let git_dir = canonical_path(&clone_path.join(".git"));

    if git_dir.join("commondir").exists() {
        reader.findings.push(IntegrityFinding::new(
            "the clone's git folder points git at another repository (commondir)",
            display(&git_dir.join("commondir")),
        ));
    }

    let refs = lines(
        reader
            .read(
                &["for-each-ref", "--format=%(refname)"],
                clone_path,
                "the refs",
            )
            .await?,
    );
    for r in refs.iter().filter(|r| r.starts_with("refs/replace/")) {
        reader.findings.push(IntegrityFinding::new(
            "a replace ref swaps one commit's content for another",
            r.clone(),
        ));
    }
    reader.findings.extend(shadowing_refs(&refs));

    let admin_dir = resolve_admin_name(clone_path, worktree_path)
        .map(|name| git_dir.join("worktrees").join(name));
    match &admin_dir {
        None => reader.findings.push(IntegrityFinding::new(
            "no worktree registered with the clone points back at this folder",
            display(worktree_path),
        )),
        Some(admin_dir) => {
            let worktree_git = worktree_path.join(".git");
            if worktree_git.is_dir() {
                reader.findings.push(IntegrityFinding::new(
                    "the worktree has a git folder of its own",
                    display(&worktree_git),
                ));
            } else if read_git_file(&worktree_git) != Some(canonical_path(admin_dir)) {
                reader.findings.push(IntegrityFinding::new(
                    "the worktree's .git file points somewhere other than its clone",
                    display(&worktree_git),
                ));
            }
            match std::fs::read_to_string(admin_dir.join("commondir")) {
                Ok(common) => {
                    if canonical_path(&admin_dir.join(common.trim())) != git_dir {
                        reader.findings.push(IntegrityFinding::new(
                            "the worktree's commondir points at another repository",
                            display(&admin_dir.join("commondir")),
                        ));
                    }
                }
                Err(_) => reader.findings.push(IntegrityFinding::new(
                    "the worktree's commondir is missing",
                    display(admin_dir),
                )),
            }
            if admin_dir.join("config.worktree").exists() {
                reader.findings.push(IntegrityFinding::new(
                    "the worktree has its own git config (config.worktree)",
                    display(&admin_dir.join("config.worktree")),
                ));
            }
            reader
                .findings
                .extend(admin_dir_findings(&git_dir, admin_dir));
        }
    }

    let declared = declared_submodules(&mut reader, worktree_path).await?;
    if declared.is_empty() && git_dir.join("modules").exists() {
        reader.findings.push(IntegrityFinding::new(
            "the clone has submodule git folders but the repo declares no submodules",
            display(&git_dir.join("modules")),
        ));
    }
    let mut allowed_module_roots = vec![git_dir.join("modules")];
    if let Some(admin_dir) = &admin_dir {
        allowed_module_roots.push(canonical_path(admin_dir).join("modules"));
    }
    for path in staged_gitlinks(&mut reader, worktree_path).await? {
        if !declared.contains(&path) {
            reader.findings.push(IntegrityFinding::new(
                "a submodule entry that .gitmodules doesn't declare",
                path.clone(),
            ));
        }
        let sub_git = worktree_path.join(&path).join(".git");
        if !sub_git.exists() {
            continue;
        }
        if sub_git.is_dir() {
            reader.findings.push(IntegrityFinding::new(
                "a submodule with a git folder of its own",
                display(&sub_git),
            ));
            continue;
        }
        let inside_allowed = read_git_file(&sub_git).is_some_and(|target| {
            allowed_module_roots
                .iter()
                .any(|root| target.starts_with(root))
        });
        if !inside_allowed {
            reader.findings.push(IntegrityFinding::new(
                "a submodule whose .git points outside the clone's submodule folders",
                display(&sub_git),
            ));
        }
    }

    reader.findings.truncate(MAX_FINDINGS);
    Ok(reader.findings)
}

/// The check to run right before Yarvis pushes or merges for a workspace. It
/// fails closed: a git command that fails, or a check that errors, is a
/// finding, so the push or merge doesn't go ahead on a check that never looked.
pub async fn check_before_write(
    runner: &dyn GitRunner,
    clone_path: &Path,
    worktree_path: &Path,
) -> Vec<IntegrityFinding> {
    match check_repo_integrity(runner, clone_path, worktree_path, true).await {
        Ok(findings) => findings,
        Err(e) => vec![IntegrityFinding::new(
            format!("the integrity check couldn't run ({e})"),
            display(worktree_path),
        )],
    }
}

/// One line per finding, for logs, errors and the attention item.
pub fn describe_findings(findings: &[IntegrityFinding]) -> String {
    findings
        .iter()
        .map(|f| format!("{}: {}", f.problem, f.location))
        .collect::<Vec<_>>()
        .join("; ")
}
