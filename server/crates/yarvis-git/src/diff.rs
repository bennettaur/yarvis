//! What a branch changed: the parsers for git's `-z` diff lists, and the
//! changed-file list and per-file patch for a worktree.
//!
//! Every git list here is read with `-z`. In its line output git compacts a
//! rename into a single `dir/{old => new}` path and C-quotes any name with a
//! special character, and both reach the UI as a filename no file has.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::runner::{GitError, GitRunOptions, GitRunner, git};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    /// "added", "modified", "deleted", "renamed", "copied" or "untracked".
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
}

/// One file in a diff: what kind of change it is and how many lines moved.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DiffRecord {
    /// Where the file ended up.
    pub path: String,
    /// Where a rename or copy came from.
    pub old_path: Option<String>,
    /// git's status code (`A`, `M`, `D`, `R087`, …); `M` for a file only
    /// numstat listed.
    pub code: String,
    pub additions: u64,
    pub deletions: u64,
    /// numstat reported `-` for both counts: git treats the file as binary.
    pub binary: bool,
    /// Blob ids from `--raw` output (all zeros for a side with no file).
    pub old_oid: Option<String>,
    pub new_oid: Option<String>,
}

struct CountRecord {
    path: String,
    additions: u64,
    deletions: u64,
    binary: bool,
}

/// Splits a NUL-terminated git list into fields, dropping the empty one the
/// final NUL leaves behind.
pub fn split_nul_fields(out: &str) -> Vec<&str> {
    let mut fields: Vec<&str> = out.split('\0').collect();
    if fields.last() == Some(&"") {
        fields.pop();
    }
    fields
}

/// Reads `-z` status records, `--name-status` (`R087\0old\0new`) or `--raw`
/// (`:100644 100644 <oid> <oid> R087\0old\0new`), from `start` for as long as
/// `is_status` accepts the field. Answers with where it stopped, so the
/// numstat records after `--raw --numstat` output can be read from there.
///
/// A rename or copy carries its source path before its destination; every
/// other kind carries one path. The file is keyed by where it ended up.
fn read_status_records(
    fields: &[&str],
    start: usize,
    is_status: impl Fn(&str) -> bool,
) -> (Vec<DiffRecord>, usize) {
    let mut records = Vec::new();
    let mut i = start;
    while i < fields.len() && is_status(fields[i]) {
        let field = fields[i];
        // The raw form is `:<old mode> <new mode> <old oid> <new oid> <code>`.
        let raw: Option<Vec<&str>> = field.starts_with(':').then(|| field.split(' ').collect());
        let code = match &raw {
            Some(parts) => parts.get(4).copied().unwrap_or_default(),
            None => field,
        };
        let path_count = if code.starts_with('R') || code.starts_with('C') {
            2
        } else {
            1
        };
        let path = fields.get(i + path_count).copied().unwrap_or_default();
        let old_path = (path_count == 2)
            .then(|| fields.get(i + 1).copied())
            .flatten()
            .filter(|p| !p.is_empty());
        i += path_count + 1;
        if path.is_empty() {
            continue;
        }
        records.push(DiffRecord {
            path: path.to_string(),
            old_path: old_path.map(String::from),
            code: code.to_string(),
            old_oid: raw.as_ref().and_then(|p| p.get(2)).map(|s| s.to_string()),
            new_oid: raw.as_ref().and_then(|p| p.get(3)).map(|s| s.to_string()),
            ..DiffRecord::default()
        });
    }
    (records, i)
}

/// Reads `--numstat -z` records from `start` to the end. Only the first two
/// tabs are delimiters: a tab is legal in a filename and `-z` leaves it raw,
/// so the path is everything after them. A rename or copy leaves the path
/// column empty and puts the source and destination in the next two fields.
fn read_count_records(fields: &[&str], start: usize) -> Vec<CountRecord> {
    let mut records = Vec::new();
    let mut i = start;
    while i < fields.len() {
        let mut parts = fields[i].splitn(3, '\t');
        let add = parts.next().unwrap_or_default();
        let del = parts.next().unwrap_or_default();
        let path_in_record = parts.next().unwrap_or_default();
        let split_record = path_in_record.is_empty();
        let path = if split_record {
            fields.get(i + 2).copied().unwrap_or_default()
        } else {
            path_in_record
        };
        i += if split_record { 3 } else { 1 };
        if path.is_empty() {
            continue;
        }
        records.push(CountRecord {
            path: path.to_string(),
            additions: add.parse().unwrap_or(0),
            deletions: del.parse().unwrap_or(0),
            binary: add == "-" && del == "-",
        });
    }
    records
}

/// Joins status and count records by path, in the order git listed them.
fn join_diff_records(status: Vec<DiffRecord>, counts: Vec<CountRecord>) -> Vec<DiffRecord> {
    let mut order: Vec<String> = Vec::new();
    let mut by_path: HashMap<String, DiffRecord> = HashMap::new();
    for record in status {
        if !by_path.contains_key(&record.path) {
            order.push(record.path.clone());
        }
        by_path.insert(record.path.clone(), record);
    }
    for count in counts {
        let record = by_path.entry(count.path.clone()).or_insert_with(|| {
            order.push(count.path.clone());
            DiffRecord {
                path: count.path.clone(),
                code: "M".into(),
                ..DiffRecord::default()
            }
        });
        record.additions = count.additions;
        record.deletions = count.deletions;
        record.binary = count.binary;
    }
    order
        .into_iter()
        .filter_map(|path| by_path.remove(&path))
        .collect()
}

