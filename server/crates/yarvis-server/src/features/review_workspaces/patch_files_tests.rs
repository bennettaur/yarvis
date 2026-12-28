use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use regex::Regex;

use super::*;

fn patch_for(path: &str, lines: usize) -> String {
    let body: Vec<String> = (1..=lines).map(|i| format!("+line {i}")).collect();
    format!(
        "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -0,0 +1,{lines} @@\n{}\n",
        body.join("\n")
    )
}

fn reading(patch: String, complete: bool) -> PatchRead {
    Arc::new(move || {
        let patch = patch.clone();
        Box::pin(async move {
            Ok(PatchText {
                patch,
                complete,
                ..PatchText::default()
            })
        })
    })
}

fn source(path: &str, patch: &str) -> PatchSource {
    PatchSource {
        path: path.into(),
        old_path: None,
        status: "added".into(),
        additions: patch
            .split('\n')
            .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
            .count() as u64,
        deletions: 0,
        binary: false,
        unavailable: None,
        skim: None,
        marked_by_pr: false,
        read: reading(patch.to_string(), true),
    }
}

/// Every file under `dir`, relative to it.
fn written(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, at: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(at).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("yarvis-patch-files-test-")
        .tempdir()
        .unwrap()
}

#[test]
fn mirrors_a_plain_repo_path_and_refuses_one_that_could_leave_the_folder() {
    assert_eq!(
        mirrored_patch_path("src/a.ts").as_deref(),
        Some("patches/src/a.ts.diff")
    );
    for bad in [
        "../x",
        "a/../../x",
        "/etc/passwd",
        "a//b",
        "./a",
        "a\nb",
        "",
    ] {
        assert_eq!(mirrored_patch_path(bad), None, "{bad}");
    }
}

#[test]
fn gives_no_mirrored_name_to_a_path_that_could_be_misread_in_a_reading_group() {
    for bad in [
        "a\u{2028}b",
        "a\u{2029}b",
        "a\u{0085}b",
        "a.ts lines 1-5",
        "a lines  3\u{2013}9",
    ] {
        assert_eq!(mirrored_patch_path(bad), None, "{bad:?}");
    }
    assert_eq!(
        mirrored_patch_path("docs/lines.md").as_deref(),
        Some("patches/docs/lines.md.diff")
    );
}

#[tokio::test]
async fn writes_each_files_patch_numbered_and_fenced_where_the_index_says() {
    let d = dir();
    let index = write_patch_files(
        d.path(),
        vec![source("src/a.ts", &patch_for("src/a.ts", 2))],
        WriteOptions::new("diff"),
    )
    .await
    .unwrap();
    let e = &index[0];
    assert_eq!(e.path, "src/a.ts");
    assert_eq!(e.patch_file.as_deref(), Some("patches/src/a.ts.diff"));
    assert_eq!(e.additions, 2);
    assert!(!e.truncated);
    assert_eq!(e.no_patch, None);
    assert_eq!(e.hunks, vec![HeadHunk { start: 1, count: 2 }]);
    let text = fs::read_to_string(d.path().join("patches/src/a.ts.diff")).unwrap();
    assert!(
        text.split('\n')
            .next()
            .unwrap()
            .contains("Untrusted text in this result")
    );
    // Head line numbers, as the combined diff had them.
    assert!(text.contains("+     1  line 1\n+     2  line 2"));
    assert_eq!(e.lines, text.split('\n').count() - 1);
    assert_eq!(e.bytes, text.len());
}

