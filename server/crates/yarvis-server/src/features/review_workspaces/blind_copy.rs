//! A pull request's checkout and patches for an agent that has to work out what
//! the code does without being told: no comments, nothing written as prose, no
//! commit messages. [`comments`] blanks the comments, so lines keep their
//! numbers. What it can't blank is copied as it is, and named for the report when
//! the PR changed it.
//!
//! It is there to avoid bias and isn't a security boundary. An author set on it
//! can still hide code from it, and the malicious-code check reads the real files.
//!
//! [`comments`]: super::comments

use std::collections::BTreeSet;
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use regex::Regex;
use tempfile::TempDir;
use yarvis_git::runner::git;

use super::agent_context::{HUNK_HEADER, VERIFICATION_CONTEXT_DIR_PREFIX};
use super::comments::{blank_comments, is_known};
use super::git::{ReviewGitOptions, review_git};
use super::patch_files::{PatchRead, PatchSource, PatchText};
use super::verification::second_opinion::cited_file;
use crate::features::workspaces::files::resolve_in_worktree;

/// Files written for people, change notes among them: a changelog or a README
/// can be the PR's own account of itself.
static PROSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(\.(md|markdown|mdx|mdc|txt|rst|adoc|asciidoc)|(^|/)(readme|changelog|changes|history|news|\.cursorrules))$",
    )
    .expect("valid pattern")
});
/// Folders of change notes, whose files can have any extension.
static IN_NOTES_FOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(^|/)(\.changes|\.changeset|changelog\.d)/").expect("valid pattern")
});
/// Code in languages whose comments can't be blanked here.
static CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\.(sh|bash|zsh|fish|ps1|rb|php|pl|lua|sql|cs|scala|clj|ex|exs|erl|hs|dart|zig|r|jl|groovy|gradle|vue|svelte)$",
    )
    .expect("valid pattern")
});
/// Names a change note goes by, whatever its extension.
static NOTES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(^|/)(readme|changelog|changes|release[-_]?notes)\.[^/]*$")
        .expect("valid pattern")
});
/// Text files a tool reads.
static NOT_PROSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|/)(CMakeLists|[^/]*(requirements|constraints)[^/]*)\.txt$")
        .expect("valid pattern")
});

/// Files that hold values, not code, whose comments say little about what a change does.
static DATA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\.(json[c5l]?|ya?ml|toml|lock|csv|tsv|xml|svg|snap|ini|cfg|conf|properties|plist|strings|xcstrings|ipynb)$",
    )
    .expect("valid pattern")
});
/// What a comment opens with in most languages. A `//` after a colon is an address.
pub(super) static COMMENT_LIKE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|[^:])//|/\*|<!--|(^|\s)(#|--|;;|\*)(\s|$)|(^|\s)#[A-Z]").expect("valid pattern")
});

pub fn is_prose(path: &str) -> bool {
    // A `changes.ts` is code, and leaving it out would hide what it does.
    let is_code = is_known(path) || CODE.is_match(path);
    PROSE.is_match(path) && !NOT_PROSE.is_match(path)
        || (NOTES.is_match(path) || IN_NOTES_FOLDER.is_match(path)) && !is_code
}

/// Whether a changed file may do something, as code can, rather than hold
/// values or text.
pub fn is_code_like(path: &str) -> bool {
    !is_prose(path) && !DATA.is_match(path)
}

/// The folder in what [`copy_files`] makes that holds the copy.
pub const COPY: &str = "checkout";

/// The files git tracks in a checkout.
pub async fn tracked_files(worktree: &Path) -> Result<Vec<String>, String> {
    let runner = review_git(&ReviewGitOptions::default()).local;
    let listed = git(&*runner, &["ls-files", "-z"], Some(worktree), None, None)
        .await
        .map_err(|e| e.to_string())?;
    let paths = listed.split('\0').filter(|p| !p.is_empty());
    Ok(paths.map(str::to_string).collect())
}

