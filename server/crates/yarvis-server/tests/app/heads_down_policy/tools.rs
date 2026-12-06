//! `tools.test.ts`: the chat's heads-down tools. The stop-time parsing cases
//! are `control.rs`'s, tested with it.

use std::collections::HashSet;

use chrono::{DateTime, Duration, Local, Timelike, Utc};
use yarvis_llm::generate::{Tool, ToolContext};
use yarvis_server::features::agents::run::select_tools;
use yarvis_server::features::chat::destructive_tools::always_confirm;
use yarvis_server::features::chat::tool_family::{ToolDeps, ToolFamily};
use yarvis_server::features::heads_down::control::{NOT_RUNNING, STOP_TIME_PASSED};
use yarvis_server::features::heads_down::policy::PASS_REFUSED_TOOLS;
use yarvis_server::features::heads_down::routines::Routines;
use yarvis_server::features::heads_down::service::get_active_run;
use yarvis_server::features::heads_down::tools::{tools, tools_with};

use super::*;

struct Chat {
    family: ToolFamily,
    dir: tempfile::TempDir,
}

/// The chat's tools, with routines read from and written to a temp folder.
fn chat(api: &Api) -> Chat {
    let dir = tempfile::tempdir().unwrap();
    let routines = Routines::with_dir(dir.path().join("routines"));
    Chat {
        family: tools_with(api.state.clone(), routines),
        dir,
    }
}

fn context() -> ToolContext {
    ToolContext {
        tool_call_id: "test".into(),
        messages: Arc::new(Vec::new()),
        cancel: CancellationToken::new(),
    }
}

fn named(family: &ToolFamily, name: &str) -> Arc<dyn Tool> {
    family
        .tools
        .iter()
        .find(|t| t.tool.spec().name == name)
        .unwrap_or_else(|| panic!("no tool {name}"))
        .tool
        .clone()
}

