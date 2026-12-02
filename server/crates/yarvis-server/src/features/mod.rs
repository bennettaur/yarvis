//! Routes ported from the Bun sidecar, served here instead of through the
//! proxy. Each keeps its sidecar path: the client still calls
//! `/api/sidecar/api/<path>`, and a path registered here is answered here
//! while every other one still reaches the sidecar. `docs/rust-port.md`
//! has the conventions.
//!
//! [`crate::sidecar_proxy::native_guard`] authenticates every request with
//! the scope the proxy would have asked for and puts the device in the
//! request's extensions.

pub mod events;
pub mod todos;

use axum::Router;
use axum::body::Bytes;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use serde::de::DeserializeOwned;

use crate::AppState;
use crate::error::ApiError;

pub fn router(state: &AppState) -> Router<AppState> {
    Router::new()
        .nest("/events", events::router())
        .nest("/todos", todos::router())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::sidecar_proxy::native_guard,
        ))
}

/// The request's query string as its pairs, for routes that take a key more
/// than once (`?type=a&type=b`), which `axum::extract::Query` can't read.
pub struct QueryPairs(Vec<(String, String)>);

impl QueryPairs {
    /// The first value for `key`, as Hono's `c.req.query(key)` gave it.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Every value for `key`, in order.
    pub fn all<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.0
            .iter()
            .filter(move |(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

impl<S: Send + Sync> FromRequestParts<S> for QueryPairs {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let query = parts.uri.query().unwrap_or_default();
        Ok(Self(
            url::form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect(),
        ))
    }
}

/// Parses a JSON body the way the sidecar's routes did: a body that isn't
/// JSON, or doesn't match `T`, is a 400 naming what was wrong. The sidecar
/// sent zod's error object; the web UI reads a string `error` just as well.
pub fn json_body<T: DeserializeOwned>(body: &Bytes) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|e| ApiError::bad_request(e.to_string()))
}

/// Whether `id` is shaped like a UUID. Matched by shape rather than parsed,
/// as the sidecar did: Postgres accepts ids whose version bits a strict
/// parser would refuse.
pub fn is_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// A field a PATCH body may set, clear (`null`) or leave alone (absent).
/// Serde can't tell absent from `null` with a plain `Option<Option<T>>`
/// unless the field is marked `#[serde(default, deserialize_with = ...)]`;
/// this type does that once.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Patch<T> {
    #[default]
    Absent,
    Null,
    Value(T),
}

impl<T> Patch<T> {
    pub fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }

    /// `None` when absent, `Some(None)` when cleared.
    pub fn into_option(self) -> Option<Option<T>> {
        match self {
            Self::Absent => None,
            Self::Null => Some(None),
            Self::Value(v) => Some(Some(v)),
        }
    }
}

impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for Patch<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Option::<T>::deserialize(deserializer)? {
            None => Self::Null,
            Some(v) => Self::Value(v),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_shape() {
        assert!(is_uuid("00000000-0000-4000-8000-000000000000"));
        assert!(is_uuid("ABCDEF00-0000-0000-0000-000000000000"));
        assert!(!is_uuid("not-a-uuid"));
        assert!(!is_uuid("00000000-0000-4000-8000-00000000000g"));
    }

    #[test]
    fn patch_tells_absent_from_null() {
        #[derive(serde::Deserialize)]
        struct Body {
            #[serde(default)]
            a: Patch<String>,
            #[serde(default)]
            b: Patch<String>,
            #[serde(default)]
            c: Patch<String>,
        }
        let body: Body = serde_json::from_str(r#"{"a": null, "b": "x"}"#).unwrap();
        assert_eq!(body.a, Patch::Null);
        assert_eq!(body.b, Patch::Value("x".into()));
        assert_eq!(body.c, Patch::Absent);
    }
}
