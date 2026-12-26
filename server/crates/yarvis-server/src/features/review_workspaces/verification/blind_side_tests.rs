use std::fs;
use std::os::unix::fs::symlink;

use yarvis_agent_cli::stream_json::FileRead;

use super::*;
use crate::features::review_workspaces::patch_files::PatchText;

/// What a commit's own file list can name in a folder exported from it.
#[tokio::test]
async fn a_folder_with_no_git_data_is_read_from_the_files_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let export = dir.path().join("export");
    fs::create_dir_all(export.join("src")).unwrap();
    fs::write(export.join("src/a.ts"), "// MARK\na();\n").unwrap();
    fs::write(export.join("README.md"), "MARK\n").unwrap();
    fs::write(export.join("unlisted.ts"), "b();\n").unwrap();
    fs::write(dir.path().join("outside.ts"), "c();\n").unwrap();
    symlink("../outside.ts", export.join("link.ts")).unwrap();
    let outside = dir.path().join("outside.ts").to_string_lossy().into_owned();
    let listed = [
        "src/a.ts",
        "README.md",
        "gone.ts",
        "src",
        "link.ts",
        "../outside.ts",
        &outside,
    ];
    let text = PatchText {
        patch: "@@ -0,0 +1,2 @@\n+// MARK\n+a();\n".into(),
        complete: true,
        ..PatchText::default()
    };
    let source = PatchSource {
        path: "src/a.ts".into(),
        old_path: None,
        status: "added".into(),
        additions: 2,
        deletions: 0,
        binary: false,
        unavailable: None,
        skim: None,
        marked_by_pr: false,
        read: Arc::new(move || {
            let text = text.clone();
            Box::pin(async move { Ok(text) })
        }),
    };
    let files = listed.map(String::from).to_vec();
    let blind = BlindSide::prepare(dir.path(), &export, files, vec![source], "abc")
        .await
        .unwrap();

    let copy = PathBuf::from(blind.checkout());
    let names = |of: &Path| -> Vec<String> {
        let entries = fs::read_dir(of).unwrap().flatten();
        entries
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    };
    assert_eq!(names(&copy), ["src"]);
    assert!(!blind.folder_outside_readers("outside.ts").exists());
    assert_eq!(names(&copy.join("src")), ["a.ts"]);
    assert_eq!(
        fs::read_to_string(copy.join("src/a.ts")).unwrap(),
        "       \na();\n"
    );
    assert_eq!(blind.readers().count(), 1);
    let seen = blind.seen(&[json!({ "behaviours": [
        { "behaviour": "Calls a", "path": "src/a.ts", "line": 2, "quote": "a();", "minor": false },
    ] })]);
    let (id, behaviour) = &seen.behaviours[0];
    assert_eq!((id.as_str(), behaviour.line), ("B1", Some(2)));
    assert!(seen.notes().is_empty());
    assert!(!seen.may_have_more);
}

/// A changed file whose patch adds `line`.
fn adds(path: &str, line: String) -> PatchSource {
    let text = PatchText {
        patch: format!("@@ -0,0 +1 @@\n+{line}\n"),
        complete: true,
        ..PatchText::default()
    };
    PatchSource {
        path: path.into(),
        old_path: None,
        status: "modified".into(),
        additions: 1,
        deletions: 0,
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

async fn prepared(dir: &Path, sources: Vec<PatchSource>) -> BlindSide {
    let export = dir.join("export");
    fs::create_dir_all(&export).unwrap();
    BlindSide::prepare(dir, &export, vec![], sources, "abc")
        .await
        .unwrap()
}

#[tokio::test]
async fn code_the_readers_didnt_get_whole_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let skim = |path: &str, kind: &str| PatchSource {
        skim: Some(kind.into()),
        ..adds(path, "a();".into())
    };
    let sources = vec![
        adds("src/a.ts", "a();".into()),
        adds("src/long.ts", "a();".repeat(600)),
        skim("dist/app.js", "build output"),
        skim("vendor/data.json", "vendored"),
        skim("go.sum", "lockfile"),
    ];
    assert_eq!(
        prepared(dir.path(), sources).await.not_given_notes(),
        [
            "The blind reader wasn't given dist/app.js: vendored, built or minified.",
            "The blind reader saw only part of src/long.ts: too long.",
        ]
    );
}

#[tokio::test]
async fn only_the_readers_own_reads_count_as_read() {
    let dir = tempfile::tempdir().unwrap();
    let blind = prepared(dir.path(), vec![adds("src/a.ts", "a();".into())]).await;
    let patch = blind.index[0].patch_file.as_deref().unwrap();
    let read_by = |agent: &str| {
        let read = FileRead {
            path: format!("{}/{patch}", blind.context()),
            offset: None,
            limit: None,
            malformed: false,
            failed: false,
            subagent_id: Some("part-1".into()),
        };
        blind.unread_note(&RunActivity {
            answered_reads: vec![read],
            subagents: [("part-1".to_string(), agent.to_string())].into(),
            ..RunActivity::default()
        })
    };
    assert_eq!(read_by(READER), None);
    assert_eq!(
        read_by("reviewing the PR").as_deref(),
        Some("The blind reader didn't finish reading src/a.ts.")
    );
}

#[tokio::test]
async fn a_full_list_is_asked_for_the_rest_once_and_both_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let blind = prepared(dir.path(), vec![adds("src/a.ts", "a();".into())]).await;
    let listing = |from: usize, count: usize| {
        let behaviours: Vec<Value> = (from..from + count)
            .map(|i| json!({ "behaviour": format!("Does {i}"), "path": "src/a.ts" }))
            .collect();
        json!({ "behaviours": behaviours })
    };
    let Recheck { ask, settle } = ask_for_the_rest();
    assert_eq!(ask(&listing(0, MAX_BEHAVIOURS - 1)), None);
    // The reviewer's own answer.
    assert_eq!(ask(&json!({ "verdict": "pass" })), None);
    let full = listing(0, MAX_BEHAVIOURS);
    assert!(ask(&full).unwrap().contains("Does 11"));
    assert!(blind.seen(std::slice::from_ref(&full)).may_have_more);

    let both = settle(full.clone(), listing(MAX_BEHAVIOURS, 3));
    let seen = blind.seen(&[both]);
    assert_eq!(seen.behaviours.len(), MAX_BEHAVIOURS + 3);
    assert_eq!((seen.left_out, seen.may_have_more), (0, false));
    let still_full = settle(full, listing(MAX_BEHAVIOURS, MAX_BEHAVIOURS));
    assert!(blind.seen(&[still_full]).may_have_more);
}

#[test]
fn a_note_names_a_few_files_and_counts_the_rest() {
    assert_eq!(
        named(&["a", "b", "c", "d", "e"].map(String::from)),
        "a, b, c and 2 more"
    );
}
