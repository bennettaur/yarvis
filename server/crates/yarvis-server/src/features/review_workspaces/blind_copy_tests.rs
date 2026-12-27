use std::fs;
use std::os::unix::fs::symlink;

use super::*;
use crate::features::review_workspaces::git::fixture::sh;

const HEAD: &str = "/*\n * MARK\n */\nfn a() {\n    // MARK\n    b(2);\n}\n";

fn patch(text: &str) -> PatchText {
    PatchText {
        patch: text.into(),
        complete: true,
        ..PatchText::default()
    }
}

fn source(path: &str, status: &str, text: &str) -> PatchSource {
    let text = patch(text);
    PatchSource {
        path: path.into(),
        old_path: None,
        status: status.into(),
        additions: 1,
        deletions: 1,
        binary: false,
        unavailable: None,
        skim: None,
        marked_by_pr: false,
        read: Arc::new(move || {
            let text = text.clone();
            Box::pin(async move { Ok(text) })
        }),
    }
}

#[test]
fn a_patch_loses_the_comments_on_both_its_sides_and_keeps_its_line_numbers() {
    // The comment opens above the hunk, so only the whole file shows line 2 is in it.
    let text = "--- a/a.rs\n+++ b/a.rs\n@@ -2,5 +2,5 @@ // MARK\n  * MARK\n  */\n fn a() {\n-    // MARK was\n-    b(1);\n+    // MARK\n+    b(2);\n }\n";
    let (blanked, some_left) = blank_patch(("a.rs", "a.rs"), &patch(text), Some(HEAD));
    let blank = |width| " ".repeat(width);
    let expected = [
        "--- a/a.rs".to_string(),
        "+++ b/a.rs".into(),
        "@@ -2,5 +2,5 @@".into(),
        format!(" {}", blank(" * MARK".len())),
        format!(" {}", blank(" */".len())),
        " fn a() {".into(),
        format!("-{}", blank("    // MARK was".len())),
        "-    b(1);".into(),
        format!("+{}", blank("    // MARK".len())),
        "+    b(2);".into(),
        " }".into(),
        String::new(),
    ];
    assert_eq!(blanked.split('\n').collect::<Vec<_>>(), expected);
    assert!(!some_left);
}

#[test]
fn added_and_deleted_files_are_blanked() {
    let added = patch("@@ -0,0 +1,2 @@\n+// MARK\n+a();\n");
    let (blanked, some_left) = blank_patch(("a.ts", "a.ts"), &added, Some("// MARK\na();\n"));
    assert_eq!(blanked, "@@ -0,0 +1,2 @@\n+       \n+a();\n");
    assert!(!some_left);
    let deleted = patch("@@ -1,2 +0,0 @@\n-// MARK\n-a();\n");
    let (blanked, some_left) = blank_patch(("a.ts", "a.ts"), &deleted, Some(""));
    assert_eq!(blanked, "@@ -1,2 +0,0 @@\n-       \n-a();\n");
    assert!(!some_left);
}

#[test]
fn a_patch_that_cant_be_blanked_keeps_its_code_and_says_so() {
    let text = patch("@@ -1 +1 @@\n-a // b\n+c // d\n");
    let clean = patch("@@ -1 +1 @@\n-a(\"http://b\")\n+c()\n");
    // Not from this head, no head to go by, and a language nobody taught it.
    for (path, head) in [
        ("a.ts", Some("e\n")),
        ("a.ts", None),
        ("a.zig", Some("c // d\n")),
    ] {
        let (blanked, some_left) = blank_patch((path, path), &text, head);
        assert_eq!(blanked, text.patch, "{path}");
        assert!(some_left, "{path}");
        let (_, some_left) = blank_patch((path, path), &clean, head);
        assert!(!some_left, "{path}");
    }
}

#[test]
fn a_patch_cut_off_part_way_through_a_line_is_still_blanked() {
    let text = PatchText {
        complete: false,
        ..patch("@@ -0,0 +1,3 @@\n+// MARK\n+a();\n+b(")
    };
    let head = Some("// MARK\na();\nb();\n");
    let (blanked, some_left) = blank_patch(("a.ts", "a.ts"), &text, head);
    assert_eq!(blanked, "@@ -0,0 +1,3 @@\n+       \n+a();");
    assert!(!some_left);
}

#[test]
fn prose_is_told_from_text_a_tool_reads() {
    for path in [
        "README.md",
        "docs/a.mdx",
        ".changeset/x.md",
        ".changes/unreleased/x.yaml",
        "a/changelog.d/12.fixed",
        "CHANGELOG",
        "CHANGELOG.org",
        "a/changes.yaml",
        "Release-Notes.html",
        "a/notes.txt",
    ] {
        assert!(is_prose(path), "{path}");
    }
    for path in [
        "requirements-dev.txt",
        "CMakeLists.txt",
        "src/history.rs",
        "src/changes.ts",
        "a/changelog.d/run.ts",
        ".changes/release.sh",
        "a.ts",
    ] {
        assert!(!is_prose(path), "{path}");
    }
}

