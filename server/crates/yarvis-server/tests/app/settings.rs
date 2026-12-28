//! Tests for the settings store and the structural config migration, plus the
//! section API.

use serde_json::{Value, json};
use yarvis_server::settings::{SectionError, SectionUpdate, SettingsStore};

fn temp_store() -> (tempfile::TempDir, SettingsStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SettingsStore::new(dir.path().join("settings.json"));
    (dir, store)
}

fn on_disk(store: &SettingsStore) -> Value {
    serde_json::from_str(&std::fs::read_to_string(store.path()).unwrap()).unwrap()
}

fn put<T: serde::Serialize + serde::de::DeserializeOwned>(
    store: &SettingsStore,
    key: &str,
    value: T,
) {
    store
        .with_section(key, |_| (SectionUpdate::Save(value), ()))
        .unwrap();
}

mod store {
    use super::*;
    use serde::{Deserialize, Serialize};
    use serde_json::Map;

    #[test]
    fn reads_an_absent_section_as_undefined() {
        let (_dir, store) = temp_store();
        assert!(
            store
                .read_section::<Value>("customProviders")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn writes_a_section_and_reads_it_back() {
        let (_dir, store) = temp_store();
        put(&store, "widgets", json!({ "a": 1 }));
        assert_eq!(
            store.read_section::<Value>("widgets").unwrap(),
            Some(json!({ "a": 1 }))
        );
    }

    #[test]
    fn hands_the_current_value_to_the_mutator() {
        let (_dir, store) = temp_store();
        put(&store, "widgets", json!({ "a": 1 }));
        store
            .with_section("widgets", |current: Option<Value>| {
                let a = current.and_then(|c| c["a"].as_i64()).unwrap_or(0);
                (SectionUpdate::Save(json!({ "a": a + 1 })), ())
            })
            .unwrap();
        assert_eq!(
            store.read_section::<Value>("widgets").unwrap(),
            Some(json!({ "a": 2 }))
        );
    }

    #[test]
    fn returns_the_mutators_result() {
        let (_dir, store) = temp_store();
        let result = store
            .with_section("widgets", |_: Option<Value>| {
                (SectionUpdate::Save(json!({ "a": 1 })), "saved")
            })
            .unwrap();
        assert_eq!(result, "saved");
    }

    #[test]
    fn never_touches_another_section() {
        let (_dir, store) = temp_store();
        put(&store, "alpha", json!({ "a": 1 }));
        put(&store, "beta", json!({ "b": 2 }));
        assert_eq!(
            store.read_section::<Value>("alpha").unwrap(),
            Some(json!({ "a": 1 }))
        );
        assert_eq!(
            store.read_section::<Value>("beta").unwrap(),
            Some(json!({ "b": 2 }))
        );
    }

    #[test]
    fn preserves_keys_it_does_not_know_about_eg_the_cores_own_settings() {
        let (_dir, store) = temp_store();
        put(&store, "alpha", json!({ "a": 1 }));
        let mut raw = on_disk(&store);
        raw["maxPtySessions"] = json!(42);
        std::fs::write(store.path(), raw.to_string()).unwrap();

        store
            .with_section("alpha", |current: Option<Value>| {
                let a = current.and_then(|c| c["a"].as_i64()).unwrap_or(0);
                (SectionUpdate::Save(json!({ "a": a + 1 })), ())
            })
            .unwrap();

        let fin = on_disk(&store);
        assert_eq!(fin["maxPtySessions"], 42);
        assert_eq!(fin["alpha"], json!({ "a": 2 }));
        assert_eq!(store.snapshot().max_pty_sessions, Some(42));
    }

    #[test]
    fn serializes_concurrent_writes_rather_than_losing_one() {
        let (_dir, store) = temp_store();
        std::thread::scope(|scope| {
            for i in 0..20 {
                let store = &store;
                scope.spawn(move || {
                    store
                        .with_section("list", |current: Option<Vec<i64>>| {
                            let mut list = current.unwrap_or_default();
                            list.push(i);
                            (SectionUpdate::Save(list), ())
                        })
                        .unwrap();
                });
            }
        });
        let mut list = store.read_section::<Vec<i64>>("list").unwrap().unwrap();
        list.sort();
        assert_eq!(list, (0..20).collect::<Vec<_>>());
    }

    #[cfg(unix)]
    #[test]
    fn creates_the_directory_and_file_with_restrictive_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let yarvis = dir.path().join(".yarvis");
        let store = SettingsStore::new(yarvis.join("settings.json"));
        put(&store, "alpha", json!({ "a": 1 }));
        let file_mode = std::fs::metadata(store.path())
            .unwrap()
            .permissions()
            .mode();
        let dir_mode = std::fs::metadata(&yarvis).unwrap().permissions().mode();
        assert_eq!(file_mode & 0o777, 0o600);
        assert_eq!(dir_mode & 0o777, 0o700);
    }

    #[test]
    fn falls_back_to_an_empty_document_when_the_file_holds_malformed_json() {
        let (_dir, store) = temp_store();
        std::fs::write(store.path(), "not json").unwrap();
        assert!(store.read_section::<Value>("alpha").unwrap().is_none());
    }

    #[test]
    fn removes_a_section_when_the_mutator_returns_undefined() {
        let (_dir, store) = temp_store();
        put(&store, "alpha", json!({ "a": 1 }));
        put(&store, "beta", json!({ "b": 2 }));
        store
            .with_section("alpha", |_: Option<Value>| (SectionUpdate::Remove, ()))
            .unwrap();
        let fin = on_disk(&store);
        assert!(fin.get("alpha").is_none(), "{fin}");
        assert_eq!(fin["beta"], json!({ "b": 2 }));
    }

    #[cfg(unix)]
    #[test]
    fn tightens_a_directory_that_is_too_open() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, store) = temp_store();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        put(&store, "alpha", json!({ "a": 1 }));
        let dir_mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
        let file_mode = std::fs::metadata(store.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(dir_mode & 0o777, 0o700);
        assert_eq!(file_mode & 0o777, 0o600);
    }

