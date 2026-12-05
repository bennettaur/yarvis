//! Ported from `sidecar/src/reviewWorkspaces/sinceReview.test.ts`, against
//! real git: a `file://` remote and a blobless review clone of it.

use std::path::PathBuf;
use std::sync::Arc;

use super::super::git::fixture::{sh, write};
use super::super::git::{
    HeadSource, PrShas, ReviewGitOptions, changed_files_between, ensure_review_clone, fetch_pr,
    read_file_at, review_git,
};
use super::*;

/// Twenty numbered lines, so an upstream edit at the top moves a PR hunk lower down.
fn lines() -> Vec<String> {
    (1..=20).map(|i| format!("line {i}")).collect()
}

fn text(lines: &[String]) -> String {
    format!("{}\n", lines.join("\n"))
}

fn with_line(n: usize, value: &str, lines: Vec<String>) -> Vec<String> {
    lines
        .into_iter()
        .enumerate()
        .map(|(i, l)| if i == n - 1 { value.to_string() } else { l })
        .collect()
}

/// `text(with_line(n, value, LINES))`.
fn at(n: usize, value: &str) -> String {
    text(&with_line(n, value, lines()))
}

/// A remote with `main` and a PR (`refs/pull/1/head`, branch `feature` in the
/// work repo), and a blobless review clone of it. Commits are made in the
/// work repo and pushed; `sync` fetches the PR again the way a refresh does.
struct Fixture {
    _root: tempfile::TempDir,
    work: PathBuf,
    bare: PathBuf,
    clone_path: PathBuf,
    runners: ReviewGit,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::Builder::new()
            .prefix("yarvis-since-")
            .tempdir()
            .unwrap();
        let work = root.path().join("work");
        let bare = root.path().join("remote.git");
        let clone_path = root.path().join("clone");
        std::fs::create_dir(&work).unwrap();
        sh(&work, &["init", "-q"]);
        write(&work, "src/a.ts", text(&lines()));
        write(&work, "src/x.ts", "export const x = 1;\n");
        sh(&work, &["add", "-A"]);
        sh(&work, &["commit", "-q", "-m", "base"]);
        sh(&work, &["branch", "feature"]);
        sh(
            root.path(),
            &[
                "clone",
                "-q",
                "--bare",
                &work.to_string_lossy(),
                &bare.to_string_lossy(),
            ],
        );
        sh(&bare, &["config", "uploadpack.allowFilter", "true"]);
        sh(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        let runners = review_git(&ReviewGitOptions {
            credentials: None,
            allow_file_protocol: true,
        });
        Self {
            _root: root,
            work,
            bare,
            clone_path,
            runners,
        }
    }

    /// Commits `files` (`None` removes one) on `branch` and returns the sha.
    fn commit(&self, branch: &str, files: &[(&str, Option<&str>)], message: &str) -> String {
        sh(&self.work, &["checkout", "-q", branch]);
        for (path, content) in files {
            match content {
                Some(content) => write(&self.work, path, content),
                None => {
                    sh(&self.work, &["rm", "-q", path]);
                }
            }
        }
        sh(&self.work, &["add", "-A"]);
        sh(&self.work, &["commit", "-q", "-m", message]);
        self.rev("HEAD")
    }

    fn run(&self, args: &[&str]) -> String {
        sh(&self.work, args)
    }

    fn rev(&self, what: &str) -> String {
        self.run(&["rev-parse", what]).trim().to_string()
    }

    async fn sync(&self) -> PrShas {
        sh(
            &self.work,
            &[
                "push",
                "-q",
                "--force",
                &self.bare.to_string_lossy(),
                "main:main",
                "feature:refs/pull/1/head",
            ],
        );
        let url = format!("file://{}", self.bare.display());
        ensure_review_clone(&self.runners, &url, &self.clone_path)
            .await
            .unwrap();
        fetch_pr(
            &self.runners,
            &self.clone_path,
            1,
            &HeadSource::Ref("refs/pull/1/head".into()),
            "main",
        )
        .await
        .unwrap()
    }

    async fn entries(&self, range: &SinceRange) -> Vec<SinceEntry> {
        let runners = self.runners.clone();
        let clone_path = self.clone_path.clone();
        files_since::<_, _, GitError>(&self.runners, &self.clone_path, range, |from, to| {
            let runners = runners.clone();
            let clone_path = clone_path.clone();
            async move {
                Ok(Arc::new(
                    changed_files_between(&runners, &clone_path, &from, &to).await?,
                ))
            }
        })
        .await
        .unwrap()
    }

