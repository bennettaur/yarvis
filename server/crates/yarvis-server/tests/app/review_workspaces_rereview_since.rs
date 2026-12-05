//! The since-review and commit reads, ported from the since-review tests in
//! `sidecar/src/reviewWorkspaces/reviewMarks.test.ts`.

use axum::http::StatusCode;
use serde_json::Value;
use yarvis_server::features::pr::review_marks::{
    ReviewMarkInput, ReviewMarkSource, latest_review_mark,
};
use yarvis_server::features::pr::types::ViewerReview;
use yarvis_server::features::review_workspaces::review_marks::mark_reviewed;

use super::fixture::sh;
use super::{Env, github};

fn shas_and_new(commits: &Value) -> Vec<(String, bool)> {
    commits
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["sha"].as_str().unwrap().to_string(),
                c["isNew"].as_bool().unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn reads_a_review_made_on_the_provider_and_shows_what_changed_since_it_after_a_push() {
    let env = Env::new().await;
    let ready = env.ready_pr().await;
    let reviewed = ready.head_sha.clone();
    *env.marks.reviews.lock().unwrap() = vec![ViewerReview {
        head_sha: reviewed.clone(),
        merge_base_sha: None,
        submitted_at: chrono::Utc::now().to_rfc3339(),
    }];
    let pushed = env
        .remote
        .push_to_pr("src/added.ts", "export const added = true;\n");
    env.refresh(&ready).await;
    let base = ready.base();

    let since = env.get_ok(&format!("{base}/since-review")).await;
    assert_eq!(since["fromHeadSha"], reviewed.as_str());
    assert_eq!(since["toHeadSha"], pushed.as_str());
    assert_eq!(since["rebased"], false);
    let files = since["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0]["path"], "src/added.ts");
    assert_eq!(files[0]["status"], "added");
    assert_eq!(files[0]["additions"], 1);
    assert_eq!(
        shas_and_new(&since["commits"]),
        [(pushed, true), (reviewed, false)]
    );
    // The merge-base worked out for the provider's mark is kept on it.
    let mark = latest_review_mark(env.api.db(), &github(1))
        .await
        .unwrap()
        .expect("a mark");
    assert!(mark.merge_base_sha.is_some_and(|s| s.len() == 40));

    let file = env
        .get_ok(&format!("{base}/since-review/file?path=src/added.ts"))
        .await;
    assert_eq!(file["original"], Value::Null);
    assert!(
        file["modified"]["content"]
            .as_str()
            .unwrap()
            .contains("added = true")
    );
    assert!(
        file["patch"]
            .as_str()
            .unwrap()
            .contains("+export const added = true;")
    );
    let (status, _) = env
        .call("GET", &format!("{base}/since-review/file?path=src/a.ts"))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn lists_commits_with_what_is_new_since_an_explicit_from_and_diffs_one() {
    let env = Env::new().await;
    let ready = env.ready_pr().await;
    let first = ready.head_sha.clone();
    env.mark_here(&ready).await;
    let pushed = env.remote.push_to_pr("src/a.ts", "export const a = 3;\n");
    env.refresh(&ready).await;
    // A later review makes `from` the only way back to the first.
    mark_reviewed(
        &env.api.state,
        ReviewMarkInput {
            pr_ref: github(1),
            head_sha: pushed.clone(),
            base_sha: None,
            merge_base_sha: None,
            source: ReviewMarkSource::Review,
        },
    )
    .await
    .expect("recorded");
    let base = ready.base();

    let listed = env.get_ok(&format!("{base}/commits?from={first}")).await;
    assert_eq!(listed["fromHeadSha"], first.as_str());
    assert_eq!(
        shas_and_new(&listed["commits"]),
        [(pushed.clone(), true), (first.clone(), false)]
    );

    let files = env.get_ok(&format!("{base}/commits/{pushed}/diff")).await;
    assert_eq!(files["parentSha"], first.as_str());
    let paths: Vec<&str> = files["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["src/a.ts"]);
    let diff = env
        .get_ok(&format!("{base}/commits/{pushed}/diff?path=src/a.ts"))
        .await;
    assert!(
        diff["original"]["content"]
            .as_str()
            .unwrap()
            .contains("a = 2")
    );
    assert!(
        diff["patch"]
            .as_str()
            .unwrap()
            .contains("+export const a = 3;")
    );
}

#[tokio::test]
async fn without_a_mark_commits_list_with_nothing_flagged_new() {
    let env = Env::new().await;
    let ready = env.ready_pr().await;
    let listed = env.get_ok(&format!("{}/commits", ready.base())).await;
    assert_eq!(listed["fromHeadSha"], Value::Null);
    let commits = listed["commits"].as_array().unwrap();
    assert!(!commits.is_empty());
    assert!(commits.iter().all(|c| c["isNew"] == false));
}

#[tokio::test]
async fn validates_shas_and_paths() {
    let env = Env::new().await;
    let ready = env.ready_pr().await;
    let (base, head) = (ready.base(), ready.head_sha.clone());
    let status = |path: String| {
        let env = &env;
        async move { env.call("GET", &path).await.0 }
    };
    let bad = StatusCode::BAD_REQUEST;
    assert_eq!(status(format!("{base}/since-review?from=main")).await, bad);
    assert_eq!(status(format!("{base}/commits?from=HEAD~1")).await, bad);
    assert_eq!(status(format!("{base}/commits/HEAD/diff")).await, bad);
    assert_eq!(
        status(format!(
            "{base}/since-review/file?path=../etc/passwd&from={head}"
        ))
        .await,
        bad
    );
    assert_eq!(
        status(format!("{base}/commits/{head}/diff?path=a//b")).await,
        bad
    );
    // A commit outside the PR's own range, like the base branch's.
    let main_tip = sh(&env.remote.work, &["rev-parse", "main"])
        .trim()
        .to_string();
    assert_eq!(
        status(format!("{base}/commits/{main_tip}/diff")).await,
        StatusCode::NOT_FOUND
    );
    // Only a commit a review was recorded at can be compared from, even a real one.
    for path in ["since-review", "since-review/file", "commits"] {
        let query = if path == "since-review/file" {
            "path=src/a.ts&"
        } else {
            ""
        };
        for from in ["b".repeat(40), main_tip.clone(), head.clone()] {
            assert_eq!(
                status(format!("{base}/{path}?{query}from={from}")).await,
                bad,
                "{path} from {from}"
            );
        }
    }
}

#[tokio::test]
async fn ignores_a_recorded_merge_base_that_isnt_one_of_the_reviewed_commit() {
    let env = Env::new().await;
    let ready = env.ready_pr().await;
    // main's tip is a commit, but not an ancestor of the PR head.
    let main_tip = sh(&env.remote.work, &["rev-parse", "main"])
        .trim()
        .to_string();
    mark_reviewed(
        &env.api.state,
        ReviewMarkInput {
            pr_ref: github(1),
            head_sha: ready.head_sha.clone(),
            base_sha: None,
            merge_base_sha: Some(main_tip.clone()),
            source: ReviewMarkSource::Review,
        },
    )
    .await
    .expect("recorded");
    env.remote
        .push_to_pr("src/added.ts", "export const added = true;\n");
    env.refresh(&ready).await;
    let since = env.get_ok(&format!("{}/since-review", ready.base())).await;
    assert_ne!(since["fromMergeBase"], main_tip.as_str());
    let paths: Vec<&str> = since["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["src/added.ts"]);
}

#[tokio::test]
async fn lists_binary_and_too_large_files_with_no_counts_and_reads_neither() {
    let env = Env::new().await;
    let ready = env.ready_pr().await;
    env.mark_here(&ready).await;
    env.remote.push_to_pr("image.bin", "\u{0}new bytes\u{0}");
    env.remote
        .push_to_pr("huge.txt", &format!("{}\n", "w".repeat(99)).repeat(20_001));
    env.refresh(&ready).await;
    let base = ready.base();

    let since = env.get_ok(&format!("{base}/since-review")).await;
    let files: Vec<(&str, bool, bool, u64)> = since["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["path"].as_str().unwrap(),
                f["binary"].as_bool().unwrap(),
                f["tooLarge"].as_bool().unwrap(),
                f["additions"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        files,
        [("huge.txt", false, true, 0), ("image.bin", true, false, 0)]
    );
    for (path, too_large) in [("huge.txt", true), ("image.bin", false)] {
        let file = env
            .get_ok(&format!("{base}/since-review/file?path={path}"))
            .await;
        assert_eq!(file["path"], path);
        assert_eq!(file["mode"], "direct");
        assert_eq!(file["original"], Value::Null);
        assert_eq!(file["modified"], Value::Null);
        assert_eq!(file["patch"], "");
        assert_eq!(file["tooLarge"], too_large);
    }
}
