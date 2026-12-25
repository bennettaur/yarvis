//! Serves the built web UI from `config.server.web_dir`.
//!
//! A path with no file behind it gets `index.html`, so a reload on a client
//! route like `/settings` loads the app rather than a 404. Two kinds of path
//! never fall back: an unknown `/api` route is a JSON 404, not a page of HTML
//! a client would fail to parse, and a missing file under `/assets/` is a 404,
//! so a tab from before an update fails to load a script that's gone rather
//! than getting HTML in its place.
//!
//! Vite puts a hash of the content in every name under `/assets/`, so browsers
//! keep those for good. Every other name is the same in each build, so browsers
//! check those each time.

use std::path::Path;

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

use crate::error::ApiError;

const HASHED: HeaderValue = HeaderValue::from_static("public, max-age=31536000, immutable");
const REVALIDATE: HeaderValue = HeaderValue::from_static("no-cache");

#[derive(Clone)]
struct WebFiles {
    /// Answers a missing file with a 404.
    assets: ServeDir,
    /// Answers a missing file with `index.html`.
    pages: ServeDir<ServeFile>,
}

/// The fallback for every route the router doesn't define.
pub fn fallback<S: Clone + Send + Sync + 'static>(web_dir: Option<&Path>) -> Router<S> {
    let Some(dir) = web_dir else {
        return Router::new().fallback(|| async { ApiError::not_found() });
    };
    let files = WebFiles {
        assets: ServeDir::new(dir),
        pages: ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html"))),
    };
    Router::new().fallback(move |request: Request| {
        let files = files.clone();
        async move { files.serve(request).await }
    })
}

impl WebFiles {
    async fn serve(self, request: Request) -> Response {
        let path = request.uri().path();
        if path == "/api" || path.starts_with("/api/") {
            return ApiError::not_found().into_response();
        }
        // `ServeDir` answers every failure with a response, so it never errs.
        if path.starts_with("/assets/") {
            let Ok(mut response) = self.assets.oneshot(request).await;
            let status = response.status();
            if status.is_success() || status == StatusCode::NOT_MODIFIED {
                response.headers_mut().insert(header::CACHE_CONTROL, HASHED);
            }
            return response.into_response();
        }
        let Ok(mut response) = self.pages.oneshot(request).await;
        let headers = response.headers_mut();
        headers.insert(header::CACHE_CONTROL, REVALIDATE);
        // After a rollback the page is older than a browser's cached copy, so a
        // date check would answer 304 and keep a page whose assets are gone.
        if is_html(headers) {
            headers.remove(header::LAST_MODIFIED);
        }
        response.into_response()
    }
}

fn is_html(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .is_some_and(|kind| kind.as_bytes().starts_with(b"text/html"))
}