    async fn view(&self, range: &SinceRange, entry: &SinceEntry) -> SinceFileView {
        let runners = self.runners.clone();
        let clone_path = self.clone_path.clone();
        file_since::<_, _, ReviewGitError>(&self.runners, range, entry, |sha, path| {
            let runners = runners.clone();
            let clone_path = clone_path.clone();
            async move { read_file_at(&runners, &clone_path, &sha, &path, MAX_FILE_BYTES, true).await }
        })
        .await
        .unwrap()
    }

    async fn since(&self, range: &SinceRange) -> Since {
        let entries = self.entries(range).await;
        Since {
            files: entries.iter().map(|e| (e.path.clone(), e.status)).collect(),
            commits: commits_since(
                &self.runners,
                &self.clone_path,
                range,
                MatchLimits::default(),
            )
            .await
            .unwrap(),
            fast_forward: fast_forward(&self.runners, &self.clone_path, range)
                .await
                .unwrap(),
            entries,
        }
    }
}

struct Since {
    files: Vec<(String, SinceStatus)>,
    commits: SinceCommits,
    fast_forward: bool,
    entries: Vec<SinceEntry>,
}

impl Since {
    fn entry(&self, path: &str) -> &SinceEntry {
        self.entries
            .iter()
            .find(|e| e.path == path)
            .unwrap_or_else(|| panic!("{path} not listed"))
    }
}

fn range_of(from: &PrShas, to: &PrShas) -> SinceRange {
    SinceRange {
        from_head: from.head_sha.clone(),
        from_merge_base: from.merge_base_sha.clone(),
        to_head: to.head_sha.clone(),
        to_merge_base: to.merge_base_sha.clone(),
    }
}

fn files(list: &[(&str, SinceStatus)]) -> Vec<(String, SinceStatus)> {
    list.iter().map(|(p, s)| (p.to_string(), *s)).collect()
}

fn content(f: &Option<FileAtSide>) -> &str {
    &f.as_ref().expect("a file").content
}

// ---------------------------------------------------------------------------
// change_signature and count_changes
// ---------------------------------------------------------------------------

#[test]
fn change_signature_ignores_where_a_hunk_landed_but_not_what_it_changed() {
    let at = |n: u32, line: &str| {
        format!(
            "diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n@@ -{n} +{n} @@\n-old\n+{line}\n"
        )
    };
    assert_eq!(
        change_signature(&at(3, "new")),
        change_signature(&at(13, "new"))
    );
    assert_ne!(
        change_signature(&at(3, "new")),
        change_signature(&at(3, "other"))
    );
}

#[test]
fn change_signature_keeps_body_lines_that_look_like_file_headers() {
    let patch = |body: &str| {
        format!("diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n{body}\n")
    };
    // A removed SQL comment, a removed YAML document start, an added `++i;`.
    for body in ["--- old comment\n+x", "----\n+x", "-a\n+++i;"] {
        assert_ne!(
            change_signature(&patch(body)),
            change_signature(&patch("-a\n+x"))
        );
    }
    // The next file's headers are headers again.
    let two = format!(
        "{}diff --git a/g b/g\n--- a/g\n+++ b/g\n@@ -1 +1 @@\n-p\n+q\n",
        patch("-- note")
    );
    assert_eq!(change_signature(&two), "@@\n-- note\n@@\n-p\n+q");
}

#[test]
fn count_changes_counts_body_lines_not_headers() {
    assert_eq!(
        count_changes("--- a/f\n+++ b/f\n@@ -1 +1,2 @@\n-a\n+b\n+c\n"),
        (2, 1)
    );
}

#[test]
fn count_changes_counts_body_lines_that_start_like_headers() {
    // Removes the SQL comment `-- old` and the YAML `---`; adds `++i;` and `-- new`.
    let patch = "--- a/q.sql\n+++ b/q.sql\n@@ -1,2 +1,2 @@\n--- old\n----\n+++i;\n+-- new\n";
    assert_eq!(count_changes(patch), (2, 2));
}

