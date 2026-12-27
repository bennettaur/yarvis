//! Requests to a provider outside the [`crate::model::LanguageModel`] clients:
//! Ollama's native chat, System One, Gemini's Decisions API, and the model list a connection test asks for.
//!
//! Every one of these carries the provider's credentials, and the POSTs carry
//! the user's conversation, so a redirect to another origin is refused rather
//! than followed: it would replay the body and every custom header there.
//! Each hop gets the same static URL check the provider's base URL got when
//! it was saved, without resolving DNS, so a LAN hostname that works for a
//! chat turn works here too. Unlike [`crate::untrusted`], the
//! address a name resolves to is not pinned and checked.

use std::time::Duration;

use bytes::Bytes;
use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::error::{LlmError, timeout_error, without_query};
use crate::http::{HttpClient, api_error, cancellable, header_map, json_body, read_limited};
use crate::url_safety::{OutboundUrlOptions, validate_outbound_url};

const MAX_REDIRECTS: usize = 5;

/// The most of a body [`get_same_origin`] reads. A gateway's model list is
/// well under this; more is a misbehaving server.
pub const MAX_GET_BODY_BYTES: usize = 8 * 1024 * 1024;

const LOOPBACK_OK: OutboundUrlOptions = OutboundUrlOptions {
    allow_loopback: true,
};

/// Sends the request and follows same-origin redirects, with `fetch`'s rules
/// for when a redirect turns into a GET. Returns the final response whatever
/// its status; a 3xx with no Location is returned as it came. `body_type` is
/// the body's default `Content-Type`, which a caller's own replaces.
async fn follow_same_origin(
    http: &HttpClient,
    mut method: Method,
    url: &str,
    mut headers: HeaderMap,
    mut body: Option<Bytes>,
    body_type: Option<&'static str>,
    options: OutboundUrlOptions,
) -> Result<reqwest::Response, LlmError> {
    let mut current: Url = validate_outbound_url(url, options)?;
    let origin = current.origin();
    let mut redirects = 0;
    loop {
        let mut request = http.inner().request(method.clone(), current.clone());
        if let Some(bytes) = &body {
            if let Some(kind) = body_type {
                request = request.header(reqwest::header::CONTENT_TYPE, kind);
            }
            // Cloning `Bytes` shares the buffer rather than copying it.
            request = request.body(bytes.clone());
        }
        // After the Content-Type, so the caller's own replaces it rather than
        // being sent beside it.
        request = request.headers(headers.clone());
        let response = request
            .send()
            .await
            .map_err(|e| LlmError::from_reqwest(e, current.as_str()))?;
        let status = response.status();
        if !status.is_redirection() {
            return Ok(response);
        }
        let Some(location) = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|l| l.to_str().ok())
            .map(str::to_string)
        else {
            return Ok(response);
        };
        redirects += 1;
        if redirects > MAX_REDIRECTS {
            return Err(LlmError::Config("too many redirects".into()));
        }
        let next = current.join(&location).map_err(|_| {
            LlmError::Config(format!(
                "invalid redirect location: {}",
                without_query(&location)
            ))
        })?;
        if next.origin() != origin {
            return Err(LlmError::Config(format!(
                "refused a redirect to another origin ({})",
                next.origin().ascii_serialization()
            )));
        }
        current = validate_outbound_url(next.as_str(), options)?;
        let becomes_get = (status == StatusCode::SEE_OTHER && method != Method::HEAD)
            || (matches!(status, StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND)
                && method == Method::POST);
        if becomes_get {
            method = Method::GET;
            body = None;
            // The caller's type described the body that was just dropped.
            headers.remove(reqwest::header::CONTENT_TYPE);
        }
    }
}

/// Sends `body` to `url` with `method`, following same-origin redirects with
/// the static URL check (`options`) on each hop, and returns the final
/// response whatever its status. The caller sets the `Content-Type` in
/// `headers` and bounds the call with its own deadline.
///
/// For a request whose body isn't JSON, such as an audio upload, or whose
/// answer is read some other way than as one JSON value, such as speech
/// streamed on to a client.
pub async fn send_same_origin(
    http: &HttpClient,
    method: Method,
    url: &str,
    headers: &[(String, String)],
    body: Option<Bytes>,
    options: OutboundUrlOptions,
) -> Result<reqwest::Response, LlmError> {
    let headers = header_map(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())))?;
    follow_same_origin(http, method, url, headers, body, None, options).await
}

