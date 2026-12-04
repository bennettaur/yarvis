//! The `/api/cc` routes and the file readers behind them. The parser tests
//! are beside the parsers, in `features/cc/parse.rs`. The route tests mirror
//! `sidecar/src/cc/routes.test.ts`, which pins the same contract on the
//! sidecar.

use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, SystemTime};

use axum::http::StatusCode;
use serde_json::{Value, json};
use tempfile::TempDir;
use yarvis_server::features::cc::*;

use crate::common::features::Api;

struct Home {
    dir: TempDir,
    api: Api,
}

impl Home {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let api = Api::without_db().await.with_claude_home(dir.path());
        Self { dir, api }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.api.get(&format!("/api/cc{path}")).await
    }

    /// Writes a session file; a string is a raw line, anything else is JSON.
    fn session(&self, dir: &str, id: &str, lines: &[Value], mtime: Option<u64>) {
        let folder = self.path().join("projects").join(dir);
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join(format!("{id}.jsonl"));
        write_lines(&file, lines);
        if let Some(mtime) = mtime {
            set_mtime(&file, mtime);
        }
    }
}

fn write_lines(file: &Path, lines: &[Value]) {
    let text: Vec<String> = lines
        .iter()
        .map(|l| l.as_str().map_or_else(|| l.to_string(), str::to_string))
        .collect();
    fs::write(file, text.join("\n")).unwrap();
}

fn set_mtime(file: &Path, secs: u64) {
    File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

fn user_line() -> Value {
    json!({
        "type": "user",
        "sessionId": "s1",
        "timestamp": "2026-05-01T10:00:00Z",
        "cwd": "/Users/x/proj",
        "gitBranch": "main",
        "message": { "role": "user", "content": "first prompt" },
    })
}

#[tokio::test]
async fn requires_the_bearer_token() {
    let home = Home::new().await;
    let (status, _) = home
        .api
        .call_as(None, "GET", "/api/cc/projects", None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn lists_nothing_when_claude_has_no_data() {
    let home = Home::new().await;
    for path in ["/projects", "/plans", "/history", "/projects/nope/sessions"] {
        let (status, body) = home.get(path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(body, json!([]), "{path}");
    }
}

#[tokio::test]
async fn lists_projects_with_their_real_cwd_newest_first_skipping_empty_ones() {
    let home = Home::new().await;
    let at = |cwd: &str| {
        vec![{
            let mut line = user_line();
            line["cwd"] = json!(cwd);
            line
        }]
    };
    home.session(
        "-Users-x-old",
        "a",
        &at("/Users/x/old"),
        Some(1_700_000_000),
    );
    home.session(
        "-Users-x-new",
        "b",
        &at("/Users/x/new"),
        Some(1_700_100_000),
    );
    home.session(
        "-Users-x-new",
        "c",
        &at("/Users/x/newer"),
        Some(1_700_200_000),
    );
    // No cwd recorded: the directory name is decoded instead.
    home.session(
        "-Users-x-bare",
        "d",
        &[json!({ "type": "last-prompt", "lastPrompt": "p" })],
        Some(1_600_000_000),
    );
    fs::create_dir_all(home.path().join("projects/empty")).unwrap();
    fs::write(home.path().join("projects/stray.txt"), "x").unwrap();
    fs::create_dir_all(home.path().join("projects/notes")).unwrap();
    fs::write(home.path().join("projects/notes/readme.md"), "x").unwrap();

    let (status, body) = home.get("/projects").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!([
            {
                "dir": "-Users-x-new",
                "path": "/Users/x/newer",
                "sessionCount": 2,
                "updatedAt": "2023-11-17T05:46:40.000Z",
            },
            {
                "dir": "-Users-x-old",
                "path": "/Users/x/old",
                "sessionCount": 1,
                "updatedAt": "2023-11-14T22:13:20.000Z",
            },
            {
                "dir": "-Users-x-bare",
                "path": "/Users/x/bare",
                "sessionCount": 1,
                "updatedAt": "2020-09-13T12:26:40.000Z",
            },
        ])
    );
}

#[tokio::test]
async fn summarizes_a_projects_sessions_newest_first() {
    let home = Home::new().await;
    home.session(
        "p",
        "s1",
        &[
            json!({ "type": "custom-title", "customTitle": "My Session", "sessionId": "s1" }),
            user_line(),
            json!({
                "type": "assistant",
                "sessionId": "s1",
                "timestamp": "2026-05-01T10:01:00Z",
                "message": { "role": "assistant", "content": [{ "type": "text", "text": "hello" }] },
            }),
            json!({ "type": "last-prompt", "lastPrompt": "final prompt", "sessionId": "s1" }),
            json!("definitely not json{"),
        ],
        None,
    );
    // No sessionId on any line: the file name stands in.
    home.session(
        "p",
        "nameless",
        &[json!({
            "type": "user",
            "timestamp": "2026-06-01T00:00:00Z",
            "message": { "role": "user", "content": "x" },
        })],
        None,
    );
    home.session("p", "empty", &[], None);
    fs::write(home.path().join("projects/p/notes.txt"), "not a session").unwrap();

    let (status, body) = home.get("/projects/p/sessions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!([
            {
                "id": "nameless",
                "title": null,
                "firstPrompt": "x",
                "lastPrompt": null,
                "messageCount": 1,
                "cwd": null,
                "gitBranch": null,
                "startedAt": "2026-06-01T00:00:00Z",
                "updatedAt": "2026-06-01T00:00:00Z",
            },
            {
                "id": "s1",
                "title": "My Session",
                "firstPrompt": "first prompt",
                "lastPrompt": "final prompt",
                "messageCount": 2,
                "cwd": "/Users/x/proj",
                "gitBranch": "main",
                "startedAt": "2026-05-01T10:00:00Z",
                "updatedAt": "2026-05-01T10:01:00Z",
            },
            {
                "id": "empty",
                "title": null,
                "firstPrompt": null,
                "lastPrompt": null,
                "messageCount": 0,
                "cwd": null,
                "gitBranch": null,
                "startedAt": null,
                "updatedAt": null,
            },
        ])
    );
}

#[tokio::test]
async fn returns_a_sessions_transcript() {
    let home = Home::new().await;
    home.session(
        "p",
        "s1",
        &[
            user_line(),
            json!({
                "type": "assistant",
                "timestamp": "2026-05-01T10:01:00Z",
                "message": {
                    "role": "assistant",
                    "content": [
                        { "type": "text", "text": "hello" },
                        { "type": "tool_use", "name": "Bash" },
                    ],
                },
            }),
            json!({ "type": "assistant", "message": { "role": "assistant", "content": [{ "type": "tool_use" }] } }),
            json!({ "type": "assistant", "message": { "content": [] } }),
            json!({ "type": "user", "message": { "content": "no timestamp, no role" } }),
            json!({ "type": "last-prompt", "lastPrompt": "skipped" }),
        ],
        None,
    );
    let (status, body) = home.get("/projects/p/sessions/s1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!([
            { "role": "user", "text": "first prompt", "timestamp": "2026-05-01T10:00:00Z" },
            { "role": "assistant", "text": "hello\n[tool: Bash]", "timestamp": "2026-05-01T10:01:00Z" },
            { "role": "assistant", "text": "[tool: ?]", "timestamp": null },
            { "role": "user", "text": "no timestamp, no role", "timestamp": null },
        ])
    );
}