// ---------------------------------------------------------------------------
// since review
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_plain_new_commit_only_the_authors_new_work_and_only_the_new_commit_is_new() {
    let f = Fixture::new();
    let c1 = f.commit("feature", &[("src/a.ts", Some(&at(5, "pr one")))], "first");
    let reviewed = f.sync().await;
    let both = text(&with_line(15, "pr two", with_line(5, "pr one", lines())));
    let c2 = f.commit(
        "feature",
        &[("src/a.ts", Some(&both)), ("src/b.ts", Some("new\n"))],
        "second",
    );
    let now = f.sync().await;
    let range = range_of(&reviewed, &now);
    let result = f.since(&range).await;

    assert_eq!(
        result.files,
        files(&[
            ("src/a.ts", SinceStatus::Modified),
            ("src/b.ts", SinceStatus::Added)
        ])
    );
    assert!(result.fast_forward);
    let flagged: Vec<(String, bool)> = result
        .commits
        .commits
        .iter()
        .map(|c| (c.sha.clone(), c.is_new))
        .collect();
    assert_eq!(flagged, vec![(c2, true), (c1, false)]);
    assert!(result.commits.removed.is_empty());
    let a = f.view(&range, result.entry("src/a.ts")).await;
    assert_eq!(a.mode, CarriedMode::Direct);
    assert!(a.patch.contains("-line 15"));
    assert!(a.patch.contains("+pr two"));
    assert!(!a.patch.contains("pr one\n+"));
    assert_eq!((a.additions, a.deletions), (1, 1));
}

#[tokio::test]
async fn a_rebase_onto_a_moved_base_upstream_changes_are_left_out() {
    let f = Fixture::new();
    let c1 = f.commit(
        "feature",
        &[("src/a.ts", Some(&at(15, "pr change")))],
        "pr work",
    );
    let reviewed = f.sync().await;
    // Upstream edits the top of the same file (moving the PR's hunk) and another file.
    f.commit(
        "main",
        &[
            ("src/a.ts", Some(&at(1, "upstream"))),
            ("src/x.ts", Some("export const x = 2;\n")),
        ],
        "upstream",
    );
    f.run(&["checkout", "-q", "feature"]);
    f.run(&["-c", "core.editor=true", "rebase", "-q", "main"]);
    let c1_rebased = f.rev("HEAD");
    let rebased_only = f.sync().await;

    let unchanged = f.since(&range_of(&reviewed, &rebased_only)).await;
    assert!(unchanged.files.is_empty());
    assert!(!unchanged.fast_forward);
    let [commit] = unchanged.commits.commits.as_slice() else {
        panic!("one commit");
    };
    assert_eq!(commit.sha, c1_rebased);
    assert!(!commit.is_new);
    assert_eq!(commit.rebased_from.as_deref(), Some(c1.as_str()));
    assert!(unchanged.commits.removed.is_empty());

    // A new commit on top of the rebase is what shows, carried onto the new base.
    let more = text(&with_line(
        18,
        "pr more",
        with_line(15, "pr change", with_line(1, "upstream", lines())),
    ));
    f.commit("feature", &[("src/a.ts", Some(&more))], "more pr work");
    let now = f.sync().await;
    let range = range_of(&reviewed, &now);
    let result = f.since(&range).await;
    assert_eq!(result.files, files(&[("src/a.ts", SinceStatus::Modified)]));
    let a = f.view(&range, result.entry("src/a.ts")).await;
    assert_eq!(a.mode, CarriedMode::Carried);
    // Both sides carry the upstream line, so it isn't part of the diff.
    assert!(content(&a.original).contains("upstream"));
    assert!(!a.patch.contains("upstream"));
    assert!(a.patch.contains("+pr more"));
    assert_eq!((a.additions, a.deletions), (1, 1));
}

#[tokio::test]
async fn a_merge_of_the_base_into_the_head_the_merged_in_changes_are_left_out() {
    let f = Fixture::new();
    f.commit(
        "feature",
        &[("src/a.ts", Some(&at(15, "pr change")))],
        "pr work",
    );
    let reviewed = f.sync().await;
    f.commit(
        "main",
        &[
            ("src/a.ts", Some(&at(1, "upstream"))),
            ("src/x.ts", Some("export const x = 2;\n")),
        ],
        "upstream",
    );
    f.run(&["checkout", "-q", "feature"]);
    f.run(&["merge", "-q", "--no-edit", "main"]);
    let merge = f.rev("HEAD");
    let now = f.sync().await;

    assert_ne!(now.merge_base_sha, reviewed.merge_base_sha);
    let result = f.since(&range_of(&reviewed, &now)).await;
    assert!(result.files.is_empty());
    assert!(result.fast_forward);
    let flagged = result
        .commits
        .commits
        .iter()
        .find(|c| c.sha == merge)
        .expect("the merge is listed");
    assert!(flagged.is_new);
    assert_eq!(flagged.parents.len(), 2);
}