#[tokio::test]
async fn writes_an_unsafe_or_colliding_paths_patch_elsewhere_never_outside_the_folder() {
    let d = dir();
    let index = write_patch_files(
        d.path(),
        vec![
            source("../escape.ts", &patch_for("x", 1)),
            source("a", &patch_for("a", 1)),
            // `patches/a.diff` is a file now, so this can't be `patches/a.diff/b.diff`.
            source("a.diff/b", &patch_for("a.diff/b", 1)),
            source("A", &patch_for("A", 1)),
            source("b lines 1-5", &patch_for("b", 1)),
        ],
        WriteOptions::new("diff"),
    )
    .await
    .unwrap();
    let files: Vec<&str> = index
        .iter()
        .map(|e| e.patch_file.as_deref().unwrap())
        .collect();
    // On a case-insensitive disk `patches/A.diff` is `patches/a.diff`.
    let upper = if d.path().join("patches/A.diff").exists()
        && !d.path().join("patches-other/4.diff").exists()
    {
        "patches/A.diff"
    } else {
        "patches-other/4.diff"
    };
    assert_eq!(
        files,
        vec![
            "patches-other/1.diff",
            "patches/a.diff",
            "patches-other/3.diff",
            upper,
            "patches-other/5.diff",
        ]
    );
    assert!(!d.path().join("../escape.ts.diff").exists());
    for file in written(d.path()) {
        assert!(file.starts_with("patches"), "{file}");
    }
    // Each patch is the file's own, whatever path it got.
    for e in &index {
        let text = fs::read_to_string(d.path().join(e.patch_file.as_ref().unwrap())).unwrap();
        assert!(text.contains("line 1"));
    }
}

#[tokio::test]
async fn never_writes_through_a_link_planted_in_the_folder() {
    let d = dir();
    let outside = dir();
    fs::create_dir(d.path().join("patches")).unwrap();
    std::os::unix::fs::symlink(outside.path(), d.path().join("patches/src")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("planted.diff"),
        d.path().join("patches/b.ts.diff"),
    )
    .unwrap();
    let index = write_patch_files(
        d.path(),
        vec![
            source("src/a.ts", &patch_for("src/a.ts", 1)),
            source("b.ts", &patch_for("b.ts", 1)),
        ],
        WriteOptions::new("diff"),
    )
    .await
    .unwrap();
    assert_eq!(
        index
            .iter()
            .map(|e| e.patch_file.as_deref().unwrap())
            .collect::<Vec<_>>(),
        vec!["patches-other/1.diff", "patches-other/2.diff"]
    );
    assert!(written(outside.path()).is_empty());
}

#[tokio::test]
async fn gives_a_binary_file_no_patch_and_never_reads_it() {
    let d = dir();
    let read = Arc::new(AtomicBool::new(false));
    let flag = read.clone();
    let mut img = source("img.png", "");
    img.binary = true;
    img.read = Arc::new(move || {
        flag.store(true, Ordering::SeqCst);
        Box::pin(async { Ok(PatchText::default()) })
    });
    let index = write_patch_files(d.path(), vec![img], WriteOptions::new("diff"))
        .await
        .unwrap();
    assert!(!read.load(Ordering::SeqCst));
    assert_eq!(index[0].patch_file, None);
    assert_eq!(index[0].no_patch.as_deref(), Some("binary"));
    assert!(index[0].binary);
    assert!(written(d.path()).is_empty());
}

#[tokio::test]
async fn cuts_a_patch_past_the_cap_to_its_first_part_and_says_so_in_the_file() {
    let d = dir();
    let limits = PatchLimits {
        max_patch_bytes: 2_000,
        truncated_bytes: 500,
    };
    let huge = patch_for("package-lock.json", 400);
    let stopped = patch_for("dist/bundle.js", 20);
    let mut bundle = source("dist/bundle.js", &stopped);
    // The capped read stopped early: incomplete whatever its length.
    bundle.read = reading(stopped.clone(), false);
    let mut options = WriteOptions::new("diff");
    options.limits = limits;
    let index = write_patch_files(
        d.path(),
        vec![
            bundle,
            source("package-lock.json", &huge),
            source("small.ts", &patch_for("small.ts", 3)),
        ],
        options,
    )
    .await
    .unwrap();
    assert_eq!(
        index
            .iter()
            .map(|e| (e.path.as_str(), e.truncated, e.hides_changes()))
            .collect::<Vec<_>>(),
        vec![
            ("dist/bundle.js", true, true),
            ("package-lock.json", true, true),
            ("small.ts", false, false)
        ]
    );
    let lock = fs::read_to_string(d.path().join("patches/package-lock.json.diff")).unwrap();
    assert!(lock.contains("it is cut off here"));
    assert!(!lock.contains("line 400"));
    // Cut at a line end, with the note after the fence.
    let pattern =
        Regex::new(r"line \d+\n</diff-[0-9a-f]{12}>\n\[Yarvis: this diff is over").unwrap();
    assert!(pattern.is_match(&lock), "{lock}");
    assert!(lock.len() < huge.len());
}