#[tokio::test]
async fn answers_400_for_a_transcript_that_does_not_exist() {
    let home = Home::new().await;
    let (status, body) = home.get("/projects/p/sessions/missing").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "invalid session" }));
}

/// Names a request can carry that no file has: the route answers 400.
const UNSAFE_NAMES: [&str; 4] = ["...", "a%00b", "a%20b", "%C3%A9"];

/// Names `native_guard` stops before the route, as it does for the proxy:
/// dot segments and encoded separators.
const GUARDED_NAMES: [&str; 7] = [
    "..",
    ".",
    "a%2Fb",
    "a%5Cb",
    "..%2Fsecret",
    "%2E%2E%2Fsecret",
    "p%2F..%2F..%2Fsecret",
];

#[tokio::test]
async fn refuses_project_and_session_names_that_could_leave_the_directory() {
    let home = Home::new().await;
    // A file an escape would find, beside the projects directory.
    fs::write(home.path().join("secret.jsonl"), user_line().to_string()).unwrap();
    home.session("p", "s1", &[user_line()], None);

    for name in UNSAFE_NAMES {
        let (status, body) = home.get(&format!("/projects/{name}/sessions")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "project {name}");
        assert_eq!(body, json!({ "error": "invalid project" }), "{name}");
        let (status, body) = home.get(&format!("/projects/p/sessions/{name}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "session {name}");
        assert_eq!(body, json!({ "error": "invalid session" }), "{name}");
    }
    for name in GUARDED_NAMES {
        for path in [
            format!("/projects/{name}/sessions"),
            format!("/projects/p/sessions/{name}"),
            format!("/projects/{name}/sessions/s1"),
        ] {
            let (status, body) = home.get(&path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(body, json!({ "error": "not found" }), "{path}");
        }
    }
}

/// What the route's own check does with a name, whatever sits in front of it.
#[tokio::test]
async fn the_service_refuses_names_that_could_leave_the_directory() {
    let home = Home::new().await;
    fs::write(home.path().join("secret.jsonl"), user_line().to_string()).unwrap();
    fs::write(home.path().join("secret.md"), "# secret").unwrap();
    fs::create_dir_all(home.path().join("plans")).unwrap();
    home.session("p", "s1", &[user_line()], None);

    for name in [
        "..",
        "../secret",
        "a/b",
        "/etc",
        "a\\b",
        "",
        "a\0b",
        "...",
        "~",
        "é",
    ] {
        assert!(list_sessions(home.path(), name).await.is_err(), "{name:?}");
        assert!(
            list_session_files(home.path(), name).await.is_err(),
            "{name:?}"
        );
        assert!(
            get_transcript(home.path(), name, "s1").await.is_err(),
            "{name:?}"
        );
        assert!(
            get_transcript(home.path(), "p", name).await.is_err(),
            "{name:?}"
        );
        assert!(
            get_plan(home.path(), &format!("{name}.md")).await.is_err(),
            "{name:?}"
        );
    }
    // `..` as the id would name `p/...jsonl`, never `secret.jsonl`; `../secret`
    // is what would reach it.
    assert!(get_transcript(home.path(), "p", "../secret").await.is_err());
    assert!(get_plan(home.path(), "../secret.md").await.is_err());
    assert!(get_plan(home.path(), "secret").await.is_err());
    // A lone dot is the projects directory itself, which is inside it.
    assert_eq!(list_sessions(home.path(), ".").await.unwrap(), []);
    assert_eq!(
        get_transcript(home.path(), "p", "s1").await.unwrap().len(),
        1
    );
    // The identifiers `read_session_activity_by_id` builds are held to the same rule.
    assert!(
        read_session_activity_by_id(home.path(), "/x", "../secret", 5)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_session_that_is_a_directory_is_skipped_in_the_list_and_refused_as_a_transcript() {
    let home = Home::new().await;
    fs::create_dir_all(home.path().join("projects/p/trap.jsonl")).unwrap();
    home.session("p", "ok", &[user_line()], None);
    let (_, body) = home.get("/projects/p/sessions").await;
    assert_eq!(body.as_array().unwrap().len(), 1);
    let (status, _) = home.get("/projects/p/sessions/trap").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn takes_empty_timestamps_as_unset_when_a_later_line_has_one() {
    let home = Home::new().await;
    let line = |ts: &str| json!({ "type": "user", "timestamp": ts });
    home.session(
        "p",
        "ts",
        &[
            line(""),
            line("2026-05-01T10:00:00Z"),
            line("2026-05-01T09:00:00Z"),
        ],
        None,
    );
    home.session("p", "only-empty", &[line("")], None);
    let (_, body) = home.get("/projects/p/sessions").await;
    let by_id = |id: &str| {
        body.as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(by_id("ts")["startedAt"], "2026-05-01T09:00:00Z");
    assert_eq!(by_id("ts")["updatedAt"], "2026-05-01T10:00:00Z");
    assert_eq!(by_id("only-empty")["startedAt"], "");
}

#[tokio::test]
async fn accepts_a_session_id_ending_in_a_dot() {
    let home = Home::new().await;
    fs::create_dir_all(home.path().join("projects/p")).unwrap();
    fs::write(
        home.path().join("projects/p/a..jsonl"),
        user_line().to_string(),
    )
    .unwrap();
    let (status, body) = home.get("/projects/p/sessions/a.").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 1);
}

/// `~/.claude` is the user's own, so a link in it is followed, as in the
/// sidecar. Pinned here so refusing links later is a decision.
#[cfg(unix)]
#[tokio::test]
async fn follows_a_symlinked_session_file_and_plan() {
    let home = Home::new().await;
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("real.jsonl"), user_line().to_string()).unwrap();
    fs::write(outside.path().join("real.md"), "# Linked\n").unwrap();
    fs::create_dir_all(home.path().join("projects/p")).unwrap();
    fs::create_dir_all(home.path().join("plans")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("real.jsonl"),
        home.path().join("projects/p/link.jsonl"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("real.md"),
        home.path().join("plans/link.md"),
    )
    .unwrap();

    let (status, body) = home.get("/projects/p/sessions/link").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["text"], "first prompt");
    let (_, body) = home.get("/plans/link.md").await;
    assert_eq!(body, json!({ "name": "link.md", "content": "# Linked\n" }));
}

#[tokio::test]
async fn a_directory_named_like_a_plan_is_refused_and_left_out_of_the_list() {
    let home = Home::new().await;
    fs::create_dir_all(home.path().join("plans/x.md")).unwrap();
    fs::write(home.path().join("plans/ok.md"), "# Ok").unwrap();
    let (status, body) = home.get("/plans/x.md").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({ "error": "invalid plan" }));
    // The sidecar's list failed with a 500 here; this one skips it.
    let (status, body) = home.get("/plans").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn lists_plans_with_their_titles_newest_first() {
    let home = Home::new().await;
    let plans = home.path().join("plans");
    fs::create_dir_all(&plans).unwrap();
    for (name, content, mtime) in [
        ("old.md", "intro\n# The Plan\nbody", 1_700_000_000),
        ("new.md", "no heading", 1_700_100_000),
        ("crlf.md", "# Windows\r\nbody", 1_700_050_000),
    ] {
        fs::write(plans.join(name), content).unwrap();
        set_mtime(&plans.join(name), mtime);
    }
    fs::write(plans.join("sub.txt"), "ignored").unwrap();

    let (status, body) = home.get("/plans").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!([
            { "name": "new.md", "title": null, "updatedAt": "2023-11-16T02:00:00.000Z", "size": 10 },
            { "name": "crlf.md", "title": null, "updatedAt": "2023-11-15T12:06:40.000Z", "size": 15 },
            { "name": "old.md", "title": "The Plan", "updatedAt": "2023-11-14T22:13:20.000Z", "size": 21 },
        ])
    );
}

#[tokio::test]
async fn returns_a_plans_content() {
    let home = Home::new().await;
    fs::create_dir_all(home.path().join("plans")).unwrap();
    fs::write(home.path().join("plans/a.md"), "# A\nbody\n").unwrap();
    let (status, body) = home.get("/plans/a.md").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "name": "a.md", "content": "# A\nbody\n" }));
}

#[tokio::test]
async fn refuses_plan_names_that_are_not_plain_markdown_files() {
    let home = Home::new().await;
    fs::create_dir_all(home.path().join("plans")).unwrap();
    fs::write(home.path().join("plans/a.txt"), "x").unwrap();
    fs::write(home.path().join("secret.md"), "x").unwrap();
    for name in [
        "a.txt",
        "missing.md",
        "...",
        "a%00.md",
        "a.md%20",
        "a%20.md",
    ] {
        let (status, body) = home.get(&format!("/plans/{name}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(body, json!({ "error": "invalid plan" }), "{name}");
    }
    for name in [
        "..",
        ".",
        "a%2Fb.md",
        "..%2Fsecret.md",
        "%2E%2E%2Fsecret.md",
    ] {
        let (status, _) = home.get(&format!("/plans/{name}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{name}");
    }
}

mod history {
    use super::*;

    fn entry(display: &str, project: Option<&str>, timestamp: Option<Value>) -> Value {
        json!({ "display": display, "project": project, "timestamp": timestamp })
    }

    async fn home_with_history() -> Home {
        let home = Home::new().await;
        let lines = [
            json!({ "display": "one", "project": "/a", "timestamp": 1 }),
            json!("garbage"),
            json!({ "display": "two", "project": "/b", "timestamp": 2 }),
            json!({ "display": "three", "project": "/a", "timestamp": 3 }),
            json!({ "display": 4, "project": 5, "timestamp": "6" }),
            json!(""),
        ];
        write_lines(&home.path().join("history.jsonl"), &lines);
        home
    }

    async fn displays(home: &Home, query: &str) -> Vec<String> {
        let (status, body) = home.get(&format!("/history{query}")).await;
        assert_eq!(status, StatusCode::OK, "{query}");
        body.as_array()
            .unwrap()
            .iter()
            .map(|e| e["display"].as_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test]
    async fn returns_entries_newest_first_50_at_most_by_default() {
        let home = home_with_history().await;
        let (status, body) = home.get("/history").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!([
                entry("", None, None),
                entry("three", Some("/a"), Some(json!(3))),
                entry("two", Some("/b"), Some(json!(2))),
                entry("one", Some("/a"), Some(json!(1))),
            ])
        );
    }

    #[tokio::test]
    async fn limits_filters_by_project_and_falls_back_on_an_unreadable_limit() {
        let home = home_with_history().await;
        assert_eq!(displays(&home, "?limit=2").await, ["", "three"]);
        assert!(displays(&home, "?limit=0").await.is_empty());
        assert_eq!(displays(&home, "?limit=abc").await.len(), 4);
        assert_eq!(displays(&home, "?limit=1.9").await.len(), 1);
        assert_eq!(displays(&home, "?project=%2Fa").await, ["three", "one"]);
        assert_eq!(displays(&home, "?project=%2Fa&limit=1").await, ["three"]);
        assert_eq!(displays(&home, "?project=").await.len(), 4);
        assert!(displays(&home, "?project=%2Fnone").await.is_empty());
        // `slice(0, -1)` drops the oldest, and the sidecar let it through.
        assert_eq!(displays(&home, "?limit=-1").await, ["", "three", "two"]);
    }
}

// The service functions other modules will call once they move.

#[tokio::test]
async fn names_a_projects_session_files_newest_first() {
    let home = Home::new().await;
    home.session("p", "old", &[user_line()], Some(1_700_000_000));
    home.session("p", "new", &[user_line(), user_line()], Some(1_700_100_000));
    fs::write(home.path().join("projects/p/notes.txt"), "x").unwrap();

    let files = list_session_files(home.path(), "p").await.unwrap();
    let names: Vec<_> = files.iter().map(|f| f.session_id.as_str()).collect();
    assert_eq!(names, ["new", "old"]);
    assert_eq!(files[0].mtime_ms, 1_700_100_000_000.0);
    assert!(files[0].bytes > files[1].bytes);
    assert_eq!(
        latest_session_file(home.path(), "p").await.unwrap(),
        Some(files[0].clone())
    );
    assert_eq!(
        latest_session_file(home.path(), "none").await.unwrap(),
        None
    );
    assert!(list_session_files(home.path(), "..").await.is_err());
}

#[tokio::test]
async fn reads_a_sessions_recent_activity_from_its_working_directory() {
    let home = Home::new().await;
    let cwd = "/Users/me/ws/fix-the-api";
    home.session(
        &cc_project_dir_for(cwd),
        "s1",
        &[
            json!({ "type": "user", "message": { "role": "user", "content": "rebuild the client" } }),
            json!({
                "type": "assistant",
                "message": { "role": "assistant", "content": [{ "type": "text", "text": "Clearing build first." }] },
            }),
        ],
        None,
    );
    let activity = read_session_activity_by_id(home.path(), cwd, "s1", 5)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(activity.prompts[0].text, "rebuild the client");
    assert_eq!(
        activity.last_reply.map(|r| r.text).as_deref(),
        Some("Clearing build first.")
    );
    // No such session, or an id that can't be one.
    for id in ["missing", "../s1", ""] {
        assert!(
            read_session_activity_by_id(home.path(), cwd, id, 5)
                .await
                .unwrap()
                .is_none(),
            "{id:?}"
        );
    }
}

#[tokio::test]
async fn reads_only_the_tail_of_a_long_transcript_and_drops_the_partial_first_line() {
    let home = Home::new().await;
    let project = "p";
    let folder = home.path().join("projects").join(project);
    fs::create_dir_all(&folder).unwrap();
    let prompt = |text: &str| {
        json!({ "type": "user", "message": { "role": "user", "content": text } }).to_string()
    };
    // Past 4 MiB of old prompts, then one recent one.
    let filler = prompt(&"x".repeat(1024));
    let mut text = String::new();
    while text.len() < 5 * 1024 * 1024 {
        text.push_str(&filler);
        text.push('\n');
    }
    text.push_str(&prompt("recent"));
    fs::write(folder.join("big.jsonl"), &text).unwrap();

    let info = latest_session_file(home.path(), project)
        .await
        .unwrap()
        .unwrap();
    let activity = read_session_activity(home.path(), project, &info, 3)
        .await
        .unwrap();
    let texts: Vec<_> = activity.prompts.iter().map(|p| p.text.len()).collect();
    assert_eq!(texts, [1024, 1024, "recent".len()]);
}