#[tokio::test]
async fn a_force_push_that_rewrites_history_the_rewritten_change_shows_the_old_commit_is_gone() {
    let f = Fixture::new();
    let c1 = f.commit(
        "feature",
        &[("src/a.ts", Some(&at(5, "first try")))],
        "attempt",
    );
    let reviewed = f.sync().await;
    f.run(&["checkout", "-q", "feature"]);
    f.run(&["reset", "-q", "--hard", "main"]);
    let rewritten = f.commit(
        "feature",
        &[("src/a.ts", Some(&at(5, "second try")))],
        "attempt",
    );
    let now = f.sync().await;

    let range = range_of(&reviewed, &now);
    let result = f.since(&range).await;
    assert_eq!(result.files, files(&[("src/a.ts", SinceStatus::Modified)]));
    assert!(!result.fast_forward);
    let [commit] = result.commits.commits.as_slice() else {
        panic!("one commit");
    };
    assert_eq!(commit.sha, rewritten);
    assert!(commit.is_new);
    let removed: Vec<&str> = result
        .commits
        .removed
        .iter()
        .map(|c| c.sha.as_str())
        .collect();
    assert_eq!(removed, vec![c1.as_str()]);
    let a = f.view(&range, result.entry("src/a.ts")).await;
    assert!(a.patch.contains("-first try"));
    assert!(a.patch.contains("+second try"));
}

#[tokio::test]
async fn a_file_changed_and_then_reverted_reads_as_reverted() {
    let f = Fixture::new();
    f.commit(
        "feature",
        &[
            ("src/a.ts", Some(&at(5, "kept"))),
            ("src/x.ts", Some("export const x = 99;\n")),
        ],
        "two changes",
    );
    let reviewed = f.sync().await;
    f.commit(
        "feature",
        &[("src/x.ts", Some("export const x = 1;\n"))],
        "put x back",
    );
    let now = f.sync().await;

    let range = range_of(&reviewed, &now);
    let result = f.since(&range).await;
    assert_eq!(result.files, files(&[("src/x.ts", SinceStatus::Reverted)]));
    let x = f.view(&range, result.entry("src/x.ts")).await;
    assert!(x.patch.contains("-export const x = 99;"));
    assert!(x.patch.contains("+export const x = 1;"));
}

#[tokio::test]
async fn when_upstream_rewrote_the_prs_lines_or_added_the_prs_file_the_reviewed_file_shows_as_it_was()
 {
    let f = Fixture::new();
    f.commit(
        "feature",
        &[
            ("src/a.ts", Some(&at(5, "pr"))),
            ("src/new.ts", Some("pr's new file\n")),
        ],
        "pr work",
    );
    let reviewed = f.sync().await;
    // Upstream edits the PR's very line, and adds a file of the same name.
    f.commit(
        "main",
        &[
            ("src/a.ts", Some(&at(5, "upstream"))),
            ("src/new.ts", Some("upstream's file\n")),
        ],
        "upstream",
    );
    f.run(&["checkout", "-q", "feature"]);
    f.run(&["reset", "-q", "--hard", "main"]);
    f.commit(
        "feature",
        &[
            ("src/a.ts", Some(&at(5, "pr again"))),
            ("src/new.ts", Some("pr's file, again\n")),
        ],
        "pr work, redone",
    );
    let now = f.sync().await;

    let range = range_of(&reviewed, &now);
    let result = f.since(&range).await;
    // A merge-file conflict: upstream and the PR both changed line 5.
    let a = f.view(&range, result.entry("src/a.ts")).await;
    assert_eq!(a.mode, CarriedMode::UpstreamIncluded);
    assert_eq!(content(&a.original), at(5, "pr"));
    assert!(a.patch.contains("-pr\n"));
    assert!(a.patch.contains("+pr again"));
    // No file at the reviewed merge-base to carry from.
    let added = f.view(&range, result.entry("src/new.ts")).await;
    assert_eq!(added.mode, CarriedMode::UpstreamIncluded);
    assert_eq!(content(&added.original), "pr's new file\n");
}

