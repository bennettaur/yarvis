use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;
use yarvis_server::auth::{Scope, create_device};
use yarvis_server::config::Config;
use yarvis_server::{AppState, app};

async fn get(state: &AppState, path: &str, token: Option<&str>) -> (StatusCode, serde_json::Value) {
    let mut request = Request::get(path).header("Host", "localhost:7878");
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let response = app(state.clone())
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn state() -> AppState {
    yarvis_server::testing::state(
        Config::default(),
        yarvis_server::store::testing::store().await,
    )
}

/// A test that writes a secret or a setting must never reach the user's own
/// `~/.yarvis` or Keychain item, whichever part of the app does the writing.
#[tokio::test]
async fn a_test_state_keeps_settings_and_secrets_off_the_real_ones() {
    let state = state().await;
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    for path in [
        state.settings.path(),
        state.secrets.settings().path(),
        state.pty.secrets().settings().path(),
        state.config.server.data_dir.as_path(),
    ] {
        assert!(
            path.starts_with(std::env::temp_dir()),
            "{} isn't in the temp folder",
            path.display()
        );
        if let Some(home) = &home {
            assert!(
                !path.starts_with(home.join(".yarvis")),
                "{}",
                path.display()
            );
        }
    }
    assert_eq!(state.secrets.active().unwrap().label, "memory");
    assert_eq!(state.pty.secrets().active().unwrap().label, "memory");
}

#[tokio::test]
async fn health_needs_no_token() {
    let (status, body) = get(&state().await, "/api/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["database"], "ok");
}

/// A server whose database isn't up yet answers 503, so a client waits and
/// retries rather than treating it as signed out or set up.
#[tokio::test]
async fn before_the_database_is_ready_health_and_auth_status_answer_503() {
    let store = yarvis_server::store::Store::connect_lazy(
        &yarvis_server::store::testing::test_database_url(),
        "yarvis_never_migrated",
    )
    .unwrap();
    let state = yarvis_server::testing::state(Config::default(), store);
    let (status, body) = get(&state, "/api/health", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["database"], "unavailable");
    let (status, body) = get(&state, "/api/auth/status", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "database_unavailable");
    let (status, _) = get(&state, "/api/devices/me", Some("AAAA")).await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "not 401, which would sign the client out"
    );
}

#[tokio::test]
async fn settings_see_where_the_database_url_came_from_but_never_its_password() {
    use yarvis_server::database_url::{DatabaseUrl, UrlSource};
    let mut state = state().await;
    let (_, reader) = create_device(&state.store, "phone", "token", &[Scope::Read], None)
        .await
        .unwrap();
    let (_, token) = create_device(&state.store, "laptop", "token", &[Scope::Admin], None)
        .await
        .unwrap();
    let request = Request::post("/api/core/get_database_info")
        .header("Host", "localhost:7878")
        .header("Authorization", format!("Bearer {reader}"))
        .body(Body::empty())
        .unwrap();
    let response = app(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "it names the database host"
    );
    let info = |state: &AppState| {
        let request = Request::post("/api/core/get_database_info")
            .header("Host", "localhost:7878")
            .header("Authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let app = app(state.clone());
        async move {
            let response = app.oneshot(request).await.unwrap();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
        }
    };
    assert_eq!(info(&state).await, serde_json::Value::Null);
    state.database = Some(DatabaseUrl {
        url: "postgres://me:s3cret@localhost:5432/yarvis".into(),
        source: UrlSource::ConfigFile,
    });
    assert_eq!(
        info(&state).await,
        serde_json::json!({
            "url": "postgres://me:****@localhost:5432/yarvis",
            "source": "configFile",
        })
    );
}

#[tokio::test]
async fn a_request_with_no_token_gets_401_in_the_shared_error_shape() {
    let (status, body) = get(&state().await, "/api/devices/me", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body["error"].is_string());
}

#[tokio::test]
async fn a_device_without_the_scope_gets_403() {
    let state = state().await;
    let (_, token) = create_device(&state.store, "bot", "token", &[Scope::Chat], None)
        .await
        .unwrap();
    let (status, body) = get(&state, "/api/devices/me", Some(&token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body["error"].as_str().unwrap().contains("read"));
}

#[tokio::test]
async fn a_device_sees_itself() {
    let state = state().await;
    let (id, token) = create_device(&state.store, "laptop", "token", &[Scope::Read], None)
        .await
        .unwrap();
    let (status, body) = get(&state, "/api/devices/me", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["deviceId"], id);
    assert_eq!(body["scopes"], serde_json::json!(["read"]));
}

#[tokio::test]
async fn a_request_naming_another_host_is_refused() {
    // DNS rebinding: a page on evil.example resolved its name to 127.0.0.1.
    let request = Request::get("/api/health")
        .header("Host", "evil.example:7878")
        .body(Body::empty())
        .unwrap();
    let response = app(state().await).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn responses_carry_the_security_headers() {
    let request = Request::get("/api/health")
        .header("Host", "127.0.0.1:7878")
        .body(Body::empty())
        .unwrap();
    let response = app(state().await).oneshot(request).await.unwrap();
    let csp = response.headers()["content-security-policy"]
        .to_str()
        .unwrap();
    assert!(csp.contains("frame-ancestors 'none'"));
    assert_eq!(response.headers()["x-frame-options"], "DENY");
}

#[tokio::test]
async fn a_revoked_token_gets_401() {
    let state = state().await;
    let (id, token) = create_device(&state.store, "phone", "token", &[Scope::Read], None)
        .await
        .unwrap();
    sqlx::query("UPDATE devices SET revoked_at = 1 WHERE id = $1")
        .bind(id)
        .execute(state.store.db().unwrap())
        .await
        .unwrap();
    let (status, _) = get(&state, "/api/devices/me", Some(&token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_device_view_has_no_token_material() {
    let state = state().await;
    let (_, token) = create_device(&state.store, "laptop", "token", &[Scope::Read], None)
        .await
        .unwrap();
    let (_, body) = get(&state, "/api/devices/me", Some(&token)).await;
    let keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["deviceId", "name", "scopes", "verifiedAt"]);
}

/// `path`'s status and body as text, for routes that may answer with HTML.
async fn get_text(state: &AppState, path: &str) -> (StatusCode, String) {
    let request = Request::get(path).header("Host", "localhost:7878");
    let response = app(state.clone())
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// A reload on a client route loads the app, but an unknown API route stays a
/// JSON 404 a client can parse.
#[tokio::test]
async fn serves_the_ui_with_a_fallback_to_index_but_not_under_api() {
    let web = tempfile::tempdir().unwrap();
    std::fs::write(web.path().join("index.html"), "<p>the app</p>").unwrap();
    std::fs::create_dir(web.path().join("assets")).unwrap();
    std::fs::write(web.path().join("assets/app.js"), "run()").unwrap();
    let mut config = Config::default();
    config.server.web_dir = Some(web.path().to_path_buf());
    let state = yarvis_server::testing::state(config, yarvis_server::store::testing::store().await);

    assert_eq!(
        get_text(&state, "/assets/app.js").await,
        (StatusCode::OK, "run()".to_string())
    );
    assert_eq!(
        get_text(&state, "/settings").await,
        (StatusCode::OK, "<p>the app</p>".to_string())
    );
    for path in ["/api", "/api/nothing-here"] {
        let (status, body) = get(&state, path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert!(body["error"].is_string(), "{path}: {body}");
    }
}

/// A server with `index.html`, `logo.png` and `assets/app-1a2b.js` in its web
/// folder.
async fn web_state(web: &std::path::Path) -> AppState {
    std::fs::write(web.join("index.html"), "<p>the app</p>").unwrap();
    std::fs::write(web.join("logo.png"), "png").unwrap();
    std::fs::create_dir(web.join("assets")).unwrap();
    std::fs::write(web.join("assets/app-1a2b.js"), "run();".repeat(1000)).unwrap();
    let mut config = Config::default();
    config.server.web_dir = Some(web.to_path_buf());
    yarvis_server::testing::state(config, yarvis_server::store::testing::store().await)
}

async fn respond(
    state: &AppState,
    path: &str,
    headers: &[(&str, &str)],
) -> axum::response::Response {
    let mut request = Request::get(path).header("Host", "localhost:7878");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    app(state.clone())
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn browsers_keep_hashed_files_and_check_every_other_one() {
    let web = tempfile::tempdir().unwrap();
    let state = web_state(web.path()).await;

    let asset = respond(&state, "/assets/app-1a2b.js", &[]).await;
    assert_eq!(
        asset.headers()["cache-control"],
        "public, max-age=31536000, immutable"
    );
    let modified = asset.headers()["last-modified"].to_str().unwrap();
    let unchanged = respond(
        &state,
        "/assets/app-1a2b.js",
        &[("If-Modified-Since", modified)],
    )
    .await;
    assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(
        unchanged.headers()["cache-control"],
        asset.headers()["cache-control"]
    );

    for path in ["/", "/index.html", "/settings"] {
        let page = respond(&state, path, &[]).await;
        assert_eq!(page.headers()["cache-control"], "no-cache", "{path}");
        assert!(!page.headers().contains_key("last-modified"), "{path}");
    }
    let logo = respond(&state, "/logo.png", &[]).await;
    assert_eq!(logo.headers()["cache-control"], "no-cache");
    assert!(logo.headers().contains_key("last-modified"));
}

#[tokio::test]
async fn a_missing_asset_is_a_404_no_browser_keeps() {
    let web = tempfile::tempdir().unwrap();
    let state = web_state(web.path()).await;
    let gone = respond(&state, "/assets/app-0ld0.js", &[]).await;
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);
    assert!(!gone.headers().contains_key("cache-control"));
    let body = gone.into_body().collect().await.unwrap().to_bytes();
    assert!(body.is_empty(), "{body:?}");
}

/// The answer's `Content-Encoding` and its length as sent.
async fn encoding_and_length(response: axum::response::Response) -> (Option<String>, usize) {
    let encoding = response
        .headers()
        .get("content-encoding")
        .map(|value| value.to_str().unwrap().to_string());
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (encoding, bytes.len())
}

#[tokio::test]
async fn web_files_are_compressed_for_clients_that_ask() {
    let web = tempfile::tempdir().unwrap();
    let state = web_state(web.path()).await;
    let path = "/assets/app-1a2b.js";
    let (plain, full) = encoding_and_length(respond(&state, path, &[]).await).await;
    assert_eq!(plain, None);

    for (accept, expected) in [("gzip", "gzip"), ("gzip, deflate, br", "br")] {
        let response = respond(&state, path, &[("Accept-Encoding", accept)]).await;
        assert_eq!(response.headers()["vary"], "accept-encoding");
        assert_eq!(
            response.headers()["cache-control"],
            "public, max-age=31536000, immutable"
        );
        let (encoding, length) = encoding_and_length(response).await;
        assert_eq!(encoding.as_deref(), Some(expected));
        assert!(length < full / 2, "{expected}: {length} of {full} bytes");
    }
}

/// `response`'s body, decoded as its `Content-Encoding` says.
async fn decoded(response: axum::response::Response) -> axum::body::Bytes {
    let mut response = Some(response);
    let answer = tower::service_fn(move |_: Request<Body>| {
        std::future::ready(Ok::<_, std::io::Error>(response.take().unwrap()))
    });
    let decoded = tower_http::decompression::Decompression::new(answer)
        .oneshot(Request::new(Body::empty()))
        .await
        .unwrap();
    decoded.into_body().collect().await.unwrap().to_bytes()
}

#[tokio::test]
async fn compressed_answers_decode_to_the_same_bytes() {
    let web = tempfile::tempdir().unwrap();
    let state = web_state(web.path()).await;
    let (_, token) = create_device(&state.store, "phone", "token", &[Scope::Read], None)
        .await
        .unwrap();
    let auth = format!("Bearer {token}");
    let auth = ("Authorization", auth.as_str());
    for path in ["/assets/app-1a2b.js", "/api/sidecar/api/chat/providers"] {
        let plain = respond(&state, path, &[auth]).await;
        let plain = plain.into_body().collect().await.unwrap().to_bytes();
        for encoding in ["gzip", "br"] {
            let packed = respond(&state, path, &[auth, ("Accept-Encoding", encoding)]).await;
            assert_eq!(packed.headers()["content-encoding"], encoding, "{path}");
            assert!(!packed.headers().contains_key("content-length"), "{path}");
            assert_eq!(decoded(packed).await, plain, "{path} as {encoding}");
        }
    }
}

/// A range counts the file's own bytes, so it may not come with an encoding. A
/// HEAD could describe the compressed file, but its length isn't known yet.
#[tokio::test]
async fn head_and_range_requests_describe_the_uncompressed_file() {
    let web = tempfile::tempdir().unwrap();
    let state = web_state(web.path()).await;
    let head = Request::head("/assets/app-1a2b.js")
        .header("Host", "localhost:7878")
        .header("Accept-Encoding", "gzip, br")
        .body(Body::empty())
        .unwrap();
    let head = app(state.clone()).oneshot(head).await.unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers()["content-length"], "6000");
    assert_eq!(encoding_and_length(head).await, (None, 0));

    // Longer than the size below which nothing is compressed.
    let range = [("Range", "bytes=1-3000"), ("Accept-Encoding", "gzip, br")];
    let part = respond(&state, "/assets/app-1a2b.js", &range).await;
    assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.headers()["content-range"], "bytes 1-3000/6000");
    assert!(!part.headers().contains_key("content-encoding"));
    let part = part.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(part, "run();".repeat(1000).as_bytes()[1..=3000]);
}

/// Core commands can answer with credentials, so only feature routes are
/// compressed (`compression.rs`).
#[tokio::test]
async fn feature_answers_are_compressed_and_core_answers_are_not() {
    let state = state().await;
    let commands: Vec<String> = (0..200).map(|n| format!("/command-{n}")).collect();
    let settings = serde_json::json!({ "allowedSlashCommands": commands });
    std::fs::write(state.settings.path(), settings.to_string()).unwrap();
    let (_, token) = create_device(&state.store, "phone", "token", &[Scope::Read], None)
        .await
        .unwrap();
    let auth = format!("Bearer {token}");

    let feature = "/api/sidecar/api/chat/providers";
    let plain = respond(&state, feature, &[("Authorization", &auth)]).await;
    assert_eq!(plain.status(), StatusCode::OK);
    let (_, full) = encoding_and_length(plain).await;
    let gzip = [
        ("Authorization", auth.as_str()),
        ("Accept-Encoding", "gzip"),
    ];
    let (encoding, length) = encoding_and_length(respond(&state, feature, &gzip).await).await;
    assert_eq!(encoding.as_deref(), Some("gzip"));
    assert!(length < full, "{length} of {full} bytes");

    let core = Request::post("/api/core/get_settings")
        .header("Host", "localhost:7878")
        .header("Authorization", &auth)
        .header("Accept-Encoding", "gzip")
        .header("Content-Type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let core = app(state.clone()).oneshot(core).await.unwrap();
    assert_eq!(core.status(), StatusCode::OK);
    let (encoding, length) = encoding_and_length(core).await;
    assert_eq!(encoding, None);
    assert!(length > 1024, "long enough to be compressed: {length}");
}

/// `native_guard` cuts off streams when a device is revoked. Compressed inside
/// it, an answer that was already complete would look like one.
#[tokio::test]
async fn a_revocation_does_not_cut_off_a_compressed_answer() {
    let state = state().await;
    let (device, token) = create_device(&state.store, "phone", "token", &[Scope::Read], None)
        .await
        .unwrap();
    let auth = format!("Bearer {token}");
    let ask = async || {
        let headers = [
            ("Authorization", auth.as_str()),
            ("Accept-Encoding", "gzip"),
        ];
        respond(&state, "/api/sidecar/api/chat/providers", &headers).await
    };
    let whole = encoding_and_length(ask().await).await;
    assert_eq!(whole.0.as_deref(), Some("gzip"));

    let answer = ask().await;
    state.auth.announce_revocation(&device);
    assert_eq!(encoding_and_length(answer).await, whole);
}

#[tokio::test]
async fn with_no_web_dir_every_other_path_is_a_json_404() {
    let state = state().await;
    for path in ["/", "/settings", "/assets/app.js"] {
        let (status, body) = get(&state, path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert!(body["error"].is_string(), "{path}: {body}");
    }
}

/// The webview writes secrets and never reads one back, so the status list
/// says which are set and nothing more.
#[tokio::test]
async fn the_secret_status_list_never_echoes_a_value() {
    let state = state().await;
    state
        .secrets
        .set_secret("github_token", "ghp_a-secret-value".into())
        .unwrap();
    let (_, token) = create_device(&state.store, "laptop", "token", &[Scope::Read], None)
        .await
        .unwrap();
    let request = Request::post("/api/core/list_secret_status")
        .header("Host", "localhost:7878")
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let response = app(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("github_token"), "{text}");
    assert!(!text.contains("ghp_a-secret-value"), "{text}");
}