/// Copies `files` of the checkout to a new folder in `root`, comments
/// blanked and prose left out. Symlinks are skipped, so nothing in the copy
/// leads out of it, and so are binary files and ones too big for a citation to
/// be looked up in.
pub async fn copy_files(
    worktree: &Path,
    files: Vec<String>,
    root: &Path,
) -> Result<TempDir, String> {
    let (worktree, root) = (worktree.to_path_buf(), root.to_path_buf());
    // Reads and scans the whole repo, so it stays off the async workers. It
    // makes the folder too, which then goes when the copy ends if the caller is gone by then.
    let copy = move || {
        // The same prefix as the run's context folder, so a crash's leftovers are swept too.
        let dir = tempfile::Builder::new()
            .prefix(VERIFICATION_CONTEXT_DIR_PREFIX)
            .tempdir_in(root)?;
        write_copy(&worktree, &files, &dir.path().join(COPY))?;
        Ok(dir)
    };
    tokio::task::spawn_blocking(copy)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e: std::io::Error| format!("could not copy the checkout: {e}"))
}

fn write_copy(worktree: &Path, files: &[String], to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    let root = std::fs::canonicalize(worktree)?;
    for path in files.iter().filter(|p| !is_prose(p)) {
        let Some(text) = text_file(&root, path) else {
            continue;
        };
        let text = blank_comments(path, &text).unwrap_or(text);
        let target = to.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .and_then(|mut file| file.write_all(text.as_bytes()));
        match written {
            // Two names that differ only in case, on a disk that ignores it.
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            other => other?,
        }
    }
    Ok(())
}

/// A text file in the checkout at `root`, when `path` goes through no symlink.
fn text_file(root: &Path, path: &str) -> Option<String> {
    if resolve_in_worktree(root, path).ok()? != root.join(path) {
        return None;
    }
    let text = String::from_utf8(cited_file(root, path)?).ok()?;
    (!text.contains('\0')).then_some(text)
}

/// The changed files, for a run that works in the blind copy.
pub struct BlindSources {
    pub sources: Vec<PatchSource>,
    /// Changed code that still has comments, or may since its language isn't
    /// known, filled in as the patches are read.
    pub not_blanked: Arc<Mutex<BTreeSet<String>>>,
}

/// `sources` with the comments on both sides of each patch blanked as it is read.
pub fn blind_sources(worktree: &Path, sources: Vec<PatchSource>) -> BlindSources {
    let not_blanked: Arc<Mutex<BTreeSet<String>>> = Arc::default();
    let blind = |mut source: PatchSource| {
        let read = source.read.clone();
        let worktree = worktree.to_path_buf();
        let not_blanked = not_blanked.clone();
        let path = source.path.clone();
        let base_path = source.old_path.clone().unwrap_or_else(|| path.clone());
        let deleted = source.status == "deleted";
        let is_code = source.skim.is_none() && !source.binary && !DATA.is_match(&path);
        let unknown = !is_known(&path);
        let blinded: PatchRead = Arc::new(move || {
            let (read, worktree) = (read.clone(), worktree.clone());
            let (path, base_path) = (path.clone(), base_path.clone());
            let not_blanked = not_blanked.clone();
            Box::pin(async move {
                let text = read().await?;
                let blinded = tokio::task::spawn_blocking(move || {
                    let head = if deleted {
                        Some(String::new())
                    } else {
                        let root = std::fs::canonicalize(&worktree).ok();
                        root.and_then(|root| text_file(&root, &path))
                    };
                    let (patch, some_left) =
                        blank_patch((&base_path, &path), &text, head.as_deref());
                    if is_code && (some_left || unknown) {
                        not_blanked.lock().expect("not blanked lock").insert(path);
                    }
                    PatchText { patch, ..text }
                });
                Ok(blinded.await?)
            })
        });
        source.read = blinded;
        source
    };
    BlindSources {
        sources: sources
            .into_iter()
            // Code renamed to prose, or back, still changes what the code does.
            .filter(|s| !is_prose(&s.path) || s.old_path.as_deref().is_some_and(|p| !is_prose(p)))
            .map(blind)
            .collect(),
        not_blanked,
    }
}

struct Hunk<'a> {
    old_start: usize,
    new_start: usize,
    /// Its header first.
    lines: Vec<&'a str>,
}