#[tokio::test]
async fn a_file_the_pr_newly_touches_after_a_base_move_shows_only_the_prs_edit() {
    let f = Fixture::new();
    f.commit("feature", &[("src/a.ts", Some(&at(5, "pr")))], "pr work");
    let reviewed = f.sync().await;
    f.commit(
        "main",
        &[("src/x.ts", Some("export const x = 2;\n"))],
        "upstream",
    );
    f.run(&["checkout", "-q", "feature"]);
    f.run(&["-c", "core.editor=true", "rebase", "-q", "main"]);
    f.commit(
        "feature",
        &[("src/x.ts", Some("export const x = 3;\n"))],
        "pr touches x",
    );
    let now = f.sync().await;

    let range = range_of(&reviewed, &now);
    let result = f.since(&range).await;
    assert_eq!(result.files, files(&[("src/x.ts", SinceStatus::Added)]));
    let x = f.view(&range, result.entry("src/x.ts")).await;
    assert_eq!(x.mode, CarriedMode::Carried);
    // The left side is today's base, so upstream's x = 2 isn't the author's.
    assert_eq!(content(&x.original), "export const x = 2;\n");
    assert!(!x.patch.contains("x = 1"));
    assert_eq!((x.additions, x.deletions), (1, 1));
}

#[tokio::test]
async fn a_file_the_pr_renamed_since_the_review_is_one_modified_file_not_a_revert_and_an_add() {
    let f = Fixture::new();
    f.commit("feature", &[("src/a.ts", Some(&at(5, "pr")))], "pr work");
    let reviewed = f.sync().await;
    f.run(&["checkout", "-q", "feature"]);
    f.run(&["mv", "src/a.ts", "src/renamed.ts"]);
    let moved = text(&with_line(6, "more", with_line(5, "pr", lines())));
    f.commit("feature", &[("src/renamed.ts", Some(&moved))], "move");
    let now = f.sync().await;

    let range = range_of(&reviewed, &now);
    let result = f.since(&range).await;
    assert_eq!(
        result.files,
        files(&[("src/renamed.ts", SinceStatus::Modified)])
    );
    let view = f.view(&range, result.entry("src/renamed.ts")).await;
    assert_eq!(view.old_path.as_deref(), Some("src/a.ts"));
    assert_eq!(content(&view.original), at(5, "pr"));
    assert!(view.patch.contains("+more"));
    assert_eq!((view.additions, view.deletions), (1, 1));
}

#[tokio::test]
async fn a_binary_file_is_listed_but_not_read() {
    let f = Fixture::new();
    f.commit("feature", &[("src/a.ts", Some(&at(5, "pr")))], "pr work");
    let reviewed = f.sync().await;
    f.commit(
        "feature",
        &[("logo.png", Some("\u{0}\u{1}binary\u{0}"))],
        "add a binary",
    );
    let now = f.sync().await;

    let range = range_of(&reviewed, &now);
    let entries = f.entries(&range).await;
    let [entry] = entries.as_slice() else {
        panic!("one file");
    };
    assert_eq!(entry.path, "logo.png");
    assert!(entry.binary);
    let view = f.view(&range, entry).await;
    assert_eq!(view.patch, "");
    assert_eq!((view.additions, view.deletions), (0, 0));
}

#[tokio::test]
async fn a_partial_rebase_the_kept_commit_matches_its_old_self_the_rewritten_one_is_new() {
    let f = Fixture::new();
    let c1 = f.commit("feature", &[("src/a.ts", Some(&at(5, "one")))], "one");
    let two = text(&with_line(15, "two", with_line(5, "one", lines())));
    let c2 = f.commit("feature", &[("src/a.ts", Some(&two))], "two");
    let reviewed = f.sync().await;
    f.commit(
        "main",
        &[("src/x.ts", Some("export const x = 2;\n"))],
        "upstream",
    );
    f.run(&["checkout", "-q", "feature"]);
    f.run(&["-c", "core.editor=true", "rebase", "-q", "main"]);
    // The top commit is dropped and redone as a different change.
    f.run(&["reset", "-q", "--hard", "HEAD~1"]);
    let c1_rebased = f.rev("HEAD");
    let redone = text(&with_line(15, "two, redone", with_line(5, "one", lines())));
    let c2_redone = f.commit("feature", &[("src/a.ts", Some(&redone))], "two, redone");
    let now = f.sync().await;

    let commits = f.since(&range_of(&reviewed, &now)).await.commits;
    let flagged: Vec<(String, bool, Option<String>)> = commits
        .commits
        .iter()
        .map(|c| (c.sha.clone(), c.is_new, c.rebased_from.clone()))
        .collect();
    assert_eq!(
        flagged,
        vec![(c2_redone, true, None), (c1_rebased, false, Some(c1))]
    );
    let removed: Vec<&str> = commits.removed.iter().map(|c| c.sha.as_str()).collect();
    assert_eq!(removed, vec![c2.as_str()]);
    assert!(!commits.rebase_match_skipped);
}