impl Chat {
    async fn call(&self, name: &str, input: Value) -> Value {
        named(&self.family, name)
            .execute(input, context())
            .await
            .unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    async fn refuses_input(&self, name: &str, input: Value) -> bool {
        named(&self.family, name)
            .execute(input, context())
            .await
            .is_err()
    }
}

#[tokio::test]
async fn wont_start_with_a_stop_time_already_passed() {
    let api = Api::new().await;
    let chat = chat(&api);
    let passed = (Utc::now() - Duration::minutes(1)).to_rfc3339();
    assert_eq!(
        chat.call("start_heads_down", json!({ "stopAt": passed }))
            .await,
        json!({ "error": STOP_TIME_PASSED })
    );
    assert!(get_active_run(api.db()).await.unwrap().is_none());
}

#[tokio::test]
async fn sets_a_stop_time_from_the_users_local_hh_mm_and_refuses_one_when_nothing_runs() {
    let api = Api::new().await;
    let chat = chat(&api);
    assert_eq!(
        chat.call("set_heads_down_stop_time", json!({ "stopAt": "19:00" }))
            .await,
        json!({ "error": NOT_RUNNING })
    );

    chat.call("start_heads_down", json!({})).await;
    let result = chat
        .call("set_heads_down_stop_time", json!({ "stopAt": "19:00" }))
        .await;
    let stop_at: DateTime<Utc> = result["stopAt"].as_str().unwrap().parse().unwrap();
    assert_eq!(stop_at.with_timezone(&Local).hour(), 19);
    assert!(stop_at > Utc::now());
    assert!(stop_at - Utc::now() <= Duration::hours(24));

    assert_eq!(
        chat.call("set_heads_down_stop_time", json!({ "stopAt": null }))
            .await,
        json!({ "stopAt": null })
    );
    assert!(
        chat.refuses_input("set_heads_down_stop_time", json!({ "stopAt": "7pm" }))
            .await
    );
}

#[tokio::test]
async fn reports_whether_it_is_paused_and_when_it_stops() {
    let api = Api::new().await;
    let chat = chat(&api);
    chat.call(
        "start_heads_down",
        json!({ "stopAt": "19:00", "focus": "  billing  " }),
    )
    .await;
    chat.call("pause_heads_down", json!({})).await;

    let status = chat.call("heads_down_status", json!({})).await;
    assert_eq!(status["running"], true);
    assert_eq!(status["paused"], true);
    assert_eq!(status["focus"], "billing");
    assert!(status["stopAt"].is_string());
}

#[tokio::test]
async fn says_so_when_there_is_nothing_to_pause_or_resume() {
    let api = Api::new().await;
    let chat = chat(&api);
    assert_eq!(
        chat.call("pause_heads_down", json!({})).await["paused"],
        false
    );
    let started = chat.call("start_heads_down", json!({})).await;
    assert_eq!(started["paused"], false);
    assert!(started["runId"].is_string());
    assert_eq!(
        chat.call("resume_heads_down", json!({})).await["resumed"],
        false
    );
    assert_eq!(
        chat.call("stop_heads_down", json!({})).await,
        json!({ "stopped": true })
    );
    assert_eq!(
        chat.call("stop_heads_down", json!({})).await["stopped"],
        false
    );
}

#[tokio::test]
async fn asks_the_user_before_writing_or_turning_one_on_and_a_pass_or_specialist_never_gets_either()
{
    let api = Api::without_db().await;
    let family = tools(&ToolDeps::for_metadata(&api.state));
    let confirmed = always_confirm(std::slice::from_ref(&family));
    for name in ["save_heads_down_routine", "set_heads_down_routine_enabled"] {
        assert!(confirmed.contains(name), "{name}");
        assert!(PASS_REFUSED_TOOLS.contains(&name), "{name}");
    }
    assert!(!confirmed.contains("list_heads_down_routines"));

    // Even a specialist file granting them as unattended doesn't get them.
    let ids =
        |names: &[&str]| -> Vec<String> { names.iter().map(|n| format!("builtin:{n}")).collect() };
    let selected = select_tools(
        &family.tools,
        &ids(&[
            "save_heads_down_routine",
            "set_heads_down_routine_enabled",
            "list_heads_down_routines",
        ]),
        &HashSet::new(),
        &ids(&["save_heads_down_routine", "set_heads_down_routine_enabled"]),
    );
    let names: Vec<String> = selected.iter().map(|t| t.spec().name.clone()).collect();
    assert_eq!(names, vec!["list_heads_down_routines"]);
}

#[tokio::test]
async fn writes_a_one_off_lists_it_with_its_body_and_turns_a_shipped_one_on() {
    let api = Api::new().await;
    let chat = chat(&api);
    let mut events = api.state.heads_down.hub.subscribe();
    let saved = chat
        .call(
            "save_heads_down_routine",
            json!({
                "name": "check-release",
                "description": "Checks the release channel",
                "once": true,
                "tools": ["slack_read_channel"],
                "config": { "channel": "#releases" },
                "body": "Read the release channel and tell me what shipped today.",
            }),
        )
        .await;
    assert_eq!(saved["ok"], true);
    assert_eq!(
        saved["path"],
        chat.dir
            .path()
            .join("routines/check-release.md")
            .display()
            .to_string()
    );
    assert!(events.try_recv().is_ok(), "the page hears about it");

    let all = chat.call("list_heads_down_routines", json!({})).await;
    let routines = all["routines"].as_array().unwrap();
    // Bodies only for the routine asked about, so a routine chat doesn't carry every one.
    assert!(routines.iter().all(|r| r.get("body").is_none()));

    let one = chat
        .call(
            "list_heads_down_routines",
            json!({ "name": "check-release" }),
        )
        .await;
    let routines = one["routines"].as_array().unwrap();
    let listed = routines
        .iter()
        .find(|r| r["name"] == "check-release")
        .unwrap();
    assert_eq!(listed["once"], true);
    assert_eq!(listed["every"], Value::Null);
    assert_eq!(listed["config"], json!({ "channel": "#releases" }));
    assert_eq!(
        listed["body"],
        "Read the release channel and tell me what shipped today."
    );
    assert_eq!(
        routines.iter().filter(|r| r.get("body").is_some()).count(),
        1
    );

    assert_eq!(
        chat.call(
            "set_heads_down_routine_enabled",
            json!({ "name": "review-prep", "enabled": true }),
        )
        .await,
        json!({ "ok": true, "enabled": true })
    );
    // The switch shows in the list, and the shipped routine stays shipped.
    let after = chat
        .call("list_heads_down_routines", json!({ "name": "review-prep" }))
        .await;
    let prep = after["routines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "review-prep")
        .unwrap()
        .clone();
    assert_eq!(prep["enabled"], true);
    assert_eq!(prep["source"], "builtin");
}

#[tokio::test]
async fn refuses_a_name_in_use_and_a_routine_that_isnt_there_as_answers_not_failures() {
    let api = Api::new().await;
    let chat = chat(&api);
    let routine = json!({
        "name": "review-prep",
        "description": "Mine",
        "every": "1d",
        "body": "Do it.",
    });
    let refused = chat.call("save_heads_down_routine", routine).await;
    assert_eq!(refused["ok"], false);
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("already exists")
    );
    let missing = chat
        .call(
            "set_heads_down_routine_enabled",
            json!({ "name": "no-such-routine", "enabled": true }),
        )
        .await;
    assert_eq!(missing["ok"], false);
}

#[tokio::test]
async fn refuses_a_routine_with_neither_a_cadence_nor_once_and_invisible_text() {
    let api = Api::new().await;
    let chat = chat(&api);
    let routine = json!({ "name": "x", "description": "x", "body": "Do it." });
    assert!(
        chat.refuses_input("save_heads_down_routine", routine.clone())
            .await
    );
    let mut with_every = routine.clone();
    with_every["every"] = json!("1d");
    assert_eq!(
        chat.call("save_heads_down_routine", with_every).await["ok"],
        true
    );
    let mut invisible = routine.clone();
    invisible["name"] = json!("y");
    invisible["once"] = json!(true);
    invisible["body"] = json!("Do\u{200b} it.");
    assert!(
        chat.refuses_input("save_heads_down_routine", invisible.clone())
            .await
    );
    invisible["body"] = json!("Do it.");
    invisible["config"] = json!({ "channel": ["#a", "#\u{200b}b"] });
    assert!(
        chat.refuses_input("save_heads_down_routine", invisible)
            .await
    );
}

#[tokio::test]
async fn schemas_match_the_sidecars() {
    let api = Api::without_db().await;
    let family = tools(&ToolDeps::for_metadata(&api.state));
    let path = format!(
        "{}/tests/fixtures/tool_schemas/headsDown.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let expected: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut names: Vec<String> = family
        .tools
        .iter()
        .map(|t| t.tool.spec().name.clone())
        .collect();
    names.sort();
    let mut want: Vec<String> = expected.as_object().unwrap().keys().cloned().collect();
    want.sort();
    assert_eq!(names, want);
    for tool in &family.tools {
        let spec = tool.tool.spec();
        let want = &expected[&spec.name];
        assert_eq!(
            spec.description.as_deref(),
            want["description"].as_str(),
            "{}",
            spec.name
        );
        assert_eq!(&spec.input_schema, &want["inputSchema"], "{}", spec.name);
    }
}