/// A checkout with something of everything the copy has to leave behind.
fn checkout() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(dir.path().join("outside.ts"), "secret();\n").unwrap();
    fs::write(root.join("src/a.rs"), HEAD).unwrap();
    fs::write(root.join("CHANGELOG.md"), "MARK\n").unwrap();
    fs::write(root.join("build.zig"), "// left in\n").unwrap();
    fs::write(root.join("a.bin"), b"a\0b").unwrap();
    symlink("../outside.ts", root.join("out.ts")).unwrap();
    symlink("src", root.join("inside")).unwrap();
    symlink("CHANGELOG.md", root.join("notes.ts")).unwrap();
    sh(&root, &["init", "-q"]);
    sh(&root, &["add", "-A"]);
    sh(&root, &["commit", "-q", "-m", "MARK"]);
    fs::write(root.join("untracked.ts"), "a();\n").unwrap();
    dir
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type().unwrap().is_dir() {
            found.extend(
                files_in(&entry.path())
                    .iter()
                    .map(|f| format!("{name}/{f}")),
            );
        } else {
            found.push(name);
        }
    }
    found.sort();
    found
}

#[tokio::test]
async fn the_copy_holds_only_tracked_code_with_its_comments_blanked() {
    let dir = checkout();
    let repo = dir.path().join("repo");
    let files = tracked_files(&repo).await.unwrap();
    let made = copy_files(&repo, files, dir.path()).await.unwrap();
    let copy = made.path().join(COPY);
    assert_eq!(files_in(&copy), ["build.zig", "src/a.rs"]);
    let blanked = fs::read_to_string(copy.join("src/a.rs")).unwrap();
    assert!(!blanked.contains("MARK"));
    assert_eq!(blanked.lines().nth(5), Some("    b(2);"));
    assert_eq!(
        fs::read_to_string(copy.join("build.zig")).unwrap(),
        "// left in\n"
    );
}

/// A request can be dropped while the copy is still being written.
#[test]
fn a_copy_nobody_waits_for_any_more_is_removed() {
    let dir = checkout();
    let root = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    for i in 0..300 {
        fs::write(repo.join(format!("src/{i}.rs")), HEAD).unwrap();
    }
    sh(&repo, &["add", "-A"]);
    let made = || fs::read_dir(root.path()).unwrap().count();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let to = root.path().to_path_buf();
    let copying = runtime.spawn(async move {
        let files = tracked_files(&repo).await?;
        copy_files(&repo, files, &to).await
    });
    let within = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while made() == 0 {
        assert!(std::time::Instant::now() < within, "the copy never started");
        std::thread::yield_now();
    }
    copying.abort();
    // Waits for the thread that copies, which aborting doesn't stop.
    drop(runtime);
    assert_eq!(made(), 0);
}

#[tokio::test]
async fn sources_leave_prose_out_and_name_what_kept_its_comments() {
    let dir = checkout();
    let added = |path, text| source(path, "added", text);
    let blind = blind_sources(
        &dir.path().join("repo"),
        vec![
            added("CHANGELOG.md", "@@ -0,0 +1 @@\n+MARK\n"),
            added("build.zig", "@@ -0,0 +1 @@\n+// left in\n"),
            source("gone.ts", "deleted", "@@ -1 +0,0 @@\n-// MARK\n"),
            PatchSource {
                old_path: Some("was.ts".into()),
                ..source("now.md", "renamed", "@@ -1 +0,0 @@\n-// MARK\n")
            },
            PatchSource {
                old_path: Some("was.md".into()),
                ..source("still.md", "renamed", "@@ -1 +0,0 @@\n-MARK\n")
            },
            // Nothing a clean PR should be told about.
            added("ci.yml", "@@ -0,0 +1 @@\n+# a\n"),
            added("run.ts", "@@ -0,0 +1 @@\n+run();\n"),
            // Nobody knows what a comment is in these.
            added("SUMMARY.org", "@@ -0,0 +1 @@\n+run\n"),
            added("pr-requirements.txt", "@@ -0,0 +1 @@\n+run\n"),
            PatchSource {
                skim: Some("generated".into()),
                ..added("made.zig", "@@ -0,0 +1 @@\n+// a\n")
            },
        ],
    );
    let paths: Vec<&str> = blind.sources.iter().map(|s| s.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "build.zig",
            "gone.ts",
            "now.md",
            "ci.yml",
            "run.ts",
            "SUMMARY.org",
            "pr-requirements.txt",
            "made.zig"
        ]
    );
    let mut patches = Vec::new();
    for source in &blind.sources {
        patches.push((source.read)().await.unwrap().patch);
    }
    assert_eq!(
        patches[..2],
        ["@@ -0,0 +1 @@\n+// left in\n", "@@ -1 +0,0 @@\n-       \n"]
    );
    let left: Vec<String> = blind.not_blanked.lock().unwrap().iter().cloned().collect();
    assert_eq!(
        left,
        ["SUMMARY.org", "build.zig", "now.md", "pr-requirements.txt"]
    );
}