    #[test]
    fn a_save_leaves_no_temp_file_behind() {
        let (dir, store) = temp_store();
        put(&store, "alpha", json!({ "a": 1 }));
        store.set_max_pty_sessions(Some(3)).unwrap();
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["settings.json"]);
    }

    #[test]
    fn counts_a_missing_file_as_readable() {
        let (_dir, store) = temp_store();
        assert!(store.settings_are_readable());
    }

    #[test]
    fn counts_a_file_holding_a_json_object_as_readable() {
        let (_dir, store) = temp_store();
        put(&store, "alpha", json!({ "a": 1 }));
        assert!(store.settings_are_readable());
    }

    #[test]
    fn counts_malformed_json_or_a_non_object_document_as_unreadable() {
        let (_dir, store) = temp_store();
        std::fs::write(store.path(), "not json").unwrap();
        assert!(!store.settings_are_readable());
        std::fs::write(store.path(), "[1, 2]").unwrap();
        assert!(!store.settings_are_readable());
    }

    // Section values are typed on read, so these cover a stored value that
    // doesn't match the requested type.

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct JobConfig {
        cc_digest_enabled: bool,
        #[serde(flatten)]
        extra: Map<String, Value>,
    }

    #[test]
    fn a_section_that_does_not_fit_the_type_is_an_error_on_read() {
        let (_dir, store) = temp_store();
        put(&store, "jobConfig", json!({ "ccDigestEnabled": "yes" }));
        let error = store.read_section::<JobConfig>("jobConfig").unwrap_err();
        assert!(
            matches!(&error, SectionError::Mismatch { key, .. } if key == "jobConfig"),
            "{error}"
        );
    }

    #[test]
    fn a_section_that_does_not_fit_the_type_is_never_overwritten() {
        let (_dir, store) = temp_store();
        put(&store, "jobConfig", json!({ "ccDigestEnabled": "yes" }));
        let before = std::fs::read_to_string(store.path()).unwrap();
        let mut called = false;
        let error = store
            .with_section("jobConfig", |_: Option<JobConfig>| {
                called = true;
                (SectionUpdate::Remove, ())
            })
            .unwrap_err();
        assert!(matches!(error, SectionError::Mismatch { .. }), "{error}");
        assert!(!called);
        assert_eq!(std::fs::read_to_string(store.path()).unwrap(), before);
    }

    #[test]
    fn a_typed_section_keeps_keys_it_does_not_model() {
        let (_dir, store) = temp_store();
        put(
            &store,
            "jobConfig",
            json!({ "ccDigestEnabled": true, "ccDigestProjectDirs": ["-Users-me-app"] }),
        );
        store
            .with_section("jobConfig", |current: Option<JobConfig>| {
                let mut config = current.unwrap();
                config.cc_digest_enabled = false;
                (SectionUpdate::Save(config), ())
            })
            .unwrap();
        assert_eq!(
            on_disk(&store)["jobConfig"],
            json!({ "ccDigestEnabled": false, "ccDigestProjectDirs": ["-Users-me-app"] })
        );
    }

    #[test]
    fn a_server_field_write_keeps_every_section() {
        let (_dir, store) = temp_store();
        put(
            &store,
            "customProviders",
            json!({ "p": { "name": "litellm" } }),
        );
        put(&store, "structuralSettingsMigrated", true);
        store.set_max_pty_sessions(Some(9)).unwrap();
        let doc = on_disk(&store);
        assert_eq!(
            doc["customProviders"],
            json!({ "p": { "name": "litellm" } })
        );
        assert_eq!(doc["structuralSettingsMigrated"], true);
        assert_eq!(doc["maxPtySessions"], 9);
    }

    #[test]
    fn a_server_field_is_not_a_section() {
        let (_dir, store) = temp_store();
        for key in [
            "maxPtySessions",
            "agentCommand",
            "agentName",
            "allowedSlashCommands",
            "channelMessaging",
            "codeMode",
            "agentHarnesses",
            "defaultAgentHarness",
            "secretBackend",
            "onePasswordVault",
            "onePasswordItem",
            "keychainSettingsMigrated",
        ] {
            let error = store
                .with_section(key, |_: Option<Value>| {
                    (SectionUpdate::Save(json!(true)), ())
                })
                .unwrap_err();
            assert!(
                matches!(error, SectionError::ServerField(_)),
                "{key}: {error}"
            );
        }
        assert!(!store.path().exists());
        // Reading one is fine.
        store.set_max_pty_sessions(Some(4)).unwrap();
        assert_eq!(
            store.read_section::<usize>("maxPtySessions").unwrap(),
            Some(4)
        );
    }

    #[test]
    fn keep_writes_nothing() {
        let (_dir, store) = temp_store();
        put(&store, "alpha", json!({ "a": 1 }));
        let before = std::fs::read_to_string(store.path()).unwrap();
        let result = store
            .with_section("alpha", |_: Option<Value>| {
                (SectionUpdate::Keep, "not found")
            })
            .unwrap();
        assert_eq!(result, "not found");
        assert_eq!(std::fs::read_to_string(store.path()).unwrap(), before);
    }

    #[test]
    fn a_null_section_reaches_the_closure_as_none() {
        let (_dir, store) = temp_store();
        std::fs::write(store.path(), r#"{ "alpha": null }"#).unwrap();
        let seen = store
            .with_section("alpha", |current: Option<Value>| {
                (SectionUpdate::Keep, current)
            })
            .unwrap();
        assert_eq!(seen, None);
    }

    /// A panic inside one caller's closure must not fail every later write.
    #[test]
    fn a_panicking_closure_does_not_break_later_writes() {
        let (_dir, store) = temp_store();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            store.with_section("alpha", |_: Option<Value>| -> (SectionUpdate<Value>, ()) {
                panic!("a caller's bug")
            })
        }));
        assert!(panicked.is_err());
        store.set_max_pty_sessions(Some(5)).unwrap();
        put(&store, "alpha", json!({ "a": 1 }));
        assert_eq!(store.snapshot().max_pty_sessions, Some(5));
    }

    #[test]
    fn a_file_that_is_not_a_json_object_is_never_overwritten() {
        let (_dir, store) = temp_store();
        for contents in ["{ not json", "[1, 2]"] {
            std::fs::write(store.path(), contents).unwrap();
            let mut called = false;
            let error = store
                .with_section("alpha", |_: Option<Value>| {
                    called = true;
                    (SectionUpdate::Save(json!(1)), ())
                })
                .unwrap_err();
            assert!(matches!(error, SectionError::Unreadable(_)), "{error}");
            assert!(!called);
            let error = store.set_max_pty_sessions(Some(3)).unwrap_err();
            assert!(error.contains("settings.json"), "{error}");
            assert_eq!(std::fs::read_to_string(store.path()).unwrap(), contents);
        }
    }

    #[test]
    fn a_section_write_and_a_server_field_write_racing_both_land() {
        for _ in 0..20 {
            let (_dir, store) = temp_store();
            std::thread::scope(|scope| {
                scope.spawn(|| put(&store, "alpha", json!({ "a": 1 })));
                scope.spawn(|| store.set_max_pty_sessions(Some(7)).unwrap());
            });
            let doc = on_disk(&store);
            assert_eq!(doc["alpha"], json!({ "a": 1 }));
            assert_eq!(doc["maxPtySessions"], 7);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_server_setter_tightens_a_directory_that_is_too_open() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, store) = temp_store();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        store.set_max_pty_sessions(Some(2)).unwrap();
        let dir_mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(dir_mode & 0o777, 0o700);
    }

    #[tokio::test]
    async fn the_async_variants_read_and_write_the_same_file() {
        let (_dir, store) = temp_store();
        let saved = store
            .with_section_async("widgets", |_: Option<Value>| {
                (SectionUpdate::Save(json!({ "a": 1 })), "saved")
            })
            .await
            .unwrap();
        assert_eq!(saved, "saved");
        assert_eq!(
            store.read_section_async::<Value>("widgets").await.unwrap(),
            Some(json!({ "a": 1 }))
        );
    }
}

