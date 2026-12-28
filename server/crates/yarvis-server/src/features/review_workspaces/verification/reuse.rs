//! Showing a check's last result again instead of paying for a new one, when nothing the check
//! read has changed: what the server wrote for it ([`given`]), and what its agents opened and
//! searched in the checkout ([`LookedAt`]). Whatever can't be told counts as changed.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, LazyLock};

use regex::{Captures, Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio::sync::Mutex;
use uuid::Uuid;
use yarvis_agent_cli::stream_json::FileSearch;
use yarvis_db::Timestamp;
use yarvis_git::runner::git;

use super::ReportSection;
use crate::features::agent_runs::service::RunActivity;
use crate::features::review_workspaces::service::{ReadyPr, ReviewResult};
use crate::features::review_workspaces::state::Checkouts;

/// Where a run's meta keeps the hash of what it was given.
pub const GIVEN_KEY: &str = "given";
/// Where a run's meta keeps its [`LookedAt`].
pub const LOOKED_AT_KEY: &str = "lookedAt";
/// Where a run's meta keeps the heads its result was reused at, each a `head` and the time it was
/// first shown there (`at`), the latest last.
pub const HOLDS_KEY: &str = "holdsAt";

/// Part of every run's hash. Bump it when a change to what the server itself does for a check
/// should make every check run again and the hash can't see it: the words of a follow-up, a
/// re-check or the claim ledger's parts, or how answers are checked and put together.
pub const REUSE_VERSION: u32 = 1;

static TICKED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^(\s*(?:[-*+]|\d+[.)])\s+)\[[xX]\]").expect("valid pattern"));

/// A hash of what a run was given: its task, the files in its context folder, and `about`, what
/// else shapes its answer. The head and the server's own fence `nonces` are left out, since they
/// differ each time.
pub fn given(
    context_dir: &Path,
    task: &str,
    head_sha: &str,
    section: ReportSection,
    nonces: &[String],
    about: &Value,
) -> std::io::Result<String> {
    let mut hash = Sha256::new();
    let mut add = |name: &str, text: &str| {
        for part in [name, text] {
            hash.update(part.len().to_le_bytes());
            hash.update(part);
        }
    };
    add("about", &about.to_string());
    add("task", &task.replace(&*context_dir.to_string_lossy(), ""));
    let mut files = Vec::new();
    files_in(context_dir, &mut files)?;
    files.sort();
    for file in files {
        let bytes = std::fs::read(&file)?;
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        for nonce in nonces {
            text = text.replace(nonce, "");
        }
        let name = file.strip_prefix(context_dir).unwrap_or(&file);
        if let Some(rest) = text.strip_prefix(&format!("# Pull request at {head_sha}")) {
            text = rest.to_string();
        }
        // Only these two weigh what the author says was done.
        if name == Path::new("pr.md")
            && !matches!(section, ReportSection::Claims | ReportSection::Risk)
        {
            let untick = |c: &Captures<'_>| format!("{}[ ]", &c[1]);
            text = TICKED.replace_all(&text, untick).into_owned();
        }
        add(&name.to_string_lossy(), &text);
    }
    Ok(crate::features::hex(&hash.finalize()))
}

fn files_in(dir: &Path, files: &mut Vec<std::path::PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            files_in(&entry.path(), files)?;
        } else {
            files.push(entry.path());
        }
    }
    Ok(())
}

/// What a run's agents looked at in the checkout. Paths are the repo's.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookedAt {
    read: BTreeSet<String>,
    /// Asked for, and not there.
    missed: BTreeSet<String>,
    /// Each one's path is its folder, empty for the whole repo.
    searches: BTreeSet<FileSearch>,
}

/// Where a run's agents can read.
pub struct Places<'a> {
    /// The checkout, and any copy of it.
    pub checkouts: Vec<&'a str>,
    /// Folders the server wrote, which [`given`] covers.
    pub given: Vec<&'a str>,
}

enum Place {
    Repo { path: String, exists: bool },
    Given,
    Unknown,
}

fn inside(path: &Path, dir: &Path) -> Option<String> {
    let rest = path.strip_prefix(dir).ok()?;
    Some(rest.to_string_lossy().into_owned())
}

