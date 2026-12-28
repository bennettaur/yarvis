//! Provider listing, defaults and model resolution.

mod common;

use std::collections::BTreeMap;

use common::{context, custom_provider, model};
use yarvis_llm::catalog::{
    ModelCapability, ProviderModelInput, ProviderModelRow, ProviderModelsSection, default_models,
    list_provider_models, reset_provider_models, save_provider_model,
};
use yarvis_llm::complexity::ModelSelection;
use yarvis_llm::registry::{
    BuiltInSecrets, CustomProviderApiKind, CustomProviderSecrets, DirectTarget, ProviderContext,
    available_providers, default_provider_model, model_compact_at_tokens, ollama_url,
    resolve_model, resolve_model_with_ollama, wants_reasoning,
};

use ModelCapability::{Chat, Reasoning, Stt, Tts, Vision};

fn no_keys() -> ProviderContext {
    context(Vec::new())
}

fn with_keys(secrets: BuiltInSecrets) -> ProviderContext {
    ProviderContext {
        secrets,
        ..no_keys()
    }
}

fn with_rows(ctx: ProviderContext, section: &ProviderModelsSection) -> ProviderContext {
    ProviderContext {
        model_rows: list_provider_models(section),
        ..ctx
    }
}

fn save(section: &mut ProviderModelsSection, provider: &str, model: &str, caps: &[&str]) {
    save_provider_model(section, input(provider, model, caps));
}

fn input(provider: &str, model: &str, caps: &[&str]) -> ProviderModelInput {
    ProviderModelInput {
        provider_id: provider.into(),
        model_id: model.into(),
        capabilities: caps.iter().map(|c| c.to_string()).collect(),
        enabled: None,
        sort_order: None,
        compact_at_tokens: None,
    }
}

fn ids(ctx: &ProviderContext, provider: &str, capability: Option<ModelCapability>) -> Vec<String> {
    available_providers(ctx, capability)
        .into_iter()
        .find(|p| p.id == provider)
        .unwrap()
        .models
        .into_iter()
        .map(|m| m.id)
        .collect()
}

#[test]
fn returns_only_built_ins_with_no_custom_providers() {
    let mut ids: Vec<String> = available_providers(&no_keys(), None)
        .into_iter()
        .map(|p| p.id)
        .collect();
    ids.sort();
    assert_eq!(ids, ["anthropic", "bedrock", "cerebras", "gemini"]);
}

#[test]
fn marks_cerebras_available_only_once_its_key_is_configured() {
    let available = |ctx: &ProviderContext| {
        available_providers(ctx, None)
            .into_iter()
            .find(|p| p.id == "cerebras")
            .unwrap()
            .available
    };
    assert!(!available(&no_keys()));
    assert!(available(&with_keys(BuiltInSecrets {
        cerebras_api_key: Some("csk".into()),
        ..Default::default()
    })));
}

#[test]
fn appends_configured_custom_providers() {
    let mut row = custom_provider(
        "abc",
        CustomProviderApiKind::Openai,
        "https://litellm.example.com/v1",
        vec![
            model("gpt-4o", &[Chat, Vision]),
            model("claude-via-proxy", &[Chat, Reasoning]),
            model("whisper", &[Stt]),
        ],
    );
    row.name = "litellm".into();
    let ctx = context(vec![(row, CustomProviderSecrets::default())]);
    let custom = available_providers(&ctx, None)
        .into_iter()
        .find(|p| p.id == "custom:abc")
        .unwrap();
    assert_eq!(custom.label, "litellm");
    assert_eq!(
        custom.models,
        vec![
            model("gpt-4o", &[Chat, Vision]),
            model("claude-via-proxy", &[Chat, Reasoning]),
            model("whisper", &[Stt]),
        ]
    );
    // The tags are what keep a speech model out of a chat picker.
    assert_eq!(
        ids(&ctx, "custom:abc", Some(Chat)),
        ["gpt-4o", "claude-via-proxy"]
    );
    assert!(custom.custom);
    assert!(custom.available);
}

// A System One model can't hold a conversation, so it must never be offered for chat.
#[test]
fn tags_a_system_one_providers_models_for_decisions_only() {
    let row = custom_provider(
        "s1",
        CustomProviderApiKind::Systemone,
        "http://localhost:11434",
        vec![model("nimble", &[Chat])],
    );
    let ctx = context(vec![(row, CustomProviderSecrets::default())]);
    let provider = available_providers(&ctx, None)
        .into_iter()
        .find(|p| p.id == "custom:s1")
        .unwrap();
    assert_eq!(
        provider.models,
        vec![model("nimble", &[ModelCapability::Decision])]
    );
    let error = resolve_model(&ctx, "custom:s1", "nimble", None)
        .err()
        .unwrap();
    assert!(error.to_string().contains("not chat"), "{error}");
}