mod clear_default_budgets {
    use super::*;
    use yarvis_server::features::settings::clear_default_budgets;

    fn section(store: &SettingsStore, key: &str) -> Value {
        store.read_section::<Value>(key).unwrap().unwrap()
    }

    #[tokio::test]
    async fn drops_the_old_defaults_once_and_keeps_what_the_user_chose() {
        let (_dir, store) = temp_store();
        put(
            &store,
            "prVerification",
            json!({ "maxBudgetUsd": 2, "harness": "oc" }),
        );
        put(
            &store,
            "prRereview",
            json!({ "maxBudgetUsd": 1, "autoStart": true }),
        );
        put(
            &store,
            "mutationTesting",
            json!({ "planningBudgetUsd": 3, "explanationBudgetUsd": 0.5, "maxMutants": 5 }),
        );
        clear_default_budgets(&store).await.unwrap();
        assert_eq!(
            section(&store, "prVerification"),
            json!({ "harness": "oc" })
        );
        assert_eq!(section(&store, "prRereview"), json!({ "autoStart": true }));
        assert_eq!(
            section(&store, "mutationTesting"),
            json!({ "planningBudgetUsd": 3, "maxMutants": 5 })
        );

        // The same amount set after that is the user's choice.
        put(&store, "prVerification", json!({ "maxBudgetUsd": 2 }));
        clear_default_budgets(&store).await.unwrap();
        assert_eq!(
            section(&store, "prVerification"),
            json!({ "maxBudgetUsd": 2 })
        );
    }
}

