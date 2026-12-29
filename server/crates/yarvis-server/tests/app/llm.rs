//! The model catalog, complexity and decision-model routes. None needs a
//! database, so the app has none.

use axum::http::StatusCode;
use serde_json::{Value, json};
use yarvis_llm::catalog::{ModelCapability, ModelInfo};
use yarvis_llm::registry::CustomProviderApiKind;
use yarvis_server::features::custom_providers::{CustomProviderInput, create_custom_provider};
use yarvis_server::settings::SettingsStore;

use crate::common::features::Api;

/// An app without a database whose settings file is its own.
struct Env {
    api: Api,
    _dir: tempfile::TempDir,
}

async fn env() -> Env {
    let mut api = Api::without_db().await;
    let dir = tempfile::tempdir().unwrap();
    api.state.settings = SettingsStore::new(dir.path().join("settings.json"));
    Env { api, _dir: dir }
}

mod model_catalog {
    use super::*;

    async fn put(env: &Env, extra: Value) -> (StatusCode, Value) {
        let mut body =
            json!({ "providerId": "anthropic", "modelId": "m", "capabilities": ["chat"] });
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        env.api.call("PUT", "/api/model-catalog", Some(body)).await
    }

    #[tokio::test]
    async fn saves_a_threshold_and_returns_it_in_the_listing() {
        let env = env().await;
        let (status, saved) = put(&env, json!({ "compactAtTokens": 90_000 })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(saved["compactAtTokens"], 90_000);
        let (_, list) = env.api.get("/api/model-catalog").await;
        assert_eq!(list["models"][0]["compactAtTokens"], 90_000);
    }

    #[tokio::test]
    async fn lists_the_bundled_thresholds_with_the_defaults() {
        let env = env().await;
        let (_, list) = env.api.get("/api/model-catalog").await;
        assert!(
            list["defaults"]["anthropic"][0]["compactAtTokens"]
                .as_u64()
                .unwrap()
                > 0
        );
    }

    #[tokio::test]
    async fn rejects_a_threshold_out_of_range_fractional_or_a_string() {
        let env = env().await;
        for bad in [
            json!(9_999),
            json!(2_000_001),
            json!(12_345.5),
            json!("90000"),
        ] {
            let (status, _) = put(&env, json!({ "compactAtTokens": bad })).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        }
    }

    #[tokio::test]
    async fn accepts_the_bounds_and_a_custom_provider() {
        let env = env().await;
        assert_eq!(
            put(&env, json!({ "compactAtTokens": 10_000 })).await.0,
            StatusCode::OK
        );
        assert_eq!(
            put(&env, json!({ "compactAtTokens": 2_000_000 })).await.0,
            StatusCode::OK
        );
        let custom = json!({ "providerId": "custom:abc", "compactAtTokens": 50_000 });
        assert_eq!(put(&env, custom).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn keeps_the_saved_value_when_a_later_save_omits_it_and_clears_it_on_null() {
        let env = env().await;
        put(&env, json!({ "compactAtTokens": 90_000 })).await;
        let (_, kept) = put(&env, json!({ "capabilities": ["chat", "vision"] })).await;
        assert_eq!(kept["compactAtTokens"], 90_000);
        let (_, cleared) = put(&env, json!({ "compactAtTokens": null })).await;
        assert!(cleared.get("compactAtTokens").is_none(), "{cleared}");
    }

    #[tokio::test]
    async fn lists_a_custom_providers_own_tagged_models_as_its_defaults() {
        let env = env().await;
        let models = vec![ModelInfo {
            id: "bedrock-claude-opus-5-5".into(),
            capabilities: vec![ModelCapability::Chat, ModelCapability::Reasoning],
            compact_at_tokens: None,
        }];
        let row = create_custom_provider(
            &env.api.state.settings,
            CustomProviderInput {
                name: "litellm".into(),
                base_url: "https://litellm.example.com/v1".into(),
                api_kind: CustomProviderApiKind::Openai,
                models,
                header_names: Vec::new(),
            },
        )
        .await
        .unwrap();
        let (_, list) = env.api.get("/api/model-catalog").await;
        assert_eq!(
            list["defaults"][format!("custom:{}", row.id)],
            json!([{ "id": "bedrock-claude-opus-5-5", "capabilities": ["chat", "reasoning"] }])
        );
    }

    #[tokio::test]
    async fn adds_a_custom_providers_new_models_to_its_saved_catalogue() {
        let env = env().await;
        let (_, created) = env
            .api
            .call(
                "POST",
                "/api/custom-providers",
                Some(json!({
                    "name": "litellm",
                    "baseUrl": "https://litellm.example.com/v1",
                    "apiKind": "openai",
                    "models": ["kept", "removed"],
                })),
            )
            .await;
        let provider = format!("custom:{}", created["id"].as_str().unwrap());
        let url = format!("/api/custom-providers/{}", created["id"].as_str().unwrap());
        put(&env, json!({ "providerId": provider, "modelId": "kept" })).await;

        let models = json!({ "models": [
            "kept",
            "removed",
            { "id": "whisper", "capabilities": ["stt"] },
        ] });
        let (status, _) = env.api.call("PATCH", &url, Some(models)).await;
        assert_eq!(status, StatusCode::OK);

        let (_, list) = env.api.get("/api/model-catalog").await;
        let rows: Vec<_> = list["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["modelId"].clone(), r["capabilities"].clone()))
            .collect();
        assert_eq!(
            rows,
            [
                (json!("kept"), json!(["chat"])),
                (json!("whisper"), json!(["stt"])),
            ]
        );
    }

    #[tokio::test]
    async fn keeps_the_catalogue_tags_of_a_model_later_added_to_the_provider() {
        let env = env().await;
        let (_, created) = env
            .api
            .call(
                "POST",
                "/api/custom-providers",
                Some(json!({
                    "name": "litellm",
                    "baseUrl": "https://litellm.example.com/v1",
                    "apiKind": "openai",
                })),
            )
            .await;
        let id = created["id"].as_str().unwrap();
        put(
            &env,
            json!({
                "providerId": format!("custom:{id}"),
                "modelId": "whisper",
                "capabilities": ["stt"],
                "compactAtTokens": 90_000,
            }),
        )
        .await;
        env.api
            .call(
                "PATCH",
                &format!("/api/custom-providers/{id}"),
                Some(json!({ "models": ["whisper"] })),
            )
            .await;
        let (_, list) = env.api.get("/api/model-catalog").await;
        assert_eq!(list["models"].as_array().unwrap().len(), 1);
        assert_eq!(list["models"][0]["capabilities"], json!(["stt"]));
        assert_eq!(list["models"][0]["compactAtTokens"], 90_000);
    }

    #[tokio::test]
    async fn adds_a_system_one_model_to_the_saved_catalogue_as_a_decision_model() {
        let env = env().await;
        let (_, created) = env
            .api
            .call(
                "POST",
                "/api/custom-providers",
                Some(json!({
                    "name": "s1",
                    "baseUrl": "https://s1.example.com",
                    "apiKind": "systemone",
                })),
            )
            .await;
        let id = created["id"].as_str().unwrap();
        let provider = format!("custom:{id}");
        put(
            &env,
            json!({ "providerId": provider, "modelId": "a", "capabilities": ["decision"] }),
        )
        .await;
        env.api
            .call(
                "PATCH",
                &format!("/api/custom-providers/{id}"),
                Some(json!({ "models": ["b"] })),
            )
            .await;
        let (_, list) = env.api.get("/api/model-catalog").await;
        assert_eq!(list["models"][1]["modelId"], "b");
        assert_eq!(list["models"][1]["capabilities"], json!(["decision"]));
    }

    #[tokio::test]
    async fn leaves_the_catalogue_alone_for_a_provider_never_customised() {
        let env = env().await;
        let (_, created) = env
            .api
            .call(
                "POST",
                "/api/custom-providers",
                Some(json!({
                    "name": "litellm",
                    "baseUrl": "https://litellm.example.com/v1",
                    "apiKind": "openai",
                })),
            )
            .await;
        let url = format!("/api/custom-providers/{}", created["id"].as_str().unwrap());
        env.api
            .call("PATCH", &url, Some(json!({ "models": ["new"] })))
            .await;
        let (_, list) = env.api.get("/api/model-catalog").await;
        assert_eq!(list["models"], json!([]));
    }

    #[tokio::test]
    async fn deletes_a_model_by_query_and_resets_a_provider() {
        let env = env().await;
        put(&env, json!({ "modelId": "openai/whisper-large-v3" })).await;
        put(&env, json!({ "modelId": "other" })).await;
        let (status, _) = env
            .api
            .call(
                "DELETE",
                "/api/model-catalog/model?providerId=anthropic&modelId=openai/whisper-large-v3",
                None,
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = env
            .api
            .call(
                "DELETE",
                "/api/model-catalog/model?providerId=anthropic&modelId=gone",
                None,
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, body) = env
            .api
            .call("DELETE", "/api/model-catalog/provider/anthropic", None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "removed": 1 }));
    }
}

mod complexity_models {
    use super::*;

    async fn patch(env: &Env, body: Value) -> (StatusCode, Value) {
        env.api
            .call("PATCH", "/api/complexity-models", Some(body))
            .await
    }

    #[tokio::test]
    async fn requires_the_bearer_token() {
        let env = env().await;
        let (status, _) = env
            .api
            .call_as(None, "GET", "/api/complexity-models", None)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = env
            .api
            .call_as(None, "PATCH", "/api/complexity-models", Some(json!({})))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn saves_and_reads_a_tier_back() {
        let env = env().await;
        let low = json!({ "provider": "cerebras", "model": "llama-3.3-70b" });
        assert_eq!(patch(&env, json!({ "low": low })).await.0, StatusCode::OK);
        let (_, read) = env.api.get("/api/complexity-models").await;
        assert_eq!(read["low"], low);
    }

    #[tokio::test]
    async fn saves_a_tiers_effort_level_and_rejects_an_unknown_one() {
        let env = env().await;
        let save = |effort: &str| json!({ "max": { "provider": "anthropic", "model": "claude-opus-4-7", "effort": effort } });
        assert_eq!(patch(&env, save("high")).await.0, StatusCode::OK);
        let (_, read) = env.api.get("/api/complexity-models").await;
        assert_eq!(read["max"]["effort"], "high");
        assert_eq!(
            patch(&env, save("ludicrous")).await.0,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn rejects_an_incomplete_selection() {
        let env = env().await;
        let (status, _) = patch(&env, json!({ "low": { "provider": "cerebras" } })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn rejects_a_model_id_shaped_like_a_path_traversal() {
        let env = env().await;
        let body = json!({ "low": { "provider": "gemini", "model": "../../v1beta/other" } });
        assert_eq!(patch(&env, body).await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn clears_a_tier_by_saving_it_as_null() {
        let env = env().await;
        patch(
            &env,
            json!({ "low": { "provider": "cerebras", "model": "llama-3.3-70b" } }),
        )
        .await;
        let (status, body) = patch(&env, json!({ "low": null })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["low"], Value::Null);
    }
}

mod decision_model {
    use super::*;

    async fn patch(env: &Env, body: &str) -> (StatusCode, Value) {
        env.api.call_raw("PATCH", "/api/decision-model", body).await
    }

    fn off(auto_approve_tools: &str) -> Value {
        json!({
            "model": null,
            "autoApproveTools": auto_approve_tools,
            "autoApproveHeadsDown": "off",
            "routeComplexity": false,
            "pickSpecialists": false,
            "triageAttention": "off",
            "decideMemory": "off",
            "reviewTriage": "off",
            "checkWebPages": false,
        })
    }

    #[tokio::test]
    async fn requires_the_bearer_token() {
        let env = env().await;
        let (status, _) = env
            .api
            .call_as(None, "GET", "/api/decision-model", None)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn answers_off_with_no_model_before_anything_is_saved() {
        let env = env().await;
        assert_eq!(env.api.get("/api/decision-model").await.1, off("off"));
    }

    #[tokio::test]
    async fn clears_the_model_without_turning_auto_mode_off() {
        let env = env().await;
        patch(
            &env,
            r#"{"model":{"provider":"custom:a","model":"jev"},"autoApproveTools":"trial"}"#,
        )
        .await;
        assert_eq!(patch(&env, r#"{"model":null}"#).await.1, off("trial"));
    }

    #[tokio::test]
    async fn saves_the_web_page_check() {
        let env = env().await;
        patch(&env, r#"{"checkWebPages":true}"#).await;
        let saved = env.api.get("/api/decision-model").await.1;
        assert_eq!(saved["checkWebPages"], true);
    }

    #[tokio::test]
    async fn rejects_a_malformed_body() {
        let env = env().await;
        for body in [
            r#"{"autoApproveTools":"yes"}"#,
            r#"{"triageAttention":true}"#,
            r#"{"reviewTriage":"on"}"#,
            "not json",
            r#"{"model":{"provider":"p","model":"../x"}}"#,
        ] {
            assert_eq!(patch(&env, body).await.0, StatusCode::BAD_REQUEST, "{body}");
        }
    }
}