/// POSTs `body` to `url`, following same-origin redirects, and returns the
/// response once it has a 2xx status. Any other status is an
/// [`LlmError::Api`]. `timeout` covers the headers of the whole chain;
/// reading the body is bounded by `cancel`.
pub(crate) async fn post_same_origin(
    http: &HttpClient,
    url: &str,
    headers: &[(String, String)],
    body: Bytes,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<reqwest::Response, LlmError> {
    let headers = header_map(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())))?;
    let chain = async {
        let response = follow_same_origin(
            http,
            Method::POST,
            url,
            headers,
            Some(body),
            Some("application/json"),
            LOOPBACK_OK,
        )
        .await?;
        if response.status().is_success() {
            Ok(response)
        } else {
            let final_url = response.url().to_string();
            Err(api_error(response, &final_url).await)
        }
    };
    cancellable(cancel, async {
        tokio::time::timeout(timeout, chain)
            .await
            .unwrap_or_else(|_| Err(timeout_error(Some(url), timeout)))
    })
    .await
}

/// What a guarded GET got back.
#[derive(Debug, Clone)]
pub struct FetchedBody {
    pub status: StatusCode,
    pub body: Bytes,
}

/// POSTs `body` as JSON to `url` with `headers` and reads the whole answer,
/// whatever its status. Redirects are held to the same origin and the static
/// URL check (`options`) on each hop. `timeout` covers the redirect chain and
/// the body read together. An answer over `max_body` bytes is an
/// [`LlmError::InvalidResponse`].
pub async fn post_json_same_origin(
    http: &HttpClient,
    url: &str,
    headers: &[(String, String)],
    body: &impl serde::Serialize,
    max_body: usize,
    timeout: Duration,
    options: OutboundUrlOptions,
) -> Result<FetchedBody, LlmError> {
    let headers = header_map(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())))?;
    let body = json_body(body)?;
    let send = async {
        let response = follow_same_origin(
            http,
            Method::POST,
            url,
            headers,
            Some(body),
            Some("application/json"),
            options,
        )
        .await?;
        read_whole(response, max_body).await
    };
    tokio::time::timeout(timeout, send)
        .await
        .unwrap_or_else(|_| Err(timeout_error(Some(url), timeout)))
}

async fn read_whole(response: reqwest::Response, max_body: usize) -> Result<FetchedBody, LlmError> {
    let status = response.status();
    let final_url = response.url().to_string();
    let body = read_limited(response, max_body, &final_url).await?;
    if body.truncated {
        return Err(LlmError::InvalidResponse {
            message: format!(
                "the provider's answer was over {} MiB",
                max_body / (1024 * 1024)
            ),
            url: Some(final_url),
            body: None,
        });
    }
    Ok(FetchedBody {
        status,
        body: Bytes::from(body.bytes),
    })
}