#[tokio::test]
async fn too_many_commits_or_blobs_to_match_a_rebase_every_rewritten_commit_reads_as_new() {
    let f = Fixture::new();
    let c1 = f.commit(
        "feature",
        &[("src/a.ts", Some(&at(15, "pr change")))],
        "pr work",
    );
    let reviewed = f.sync().await;
    f.commit(
        "main",
        &[("src/a.ts", Some(&at(1, "upstream")))],
        "upstream",
    );
    f.run(&["checkout", "-q", "feature"]);
    f.run(&["-c", "core.editor=true", "rebase", "-q", "main"]);
    let c1_rebased = f.rev("HEAD");
    let range = range_of(&reviewed, &f.sync().await);

    // Before anything reads them, the rebased commit's blobs are missing.
    for limits in [
        MatchLimits {
            max_blobs: 0,
            ..MatchLimits::default()
        },
        MatchLimits {
            max_commits: 0,
            ..MatchLimits::default()
        },
    ] {
        let result = commits_since(&f.runners, &f.clone_path, &range, limits)
            .await
            .unwrap();
        assert!(result.rebase_match_skipped);
        let [commit] = result.commits.as_slice() else {
            panic!("one commit");
        };
        assert_eq!(commit.sha, c1_rebased);
        assert!(commit.is_new);
        let removed: Vec<&str> = result.removed.iter().map(|c| c.sha.as_str()).collect();
        assert_eq!(removed, vec![c1.as_str()]);
    }
    let matched = commits_since(&f.runners, &f.clone_path, &range, MatchLimits::default())
        .await
        .unwrap();
    assert!(!matched.rebase_match_skipped);
    let [commit] = matched.commits.as_slice() else {
        panic!("one commit");
    };
    assert_eq!(commit.sha, c1_rebased);
    assert_eq!(commit.rebased_from.as_deref(), Some(c1.as_str()));
}

// ---------------------------------------------------------------------------
// keeping a reviewed commit
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fetches_a_commit_a_force_push_dropped_holds_it_with_a_ref_and_lets_it_go() {
    let f = Fixture::new();
    let dropped = f.commit(
        "feature",
        &[("src/a.ts", Some(&at(5, "dropped")))],
        "dropped",
    );
    f.run(&["checkout", "-q", "feature"]);
    f.run(&["reset", "-q", "--hard", "main"]);
    f.commit("feature", &[("src/a.ts", Some(&at(5, "kept")))], "kept");
    // Push the dropped commit somewhere the clone never fetches, so the remote has it.
    let keep = format!("{dropped}:refs/keep/dropped");
    f.run(&["push", "-q", &f.bare.to_string_lossy(), &keep]);
    f.sync().await;

    let (r, c) = (&f.runners, f.clone_path.as_path());
    // Pinning only holds what the clone has; fetching it is its own step.
    assert!(
        !pin_reviewed_commit(r, c, "gh-o-r-1", &dropped)
            .await
            .unwrap()
    );
    assert!(ensure_commit(r, c, &dropped).await.unwrap());
    assert!(
        pin_reviewed_commit(r, c, "gh-o-r-1", &dropped)
            .await
            .unwrap()
    );
    let pinned = sh(c, &["rev-parse", &ref_for_reviewed("gh-o-r-1", &dropped)]);
    assert_eq!(pinned.trim(), dropped);

    pin_reviewed_commit(r, c, "gh-o-r-2", &dropped)
        .await
        .unwrap();
    unpin_reviewed_commits(r, c, "gh-o-r-1").await.unwrap();
    let refs = sh(c, &["for-each-ref", "--format=%(refname)", "refs/yarvis/"]);
    assert_eq!(refs.trim(), ref_for_reviewed("gh-o-r-2", &dropped));
}

#[tokio::test]
async fn says_false_for_a_commit_nobody_has_and_refuses_what_isnt_a_sha() {
    let f = Fixture::new();
    f.sync().await;
    let (r, c) = (&f.runners, f.clone_path.as_path());
    assert!(!ensure_commit(r, c, &"b".repeat(40)).await.unwrap());
    assert!(!ensure_commit(r, c, "HEAD").await.unwrap());
    assert!(!pin_reviewed_commit(r, c, "k", "HEAD").await.unwrap());
}