impl Places<'_> {
    fn of(&self, path: &str) -> Place {
        let path = Path::new(path);
        let up = |c| matches!(c, std::path::Component::ParentDir);
        if path.components().any(up) {
            return Place::Unknown;
        }
        // Drops `.` segments and doubled slashes.
        let path: std::path::PathBuf = Path::new(self.checkouts[0])
            .join(path)
            .components()
            .collect();
        let real = path.canonicalize().ok();
        let within = |dir: &str| {
            let real_dir = Path::new(dir).canonicalize().ok()?;
            let named = inside(&path, Path::new(dir)).or_else(|| inside(&path, &real_dir))?;
            // Through a link, or in another case: git knows the file by another name.
            let same = real
                .as_ref()
                .is_none_or(|real| inside(real, &real_dir).as_ref() == Some(&named));
            Some((named, same))
        };
        if self
            .given
            .iter()
            .any(|dir| within(dir).is_some_and(|(_, same)| same))
        {
            return Place::Given;
        }
        match self.checkouts.iter().find_map(|dir| within(dir)) {
            Some((path, true)) => Place::Repo {
                path,
                exists: real.is_some(),
            },
            _ => Place::Unknown,
        }
    }
}

impl LookedAt {
    pub fn of(activity: &RunActivity, places: &Places<'_>) -> Self {
        let mut looked = Self::default();
        for read in &activity.reads {
            match places.of(&read.path) {
                Place::Repo { path, exists } => {
                    let paths = if exists {
                        &mut looked.read
                    } else {
                        &mut looked.missed
                    };
                    paths.insert(path);
                }
                Place::Given => {}
                Place::Unknown => {
                    looked.searches.insert(FileSearch::Unknown);
                }
            }
        }
        for search in &activity.searches {
            let mut search = search.clone();
            if let FileSearch::Grep { path, .. } | FileSearch::Glob { path, .. } = &mut search {
                match places.of(path.as_deref().unwrap_or("")) {
                    Place::Repo { path: folder, .. } => *path = Some(folder),
                    Place::Given => continue,
                    Place::Unknown => search = FileSearch::Unknown,
                }
            }
            looked.searches.insert(search);
        }
        looked
    }

    /// Whether `changes` leave everything it looked at as it was. A file git doesn't track is
    /// for the caller to rule out.
    fn unmoved_by(&self, changes: &[ChangedFile]) -> bool {
        let looked = || self.read.iter().chain(&self.missed);
        let opened = |c: &ChangedFile| looked().any(|p| under(p, &c.path) || under(&c.path, p));
        let ignores = |c: &ChangedFile| {
            [".gitignore", ".ignore", ".rgignore"]
                .contains(&c.path.rsplit('/').next().unwrap_or(""))
        };
        !changes.iter().any(opened)
            && (self.searches.is_empty() || !changes.iter().any(ignores))
            && !self.searches.iter().any(|s| finds_one_of(s, changes))
    }

    /// Whether it may have come across one of `loose`.
    fn met(&self, loose: &[LooseFile]) -> bool {
        let looked = || self.read.iter().chain(&self.missed);
        loose.iter().any(|file| {
            let opened = |p: &String| under(p, &file.path) || under(&file.path, p);
            let found = |search: &FileSearch| {
                let (folder, skips_ignored) = match search {
                    FileSearch::Unknown => return true,
                    // Claude Code documents that its Grep skips what git ignores, unless pointed
                    // at it, and that its Glob doesn't.
                    FileSearch::Grep { path, .. } => (path, true),
                    FileSearch::Glob { path, .. } => (path, false),
                };
                let folder = folder.as_deref().unwrap_or("");
                under(folder, &file.path)
                    || (under(&file.path, folder) && !(skips_ignored && file.ignored))
            };
            looked().any(opened) || self.searches.iter().any(found)
        })
    }
}

/// A file, or a whole folder, in the checkout that isn't there as its commit has it: untracked,
/// ignored or changed.
struct LooseFile {
    path: String,
    ignored: bool,
}

