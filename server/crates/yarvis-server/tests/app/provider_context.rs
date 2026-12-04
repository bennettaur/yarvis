//! `features::llm::provider_context`: what model resolution reads, gathered
//! from the secrets store, settings and the environment.

use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use axum::response::IntoResponse;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use yarvis_server::error::ApiError;
use yarvis_server::features::llm::{ProviderContextError, provider_context_with};
use yarvis_server::secret_blob::{SecretBlob, Store as SecretStore};
use yarvis_server::secret_store::memory::MemoryBackend;
use yarvis_server::settings::{SectionUpdate, SettingsStore};

use crate::common::features::Api;

struct Env {
    api: Api,
    _dir: tempfile::TempDir,
}

async fn env_with(backend: Arc<MemoryBackend>) -> Env {
    let mut api = Api::new().await;
    let dir = tempfile::tempdir().unwrap();
    let settings = SettingsStore::new(dir.path().join("settings.json"));
    api.state.secrets = SecretBlob::with_store(
        SecretStore {
            label: "the fake store",
            backend,
        },
        settings.clone(),
    );
    api.state.settings = settings;
    Env { api, _dir: dir }
}

async fn env() -> Env {
    env_with(MemoryBackend::empty()).await
}

impl Env {
    fn secrets(&self) -> &SecretBlob {
        &self.api.state.secrets
    }

    fn settings(&self) -> &SettingsStore {
        &self.api.state.settings
    }

    fn save_secret(&self, key: &str, value: &str) {
        let (key, value) = (key.to_string(), value.to_string());
        self.api
            .state
            .secrets
            .update_root(move |root| {
                root[&key] = Value::String(value);
                Ok(true)
            })
            .unwrap();
    }
}