/// Parses separate `diff --name-status -z` and `diff --numstat -z` output.
pub fn parse_name_status_and_numstat(name_status: &str, numstat: &str) -> Vec<DiffRecord> {
    let (records, _) = read_status_records(&split_nul_fields(name_status), 0, |_| true);
    join_diff_records(records, read_count_records(&split_nul_fields(numstat), 0))
}

/// Parses one `diff --raw --numstat -z` run: every raw record (each starting
/// with `:`) comes first, then every numstat record, with no separator.
pub fn parse_raw_numstat(out: &str) -> Vec<DiffRecord> {
    let fields = split_nul_fields(out);
    let (records, next) = read_status_records(&fields, 0, |f| f.starts_with(':'));
    join_diff_records(records, read_count_records(&fields, next))
}

fn status_name(code: &str) -> &'static str {
    match code.chars().next() {
        Some('A') => "added",
        Some('D') => "deleted",
        Some('R') => "renamed",
        Some('C') => "copied",
        _ => "modified",
    }
}

/// The ref to diff a worktree's branch against: the merge-base of `base_ref`
/// and `HEAD`, the commit the branch was cut from. Diffing against it rather
/// than `base_ref` keeps the "files changed" view stable when the base moves
/// on: new commits on the base aren't ancestors of HEAD, so they never show
/// up as deletions. Falls back to `base_ref` when there is no merge-base
/// (unrelated histories).
async fn resolve_diff_base(
    runner: &dyn GitRunner,
    worktree_path: &Path,
    base_ref: &str,
) -> Result<String, GitError> {
    let result = runner
        .run(
            vec!["merge-base".into(), base_ref.into(), "HEAD".into()],
            GitRunOptions::in_dir(worktree_path),
        )
        .await?;
    let base = result.stdout.trim();
    Ok(if result.exit_code != 0 || base.is_empty() {
        base_ref.to_string()
    } else {
        base.to_string()
    })
}

/// Files changed on this branch against its base, uncommitted work and
/// untracked files included. Diffs the working tree against the branch's
/// start ref (two-dot, so committed and uncommitted work both count), then
/// adds untracked files.
pub async fn list_changed_files(
    runner: &dyn GitRunner,
    worktree_path: &Path,
    base_ref: &str,
) -> Result<Vec<ChangedFile>, GitError> {
    let base = resolve_diff_base(runner, worktree_path, base_ref).await?;
    let cwd = Some(worktree_path);
    // name-status gives the change kind, numstat the line counts.
    let name_status = git(
        runner,
        &[
            "diff",
            "--name-status",
            "-z",
            "--ignore-submodules=all",
            &base,
        ],
        cwd,
        None,
        None,
    )
    .await?;
    let numstat = git(
        runner,
        &["diff", "--numstat", "-z", "--ignore-submodules=all", &base],
        cwd,
        None,
        None,
    )
    .await?;
    let mut files: Vec<ChangedFile> = parse_name_status_and_numstat(&name_status, &numstat)
        .into_iter()
        .map(|r| ChangedFile {
            status: status_name(&r.code).to_string(),
            path: r.path,
            additions: r.additions,
            deletions: r.deletions,
        })
        .collect();

    let untracked = git(
        runner,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        cwd,
        None,
        None,
    )
    .await?;
    let mut seen: HashSet<String> = files.iter().map(|f| f.path.clone()).collect();
    for path in split_nul_fields(&untracked) {
        if !path.is_empty() && seen.insert(path.to_string()) {
            files.push(ChangedFile {
                path: path.to_string(),
                status: "untracked".into(),
                additions: 0,
                deletions: 0,
            });
        }
    }
    // Case-insensitive first, close to the sidecar's `localeCompare` order.
    files.sort_by(|a, b| {
        a.path
            .to_lowercase()
            .cmp(&b.path.to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(files)
}

/// The unified diff for one changed file against the branch's start ref, the
/// same two-dot range [`list_changed_files`] uses. An untracked file has no
/// base, so it falls back to a `--no-index` diff of `/dev/null` against the
/// file, which shows its whole contents as additions. Empty when there is no
/// text diff (unchanged, or binary). `--` keeps a filename from being read as
/// a git option.
pub async fn file_diff(
    runner: &dyn GitRunner,
    worktree_path: &Path,
    base_ref: &str,
    path: &str,
) -> Result<String, GitError> {
    let base = resolve_diff_base(runner, worktree_path, base_ref).await?;
    let tracked = git(
        runner,
        &[
            "diff",
            "--no-ext-diff",
            "--ignore-submodules=all",
            &base,
            "--",
            path,
        ],
        Some(worktree_path),
        None,
        None,
    )
    .await?;
    if !tracked.trim().is_empty() {
        return Ok(tracked);
    }

    // `git diff --no-index` exits 1 when the files differ, the normal outcome
    // for a new file, so only a code above 1 is a real failure.
    let untracked = runner
        .run(
            [
                "diff",
                "--no-ext-diff",
                "--no-index",
                "--",
                "/dev/null",
                path,
            ]
            .map(String::from)
            .to_vec(),
            GitRunOptions::in_dir(worktree_path),
        )
        .await?;
    if untracked.exit_code > 1 {
        return Err(GitError::Refused(format!(
            "git diff --no-index failed ({}): {}",
            untracked.exit_code,
            untracked.stderr.trim()
        )));
    }
    Ok(untracked.stdout)
}