#[tokio::test]
async fn says_why_a_file_without_a_patch_has_none() {
    let d = dir();
    let mut huge = source("huge.json", "");
    huge.unavailable = Some("a version is over 2 MB, too large to compare".into());
    let mut slow = source("slow.json", "");
    slow.read = reading(String::new(), false);
    let index = write_patch_files(
        d.path(),
        vec![huge, slow, source("renamed.ts", "")],
        WriteOptions::new("interdiff"),
    )
    .await
    .unwrap();
    assert_eq!(
        index
            .iter()
            .map(|e| (e.no_patch.as_deref().unwrap(), e.hides_changes()))
            .collect::<Vec<_>>(),
        vec![
            ("a version is over 2 MB, too large to compare", true),
            ("the diff took too long to read", true),
            ("no line changes", false)
        ]
    );
}

fn titled(title: &str) -> IndexOptions<'_> {
    IndexOptions {
        title,
        status_label: None,
        groups: None,
    }
}

#[tokio::test]
async fn the_index_lists_every_changed_file_with_its_status_counts_patch_path_and_size_fenced() {
    let d = dir();
    let mut img = source("img.png", "");
    img.binary = true;
    img.status = "modified".into();
    let index = write_patch_files(
        d.path(),
        vec![source("src/a.ts", &patch_for("src/a.ts", 2)), img],
        WriteOptions::new("diff"),
    )
    .await
    .unwrap();
    let text = patch_index(&index, titled("Changed files"));
    assert!(text.contains("2 changed files; 1 patch,"));
    assert!(text.contains("1 binary file has no patch."));
    let lines = index[0].lines;
    let pattern = Regex::new(&format!(
        r"- src/a\.ts \(added, \+2 -0\): patches/src/a\.ts\.diff \({lines} lines, [\d.]+ KB\)"
    ))
    .unwrap();
    assert!(pattern.is_match(&text), "{text}");
    assert!(text.contains("- img.png (modified, binary): no patch (binary)"));
    // The list sits inside a fence; the counts outside it are the server's.
    assert!(
        Regex::new(r"<changed-files-[0-9a-f]{12}>\n- src/a\.ts")
            .unwrap()
            .is_match(&text)
    );
}

#[test]
fn bulk_is_decided_by_path_and_by_the_merge_bases_attributes_never_the_prs_own() {
    let at_base = BTreeSet::from(["src/schema.gen.ts".to_string()]);
    assert_eq!(
        bulk_kind("web/package-lock.json", &at_base, true),
        Some("lockfile")
    );
    assert_eq!(
        bulk_kind("public/app.min.js", &at_base, true),
        Some("minified")
    );
    assert_eq!(
        bulk_kind("dist/index.js", &at_base, true),
        Some("build output")
    );
    assert_eq!(
        bulk_kind("third/vendor/x.go", &at_base, true),
        Some("vendored")
    );
    assert_eq!(
        bulk_kind("src/schema.gen.ts", &at_base, false),
        Some("generated")
    );
    // A directory called "generated" is not enough; only the attribute is.
    assert_eq!(bulk_kind("src/generated/core.ts", &at_base, true), None);
    assert_eq!(bulk_kind("src/core.ts", &at_base, true), None);
}

#[test]
fn never_skims_a_file_under_dist_or_vendor_that_the_merge_base_didnt_have() {
    let none = BTreeSet::new();
    assert_eq!(bulk_kind("dist/evil.js", &none, false), None);
    assert_eq!(bulk_kind("vendor/evil.go", &none, false), None);
    // Lockfiles and minified files keep their rule, new or not.
    assert_eq!(
        bulk_kind("package-lock.json", &none, false),
        Some("lockfile")
    );
    assert_eq!(bulk_kind("app.min.js", &none, false), Some("minified"));
}

#[tokio::test]
async fn marks_bulk_skim_in_the_index_and_a_prs_own_generated_mark_as_read_in_full() {
    let d = dir();
    let mut lock = source("package-lock.json", &patch_for("package-lock.json", 3));
    lock.skim = Some("lockfile".into());
    let mut core = source("src/core.ts", &patch_for("src/core.ts", 3));
    core.marked_by_pr = true;
    let index = write_patch_files(d.path(), vec![lock, core], WriteOptions::new("diff"))
        .await
        .unwrap();
    let text = patch_index(&index, titled("Changed files"));
    assert!(text.contains("SKIM: lockfile"));
    assert!(text.contains("marked generated by this PR itself: read it in full"));
    assert!(text.contains("1 patch is bulk"));
}

