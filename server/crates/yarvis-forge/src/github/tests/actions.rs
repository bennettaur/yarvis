//! GitHub Actions jobs and their logs.

use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::github::errors::FailureReason;
use crate::github::test_support::*;
use crate::github::transport::HttpRequest;

const BLOB: &str = "https://productionresultssa1.blob.core.windows.net/logs/job-7.txt?sig=abc";

/// Every request the fake saw, so a test can check what was sent where.
fn recorder() -> Arc<Mutex<Vec<HttpRequest>>> {
    Arc::new(Mutex::new(Vec::new()))
}

#[tokio::test]
async fn reads_a_job_with_its_steps() {
    let gh = client(|request| {
        assert_eq!(path_of(&request), "/repos/o/r/actions/jobs/7");
        ok_json(&json!({
            "id": 7,
            "name": "test",
            "conclusion": "failure",
            "html_url": "https://github.com/o/r/actions/runs/1/job/7",
            "steps": [
                { "number": 1, "name": "Set up job", "conclusion": "success",
                  "started_at": "2026-01-01T10:00:00Z", "completed_at": "2026-01-01T10:00:02Z" },
                { "number": 2, "name": "Run tests", "conclusion": "failure",
                  "started_at": "2026-01-01T10:00:02Z", "completed_at": null },
            ],
        }))
    });
    let job = gh.actions_job("o", "r", 7).await.unwrap();
    assert_eq!(job.name, "test");
    assert_eq!(job.conclusion.as_deref(), Some("failure"));
    assert_eq!(job.steps.len(), 2);
    assert_eq!(job.steps[1].name, "Run tests");
    assert_eq!(job.steps[1].completed_at, None);
}

#[tokio::test]
async fn a_check_run_from_another_app_is_not_found() {
    let gh = client(|_| json_response(404, &json!({ "message": "Not Found" })));
    let error = gh.actions_job("o", "r", 7).await.unwrap_err();
    assert_eq!(error.reason(), Some(FailureReason::NotFound));
}

#[tokio::test]
async fn follows_the_redirect_to_log_storage_without_the_token() {
    let seen = recorder();
    let log = seen.clone();
    let gh = client(move |request| {
        log.lock().unwrap().push(request.clone());
        if request.url == BLOB {
            response(200, "line one\nline two\n")
        } else {
            assert_eq!(path_of(&request), "/repos/o/r/actions/jobs/7/logs");
            with_headers(response(302, ""), &[("location", BLOB)])
        }
    });
    let text = gh.actions_job_log("o", "r", 7).await.unwrap();
    assert_eq!(text, "line one\nline two\n");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(header_of(&seen[0], "authorization").is_some());
    // The signed link is the credential; GitHub's token never goes to storage.
    assert_eq!(header_of(&seen[1], "authorization"), None);
}

#[tokio::test]
async fn refuses_a_redirect_off_githubs_log_storage() {
    for location in [
        "https://evil.example.com/log.txt",
        "http://productionresultssa1.blob.core.windows.net/log.txt",
        "https://blob.core.windows.net.example.com/log.txt",
        "not a url",
    ] {
        let seen = recorder();
        let log = seen.clone();
        let gh = client(move |request| {
            log.lock().unwrap().push(request.clone());
            with_headers(response(302, ""), &[("location", location)])
        });
        let error = gh.actions_job_log("o", "r", 7).await.unwrap_err();
        assert!(
            error.to_string().contains("wasn't fetched"),
            "{location}: {error}"
        );
        assert_eq!(seen.lock().unwrap().len(), 1, "{location}");
    }
}

#[tokio::test]
async fn reports_logs_github_no_longer_keeps() {
    let gh = client(|_| json_response(410, &json!({ "message": "Gone" })));
    assert!(gh.actions_job_log("o", "r", 7).await.is_err());
}