async fn loose_files(ready: &ReadyPr) -> Result<Vec<LooseFile>, String> {
    let args = [
        "--no-optional-locks",
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "--untracked-files=all",
        "--ignored=matching",
        "--ignore-submodules=all",
    ];
    let worktree = Path::new(&ready.pr.worktree_path);
    let status = git(&*ready.runners.local, &args, Some(worktree), None, None)
        .await
        .map_err(|e| e.to_string())?;
    Ok(loose_in(&status))
}

/// Each entry is two letters for its state, a space and its path.
fn loose_in(status: &str) -> Vec<LooseFile> {
    let entries = status.split_terminator('\0');
    entries
        .filter_map(|entry| {
            Some(LooseFile {
                path: entry.get(3..)?.trim_end_matches('/').to_string(),
                ignored: entry.starts_with("!!"),
            })
        })
        .collect()
}

/// Whether `path` is `dir` or in it.
fn under(path: &str, dir: &str) -> bool {
    dir.is_empty()
        || path
            .strip_prefix(dir)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// A file that differs between two commits, with its text at each. `None` when git shows none.
#[derive(Debug)]
struct ChangedFile {
    path: String,
    texts: Option<[String; 2]>,
}

/// Whether `search` would find any of `changes`, before or after. Finding more than the tool did
/// is fine: the check then runs again.
fn finds_one_of(search: &FileSearch, changes: &[ChangedFile]) -> bool {
    let (regex, folder) = match search {
        FileSearch::Unknown => return true,
        FileSearch::Glob { pattern, path } => (glob_regex(pattern), path),
        FileSearch::Grep {
            pattern,
            path,
            ignore_case,
            multiline,
        } => (grep_regex(pattern, *ignore_case, *multiline), path),
    };
    let (Some(regex), Some(folder)) = (regex, folder) else {
        return true;
    };
    let mut in_folder = changes.iter().filter(|c| under(&c.path, folder));
    in_folder.any(|c| match (search, &c.texts) {
        (FileSearch::Glob { .. }, _) => {
            regex.is_match(c.path[folder.len()..].trim_start_matches('/'))
        }
        (_, Some(texts)) => texts.iter().any(|text| regex.is_match(text)),
        (_, None) => true,
    })
}

/// Grep's pattern over a whole file: ripgrep reads line by line, in this same syntax. `None` for
/// one that could then find less.
fn grep_regex(pattern: &str, ignore_case: bool, multiline: bool) -> Option<Regex> {
    static UNSETS_A_FLAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\(\?[a-zA-Z]*-").expect("valid pattern"));
    if pattern.contains(r"\A") || pattern.contains(r"\z") || UNSETS_A_FLAG.is_match(pattern) {
        return None;
    }
    RegexBuilder::new(pattern)
        .multi_line(true)
        .case_insensitive(ignore_case)
        .dot_matches_new_line(multiline)
        .build()
        .ok()
}

/// A glob over paths inside its folder, at any depth. `None` for syntax it doesn't read.
fn glob_regex(glob: &str) -> Option<Regex> {
    if glob.starts_with('/') || glob.contains(['[', '\\', '!']) {
        return None;
    }
    let mut regex = String::from("^(?:.*/)?");
    let mut rest = glob.trim_start_matches("./");
    let mut braces = 0;
    while let Some(c) = rest.chars().next() {
        let (from, to) = match c {
            '*' if rest.starts_with("**/") => ("**/", "(?:.*/)?".into()),
            '*' if rest.starts_with("**") => ("**", ".*".into()),
            '*' => ("*", "[^/]*".into()),
            '?' => ("?", "[^/]".into()),
            '{' => ("{", "(?:".into()),
            '}' => ("}", ")".into()),
            ',' if braces > 0 => (",", "|".into()),
            _ => (
                &rest[..c.len_utf8()],
                regex::escape(c.encode_utf8(&mut [0; 4])),
            ),
        };
        braces += i32::from(c == '{') - i32::from(c == '}');
        regex.push_str(&to);
        rest = &rest[from.len()..];
    }
    regex.push('$');
    Regex::new(&regex).ok()
}

/// Each file's text before and after, from a diff that shows whole files.
fn whole_texts(diff: &str) -> Vec<Option<[String; 2]>> {
    let mut files: Vec<Option<[String; 2]>> = Vec::new();
    let mut in_text = false;
    for line in diff.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            files.push(Some(Default::default()));
            in_text = false;
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if !in_text {
            in_text = line.starts_with("@@");
            if line.starts_with("Binary files ") {
                *file = None;
            }
            continue;
        }
        if let Some([before, after]) = file {
            let text = line.get(1..).unwrap_or("");
            if line.starts_with([' ', '-']) {
                before.push_str(text);
            }
            if line.starts_with([' ', '+']) {
                after.push_str(text);
            }
        }
    }
    files
}

async fn read_git(ready: &ReadyPr, args: &[&str]) -> Result<String, String> {
    let runner = &*ready.runners.local;
    git(runner, args, Some(&ready.clone_path), None, None)
        .await
        .map_err(|e| e.to_string())
}

const DIFF: [&str; 5] = [
    "diff",
    "--no-renames",
    "--no-ext-diff",
    "--no-textconv",
    // Between two commits it only compares the commit each names.
    "--ignore-submodules=none",
];

/// Each file that differs between two commits: git's line on it, with its mode and whole blob id
/// on each side, and its path. Fails when a submodule does, whose files git doesn't have here.
async fn changed_blobs(
    ready: &ReadyPr,
    from: &str,
    to: &str,
) -> Result<Vec<(String, String)>, String> {
    let args = [&DIFF[..], &["--raw", "--no-abbrev", "-z", from, to]].concat();
    blobs_in(&read_git(ready, &args).await?)
}

fn blobs_in(raw: &str) -> Result<Vec<(String, String)>, String> {
    const SUBMODULE: &str = "160000";
    let mut parts = raw.split_terminator('\0');
    let mut files = Vec::new();
    while let (Some(blobs), Some(path)) = (parts.next(), parts.next()) {
        let mut modes = blobs.trim_start_matches(':').split(' ').take(2);
        if modes.any(|mode| mode == SUBMODULE) {
            return Err("a submodule changed".into());
        }
        files.push((blobs.to_string(), path.to_string()));
    }
    Ok(files)
}

/// What differs between two commits, `None` when their files are all the same.
async fn changes_between(
    ready: &ReadyPr,
    from: &str,
    to: &str,
) -> Result<Option<Vec<ChangedFile>>, String> {
    let tree = |sha: &str| format!("{sha}^{{tree}}");
    let trees = [
        read_git(ready, &["rev-parse", "--verify", &tree(from)]).await?,
        read_git(ready, &["rev-parse", "--verify", &tree(to)]).await?,
    ];
    if trees[0] == trees[1] {
        return Ok(None);
    }
    let blobs = changed_blobs(ready, from, to).await?;
    // Every line of each file, so a search can be tried on what stayed too.
    let text = [&DIFF[..], &["--no-color", "-U999999999", from, to]].concat();
    let texts = whole_texts(&read_git(ready, &text).await?);
    if texts.len() != blobs.len() {
        return Err("the diff's files don't match its names".into());
    }
    let files = blobs.into_iter().zip(texts);
    Ok(Some(
        files
            .map(|((_, path), texts)| ChangedFile { path, texts })
            .collect(),
    ))
}

/// A section's last run, when it answered in full and what it was given was kept.
pub struct EarlierRun {
    pub id: Uuid,
    pub head_sha: String,
    pub given: String,
}

type Changes = Option<Arc<Vec<ChangedFile>>>;

/// The PR's earlier results, for a start that may show them again.
pub struct Earlier {
    runs: HashMap<ReportSection, EarlierRun>,
    ready: ReadyPr,
    /// The worktree's count when the PR was read.
    checkouts: u64,
    now: Option<Now>,
    /// By the head they are from.
    changes: Mutex<HashMap<String, Changes>>,
}

struct Now {
    /// The PR's changed files with their blob ids, which also tell apart two versions of a file
    /// whose patch is cut off or missing.
    files: Vec<(String, String)>,
    loose: Vec<LooseFile>,
}

impl Earlier {
    pub async fn new(
        ready: ReadyPr,
        checkouts: u64,
        runs: HashMap<ReportSection, EarlierRun>,
    ) -> Self {
        let now = tokio::try_join!(
            changed_blobs(&ready, &ready.merge_base_sha, &ready.head_sha),
            loose_files(&ready)
        );
        let now = now
            .inspect_err(|e| tracing::warn!("[verification] no result can be kept: {e}"))
            .ok();
        Self {
            runs,
            ready,
            checkouts,
            now: now.map(|(files, loose)| Now { files, loose }),
            changes: Mutex::default(),
        }
    }

    /// The PR's changed files, for [`given`]. `None` when no result can be kept.
    pub fn files(&self) -> Option<&[(String, String)]> {
        self.now.as_ref().map(|now| now.files.as_slice())
    }

    /// For a run that is starting on `given`.
    pub fn keeping(&self, given: String) -> Keeping {
        Keeping {
            given,
            ready: self.ready.clone(),
            checkouts: self.checkouts,
        }
    }

    /// The run whose result still holds for `section` when it is `given` this, now recorded as
    /// holding at the PR's head.
    pub async fn holding(
        &self,
        db: &PgPool,
        section: ReportSection,
        given: &str,
    ) -> ReviewResult<Option<Uuid>> {
        let Some(run) = self.runs.get(&section).filter(|r| r.given == given) else {
            return Ok(None);
        };
        match self.saw_nothing_change(db, run).await {
            Ok(true) => {}
            Ok(false) => return Ok(None),
            Err(e) => {
                tracing::warn!("[verification] running {} again: {e}", section.as_str());
                return Ok(None);
            }
        }
        let head_sha = &self.ready.head_sha;
        sqlx::query(
            "UPDATE agent_runs SET meta = jsonb_set(meta, ARRAY[$1::text], \
             coalesce(meta->$1::text, '[]'::jsonb) || $2::jsonb) \
             WHERE id = $3 \
               AND coalesce(meta->$1::text->-1->>'head', meta->>'headSha') IS DISTINCT FROM $4",
        )
        .bind(HOLDS_KEY)
        .bind(json!([{ "head": head_sha, "at": Timestamp::now().to_js_string() }]))
        .bind(run.id)
        .bind(head_sha)
        .execute(db)
        .await?;
        Ok(Some(run.id))
    }

    async fn saw_nothing_change(&self, db: &PgPool, run: &EarlierRun) -> Result<bool, String> {
        let looked: Option<Value> =
            sqlx::query_scalar("SELECT meta->$1::text FROM agent_runs WHERE id = $2")
                .bind(LOOKED_AT_KEY)
                .bind(run.id)
                .fetch_one(db)
                .await
                .map_err(|e| e.to_string())?;
        let (Some(looked), Some(now)) = (looked, &self.now) else {
            return Ok(false);
        };
        let looked: LookedAt = serde_json::from_value(looked).map_err(|e| e.to_string())?;
        if looked.met(&now.loose) || !self.all_tracked(&run.head_sha, &looked).await? {
            return Ok(false);
        }
        let Some(changes) = self.changes_since(&run.head_sha).await? else {
            return Ok(true);
        };
        // It can run many patterns over many files, so it stays off the async workers.
        tokio::task::spawn_blocking(move || looked.unmoved_by(&changes))
            .await
            .map_err(|e| e.to_string())
    }

    async fn changes_since(&self, from: &str) -> Result<Changes, String> {
        let mut known = self.changes.lock().await;
        if let Some(changes) = known.get(from) {
            return Ok(changes.clone());
        }
        let changes = changes_between(&self.ready, from, &self.ready.head_sha).await?;
        let changes = changes.map(Arc::new);
        known.insert(from.into(), changes.clone());
        Ok(changes)
    }

    /// Whether the commit it ran at has every file it read and every folder it searched. Nothing
    /// says how one git doesn't track has changed.
    async fn all_tracked(&self, head_sha: &str, looked: &LookedAt) -> Result<bool, String> {
        let folders = looked.searches.iter().filter_map(|search| match search {
            FileSearch::Grep { path, .. } | FileSearch::Glob { path, .. } => path.as_ref(),
            FileSearch::Unknown => None,
        });
        // The whole repo is the empty path.
        let paths = looked.read.iter().chain(folders).filter(|p| !p.is_empty());
        let paths: BTreeSet<&str> = paths.map(String::as_str).collect();
        if paths.is_empty() {
            return Ok(true);
        }
        let mut args = vec![
            "--literal-pathspecs",
            "ls-tree",
            "--full-tree",
            // Else a folder is left out when a file in it is asked for too.
            "-t",
            "--name-only",
            "-z",
            head_sha,
            "--",
        ];
        args.extend(&paths);
        let listed = read_git(&self.ready, &args).await?;
        let listed: BTreeSet<&str> = listed.split_terminator('\0').collect();
        Ok(paths.is_subset(&listed))
    }
}

/// What a run that is going needs for its result to be kept once it has one.
pub struct Keeping {
    given: String,
    ready: ReadyPr,
    checkouts: u64,
}

impl Keeping {
    /// The meta that lets the result be shown again. `None` when what the run `looked` at may
    /// not be what its commit has.
    pub async fn meta(self, checkouts: &Checkouts, looked: &LookedAt) -> Option<Value> {
        let loose = loose_files(&self.ready).await;
        let loose = loose
            .inspect_err(|e| tracing::warn!("[verification] a result can't be kept: {e}"))
            .ok()?;
        // Counted after git has looked, so a checkout that began meanwhile counts too.
        let stayed = checkouts.count(&self.ready.pr.worktree_path) == self.checkouts;
        (stayed && !looked.met(&loose))
            .then(|| json!({ GIVEN_KEY: self.given, LOOKED_AT_KEY: looked }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(path: &str, before: &str, after: &str) -> ChangedFile {
        ChangedFile {
            path: path.into(),
            texts: Some([before.into(), after.into()]),
        }
    }

    fn grep(pattern: &str, path: &str) -> FileSearch {
        FileSearch::Grep {
            pattern: pattern.into(),
            path: Some(path.into()),
            ignore_case: false,
            multiline: false,
        }
    }

    fn glob(pattern: &str, path: &str) -> FileSearch {
        FileSearch::Glob {
            pattern: pattern.into(),
            path: Some(path.into()),
        }
    }

    fn searched(search: FileSearch) -> LookedAt {
        LookedAt {
            searches: BTreeSet::from([search]),
            ..LookedAt::default()
        }
    }

    #[test]
    fn a_changed_file_matters_when_it_was_opened_or_looked_for() {
        let changes = [changed("src/a.ts", "x", "y")];
        let read = |path: &str| LookedAt {
            read: BTreeSet::from([path.to_string()]),
            ..LookedAt::default()
        };
        assert!(!read("src/a.ts").unmoved_by(&changes));
        assert!(read("src/a.ts.md").unmoved_by(&changes));
        assert!(read("src/b.ts").unmoved_by(&changes));
        let missed = |path: &str| LookedAt {
            missed: BTreeSet::from([path.to_string()]),
            ..LookedAt::default()
        };
        // It is there now, as a file or as the folder of one.
        assert!(!missed("src/a.ts").unmoved_by(&changes));
        assert!(!missed("src").unmoved_by(&changes));
        assert!(missed("lib/a.ts").unmoved_by(&changes));
    }

    #[test]
    fn a_search_matters_when_it_finds_a_changed_file_before_or_after() {
        let changes = [changed("src/a.ts", "let old = 1;\n", "one\nlet new = 1;\n")];
        let unmoved = |search| searched(search).unmoved_by(&changes);
        for found in ["old", "new", "^let", r"\bone$"] {
            assert!(!unmoved(grep(found, "")), "{found}");
        }
        assert!(unmoved(grep("neither", "")));
        assert!(unmoved(grep("NEW", "")));
        assert!(!unmoved(FileSearch::Grep {
            pattern: "NEW".into(),
            path: Some("".into()),
            ignore_case: true,
            multiline: false,
        }));
        assert!(!unmoved(grep("new", "src")));
        assert!(!unmoved(grep("new", "src/a.ts")));
        assert!(unmoved(grep("new", "sr")));
        // What can't be tried the same way counts as finding it.
        for unsure in [r"\Aneither", "(?-m)neither", "neither("] {
            assert!(!unmoved(grep(unsure, "")), "{unsure}");
        }
        assert!(!unmoved(FileSearch::Unknown));
        let binary = [ChangedFile {
            path: "logo.png".into(),
            texts: None,
        }];
        assert!(!searched(grep("neither", "")).unmoved_by(&binary));
        assert!(searched(grep("neither", "src")).unmoved_by(&binary));
        // It may hide or show any file to a search.
        let ignores = [changed("web/.gitignore", "", "x")];
        assert!(!searched(grep("neither", "")).unmoved_by(&ignores));
        assert!(LookedAt::default().unmoved_by(&ignores));
    }

    #[test]
    fn a_listing_matters_when_its_glob_matches_a_changed_path() {
        let changes = [changed("web/src/a.test.ts", "", "x")];
        let unmoved = |pattern, path| searched(glob(pattern, path)).unmoved_by(&changes);
        for found in [
            "**/*.ts",
            "*.test.ts",
            "web/**",
            "**/*.{js,ts}",
            "web/src/?.test.ts",
        ] {
            assert!(!unmoved(found, ""), "{found}");
        }
        assert!(!unmoved("src/*.ts", "web"));
        for other in ["**/*.tsx", "*.js", "web/*.ts", "**/*.{js,md}"] {
            assert!(unmoved(other, ""), "{other}");
        }
        assert!(unmoved("**/*.ts", "api"));
        for unsure in ["[ab].js", "!*.js", "/api/*.js", "*.{js"] {
            assert!(!unmoved(unsure, ""), "{unsure}");
        }
    }

    #[test]
    fn a_diff_of_whole_files_gives_each_side_back() {
        let diff = "diff --git a/a.ts b/a.ts\nindex 1..2 100644\n--- a/a.ts\n+++ b/a.ts\n\
                    @@ -1,2 +1,2 @@\n same\n-- old\n+++ new\n\\ No newline at end of file\n\
                    diff --git a/b.png b/b.png\nBinary files a/b.png and b/b.png differ\n\
                    diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n";
        let text = |s: &str| s.to_string();
        assert_eq!(
            whole_texts(diff),
            [
                Some([text("same\n- old\n"), text("same\n++ new\n")]),
                None,
                Some(Default::default()),
            ]
        );
    }

    #[test]
    fn keeps_what_was_looked_at_by_the_repos_own_paths() {
        let dir = tempfile::tempdir().unwrap();
        let at = |path: &str| dir.path().join(path).to_string_lossy().into_owned();
        for path in [
            "repo/src/a.ts",
            "copy/src/b.ts",
            "context/index.md",
            "home/key",
        ] {
            std::fs::create_dir_all(dir.path().join(path).parent().unwrap()).unwrap();
            std::fs::write(dir.path().join(path), "x").unwrap();
        }
        std::os::unix::fs::symlink(dir.path().join("home"), dir.path().join("repo/out")).unwrap();
        let (repo, copy, context) = (at("repo"), at("copy"), at("context"));
        let places = Places {
            checkouts: vec![&repo, &copy],
            given: vec![&context],
        };
        let looked = |reads: &[&str], searches: &[FileSearch]| {
            let read = |path: &&str| yarvis_agent_cli::stream_json::FileRead {
                path: path.to_string(),
                offset: None,
                limit: None,
                malformed: false,
                failed: false,
                subagent_id: None,
            };
            let activity = RunActivity {
                reads: reads.iter().map(read).collect(),
                searches: searches.iter().cloned().collect(),
                ..RunActivity::default()
            };
            LookedAt::of(&activity, &places)
        };
        let set = |paths: &[&str]| paths.iter().map(|p| p.to_string()).collect::<BTreeSet<_>>();
        let seen = looked(
            &[
                &at("repo/src/a.ts"),
                &at("copy/src/b.ts"),
                "./src/none.ts",
                &at("context/index.md"),
            ],
            &[
                grep("x", &at("copy/src")),
                grep("y", &context),
                FileSearch::Glob {
                    pattern: "*.ts".into(),
                    path: None,
                },
            ],
        );
        assert_eq!(seen.read, set(&["src/a.ts", "src/b.ts"]));
        assert_eq!(seen.missed, set(&["src/none.ts"]));
        assert_eq!(
            seen.searches,
            BTreeSet::from([grep("x", "src"), glob("*.ts", "")])
        );

        let unknown = BTreeSet::from([FileSearch::Unknown]);
        for path in [&at("repo/out/key"), &at("home/key"), "../home/key"] {
            assert_eq!(looked(&[path], &[]).searches, unknown, "{path}");
            assert_eq!(looked(&[], &[grep("x", path)]).searches, unknown, "{path}");
        }
    }

    #[test]
    fn a_file_git_doesnt_track_matters_where_it_was_looked_for() {
        let loose = loose_in("?? notes/a.txt\0!! build/\0 M src/a.ts\0");
        let met = |search| searched(search).met(&loose);
        let build = || LookedAt {
            read: BTreeSet::from(["build/out.js".to_string()]),
            ..LookedAt::default()
        };
        assert!(build().met(&loose));
        assert!(!build().met(&loose[..1]));
        assert!(met(FileSearch::Unknown));
        assert!(met(grep("x", "")) && met(grep("x", "notes")) && met(grep("x", "src")));
        assert!(!met(grep("x", "lib")));
        // Grep skips an ignored folder it isn't pointed at, and Glob doesn't.
        let ignored = &loose[1..2];
        assert!(!searched(grep("x", "")).met(ignored));
        assert!(searched(grep("x", "build/js")).met(ignored));
        assert!(searched(glob("*", "")).met(ignored));
        assert!(!searched(FileSearch::Unknown).met(&[]));
    }

    #[test]
    fn a_changed_submodule_keeps_no_result() {
        let file = ":100644 100644 aaa bbb M\0src/a.ts\0";
        assert_eq!(
            blobs_in(file).unwrap(),
            [(":100644 100644 aaa bbb M".into(), "src/a.ts".into())]
        );
        for modes in ["160000 160000", "000000 160000", "160000 000000"] {
            assert!(blobs_in(&format!("{file}:{modes} a b M\0lib\0")).is_err());
        }
    }

    #[tokio::test]
    async fn what_a_run_was_given_is_the_same_for_a_new_commit_and_nonce_only() {
        use crate::features::agent_runs::service::spotlight;
        use crate::features::fencing::{keeping_nonces, nonces_made};
        use ReportSection::{Bugs, Claims, Risk};
        let given = async |section, head: &str, body: &str, about: Value| {
            let dir = tempfile::tempdir().unwrap();
            let fenced = async { (spotlight("description", body), nonces_made()) };
            let (body, nonces) = keeping_nonces(fenced).await;
            let story = format!("# Pull request at {head}\n{body}");
            std::fs::create_dir(dir.path().join("groups")).unwrap();
            std::fs::write(dir.path().join("pr.md"), story).unwrap();
            std::fs::write(dir.path().join("groups/1.md"), "a.ts").unwrap();
            let task = format!("REVIEW_CONTEXT={}", dir.path().display());
            super::given(dir.path(), &task, head, section, &nonces, &about).unwrap()
        };
        let (one, two) = ("a".repeat(40), "b".repeat(40));
        let first = given(Bugs, &one, "- [ ] Tested", json!(1)).await;
        assert_eq!(given(Bugs, &two, "- [ ] Tested", json!(1)).await, first);
        assert_ne!(given(Bugs, &two, "- [ ] Tested it", json!(1)).await, first);
        assert_ne!(given(Bugs, &two, "- [ ] Tested", json!(2)).await, first);
        // Text that reads like the server's own is the author's all the same.
        let posing = |nonce: &str| format!("sits between <x-{nonce}> tags {nonce}");
        let posed = given(Bugs, &one, &posing("aaaaaaaaaaaa"), json!(1)).await;
        let other = given(Bugs, &one, &posing("bbbbbbbbbbbb"), json!(1)).await;
        assert_ne!(posed, other);
        let fixed_in = |head: &str| format!("Fixed in {head}");
        assert_ne!(
            given(Bugs, &one, &fixed_in(&one), json!(1)).await,
            given(Bugs, &two, &fixed_in(&two), json!(1)).await
        );
        // A box the author ticked is a claim, which only these two weigh.
        assert_eq!(given(Bugs, &two, "- [x] Tested", json!(1)).await, first);
        for section in [Claims, Risk] {
            assert_ne!(
                given(section, &two, "- [x] Tested", json!(1)).await,
                given(section, &two, "- [ ] Tested", json!(1)).await
            );
        }
    }
}