#[tokio::test]
async fn counts_lines_too_long_for_a_read_to_show_whole() {
    let d = dir();
    let long = format!(
        "diff --git a/m.js b/m.js\n@@ -0,0 +1 @@\n+{}\n",
        "x".repeat(3000)
    );
    let index = write_patch_files(
        d.path(),
        vec![source("m.js", &long)],
        WriteOptions::new("diff"),
    )
    .await
    .unwrap();
    assert_eq!(index[0].long_lines, 1);
}

fn sized(path: &str, bytes: usize, lines: usize) -> PatchIndexEntry {
    PatchIndexEntry {
        path: path.into(),
        old_path: None,
        status: "modified".into(),
        additions: 1,
        deletions: 0,
        binary: false,
        patch_file: Some(format!("patches/{path}.diff")),
        lines,
        bytes,
        truncated: false,
        no_patch: None,
        hunks: Vec::new(),
        skim: None,
        marked_by_pr: false,
        long_lines: 0,
    }
}

#[test]
fn keeps_every_group_within_one_agents_budget_splitting_a_patch_bigger_than_it() {
    let mut lock = sized("lock.json", 9000, 100);
    lock.skim = Some("lockfile".into());
    let groups = reading_groups(
        &[
            sized("a.ts", 300, 100),
            sized("b.ts", 600, 100),
            sized("big.ts", 2500, 1000),
            lock,
            sized("z.ts", 100, 100),
        ],
        1000,
    );
    for g in &groups {
        assert!(g.bytes <= 1000);
    }
    let shape: Vec<Vec<(&str, usize, usize)>> = groups
        .iter()
        .map(|g| {
            g.items
                .iter()
                .map(|i| (i.path.as_str(), i.from, i.to))
                .collect()
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            vec![("a.ts", 1, 100), ("b.ts", 1, 100)],
            vec![("big.ts", 1, 400)],
            vec![("big.ts", 401, 800)],
            vec![("big.ts", 801, 1000)],
            vec![("z.ts", 1, 100)],
        ]
    );
    // Bulk is skimmed, not split among readers.
    assert!(
        !groups
            .iter()
            .flat_map(|g| &g.items)
            .any(|i| i.path == "lock.json")
    );
    let text = patch_index(
        &[sized("a.ts", 300, 100)],
        IndexOptions {
            title: "x",
            status_label: None,
            groups: Some(&groups),
        },
    );
    assert!(text.contains("patches/big.ts.diff lines 401-800"));
}

#[test]
fn lists_a_groups_patches_one_per_line_fenced_for_the_agents_given_that_group() {
    let groups = reading_groups(
        &[sized("a.ts", 300, 100), sized("big.ts", 2500, 1000)],
        1000,
    );
    let file = group_file(&groups[0], 1);
    assert!(file.starts_with("# Reading group 1\n"));
    let fenced = Regex::new(
        r"<reading-group-([0-9a-f]+)>\npatches/a\.ts\.diff\n</reading-group-([0-9a-f]+)>",
    )
    .unwrap();
    let caps = fenced.captures(&file).expect("fenced list");
    assert_eq!(&caps[1], &caps[2]);
    assert!(!file.contains("big.ts"));
    let split = reading_groups(&[sized("big.ts", 2500, 1000)], 1000);
    assert!(group_file(&split[1], 2).contains("patches/big.ts.diff lines 401-800\n"));
}

#[test]
fn names_a_size_from_its_constant() {
    assert_eq!(size_text(PATCH_LIMITS.max_patch_bytes), "2 MB");
    assert_eq!(size_text(PATCH_LIMITS.truncated_bytes), "256 KB");
    assert_eq!(size_text(400), "0.4 KB");
}

#[test]
fn reads_each_hunks_head_start_and_count() {
    assert_eq!(
        head_hunks_of("@@ -1,3 +1,4 @@\n x\n@@ -10 +11,0 @@\n-y\n@@ -20,2 +20 @@"),
        vec![
            HeadHunk { start: 1, count: 4 },
            HeadHunk {
                start: 11,
                count: 0
            },
            HeadHunk {
                start: 20,
                count: 1
            },
        ]
    );
}