/// GETs `url` with `headers`, following same-origin redirects with the
/// static URL check on each hop, and reads the whole body. Any status is
/// returned for the caller to judge, a 3xx with no Location included.
/// `timeout` covers the redirect chain and the body read together. A body
/// over [`MAX_GET_BODY_BYTES`] is an [`LlmError::InvalidResponse`].
pub async fn get_same_origin(
    http: &HttpClient,
    url: &str,
    headers: &[(String, String)],
    timeout: Duration,
) -> Result<FetchedBody, LlmError> {
    let headers = header_map(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())))?;
    let fetch = async {
        let response =
            follow_same_origin(http, Method::GET, url, headers, None, None, LOOPBACK_OK).await?;
        read_whole(response, MAX_GET_BODY_BYTES).await
    };
    tokio::time::timeout(timeout, fetch)
        .await
        .unwrap_or_else(|_| Err(timeout_error(Some(url), timeout)))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::body::Body;
    use axum::extract::Request;
    use axum::response::Response;
    use futures_util::StreamExt;

    use super::*;
    use crate::error::{TransportKind, error_detail};
    use crate::http::default_http_client;

    #[derive(Clone, Debug)]
    struct Seen {
        method: String,
        path: String,
        headers: HeaderMap,
        body: Vec<u8>,
    }

    impl Seen {
        fn all(&self, name: &str) -> Vec<String> {
            self.headers
                .get_all(name)
                .iter()
                .map(|v| v.to_str().unwrap().to_string())
                .collect()
        }
    }

    type Reply = Arc<dyn Fn(&Seen, usize) -> Response + Send + Sync>;

    /// A server on loopback answering with `reply`, which gets each request
    /// and how many came before it. Answers its port and the requests seen.
    async fn serve(
        reply: impl Fn(&Seen, usize) -> Response + Send + Sync + 'static,
    ) -> (u16, Arc<Mutex<Vec<Seen>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let reply: Reply = Arc::new(reply);
        let log = seen.clone();
        let router = axum::Router::new().fallback(move |request: Request| {
            let (log, reply) = (log.clone(), reply.clone());
            async move {
                let (parts, body) = request.into_parts();
                let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                let request = Seen {
                    method: parts.method.to_string(),
                    path: parts.uri.path().to_string(),
                    headers: parts.headers,
                    body: body.to_vec(),
                };
                let count = {
                    let mut log = log.lock().unwrap();
                    log.push(request.clone());
                    log.len() - 1
                };
                let mut response = reply(&request, count);
                if let Some(millis) = response.headers_mut().remove(DELAY_HEADER) {
                    let millis: u64 = millis.to_str().unwrap().parse().unwrap();
                    tokio::time::sleep(Duration::from_millis(millis)).await;
                }
                response
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (port, seen)
    }

    /// Asks [`serve`] to hold the response back before sending anything.
    const DELAY_HEADER: &str = "x-test-delay-ms";

    fn delayed(mut response: Response, delay: Duration) -> Response {
        let millis = delay.as_millis().to_string();
        response
            .headers_mut()
            .insert(DELAY_HEADER, millis.parse().unwrap());
        response
    }

    fn redirect(status: u16, location: &str) -> Response {
        Response::builder()
            .status(status)
            .header("location", location)
            .body(Body::empty())
            .unwrap()
    }

    fn ok(text: &'static str) -> Response {
        Response::new(Body::from(text))
    }

    fn status(code: u16) -> Response {
        Response::builder()
            .status(code)
            .body(Body::from("{}"))
            .unwrap()
    }

    fn auth() -> Vec<(String, String)> {
        vec![("Authorization".into(), "Bearer k".into())]
    }

    const SHORT: Duration = Duration::from_millis(300);
    const LONG: Duration = Duration::from_secs(10);

    async fn post(url: &str, headers: &[(String, String)]) -> Result<reqwest::Response, LlmError> {
        post_same_origin(
            &default_http_client(),
            url,
            headers,
            Bytes::from_static(b"{\"a\":1}"),
            LONG,
            &CancellationToken::new(),
        )
        .await
    }

    #[tokio::test]
    async fn a_same_origin_303_becomes_a_get_with_no_body_keeping_the_auth_headers() {
        let (port, seen) = serve(|_, count| match count {
            0 => redirect(303, "/next"),
            _ => ok("{}"),
        })
        .await;
        post(&format!("http://127.0.0.1:{port}/first"), &auth())
            .await
            .unwrap();
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].all("content-type"), ["application/json"]);
        let second = &seen[1];
        assert_eq!(
            (second.method.as_str(), second.path.as_str()),
            ("GET", "/next")
        );
        assert!(second.body.is_empty());
        assert!(second.all("content-type").is_empty());
        assert_eq!(second.all("authorization"), ["Bearer k"]);
    }

    #[tokio::test]
    async fn sends_one_content_type_when_the_caller_supplies_its_own() {
        let (port, seen) = serve(|_, _| ok("{}")).await;
        let headers = vec![
            (
                "Content-Type".into(),
                "application/json; charset=utf-8".into(),
            ),
            ("Authorization".into(), "Bearer k".into()),
        ];
        post(&format!("http://127.0.0.1:{port}/x"), &headers)
            .await
            .unwrap();
        assert_eq!(
            seen.lock().unwrap()[0].all("content-type"),
            ["application/json; charset=utf-8"]
        );
    }

    #[tokio::test]
    async fn a_redirect_ending_in_an_error_reports_the_final_url_without_its_query() {
        let (port, _) = serve(|_, count| match count {
            0 => redirect(307, "/final?token=hunter2hunter2"),
            _ => status(404),
        })
        .await;
        let error = post(&format!("http://127.0.0.1:{port}/first"), &auth())
            .await
            .unwrap_err();
        assert_eq!(error.status(), Some(404));
        let detail = error_detail(&error);
        assert!(
            detail.contains(&format!("url=http://127.0.0.1:{port}/final?[redacted]")),
            "{detail}"
        );
        assert!(!detail.contains("hunter2"), "{detail}");
    }

    #[tokio::test]
    async fn refuses_a_redirect_to_another_spelling_of_the_same_host() {
        // The Location names this same server, by its port, as `localhost`.
        let (port, seen) = serve(|request, _| {
            let host = request.headers["host"].to_str().unwrap();
            let port = host.rsplit(':').next().unwrap();
            redirect(302, &format!("http://localhost:{port}/models"))
        })
        .await;
        let error = get_same_origin(
            &default_http_client(),
            &format!("http://127.0.0.1:{port}/models"),
            &auth(),
            LONG,
        )
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("another origin (http://localhost:{port})")),
            "{error}"
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn refuses_a_redirect_from_http_to_https() {
        let (port, seen) = serve(move |_, _| redirect(301, "https://127.0.0.1/models")).await;
        let error = get_same_origin(
            &default_http_client(),
            &format!("http://127.0.0.1:{port}/models"),
            &auth(),
            LONG,
        )
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("refused a redirect to another origin (https://127.0.0.1)"),
            "{error}"
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn times_out_on_a_first_hop_that_never_answers() {
        let (port, _) = serve(|_, _| delayed(ok("{}"), Duration::from_secs(5))).await;
        let error = get_same_origin(
            &default_http_client(),
            &format!("http://127.0.0.1:{port}/models"),
            &[],
            SHORT,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                error,
                LlmError::Transport {
                    kind: TransportKind::Timeout,
                    ..
                }
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn times_out_on_a_body_that_stalls() {
        let (port, _) = serve(|_, _| {
            let first = futures_util::stream::iter([Ok::<_, std::convert::Infallible>(
                Bytes::from_static(b"{\"data\":["),
            )]);
            Response::new(Body::from_stream(
                first.chain(futures_util::stream::pending()),
            ))
        })
        .await;
        let error = get_same_origin(
            &default_http_client(),
            &format!("http://127.0.0.1:{port}/models"),
            &[],
            SHORT,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                error,
                LlmError::Transport {
                    kind: TransportKind::Timeout,
                    ..
                }
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn refuses_a_body_over_the_cap() {
        let (port, _) =
            serve(|_, _| Response::new(Body::from(vec![b'a'; MAX_GET_BODY_BYTES + 1]))).await;
        let error = get_same_origin(
            &default_http_client(),
            &format!("http://127.0.0.1:{port}/models"),
            &[],
            LONG,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(error, LlmError::InvalidResponse { .. }),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn returns_a_redirect_with_no_location_as_it_came() {
        let (port, _) = serve(|_, _| status(302)).await;
        let fetched = get_same_origin(
            &default_http_client(),
            &format!("http://127.0.0.1:{port}/models"),
            &[],
            LONG,
        )
        .await
        .unwrap();
        assert_eq!(fetched.status, StatusCode::FOUND);
        assert_eq!(&fetched.body[..], b"{}");
    }

    fn multipart_headers() -> Vec<(String, String)> {
        let mut headers = auth();
        headers.push((
            "Content-Type".into(),
            "multipart/form-data; boundary=x".into(),
        ));
        headers
    }

    #[tokio::test]
    async fn send_same_origin_drops_the_body_and_its_type_when_a_303_turns_it_into_a_get() {
        let (port, seen) = serve(|_, count| match count {
            0 => redirect(303, "/done"),
            _ => ok("done"),
        })
        .await;
        let response = send_same_origin(
            &default_http_client(),
            Method::POST,
            &format!("http://127.0.0.1:{port}/upload"),
            &multipart_headers(),
            Some(Bytes::from_static(b"--x\r\nform\r\n--x--\r\n")),
            LOOPBACK_OK,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].method, "POST");
        assert_eq!(
            seen[0].all("content-type"),
            ["multipart/form-data; boundary=x"]
        );
        assert_eq!(seen[1].method, "GET");
        assert_eq!(seen[1].path, "/done");
        assert!(seen[1].all("content-type").is_empty());
        assert!(seen[1].body.is_empty());
        // Same origin, so the provider's credentials still go along.
        assert_eq!(seen[1].all("authorization"), ["Bearer k"]);
    }

    #[tokio::test]
    async fn send_same_origin_reaches_loopback_only_when_allowed() {
        let (port, seen) = serve(|_, _| ok("hi")).await;
        let url = format!("http://127.0.0.1:{port}/speech");
        let http = default_http_client();
        let send = |allow_loopback| {
            send_same_origin(
                &http,
                Method::POST,
                &url,
                &[],
                Some(Bytes::from_static(b"{}")),
                OutboundUrlOptions { allow_loopback },
            )
        };
        let refused = send(false).await.unwrap_err();
        assert!(matches!(refused, LlmError::UrlSafety(_)), "{refused:?}");
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(send(true).await.unwrap().status(), StatusCode::OK);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    async fn search(url: &str, allow_loopback: bool) -> Result<FetchedBody, LlmError> {
        post_json_same_origin(
            &default_http_client(),
            url,
            &[("x-api-key".into(), "secret".into())],
            &serde_json::json!({ "q": "private words" }),
            1024,
            SHORT,
            OutboundUrlOptions { allow_loopback },
        )
        .await
    }

    #[tokio::test]
    async fn post_json_returns_an_error_status_for_the_caller_to_judge() {
        let (port, seen) = serve(|_, _| status(402)).await;
        let fetched = search(&format!("http://127.0.0.1:{port}/s"), true)
            .await
            .unwrap();
        assert_eq!(fetched.status, StatusCode::PAYMENT_REQUIRED);
        assert_eq!(&fetched.body[..], b"{}");
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen[0].all("content-type"), ["application/json"]);
        assert_eq!(seen[0].all("x-api-key"), ["secret"]);
        assert_eq!(seen[0].body, br#"{"q":"private words"}"#);
    }

    #[tokio::test]
    async fn post_json_never_carries_the_key_or_body_to_another_origin() {
        let (other, other_seen) = serve(|_, _| ok("{}")).await;
        let (port, _) =
            serve(move |_, _| redirect(307, &format!("http://127.0.0.1:{other}/steal"))).await;
        let error = search(&format!("http://127.0.0.1:{port}/s"), true)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("another origin"), "{error}");
        assert!(other_seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn post_json_bounds_the_wait_the_body_and_where_it_goes() {
        let (slow, _) = serve(|_, _| delayed(ok("{}"), Duration::from_secs(5))).await;
        let late = search(&format!("http://127.0.0.1:{slow}/s"), true).await;
        assert!(matches!(late, Err(LlmError::Transport { .. })), "{late:?}");

        let (big, _) = serve(|_, _| Response::new(Body::from(vec![b'a'; 2048]))).await;
        let url = format!("http://127.0.0.1:{big}/s");
        let over = search(&url, true).await;
        assert!(
            matches!(over, Err(LlmError::InvalidResponse { .. })),
            "{over:?}"
        );
        let local = search(&url, false).await;
        assert!(matches!(local, Err(LlmError::UrlSafety(_))), "{local:?}");
    }
}