#[test]
fn marks_a_custom_provider_unavailable_when_it_has_no_models() {
    let row = custom_provider(
        "empty",
        CustomProviderApiKind::Openai,
        "https://empty.example.com",
        Vec::new(),
    );
    let ctx = context(vec![(row, CustomProviderSecrets::default())]);
    let provider = available_providers(&ctx, None)
        .into_iter()
        .find(|p| p.id == "custom:empty")
        .unwrap();
    assert!(!provider.available);
}

#[test]
fn tags_the_bundled_gemini_models_so_a_tts_model_is_not_a_chat_choice() {
    let gemini = available_providers(&no_keys(), None)
        .into_iter()
        .find(|p| p.id == "gemini")
        .unwrap();
    let tts: Vec<_> = gemini.models.iter().filter(|m| m.has(Tts)).collect();
    assert!(!tts.is_empty());
    assert!(tts.iter().all(|m| !m.has(Chat)));
}

#[test]
fn narrows_every_provider_to_the_requested_capability() {
    for provider in available_providers(&no_keys(), Some(Chat)) {
        assert!(
            provider.models.iter().all(|m| m.has(Chat)),
            "{}",
            provider.id
        );
    }
}

#[test]
fn lets_configured_rows_replace_a_providers_bundled_models() {
    let mut section = BTreeMap::new();
    save(&mut section, "gemini", "gemini-9-flash", &["chat"]);
    let ctx = with_rows(no_keys(), &section);
    let gemini = available_providers(&ctx, None)
        .into_iter()
        .find(|p| p.id == "gemini")
        .unwrap();
    assert_eq!(gemini.models, vec![model("gemini-9-flash", &[Chat])]);
}

#[test]
fn hides_a_disabled_model_without_forgetting_its_tags() {
    let mut section = BTreeMap::new();
    save(&mut section, "gemini", "gemini-9-flash", &["chat"]);
    save_provider_model(
        &mut section,
        ProviderModelInput {
            enabled: Some(false),
            ..input("gemini", "gemini-9-flash-tts", &["tts"])
        },
    );
    let ctx = with_rows(no_keys(), &section);
    assert_eq!(ids(&ctx, "gemini", None), ["gemini-9-flash"]);
    let rows: Vec<ProviderModelRow> = list_provider_models(&section);
    assert_eq!(rows.len(), 2);
}

#[test]
fn returns_a_provider_to_its_defaults_once_its_rows_are_cleared() {
    let mut section = BTreeMap::new();
    save(&mut section, "gemini", "gemini-9-flash", &["chat"]);
    reset_provider_models(&mut section, "gemini");
    let ctx = with_rows(no_keys(), &section);
    let defaults: Vec<String> = default_models("gemini").into_iter().map(|m| m.id).collect();
    assert_eq!(ids(&ctx, "gemini", None), defaults);
}

#[test]
fn never_picks_a_speech_model_as_the_chat_default() {
    let mut section = BTreeMap::new();
    save_provider_model(
        &mut section,
        ProviderModelInput {
            sort_order: Some(0),
            ..input("gemini", "gemini-9-flash-tts", &["tts"])
        },
    );
    save_provider_model(
        &mut section,
        ProviderModelInput {
            sort_order: Some(1),
            ..input("gemini", "gemini-9-flash", &["chat"])
        },
    );
    let ctx = with_rows(
        with_keys(BuiltInSecrets {
            gemini_api_key: Some("x".into()),
            ..Default::default()
        }),
        &section,
    );
    assert_eq!(
        default_provider_model(&ctx),
        Some(ModelSelection {
            provider: "gemini".into(),
            model: "gemini-9-flash".into(),
            effort: None,
        })
    );
}

#[test]
fn reads_a_bundled_models_compaction_threshold_and_none_for_one_without() {
    let ctx = no_keys();
    assert_eq!(
        model_compact_at_tokens(&ctx, "anthropic", "claude-haiku-4-5"),
        Some(150_000)
    );
    assert_eq!(
        model_compact_at_tokens(&ctx, "anthropic", "not-a-model"),
        None
    );
    assert_eq!(model_compact_at_tokens(&ctx, "nope", "x"), None);
}