/// An environment holding only `vars`.
fn vars(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let vars: Vec<(String, String)> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |name| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

#[tokio::test]
async fn reads_a_key_set_only_in_the_environment() {
    let env = env().await;
    let context = provider_context_with(
        env.secrets(),
        env.settings(),
        vars(&[
            ("ANTHROPIC_API_KEY", "env-anthropic"),
            ("GEMINI_API_KEY", "env-gemini"),
            ("CEREBRAS_API_KEY", "env-cerebras"),
        ]),
    )
    .await
    .unwrap();
    let keys = context.secrets;
    assert_eq!(keys.anthropic_api_key.as_deref(), Some("env-anthropic"));
    assert_eq!(keys.gemini_api_key.as_deref(), Some("env-gemini"));
    assert_eq!(keys.cerebras_api_key.as_deref(), Some("env-cerebras"));
}

#[tokio::test]
async fn prefers_the_saved_key_over_the_environment() {
    let env = env().await;
    env.save_secret("anthropic_api_key", "saved-anthropic");
    let context = provider_context_with(
        env.secrets(),
        env.settings(),
        vars(&[("ANTHROPIC_API_KEY", "env-anthropic")]),
    )
    .await
    .unwrap();
    assert_eq!(
        context.secrets.anthropic_api_key.as_deref(),
        Some("saved-anthropic")
    );
}

/// The supervisor skipped an empty saved value, so the inherited variable
/// stayed in the sidecar's environment.
#[tokio::test]
async fn an_empty_saved_key_falls_back_to_the_environment() {
    let env = env().await;
    env.save_secret("gemini_api_key", "");
    let context = provider_context_with(
        env.secrets(),
        env.settings(),
        vars(&[("GEMINI_API_KEY", "env-gemini")]),
    )
    .await
    .unwrap();
    assert_eq!(
        context.secrets.gemini_api_key.as_deref(),
        Some("env-gemini")
    );
}

#[tokio::test]
async fn ignores_an_empty_environment_variable() {
    let env = env().await;
    let context = provider_context_with(
        env.secrets(),
        env.settings(),
        vars(&[("CEREBRAS_API_KEY", "")]),
    )
    .await
    .unwrap();
    assert_eq!(context.secrets.cerebras_api_key, None);
}

#[tokio::test]
async fn carries_credentials_only_for_custom_providers_it_can_resolve() {
    let env = env().await;
    env.api
        .state
        .settings
        .with_section("customProviders", |_: Option<Value>| {
            let section = json!({
                "known": { "id": "known", "name": "k", "baseUrl": "https://a.example/v1",
                           "apiKind": "openai", "models": ["m"] },
                "future": { "id": "future", "name": "f", "baseUrl": "https://b.example/v1",
                            "apiKind": "grpc", "models": ["m"] },
            });
            (SectionUpdate::Save(section), ())
        })
        .unwrap();
    env.api
        .state
        .secrets
        .update_subtree("customProviders", |providers| {
            providers["known"] = json!({ "apiKey": "k1" });
            providers["future"] = json!({ "apiKey": "k2" });
            Ok(true)
        })
        .unwrap();
    let context = provider_context_with(env.secrets(), env.settings(), vars(&[]))
        .await
        .unwrap();
    let ids: Vec<_> = context
        .custom_providers
        .iter()
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(ids, ["known"]);
    assert_eq!(context.custom_secrets.len(), 1);
    assert_eq!(
        context.custom_secrets["known"].api_key.as_deref(),
        Some("k1")
    );
}

#[tokio::test]
async fn reads_the_anthropic_base_url_as_the_sdk_did() {
    let env = env().await;
    let base_url = |value: &'static str| {
        let env = &env;
        async move {
            provider_context_with(
                env.secrets(),
                env.settings(),
                vars(&[("ANTHROPIC_BASE_URL", value)]),
            )
            .await
            .unwrap()
            .endpoints
            .anthropic
        }
    };
    assert_eq!(
        base_url("http://127.0.0.1:4000/v1/").await,
        "http://127.0.0.1:4000/v1"
    );
    assert_eq!(
        base_url("https://api.anthropic.com/").await,
        "https://api.anthropic.com/v1"
    );
    assert_eq!(base_url("  ").await, "https://api.anthropic.com/v1");
    let unset = provider_context_with(env.secrets(), env.settings(), vars(&[]))
        .await
        .unwrap();
    assert_eq!(unset.endpoints.anthropic, "https://api.anthropic.com/v1");
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_failed_secrets_read_is_a_500_with_the_cause_logged() {
    let env = env_with(MemoryBackend::unreadable()).await;
    let error = provider_context_with(env.secrets(), env.settings(), vars(&[]))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ProviderContextError::Secrets(_)),
        "{error:?}"
    );

    let (status, _, logged) = respond(error).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(logged.contains("the fake store is unreadable"), "{logged}");
}

/// Converts `error` into a response, capturing what it logs. Answers the
/// status, the body and the log.
async fn respond(error: ProviderContextError) -> (StatusCode, String, String) {
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let error: ApiError = tracing::subscriber::with_default(subscriber, || error.into());
    let response = error.into_response();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap(), logged)
}

#[tokio::test]
async fn a_malformed_section_is_a_500_that_shows_none_of_its_contents() {
    const SECRET: &str = "sk-ant-api03-do-not-show-me";
    for file in [
        json!({ "customProviders": { "p": SECRET } }),
        json!({ "providerModels": SECRET }),
        json!({ "providerModels": { "anthropic": [{ "modelId": 5, "note": SECRET }] } }),
    ] {
        let env = env().await;
        std::fs::write(env.settings().path(), file.to_string()).unwrap();
        let error = provider_context_with(env.secrets(), env.settings(), vars(&[]))
            .await
            .unwrap_err();
        assert!(
            matches!(error, ProviderContextError::Settings(_)),
            "{error:?}"
        );
        let (status, body, logged) = respond(error).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!body.contains(SECRET), "{body}");
        assert!(!logged.contains(SECRET), "{logged}");
        assert!(!logged.is_empty(), "the failure should still be logged");
    }
}
