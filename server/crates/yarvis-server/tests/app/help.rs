//! Tests for the in-app guide; the docs tests are unit tests in
//! `features/help/docs.rs`.

use std::sync::Arc;

use serde_json::{Value, json};
use yarvis_llm::generate::ToolContext;
use yarvis_server::features::chat::tool_family::ToolDeps;
use yarvis_server::features::help::tools::tools;
use yarvis_server::secret_blob::{SecretBlob, Store};
use yarvis_server::secret_store::memory::MemoryBackend;
use yarvis_server::settings::SettingsStore;

use crate::common::features::Api;

struct Guide {
    api: Api,
    _dir: tempfile::TempDir,
}

/// An app whose settings file and secrets store hold `settings` and `secrets`.
async fn guide(settings: Value, secrets: Value) -> Guide {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(&path, settings.to_string()).unwrap();
    let settings = SettingsStore::new(path);
    let mut api = Api::new().await;
    api.state.secrets = SecretBlob::with_store(
        Store {
            label: "the test store",
            backend: MemoryBackend::holding(&secrets.to_string()),
        },
        settings.clone(),
    );
    api.state.settings = settings;
    Guide { api, _dir: dir }
}

async fn call(guide: &Guide, name: &str, input: Value) -> Value {
    let family = tools(&ToolDeps::for_metadata(&guide.api.state));
    let tool = family
        .tools
        .iter()
        .find(|t| t.tool.spec().name == name)
        .unwrap()
        .tool
        .clone();
    tool.execute(
        input,
        ToolContext {
            tool_call_id: "test".into(),
            messages: Arc::new(Vec::new()),
            cancel: tokio_util::sync::CancellationToken::new(),
        },
    )
    .await
    .unwrap()
}

async fn status(settings: Value, secrets: Value) -> Value {
    call(
        &guide(settings, secrets).await,
        "yarvis_setup_status",
        json!({}),
    )
    .await
}

#[tokio::test]
async fn reports_what_is_configured_without_any_secret_value() {
    let result = status(
        json!({
            "jiraBaseUrl": "https://x.atlassian.net",
            "jiraEmail": "me@example.test",
            "googleClientId": "id-SENTINEL",
        }),
        json!({
            "anthropic_api_key": "sk-ant-SENTINEL",
            "github_token": "ghp_SENTINEL",
            "jira_api_token": "jira-SENTINEL",
            "google_client_secret": "GOCSPX-SENTINEL",
            "telegram_bot_token": "bot-SENTINEL",
            "parallel_api_key": "par-SENTINEL",
        }),
    )
    .await;

    let text = result.to_string();
    assert!(!text.contains("SENTINEL"), "{text}");
    assert!(!text.contains("me@example.test"));
    for key in [
        "database",
        "github",
        "jira",
        "googleCalendarClient",
        "telegram",
        "webSearch",
    ] {
        assert_eq!(result[key], true, "{key}");
    }
}

#[tokio::test]
async fn needs_both_the_token_and_the_org_url_for_azure_devops() {
    let token = json!({ "azure_devops_token": "t" });
    assert_eq!(status(json!({}), token.clone()).await["azureDevops"], false);
    let org = json!({ "azureDevopsOrgUrl": "https://dev.azure.com/o" });
    assert_eq!(status(org, token).await["azureDevops"], true);
}

#[tokio::test]
async fn needs_the_token_base_url_and_email_for_jira() {
    let result = status(
        json!({ "jiraBaseUrl": "https://x.atlassian.net" }),
        json!({ "jira_api_token": "t" }),
    )
    .await;
    assert_eq!(result["jira"], false);
}

#[tokio::test]
async fn says_bedrocks_availability_is_unchecked() {
    let result = status(json!({}), json!({})).await;
    let bedrock = result["chatProviders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "bedrock")
        .expect("bedrock listed");
    assert!(bedrock["note"].as_str().unwrap().contains("not checked"));
}

#[tokio::test]
async fn names_the_real_pages_when_asked_for_one_that_doesnt_exist() {
    let g = guide(json!({}), json!({})).await;
    let result = call(&g, "read_yarvis_doc", json!({ "doc": "constructor" })).await;
    assert!(result["error"].as_str().unwrap().contains("No page named"));
    assert!(
        result["pages"]
            .as_array()
            .unwrap()
            .contains(&json!("configuration"))
    );
}

#[tokio::test]
async fn searches_and_reads_the_docs() {
    let g = guide(json!({}), json!({})).await;
    let found = call(&g, "search_yarvis_docs", json!({ "query": "github token" })).await;
    assert!(!found["matches"].as_array().unwrap().is_empty());
    let page = call(
        &g,
        "read_yarvis_doc",
        json!({ "doc": "configuration", "section": "token scopes" }),
    )
    .await;
    assert_eq!(page["doc"], "configuration");
    assert!(page["text"].as_str().unwrap().contains("Token scopes"));
}

#[tokio::test]
async fn schemas_match_the_sidecars() {
    let api = Api::new().await;
    let family = tools(&ToolDeps::for_metadata(&api.state));
    let path = format!(
        "{}/tests/fixtures/tool_schemas/help.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let expected: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for t in &family.tools {
        let spec = t.tool.spec();
        assert_eq!(
            json!({ "description": spec.description, "inputSchema": spec.input_schema }),
            expected[&spec.name],
            "{}",
            spec.name
        );
    }
    assert_eq!(family.tools.len(), expected.as_object().unwrap().len());
}