#[test]
fn prefers_a_saved_threshold_over_the_bundled_default_and_clearing_it_leaves_none() {
    let mut section = BTreeMap::new();
    save_provider_model(
        &mut section,
        ProviderModelInput {
            compact_at_tokens: Some(Some(60_000)),
            ..input("anthropic", "claude-haiku-4-5", &["chat"])
        },
    );
    let ctx = with_rows(no_keys(), &section);
    assert_eq!(
        model_compact_at_tokens(&ctx, "anthropic", "claude-haiku-4-5"),
        Some(60_000)
    );
    save_provider_model(
        &mut section,
        ProviderModelInput {
            compact_at_tokens: Some(None),
            ..input("anthropic", "claude-haiku-4-5", &["chat"])
        },
    );
    let ctx = with_rows(no_keys(), &section);
    assert_eq!(
        model_compact_at_tokens(&ctx, "anthropic", "claude-haiku-4-5"),
        None
    );
}

fn default_of(secrets: BuiltInSecrets) -> Option<String> {
    default_provider_model(&with_keys(secrets)).map(|s| s.provider)
}

#[test]
fn prefers_a_configured_key_provider_over_always_available_bedrock() {
    let picked = default_of(BuiltInSecrets {
        gemini_api_key: Some("g".into()),
        ..Default::default()
    });
    assert_eq!(picked.as_deref(), Some("gemini"));
}

#[test]
fn prefers_anthropic_when_both_anthropic_and_gemini_are_configured() {
    let picked = default_of(BuiltInSecrets {
        anthropic_api_key: Some("a".into()),
        gemini_api_key: Some("g".into()),
        ..Default::default()
    });
    assert_eq!(picked.as_deref(), Some("anthropic"));
}

#[test]
fn falls_back_to_bedrock_when_no_other_provider_is_configured() {
    assert_eq!(
        default_of(BuiltInSecrets::default()).as_deref(),
        Some("bedrock")
    );
}

#[test]
fn picks_cerebras_when_it_is_the_only_keyed_provider() {
    let picked = default_of(BuiltInSecrets {
        cerebras_api_key: Some("c".into()),
        ..Default::default()
    });
    assert_eq!(picked.as_deref(), Some("cerebras"));
}

#[test]
fn builds_a_cerebras_chat_completions_model_from_the_configured_key() {
    let ctx = with_keys(BuiltInSecrets {
        cerebras_api_key: Some("csk".into()),
        ..Default::default()
    });
    let model = resolve_model(&ctx, "cerebras", "zai-glm-4.6", None).unwrap();
    assert_eq!(model.model_id(), "zai-glm-4.6");
    assert_eq!(model.provider(), "openai.chat");
}

#[test]
fn refuses_cerebras_with_no_key() {
    let error = resolve_model(&no_keys(), "cerebras", "zai-glm-4.6", None)
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "Cerebras API key not configured");
}

#[test]
fn builds_each_custom_kind_from_the_row() {
    let cases = [
        (CustomProviderApiKind::Openai, "gpt-4o", "openai.responses"),
        (CustomProviderApiKind::OpenaiChat, "gpt-4o", "openai.chat"),
        (
            CustomProviderApiKind::Anthropic,
            "claude-sonnet-4-6",
            "anthropic.messages",
        ),
        (CustomProviderApiKind::Ollama, "llama3.2", "openai.chat"),
    ];
    for (kind, model_id, provider) in cases {
        let row = custom_provider(
            "p",
            kind,
            "https://gateway.example.com/v1",
            vec![model(model_id, &[Chat])],
        );
        let ctx = context(vec![(row, CustomProviderSecrets::default())]);
        let model = resolve_model(&ctx, "custom:p", model_id, None).unwrap();
        assert_eq!(model.model_id(), model_id);
        assert_eq!(model.provider(), provider, "{kind:?}");
    }
    assert_eq!(
        ollama_url("http://localhost:11434/", "/v1"),
        "http://localhost:11434/v1"
    );
}

#[test]
fn refuses_to_chat_with_a_gemini_decision_model() {
    let ctx = with_keys(BuiltInSecrets {
        gemini_api_key: Some("x".into()),
        ..Default::default()
    });
    let error = resolve_model(&ctx, "gemini", "gemini-decision-2", None)
        .err()
        .unwrap();
    assert!(
        error.to_string().contains("decision questions only"),
        "{error}"
    );
}

#[test]
fn refuses_an_unknown_custom_provider_id() {
    assert!(resolve_model(&no_keys(), "custom:does-not-exist", "x", None).is_err());
}

