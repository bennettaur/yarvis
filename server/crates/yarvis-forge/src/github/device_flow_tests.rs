use std::collections::VecDeque;
use std::sync::atomic::AtomicI64;

use futures_util::FutureExt;
use serde_json::json;

use super::*;
use crate::github::test_support::{Recorder, json_response, response};
use crate::github::transport::{FnTransport, HttpResponse};

fn device_code_reply() -> Value {
    json!({
        "device_code": "dev-123",
        "user_code": "ABCD-1234",
        "verification_uri": "https://github.com/login/device",
        "expires_in": 900,
        "interval": 5,
    })
}

#[derive(Clone, Debug)]
struct Seen {
    path: String,
    form: Vec<(String, String)>,
}

impl Seen {
    fn get(&self, key: &str) -> Option<&str> {
        self.form
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

enum Reply {
    Json(Value),
    Raw(HttpResponse),
}

impl From<Value> for Reply {
    fn from(v: Value) -> Self {
        Reply::Json(v)
    }
}

#[derive(Default)]
struct Options {
    device_code_reply: Option<Value>,
    save_token: Option<SaveToken>,
    lookup_login: Option<LookupLogin>,
    now: Option<Arc<AtomicI64>>,
}

struct Harness {
    flow: GithubDeviceFlow,
    saved: Recorder<String>,
    waits: Recorder<Duration>,
    requests: Recorder<Seen>,
}

impl Harness {
    fn paths(&self) -> Vec<String> {
        self.requests.all().into_iter().map(|r| r.path).collect()
    }
}

/// A fake GitHub that answers the device-code request, then each token poll in
/// turn. Once the replies run out it denies, so no poll loop outlives its test.
/// Waits take one yield rather than seconds, so the test gets to act between polls.
fn make_flow(token_replies: Vec<Reply>, options: Options) -> Harness {
    let requests = Recorder::<Seen>::default();
    let replies = Arc::new(Mutex::new(VecDeque::from(token_replies)));
    let device_code = options.device_code_reply.unwrap_or_else(device_code_reply);
    let seen = requests.clone();
    let transport = FnTransport(move |request: HttpRequest| {
        let path = url::Url::parse(&request.url).unwrap().path().to_string();
        let form = url::form_urlencoded::parse(request.body.as_deref().unwrap_or_default())
            .into_owned()
            .collect();
        seen.push(Seen {
            path: path.clone(),
            form,
        });
        let reply = if path == "/login/device/code" {
            Reply::Json(device_code.clone())
        } else {
            replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| json!({ "error": "access_denied" }).into())
        };
        let answer = match reply {
            Reply::Json(body) => json_response(200, &body),
            Reply::Raw(r) => r,
        };
        async move { Ok(answer) }.boxed()
    });

    let saved = Recorder::<String>::default();
    let save_token = options.save_token.unwrap_or_else(|| {
        let saved = saved.clone();
        Arc::new(move |token| {
            saved.push(token);
            async { Ok(()) }.boxed()
        })
    });
    let waits = Recorder::<Duration>::default();
    let sleep: Sleep = {
        let waits = waits.clone();
        Arc::new(move |d| {
            waits.push(d);
            tokio::task::yield_now().boxed()
        })
    };
    let now: Clock = match options.now {
        Some(now) => Arc::new(move || now.load(Ordering::SeqCst)),
        None => system_clock(),
    };
    let deps = DeviceFlowDeps {
        client_id: "client-abc".into(),
        save_token,
        lookup_login: options.lookup_login,
    };
    Harness {
        flow: GithubDeviceFlow::with_parts(deps, Arc::new(transport), sleep, now),
        saved,
        waits,
        requests,
    }
}

/// Lets the background poll loop run until the sign-in leaves `pending`.
async fn settle(flow: &GithubDeviceFlow, id: &str) -> Option<DeviceFlowStatus> {
    for _ in 0..100 {
        if !matches!(flow.status(id), Some(DeviceFlowStatus::Pending { .. })) {
            break;
        }
        tokio::task::yield_now().await;
    }
    flow.status(id)
}

fn login(value: &'static str) -> LookupLogin {
    Arc::new(move |_| async move { Ok(value.to_string()) }.boxed())
}

#[tokio::test]
async fn asks_for_a_code_with_only_the_public_client_id() {
    let h = make_flow(vec![], Options::default());
    let started = h.flow.start().await.unwrap();
    assert_eq!(started.user_code, "ABCD-1234");
    assert_eq!(started.verification_uri, "https://github.com/login/device");
    let code_request = &h.requests.all()[0];
    assert_eq!(code_request.path, "/login/device/code");
    assert_eq!(code_request.get("client_id"), Some("client-abc"));
    assert_eq!(code_request.get("scope"), Some("repo read:org"));
    assert_eq!(code_request.get("client_secret"), None);
}

#[tokio::test]
async fn keeps_the_user_on_github_com_whatever_page_githubs_reply_names() {
    for verification_uri in [
        json!("https://evil.example/login/device"),
        json!("http://github.com/login/device"),
        json!(42),
    ] {
        let mut reply = device_code_reply();
        reply["verification_uri"] = verification_uri;
        let h = make_flow(
            vec![],
            Options {
                device_code_reply: Some(reply),
                ..Options::default()
            },
        );
        assert_eq!(
            h.flow.start().await.unwrap().verification_uri,
            "https://github.com/login/device"
        );
    }
}

#[tokio::test]
async fn rejects_with_githubs_description_when_no_device_code_comes_back() {
    let h = make_flow(
        vec![],
        Options {
            device_code_reply: Some(
                json!({ "error": "unsupported", "error_description": "bad client" }),
            ),
            ..Options::default()
        },
    );
    assert!(h.flow.start().await.unwrap_err().contains("bad client"));
}

#[tokio::test]
async fn saves_the_token_once_the_user_approves_and_reports_who_signed_in() {
    let h = make_flow(
        vec![
            json!({ "error": "authorization_pending" }).into(),
            json!({ "access_token": "gho_secret" }).into(),
        ],
        Options {
            lookup_login: Some(login("octocat")),
            ..Options::default()
        },
    );
    let started = h.flow.start().await.unwrap();
    assert_eq!(
        settle(&h.flow, &started.id).await,
        Some(DeviceFlowStatus::Authorized {
            login: Some("octocat".into())
        })
    );
    assert_eq!(h.saved.all(), vec!["gho_secret"]);
}

#[tokio::test]
async fn still_signs_in_when_looking_up_the_login_fails() {
    let h = make_flow(
        vec![json!({ "access_token": "gho_x" }).into()],
        Options {
            lookup_login: Some(Arc::new(|_| {
                async { Err("rate limited".to_string()) }.boxed()
            })),
            ..Options::default()
        },
    );
    let started = h.flow.start().await.unwrap();
    assert_eq!(
        settle(&h.flow, &started.id).await,
        Some(DeviceFlowStatus::Authorized { login: None })
    );
}

#[tokio::test]
async fn waits_longer_when_github_says_to_slow_down() {
    let h = make_flow(
        vec![
            json!({ "error": "slow_down", "interval": 10 }).into(),
            json!({ "access_token": "x" }).into(),
        ],
        Options::default(),
    );
    let started = h.flow.start().await.unwrap();
    settle(&h.flow, &started.id).await;
    assert_eq!(
        h.waits.all(),
        vec![Duration::from_secs(5), Duration::from_secs(10)]
    );
}

#[tokio::test]
async fn keeps_polling_through_a_failed_request() {
    let h = make_flow(
        vec![
            Reply::Raw(response(502, "oops")),
            json!({ "access_token": "x" }).into(),
        ],
        Options::default(),
    );
    let started = h.flow.start().await.unwrap();
    assert!(matches!(
        settle(&h.flow, &started.id).await,
        Some(DeviceFlowStatus::Authorized { .. })
    ));
    assert_eq!(h.saved.all(), vec!["x"]);
}

#[tokio::test]
async fn reports_a_denial() {
    let h = make_flow(
        vec![json!({ "error": "access_denied" }).into()],
        Options::default(),
    );
    let started = h.flow.start().await.unwrap();
    assert_eq!(
        settle(&h.flow, &started.id).await,
        Some(DeviceFlowStatus::Denied)
    );
}

#[tokio::test]
async fn reports_expiry_when_github_says_the_code_expired() {
    let h = make_flow(
        vec![json!({ "error": "expired_token" }).into()],
        Options::default(),
    );
    let started = h.flow.start().await.unwrap();
    assert_eq!(
        settle(&h.flow, &started.id).await,
        Some(DeviceFlowStatus::Expired)
    );
}

#[tokio::test]
async fn stops_polling_once_the_codes_lifetime_has_passed() {
    let now = Arc::new(AtomicI64::new(0));
    let h = make_flow(
        vec![],
        Options {
            now: Some(now.clone()),
            ..Options::default()
        },
    );
    let started = h.flow.start().await.unwrap();
    now.store(901_000, Ordering::SeqCst);
    assert_eq!(
        settle(&h.flow, &started.id).await,
        Some(DeviceFlowStatus::Expired)
    );
    assert_eq!(h.paths(), vec!["/login/device/code"]);
}

#[tokio::test]
async fn explains_a_device_flow_turned_off_on_the_oauth_app() {
    let h = make_flow(
        vec![json!({ "error": "device_flow_disabled" }).into()],
        Options::default(),
    );
    let started = h.flow.start().await.unwrap();
    match settle(&h.flow, &started.id).await {
        Some(DeviceFlowStatus::Failed { error }) => assert!(error.contains("Enable it"), "{error}"),
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[tokio::test]
async fn reports_a_failure_to_save_the_token_instead_of_claiming_success() {
    let h = make_flow(
        vec![json!({ "access_token": "gho_x" }).into()],
        Options {
            save_token: Some(Arc::new(|_| {
                async { Err("keychain locked".to_string()) }.boxed()
            })),
            ..Options::default()
        },
    );
    let started = h.flow.start().await.unwrap();
    match settle(&h.flow, &started.id).await {
        Some(DeviceFlowStatus::Failed { error }) => {
            assert!(error.contains("keychain locked"), "{error}")
        }
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[tokio::test]
async fn never_saves_the_token_of_a_cancelled_sign_in() {
    let h = make_flow(
        vec![json!({ "access_token": "gho_x" }).into()],
        Options::default(),
    );
    let started = h.flow.start().await.unwrap();
    h.flow.cancel(&started.id);
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(h.flow.status(&started.id), None);
    assert!(h.saved.all().is_empty());
    assert_eq!(h.paths(), vec!["/login/device/code"]);
}

#[tokio::test]
async fn stops_the_previous_sign_in_when_a_new_one_starts() {
    let h = make_flow(
        vec![json!({ "access_token": "only-one" }).into()],
        Options::default(),
    );
    let first = h.flow.start().await.unwrap();
    let second = h.flow.start().await.unwrap();
    settle(&h.flow, &second.id).await;
    assert_eq!(h.flow.status(&first.id), None);
    // One token was issued, and only the current sign-in may save it.
    assert_eq!(h.saved.all(), vec!["only-one"]);
    assert!(matches!(
        h.flow.status(&second.id),
        Some(DeviceFlowStatus::Authorized { .. })
    ));
}

#[test]
fn reports_status_in_the_shape_the_settings_page_reads() {
    let pending = DeviceFlowStatus::Pending {
        user_code: "ABCD-1234".into(),
        verification_uri: "https://github.com/login/device".into(),
        expires_at: "2026-01-01T00:15:00.000Z".into(),
    };
    assert_eq!(
        serde_json::to_value(pending).unwrap(),
        json!({
            "state": "pending",
            "userCode": "ABCD-1234",
            "verificationUri": "https://github.com/login/device",
            "expiresAt": "2026-01-01T00:15:00.000Z",
        })
    );
    assert_eq!(
        serde_json::to_value(DeviceFlowStatus::Authorized { login: None }).unwrap(),
        json!({ "state": "authorized", "login": null })
    );
    assert_eq!(
        serde_json::to_value(DeviceFlowStatus::Denied).unwrap(),
        json!({ "state": "denied" })
    );
}

#[test]
fn lets_a_build_point_at_its_own_oauth_app() {
    assert_eq!(github_client_id(Some(" other-app ")), "other-app");
}

#[test]
fn falls_back_to_the_shipped_oauth_app_when_the_variable_is_blank() {
    assert_eq!(github_client_id(Some("  ")), "Ov23li5eiMR2dElA7v2T");
    assert_eq!(github_client_id(None), "Ov23li5eiMR2dElA7v2T");
}