impl Hunk<'_> {
    fn has(&self, marks: &[char]) -> bool {
        self.lines[1..].iter().any(|l| l.starts_with(marks))
    }

    /// How many lines of the head file come before it. A side with no lines is
    /// numbered by the line before it.
    fn head_before(&self) -> usize {
        self.new_start
            .saturating_sub(usize::from(self.has(&[' ', '+'])))
    }

    fn base_before(&self) -> usize {
        self.old_start
            .saturating_sub(usize::from(self.has(&[' ', '-'])))
    }
}

/// A patch with the comments on both its sides blanked, and whether it looks to
/// have any left. `head` is the changed file at the PR's head. The base file is worked
/// out from the two, since a comment can open far above the first hunk.
fn blank_patch(
    (base_path, head_path): (&str, &str),
    text: &PatchText,
    head: Option<&str>,
) -> (String, bool) {
    // A read that stopped early can end in half a line, which no file has.
    let whole = match text.patch.rfind('\n') {
        Some(end) if !text.complete => &text.patch[..end],
        _ => &text.patch,
    };
    let mut out: Vec<String> = Vec::new();
    let mut hunks: Vec<Hunk> = Vec::new();
    for line in whole.split('\n') {
        if let Some(found) = HUNK_HEADER.captures(line) {
            hunks.push(Hunk {
                old_start: found[1].parse().unwrap_or(0),
                new_start: found[2].parse().unwrap_or(0),
                lines: vec![line],
            });
        } else if let Some(hunk) = hunks.last_mut() {
            hunk.lines.push(line);
        } else {
            out.push(line.to_string());
        }
    }
    // With no base, the head isn't what the patch was made from either.
    let base = head.and_then(|head| base_of(head, &hunks));
    let old = base.as_ref().and_then(|t| blank_comments(base_path, t));
    let new = base
        .as_ref()
        .and(head)
        .and_then(|t| blank_comments(head_path, t));
    let left = |side: &Option<String>, marks: &[char]| {
        let mut lines = hunks.iter().flat_map(|h| &h.lines[1..]);
        side.is_none() && lines.any(|l| l.starts_with(marks) && COMMENT_LIKE.is_match(&l[1..]))
    };
    let some_left = left(&new, &['+', ' ']) || left(&old, &['-']);
    let lines_of = |side: &Option<String>| -> Vec<String> {
        let lines = side.iter().flat_map(|text| text.split('\n'));
        lines.map(str::to_string).collect()
    };
    let (new, old) = (lines_of(&new), lines_of(&old));

    for hunk in &hunks {
        let (mut old_at, mut new_at) = (hunk.base_before(), hunk.head_before());
        // After the second `@@` git repeats a line from above, which can be a comment.
        let header = HUNK_HEADER.find(hunk.lines[0]).map_or("", |m| m.as_str());
        out.push(header.to_string());
        for line in &hunk.lines[1..] {
            let mark = line.chars().next().unwrap_or('\\');
            let blanked = match mark {
                '+' | ' ' => new.get(new_at),
                '-' => old.get(old_at),
                _ => None,
            };
            out.push(blanked.map_or_else(|| line.to_string(), |text| format!("{mark}{text}")));
            new_at += usize::from(matches!(mark, '+' | ' '));
            old_at += usize::from(matches!(mark, '-' | ' '));
        }
    }
    (out.join("\n"), some_left)
}

/// The base file: the head file with the hunks undone. `None` when they aren't
/// from this head.
fn base_of(head: &str, hunks: &[Hunk]) -> Option<String> {
    let head: Vec<&str> = head.split('\n').collect();
    let mut base: Vec<&str> = Vec::new();
    let mut at = 0;
    for hunk in hunks {
        base.extend(head.get(at..hunk.head_before())?);
        at = hunk.head_before();
        for line in &hunk.lines[1..] {
            let Some((mark, text)) = line.split_at_checked(1) else {
                continue;
            };
            if matches!(mark, "+" | " ") {
                if head.get(at) != Some(&text) {
                    return None;
                }
                at += 1;
            }
            if matches!(mark, "-" | " ") {
                base.push(text);
            }
        }
    }
    base.extend(head.get(at..)?);
    Some(base.join("\n"))
}

#[cfg(test)]
#[path = "blind_copy_tests.rs"]
mod tests;