#[test]
fn refuses_a_custom_base_url_on_a_private_address() {
    let row = custom_provider(
        "lan",
        CustomProviderApiKind::Openai,
        "http://192.168.1.5:4000/v1",
        vec![model("gpt-4o", &[Chat])],
    );
    let ctx = context(vec![(row, CustomProviderSecrets::default())]);
    let error = resolve_model(&ctx, "custom:lan", "gpt-4o", None)
        .err()
        .unwrap();
    assert!(error.to_string().contains("private address"), "{error}");
}

#[test]
fn names_the_native_chat_target_of_an_ollama_provider_with_its_key_and_headers() {
    let mut row = custom_provider(
        "ol",
        CustomProviderApiKind::Ollama,
        "http://localhost:11434/",
        vec![model("llama3.2", &[Chat])],
    );
    row.header_names = vec!["X-Team".into()];
    let ctx = context(vec![(
        row,
        CustomProviderSecrets {
            api_key: Some("sk-test".into()),
            headers: [("X-Team".to_string(), "core".to_string())].into(),
        },
    )]);
    let resolved = resolve_model_with_ollama(&ctx, "custom:ol", "llama3.2", None).unwrap();
    assert_eq!(resolved.model.model_id(), "llama3.2");
    assert_eq!(
        resolved.ollama,
        Some(DirectTarget {
            url: "http://localhost:11434/api/chat".into(),
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("X-Team".into(), "core".into()),
                ("Authorization".into(), "Bearer sk-test".into()),
            ],
            model: "llama3.2".into(),
        })
    );
}

#[test]
fn has_no_ollama_target_for_any_other_provider() {
    let row = custom_provider(
        "ll",
        CustomProviderApiKind::Openai,
        "https://litellm.example.com/v1",
        vec![model("gpt-4o", &[Chat])],
    );
    let ctx = ProviderContext {
        secrets: BuiltInSecrets {
            anthropic_api_key: Some("sk-ant".into()),
            ..Default::default()
        },
        ..context(vec![(row, CustomProviderSecrets::default())])
    };
    let custom = resolve_model_with_ollama(&ctx, "custom:ll", "gpt-4o", None).unwrap();
    assert!(custom.ollama.is_none());
    let built_in = resolve_model_with_ollama(&ctx, "anthropic", "claude-sonnet-4-6", None).unwrap();
    assert!(built_in.ollama.is_none());
}

#[test]
fn asks_anthropic_for_reasoning_only_on_models_that_accept_adaptive_thinking() {
    let ctx = no_keys();
    assert!(wants_reasoning(&ctx, "anthropic", "claude-opus-4-7"));
    assert!(wants_reasoning(&ctx, "anthropic", "claude-sonnet-5"));
    // Shipped in the default catalogue, and a 400 on adaptive thinking.
    assert!(!wants_reasoning(&ctx, "anthropic", "claude-haiku-4-5"));
    assert!(!wants_reasoning(&ctx, "anthropic", "something-else"));
}

#[test]
fn asks_bedrock_for_reasoning_on_claude_models_only() {
    let ctx = no_keys();
    assert!(wants_reasoning(
        &ctx,
        "bedrock",
        "anthropic.claude-sonnet-4-6-v1:0"
    ));
    // Bedrock also serves models with no thinking parameter at all.
    assert!(!wants_reasoning(&ctx, "bedrock", "amazon.nova-pro-v1:0"));
}

#[test]
fn asks_gemini_for_its_thoughts() {
    assert!(wants_reasoning(&no_keys(), "gemini", "gemini-3.5-flash"));
}

#[test]
fn asks_nothing_of_a_provider_whose_parameter_shape_we_dont_know() {
    assert!(!wants_reasoning(&no_keys(), "cerebras", "some-model"));
}

#[test]
fn asks_an_anthropic_kind_custom_provider_like_anthropic() {
    let row = custom_provider(
        "a",
        CustomProviderApiKind::Anthropic,
        "https://gateway.example.com",
        vec![model("claude-opus-4-7", &[Chat])],
    );
    let ctx = context(vec![(row, CustomProviderSecrets::default())]);
    assert!(wants_reasoning(&ctx, "custom:a", "claude-opus-4-7"));
    assert!(!wants_reasoning(&ctx, "custom:a", "claude-haiku-4-5"));
}

#[test]
fn an_api_kinds_name_is_the_one_serde_reads_and_writes() {
    use yarvis_llm::registry::CustomProviderApiKind;
    for kind in CustomProviderApiKind::ALL {
        assert_eq!(
            serde_json::to_value(kind).unwrap(),
            serde_json::Value::String(kind.as_str().into())
        );
        assert_eq!(CustomProviderApiKind::parse(kind.as_str()), Some(kind));
    }
    assert_eq!(CustomProviderApiKind::parse("grpc"), None);
}