mod migrate_structural_config {
    use super::*;
    use sqlx::PgPool;
    use yarvis_db::Db;
    use yarvis_server::features::settings::{
        migrate_structural_config, migrate_structural_config_at_startup,
    };

    const EMBED_DIM: i32 = 1536;

    async fn seed_all_tables(pool: &PgPool) {
        sqlx::raw_sql(
            r#"
            INSERT INTO custom_providers (name, base_url, api_kind, models, header_names)
              VALUES ('litellm', 'https://litellm.example.com/v1', 'openai', '["gpt-4o"]', '["X-Tenant"]');
            INSERT INTO provider_models (provider_id, model_id, capabilities, sort_order) VALUES
              ('gemini', 'gemini-9-flash', '["chat"]', 1),
              ('gemini', 'gemini-9-flash-tts', '["tts"]', 0);
            INSERT INTO mcp_servers (name, transport, command, args)
              VALUES ('local-fs', 'stdio', 'mcp-fs', '["--root", "/tmp"]');
            INSERT INTO voice_config (stt_provider, stt_model, tts_provider, tts_model)
              VALUES ('gemini', 'gemini-3.5-flash', 'gemini', 'gemini-2.5-flash-preview-tts');
            INSERT INTO wip_config (sources, issue_labels) VALUES (
              '{"myPrs": false, "starredPrs": true, "reviews": true, "issues": true, "tasks": true, "workspaces": true}',
              '["in-progress"]');
            INSERT INTO github_pr_config (review_query, reviewing_lookback_days)
              VALUES ('is:open is:pr review-requested:@me', 45);
            INSERT INTO job_config (cc_digest_enabled, cc_digest_project_dirs)
              VALUES (true, '["-Users-me-dev-app"]');
            "#,
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO embeddings_config (base_url, model, api_kind, dimensions)
             VALUES ('http://localhost:11434/v1', 'nomic-embed-text', 'openai', $1)",
        )
        .bind(EMBED_DIM)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn setup() -> (Db, tempfile::TempDir, SettingsStore) {
        let db = yarvis_db::testing::db().await;
        let (dir, store) = temp_store();
        (db, dir, store)
    }

    fn section(store: &SettingsStore, key: &str) -> Option<Value> {
        store.read_section::<Value>(key).unwrap()
    }

    fn is_js_iso(value: &Value) -> bool {
        value.as_str().is_some_and(|s| {
            s.len() == 24 && s.ends_with('Z') && yarvis_db::Timestamp::parse(s).is_some()
        })
    }

    #[tokio::test]
    async fn copies_every_table_into_its_settings_json_section() {
        let (db, _dir, store) = setup().await;
        let pool = db.pool().unwrap();
        seed_all_tables(pool).await;
        migrate_structural_config(pool, &store).await.unwrap();

        let providers = section(&store, "customProviders").unwrap();
        let (provider_id, provider) = providers.as_object().unwrap().iter().next().unwrap();
        assert_eq!(provider["name"], "litellm");
        assert_eq!(provider["models"], json!(["gpt-4o"]));
        assert!(!provider_id.is_empty());

        let models = section(&store, "providerModels").unwrap();
        let mut ids: Vec<&str> = models["gemini"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["modelId"].as_str().unwrap())
            .collect();
        ids.sort();
        assert_eq!(ids, ["gemini-9-flash", "gemini-9-flash-tts"]);

        let servers = section(&store, "mcpServers").unwrap();
        let server = servers.as_object().unwrap().values().next().unwrap();
        assert_eq!(server["name"], "local-fs");
        assert_eq!(server["command"], "mcp-fs");

        assert_eq!(
            section(&store, "voiceConfig").unwrap()["sttProvider"],
            "gemini"
        );
        assert_eq!(
            section(&store, "embeddingsConfig").unwrap()["model"],
            "nomic-embed-text"
        );
        assert_eq!(
            section(&store, "wipConfig").unwrap()["issueLabels"],
            json!(["in-progress"])
        );
        assert_eq!(
            section(&store, "githubPrConfig").unwrap()["reviewingLookbackDays"],
            45
        );
        assert_eq!(
            section(&store, "jobConfig").unwrap()["ccDigestEnabled"],
            true
        );

        assert_eq!(
            section(&store, "structuralSettingsMigrated"),
            Some(json!(true))
        );
    }

    #[tokio::test]
    async fn writes_no_section_for_a_table_with_no_rows() {
        let (db, _dir, store) = setup().await;
        migrate_structural_config(db.pool().unwrap(), &store)
            .await
            .unwrap();

        assert_eq!(section(&store, "customProviders"), None);
        assert_eq!(section(&store, "mcpServers"), None);
        assert_eq!(section(&store, "voiceConfig"), None);
        assert_eq!(section(&store, "jobConfig"), None);
        assert_eq!(
            section(&store, "structuralSettingsMigrated"),
            Some(json!(true))
        );
    }

    #[tokio::test]
    async fn never_runs_twice_even_if_the_tables_change_in_between() {
        let (db, _dir, store) = setup().await;
        let pool = db.pool().unwrap();
        seed_all_tables(pool).await;
        migrate_structural_config(pool, &store).await.unwrap();

        // A user edits their job config after the one-time copy; a second call
        // (e.g. a restart) must not re-copy the stale Postgres snapshot over it.
        put(
            &store,
            "jobConfig",
            json!({ "ccDigestEnabled": false, "ccDigestProjectDirs": [] }),
        );
        sqlx::query("UPDATE job_config SET cc_digest_enabled = true")
            .execute(pool)
            .await
            .unwrap();

        migrate_structural_config(pool, &store).await.unwrap();

        assert_eq!(
            section(&store, "jobConfig").unwrap()["ccDigestEnabled"],
            false
        );
    }

    #[tokio::test]
    async fn writes_each_row_in_the_shape_the_modules_read() {
        let (db, _dir, store) = setup().await;
        let pool = db.pool().unwrap();
        seed_all_tables(pool).await;
        migrate_structural_config(pool, &store).await.unwrap();

        let providers = section(&store, "customProviders").unwrap();
        let (provider_id, provider) = providers.as_object().unwrap().iter().next().unwrap();
        assert!(is_js_iso(&provider["createdAt"]), "{provider}");
        assert!(is_js_iso(&provider["updatedAt"]), "{provider}");
        let mut provider = provider.clone();
        provider["createdAt"] = Value::Null;
        provider["updatedAt"] = Value::Null;
        assert_eq!(
            provider,
            json!({
                "id": provider_id,
                "name": "litellm",
                "baseUrl": "https://litellm.example.com/v1",
                "apiKind": "openai",
                "models": ["gpt-4o"],
                "headerNames": ["X-Tenant"],
                "createdAt": null,
                "updatedAt": null,
            })
        );

        let models = section(&store, "providerModels").unwrap();
        assert_eq!(
            models.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["gemini"]
        );
        let gemini = models["gemini"].as_array().unwrap();
        assert_eq!(gemini.len(), 2);
        assert!(gemini.contains(&json!({
            "modelId": "gemini-9-flash",
            "capabilities": ["chat"],
            "enabled": true,
            "sortOrder": 1,
        })));
        assert!(gemini.contains(&json!({
            "modelId": "gemini-9-flash-tts",
            "capabilities": ["tts"],
            "enabled": true,
            "sortOrder": 0,
        })));

        let servers = section(&store, "mcpServers").unwrap();
        let (server_id, server) = servers.as_object().unwrap().iter().next().unwrap();
        assert!(is_js_iso(&server["createdAt"]), "{server}");
        assert!(is_js_iso(&server["updatedAt"]), "{server}");
        let mut server = server.clone();
        server["createdAt"] = Value::Null;
        server["updatedAt"] = Value::Null;
        assert_eq!(
            server,
            json!({
                "id": server_id,
                "name": "local-fs",
                "transport": "stdio",
                "url": null,
                "command": "mcp-fs",
                "args": ["--root", "/tmp"],
                "headerNames": [],
                "oauth": false,
                "oauthScope": null,
                "enabled": true,
                "createdAt": null,
                "updatedAt": null,
            })
        );

        assert_eq!(
            section(&store, "voiceConfig"),
            Some(json!({
                "sttProvider": "gemini",
                "sttModel": "gemini-3.5-flash",
                "sttLanguage": "",
                "ttsProvider": "gemini",
                "ttsModel": "gemini-2.5-flash-preview-tts",
                "ttsVoice": "",
                "ttsRefAudio": "",
                "ttsExtras": {},
                "speakReplies": true,
            }))
        );
        assert_eq!(
            section(&store, "embeddingsConfig"),
            Some(json!({
                "baseUrl": "http://localhost:11434/v1",
                "model": "nomic-embed-text",
                "apiKind": "openai",
                "dimensions": EMBED_DIM,
                "headerNames": [],
            }))
        );
        assert_eq!(
            section(&store, "wipConfig"),
            Some(json!({
                "sources": {
                    "myPrs": false,
                    "starredPrs": true,
                    "reviews": true,
                    "issues": true,
                    "tasks": true,
                    "workspaces": true,
                },
                "issueLabels": ["in-progress"],
            }))
        );
        assert_eq!(
            section(&store, "githubPrConfig"),
            Some(json!({
                "reviewQuery": "is:open is:pr review-requested:@me",
                "reviewingLookbackDays": 45,
            }))
        );
        assert_eq!(
            section(&store, "jobConfig"),
            Some(json!({
                "ccDigestEnabled": true,
                "ccDigestProjectDirs": ["-Users-me-dev-app"],
            }))
        );
    }

    #[tokio::test]
    async fn copies_only_the_newest_row_of_a_single_row_config_table() {
        let (db, _dir, store) = setup().await;
        let pool = db.pool().unwrap();
        sqlx::raw_sql(
            "INSERT INTO github_pr_config (review_query, reviewing_lookback_days, updated_at) VALUES
               ('older', 1, '2026-01-01T00:00:00Z'),
               ('newer', 2, '2026-02-01T00:00:00Z')",
        )
        .execute(pool)
        .await
        .unwrap();
        migrate_structural_config(pool, &store).await.unwrap();

        assert_eq!(
            section(&store, "githubPrConfig"),
            Some(json!({ "reviewQuery": "newer", "reviewingLookbackDays": 2 }))
        );
    }

    #[tokio::test]
    async fn keeps_every_other_key_in_the_file() {
        let (db, _dir, store) = setup().await;
        let pool = db.pool().unwrap();
        std::fs::write(
            store.path(),
            json!({ "maxPtySessions": 7, "chatConfig": { "maxSteps": 50 } }).to_string(),
        )
        .unwrap();
        seed_all_tables(pool).await;
        migrate_structural_config(pool, &store).await.unwrap();

        assert_eq!(section(&store, "maxPtySessions"), Some(json!(7)));
        assert_eq!(
            section(&store, "chatConfig"),
            Some(json!({ "maxSteps": 50 }))
        );
    }

    #[tokio::test]
    async fn leaves_the_flag_unset_when_the_database_cant_be_read() {
        let (db, _dir, store) = setup().await;
        let pool = db.pool().unwrap();
        break_job_config(pool).await;
        assert!(migrate_structural_config(pool, &store).await.is_err());
        assert_eq!(section(&store, "structuralSettingsMigrated"), None);
    }

    #[tokio::test]
    async fn never_writes_a_secret_shaped_field_into_the_file() {
        let (db, _dir, store) = setup().await;
        let pool = db.pool().unwrap();
        seed_all_tables(pool).await;
        migrate_structural_config(pool, &store).await.unwrap();

        let raw = json!({
            "customProviders": section(&store, "customProviders"),
            "mcpServers": section(&store, "mcpServers"),
            "embeddingsConfig": section(&store, "embeddingsConfig"),
        })
        .to_string();
        for forbidden in [
            "apiKey",
            "headers",
            "clientSecret",
            "token",
            "Authorization",
        ] {
            assert!(!raw.contains(forbidden), "{forbidden} in {raw}");
        }
    }

    /// Startup leaves a malformed file alone, so it isn't overwritten, and tries
    /// again next time.
    #[tokio::test]
    async fn skips_a_settings_file_it_cannot_parse() {
        let (db, _dir, store) = setup().await;
        let pool = db.pool().unwrap();
        seed_all_tables(pool).await;
        std::fs::write(store.path(), "{ not json").unwrap();
        assert!(migrate_structural_config(pool, &store).await.is_err());
        assert_eq!(std::fs::read_to_string(store.path()).unwrap(), "{ not json");
    }

    async fn break_job_config(pool: &PgPool) {
        // Breaks the query in the test's own schema. Dropping the table wouldn't:
        // the search path falls back to `public`, which may hold one.
        sqlx::query("ALTER TABLE job_config RENAME COLUMN cc_digest_enabled TO gone")
            .execute(pool)
            .await
            .unwrap();
    }

    /// A lost flag must not bring back config the user has since deleted.
    #[tokio::test]
    async fn an_existing_section_survives_a_rerun_with_the_flag_removed() {
        let (db, _dir, store) = setup().await;
        let pool = db.pool().unwrap();
        seed_all_tables(pool).await;
        migrate_structural_config(pool, &store).await.unwrap();

        put(&store, "mcpServers", json!({}));
        store
            .with_section("structuralSettingsMigrated", |_: Option<Value>| {
                (SectionUpdate::Remove, ())
            })
            .unwrap();
        migrate_structural_config(pool, &store).await.unwrap();

        assert_eq!(section(&store, "mcpServers"), Some(json!({})));
        assert_eq!(
            section(&store, "structuralSettingsMigrated"),
            Some(json!(true))
        );
    }

    #[tokio::test]
    async fn a_falsy_flag_does_not_skip_the_migration() {
        let db = yarvis_db::testing::db().await;
        let pool = db.pool().unwrap();
        seed_all_tables(pool).await;
        for flag in [json!(false), json!(0), json!("")] {
            let (_dir, store) = temp_store();
            put(&store, "structuralSettingsMigrated", flag.clone());
            migrate_structural_config(pool, &store).await.unwrap();
            assert!(section(&store, "customProviders").is_some(), "{flag}");
            assert_eq!(
                section(&store, "structuralSettingsMigrated"),
                Some(json!(true))
            );
        }
    }

    #[tokio::test]
    async fn a_failed_run_is_retried_and_completes_on_the_next_start() {
        let (db, _dir, store) = setup().await;
        let pool = db.pool().unwrap();
        seed_all_tables(pool).await;
        break_job_config(pool).await;
        assert!(migrate_structural_config(pool, &store).await.is_err());
        assert_eq!(section(&store, "structuralSettingsMigrated"), None);

        sqlx::query("ALTER TABLE job_config RENAME COLUMN gone TO cc_digest_enabled")
            .execute(pool)
            .await
            .unwrap();
        migrate_structural_config(pool, &store).await.unwrap();

        assert_eq!(
            section(&store, "jobConfig").unwrap()["ccDigestEnabled"],
            true
        );
        assert!(section(&store, "customProviders").is_some());
        assert_eq!(
            section(&store, "structuralSettingsMigrated"),
            Some(json!(true))
        );
    }

    #[tokio::test]
    async fn the_startup_step_skips_without_a_database() {
        let (_dir, store) = temp_store();
        migrate_structural_config_at_startup(&Db::unavailable(), &store).await;
        assert!(!store.path().exists());
    }

    #[tokio::test]
    async fn the_startup_step_logs_a_failure_and_leaves_the_flag_unset() {
        let (db, _dir, store) = setup().await;
        break_job_config(db.pool().unwrap()).await;
        migrate_structural_config_at_startup(&db, &store).await;
        assert_eq!(section(&store, "structuralSettingsMigrated"), None);
    }
}
