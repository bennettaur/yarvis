use std::fs;
use std::os::unix::fs::symlink;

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
}

#[test]
fn a_note_names_a_few_files_and_counts_the_rest() {
    assert_eq!(
        named(&["a", "b", "c", "d", "e"].map(String::from)),
        "a, b, c and 2 more"
    );
}
