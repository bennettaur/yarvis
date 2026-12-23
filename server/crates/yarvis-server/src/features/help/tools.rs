//! Help tools the Yarvis guide answers "where is X?" and "how do I set up
//! Y?" from. `search_yarvis_docs` and `read_yarvis_doc` read the embedded
//! user docs. `yarvis_setup_status` reports whether each part of the app is
//! configured, never the values, so no secret reaches the model.

use std::sync::Arc;

use futures_util::FutureExt;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use yarvis_llm::catalog::ModelCapability;
use yarvis_llm::generate::{Tool, ToolError};
use yarvis_llm::registry::available_providers;
use yarvis_llm::schema::typed_tool;

use super::docs::{doc_names, read_doc, search_docs};
use crate::AppState;
use crate::features::chat::tool_family::{FamilyTool, ToolDeps, ToolFamily, ToolPolicy};
use crate::features::github::github_token;
use crate::features::llm::provider_context;
use crate::secret_blob::secret_from_root;

pub fn tools(deps: &ToolDeps) -> ToolFamily {
    ToolFamily {
        tools: vec![
            FamilyTool::plain(search()),
            FamilyTool::plain(read()),
            FamilyTool::plain(setup_status(deps.state.clone())),
        ],
        ..ToolFamily::empty("help", ToolPolicy::Search)
    }
}

#[derive(Deserialize, JsonSchema)]
struct SearchInput {
    /// What the user wants to do or find, in plain words
    #[schemars(length(min = 1, max = 300))]
    query: String,
}

fn search() -> Arc<dyn Tool> {
    typed_tool::<SearchInput, _>(
        "search_yarvis_docs",
        "Search Yarvis's own user documentation for how to use or configure the app: where a setting lives, what a page does, how to connect an integration. Returns the best-matching sections with a snippet of each; follow up with read_yarvis_doc for the full text.",
        |input, _| {
            async move {
                let matches = search_docs(&input.query, 5);
                Ok(if matches.is_empty() {
                    json!({
                        "matches": matches,
                        "note": format!("Nothing matched. The pages are: {}.", doc_names().join(", ")),
                    })
                } else {
                    json!({ "matches": matches })
                })
            }
            .boxed()
        },
    )
}

#[derive(Deserialize, JsonSchema)]
struct ReadInput {
    /// Page name, e.g. `configuration`
    #[schemars(length(min = 1, max = 80))]
    doc: String,
    /// Part of a heading to narrow to, e.g. `Token scopes`
    #[schemars(length(max = 120))]
    section: Option<String>,
}

fn read() -> Arc<dyn Tool> {
    typed_tool::<ReadInput, _>(
        "read_yarvis_doc",
        "Read one page of Yarvis's user documentation, or only the sections whose heading contains `section`. Page names are the `doc` values search_yarvis_docs returns, such as `configuration` or `features/pr-review`.",
        |input, _| {
            async move {
                Ok(match read_doc(&input.doc, input.section.as_deref()) {
                    Some(result) => json!(result),
                    None => json!({
                        "error": format!("No page named \"{}\".", input.doc),
                        "pages": doc_names(),
                    }),
                })
            }
            .boxed()
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[schemars(extend("properties" = {}, "additionalProperties" = false))]
struct NoInput {}

fn setup_status(state: AppState) -> Arc<dyn Tool> {
    typed_tool::<NoInput, _>(
        "yarvis_setup_status",
        "Which parts of Yarvis this user has configured: the database, each chat provider, and the integrations (GitHub, Azure DevOps, JIRA, Google Calendar, Hugging Face voice, Telegram, web search). Use it to tell the user what is already done and what they still need.",
        move |_, _| {
            let state = state.clone();
            async move { configured(&state).await.map_err(ToolError::Failed) }.boxed()
        },
    )
}

/// Whether each part of the app is set up, as booleans only.
pub async fn configured(state: &AppState) -> Result<Value, String> {
    let root = state.secrets.read_root_async().await?;
    let settings = state.settings.snapshot();
    let secret = |key: &str| secret_from_root(&root, key).is_some_and(|v| !v.is_empty());
    let setting = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.is_empty());
    let context = provider_context(&state.secrets, &state.settings)
        .await
        .map_err(|e| e.to_string())?;
    let chat_providers: Vec<Value> = available_providers(&context, Some(ModelCapability::Chat))
        .into_iter()
        .map(|p| {
            let mut provider = json!({ "id": p.id, "label": p.label, "configured": p.available });
            if p.id == "bedrock" {
                provider["note"] = json!("uses AWS credentials; not checked");
            }
            provider
        })
        .collect();
    Ok(json!({
        "database": state.db.pool().is_ok(),
        "chatProviders": chat_providers,
        "github": github_token(state).await?.is_some_and(|t| !t.is_empty()),
        "azureDevops": secret("azure_devops_token") && setting(&settings.azure_devops_org_url),
        "jira": secret("jira_api_token")
            && setting(&settings.jira_base_url)
            && setting(&settings.jira_email),
        "googleCalendarClient": setting(&settings.google_client_id) && secret("google_client_secret"),
        "huggingFace": secret("huggingface_api_key"),
        "telegram": secret("telegram_bot_token"),
        "webSearch": secret("parallel_api_key"),
    }))
}
