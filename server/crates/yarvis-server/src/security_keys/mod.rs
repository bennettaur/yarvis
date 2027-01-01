//! `/api/security-keys`: the hardware security keys (YubiKey, Titan) that
//! sign approvals.
//!
//! A key is registered from a browser page served by this server, behind
//! [`Fresh<Admin>`], and only with attestation that chains to a pinned vendor
//! CA ([`webauthn`]). Signing is a library call for the feature that needs a
//! signature: [`begin_signing`] takes the challenge the key should sign, and
//! [`finish_signing`] checks what came back.
//!
//! WebAuthn calls each register or sign round trip a ceremony: the server
//! issues a challenge, the browser asks the key, and the server checks the
//! answer. Each challenge is stored for one ceremony and taken once.
//!
//! A credential works only on the host it was registered on (its RP ID), so a
//! key registered on `localhost` signs nothing for a page on a Tailscale name.
//! This server is stricter and takes a signature only from the exact origin,
//! port included, the key was registered from.

pub mod webauthn;

use std::sync::Arc;

use axum::extract::{FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use self::webauthn::{AttestationRoots, ES256, Expected};
use crate::AppState;
use crate::auth::fresh::Fresh;
use crate::auth::{Admin, Authed, new_id};
use crate::config::https_origin;
use crate::devices::device_name;
use crate::error::{ApiError, ApiResult};
use crate::store::{StoreError, now_ms};

/// How long the browser, and the user with their key, have to answer.
pub const CEREMONY_TIMEOUT_MS: i64 = 2 * 60 * 1000;

/// The keys are non-discoverable, so this handle is never stored on them;
/// WebAuthn still requires one.
const USER_HANDLE: &[u8] = b"yarvis-account";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/security-keys", get(list).post(register))
        .route("/api/security-keys/export", get(export))
        .route("/api/security-keys/registration", post(start_registration))
        .route("/api/security-keys/{id}", delete(revoke))
}

/// The CAs registrations are checked against: the pinned vendor CAs, or a
/// test's own.
pub type Roots = Arc<AttestationRoots>;

/// The page a ceremony runs on, from the request's `Origin`. A key signs for
/// the page's host, so it has to be one this server is served on:
/// `localhost` on any port, or one of `auth.origins` over HTTPS. WebAuthn
/// takes no IP address as an RP ID, and needs HTTPS anywhere but
/// `localhost`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub origin: String,
    pub rp_id: String,
}

impl Page {
    pub fn from_origin(origin: &str, allowed_origins: &[String]) -> Option<Self> {
        let uri: axum::http::Uri = origin.parse().ok()?;
        let authority = uri.authority()?;
        let host = authority.host();
        // A browser sends a bare, lowercase origin. Anything else didn't come
        // from one, and would make the stored origin differ from the one in
        // the key's client data.
        let is_bare_origin = matches!(uri.path(), "" | "/")
            && uri.query().is_none()
            && !authority.as_str().contains('@')
            && host == host.to_ascii_lowercase();
        if !is_bare_origin {
            return None;
        }
        let page = Self {
            origin: origin.trim_end_matches('/').to_string(),
            rp_id: host.to_string(),
        };
        if host == "localhost" && matches!(uri.scheme_str(), Some("http" | "https")) {
            return Some(page);
        }
        let listed = allowed_origins
            .iter()
            .filter_map(|allowed| https_origin(allowed))
            .any(|(allowed, _)| allowed == page.origin);
        listed.then_some(page)
    }

    /// The page that sent a request with these headers.
    pub fn from_headers(headers: &HeaderMap, state: &AppState) -> ApiResult<Self> {
        let origin = headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        Page::from_origin(origin, &state.config.auth.origins).ok_or_else(|| {
            ApiError::bad_request("security keys work only from this server's own pages")
                .with_detail(
                    "open Yarvis on localhost, or on an HTTPS origin listed in auth.origins",
                )
        })
    }

    fn expected<'a>(&'a self, challenge: &'a [u8]) -> Expected<'a> {
        Expected {
            rp_id: &self.rp_id,
            origin: &self.origin,
            challenge,
        }
    }
}

impl FromRequestParts<AppState> for Page {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        Page::from_headers(&parts.headers, state)
    }
}

/// What a challenge was issued for, so one issued to register can't be
/// answered as a signature or the other way round.
#[derive(Debug, Clone, Copy)]
enum Purpose {
    Register,
    Sign,
}

impl Purpose {
    fn as_str(self) -> &'static str {
        match self {
            Purpose::Register => "register",
            Purpose::Sign => "sign",
        }
    }
}

/// One ceremony for the browser to run, with
/// `navigator.credentials.create()` or `.get()`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ceremony {
    /// Sent back with the browser's answer.
    pub challenge_id: String,
    /// The options for `navigator.credentials`, in WebAuthn's JSON form
    /// (binary fields base64url), so `parseCreationOptionsFromJSON` or
    /// `parseRequestOptionsFromJSON` takes them as they are.
    pub public_key: Value,
}

async fn start_registration(
    State(state): State<AppState>,
    Fresh { device, .. }: Fresh<Admin>,
    page: Page,
) -> ApiResult<Json<Ceremony>> {
    let (challenge_id, challenge) =
        issue_challenge(&state, Purpose::Register, &device.device_id, &page).await?;
    let exclude = credential_descriptors(&keys_on_host(&state, &page.rp_id).await?);
    Ok(Json(Ceremony {
        challenge_id,
        public_key: json!({
            "rp": { "id": page.rp_id, "name": "Yarvis" },
            "user": {
                "id": URL_SAFE_NO_PAD.encode(USER_HANDLE),
                "name": "yarvis",
                "displayName": "Yarvis",
            },
            "challenge": URL_SAFE_NO_PAD.encode(challenge),
            "pubKeyCredParams": [{ "type": "public-key", "alg": ES256 }],
            "timeout": CEREMONY_TIMEOUT_MS,
            "attestation": "direct",
            "authenticatorSelection": {
                "authenticatorAttachment": "cross-platform",
                "residentKey": "discouraged",
                "requireResidentKey": false,
                "userVerification": "required",
            },
            "excludeCredentials": exclude,
            "hints": ["security-key"],
        }),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterBody {
    challenge_id: String,
    name: String,
    /// base64url, as the browser's `PublicKeyCredential.toJSON()` gives it.
    client_data_json: String,
    attestation_object: String,
}

async fn register(
    State(state): State<AppState>,
    Fresh { device, .. }: Fresh<Admin>,
    page: Page,
    Json(body): Json<RegisterBody>,
) -> ApiResult<Json<KeyRow>> {
    let name = device_name(&body.name)?;
    let challenge = take_challenge(
        &state,
        &body.challenge_id,
        Purpose::Register,
        &device.device_id,
        &page,
    )
    .await?;
    let client_data = decode_base64url(&body.client_data_json, "clientDataJSON")?;
    let attestation = decode_base64url(&body.attestation_object, "attestationObject")?;
    let credential = webauthn::verify_registration(
        &client_data,
        &attestation,
        page.expected(&challenge),
        &state.security_key_roots,
    )
    .map_err(|refused| ApiError::bad_request(refused.0))?;

    let id = new_id();
    let created_at = now_ms();
    let db = state.store.db()?;
    let inserted = sqlx::query(
        "INSERT INTO security_keys
             (id, name, credential_id, public_key, rp_id, vendor, aaguid, sign_count,
              created_by, created_at, origin)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
         ON CONFLICT (credential_id) DO NOTHING",
    )
    .bind(&id)
    .bind(&name)
    .bind(&credential.credential_id)
    .bind(&credential.public_key)
    .bind(&page.rp_id)
    .bind(credential.vendor)
    .bind(Uuid::from_bytes(credential.aaguid).to_string())
    .bind(i64::from(credential.sign_count))
    .bind(&device.device_id)
    .bind(created_at)
    .bind(&page.origin)
    .execute(db)
    .await
    .map_err(StoreError::from)?
    .rows_affected();
    if inserted == 0 {
        let revoked: Option<bool> = sqlx::query_scalar(
            "SELECT revoked_at IS NOT NULL FROM security_keys WHERE credential_id = $1",
        )
        .bind(&credential.credential_id)
        .fetch_optional(db)
        .await
        .map_err(StoreError::from)?;
        // A revoked credential stays revoked: if it was revoked because it
        // leaked, adding it back would undo that.
        return Err(ApiError::conflict(if revoked == Some(true) {
            "that key's credential was revoked, and a revoked credential can't be added again"
        } else {
            "that key is already registered"
        }));
    }
    state
        .events
        .append(
            Some(&device.device_id),
            "security_key.added",
            json!({ "keyId": id, "name": name, "vendor": credential.vendor, "rpId": page.rp_id }),
        )
        .await?;
    Ok(Json(KeyRow {
        id,
        name,
        vendor: credential.vendor.to_string(),
        rp_id: page.rp_id,
        created_by: Some(device.device_id),
        created_at,
        last_used_at: None,
        revoked_at: None,
    }))
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct KeyRow {
    id: String,
    name: String,
    vendor: String,
    rp_id: String,
    created_by: Option<String>,
    created_at: i64,
    last_used_at: Option<i64>,
    revoked_at: Option<i64>,
}

/// Every key, revoked ones included for the audit trail.
async fn list(State(state): State<AppState>, _: Authed<Admin>) -> ApiResult<Json<Vec<KeyRow>>> {
    let rows = sqlx::query_as(
        "SELECT id, name, vendor, rp_id, created_by, created_at, last_used_at, revoked_at
         FROM security_keys ORDER BY created_at",
    )
    .fetch_all(state.store.db()?)
    .await
    .map_err(StoreError::from)?;
    Ok(Json(rows))
}

/// The keys that can sign here, as a verifier outside this server needs them:
/// which public key, and the one page address its signatures may come from.
#[derive(Serialize)]
struct KeyExport {
    version: u32,
    keys: Vec<ExportedKey>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportedKey {
    name: String,
    vendor: String,
    /// base64url, as an assertion names it.
    credential_id: String,
    /// A JWK, which WebCrypto and Node import as it is.
    public_key: Value,
    rp_id: String,
    origin: String,
}

#[derive(sqlx::FromRow)]
struct ExportRow {
    name: String,
    vendor: String,
    credential_id: Vec<u8>,
    public_key: Vec<u8>,
    rp_id: String,
    origin: String,
}

/// The keys that can sign here, for a verifier that doesn't trust this server.
async fn export(State(state): State<AppState>, _: Authed<Admin>) -> ApiResult<Json<KeyExport>> {
    let rows: Vec<ExportRow> = sqlx::query_as(
        "SELECT name, vendor, credential_id, public_key, rp_id, origin FROM security_keys
         WHERE revoked_at IS NULL AND origin IS NOT NULL ORDER BY created_at",
    )
    .fetch_all(state.store.db()?)
    .await
    .map_err(StoreError::from)?;
    let keys = rows
        .into_iter()
        // A key at an address since taken off `auth.origins` can't sign here.
        .filter(|row| Page::from_origin(&row.origin, &state.config.auth.origins).is_some())
        .map(|row| {
            Ok(ExportedKey {
                public_key: jwk(&row.public_key)?,
                credential_id: URL_SAFE_NO_PAD.encode(&row.credential_id),
                name: row.name,
                vendor: row.vendor,
                rp_id: row.rp_id,
                origin: row.origin,
            })
        })
        .collect::<ApiResult<_>>()?;
    Ok(Json(KeyExport { version: 1, keys }))
}

/// A stored P-256 key (an uncompressed point: 0x04, x, y) as a JWK.
fn jwk(point: &[u8]) -> ApiResult<Value> {
    match point {
        [0x04, xy @ ..] if xy.len() == 64 => Ok(json!({
            "kty": "EC",
            "crv": "P-256",
            "x": URL_SAFE_NO_PAD.encode(&xy[..32]),
            "y": URL_SAFE_NO_PAD.encode(&xy[32..]),
        })),
        _ => Err(ApiError::internal(
            "a stored security key isn't an uncompressed P-256 point",
        )),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Revoked {
    revoked_at: i64,
}

async fn revoke(
    State(state): State<AppState>,
    Fresh { device, .. }: Fresh<Admin>,
    Path(id): Path<String>,
) -> ApiResult<Json<Revoked>> {
    let revoked_at = now_ms();
    let changed = sqlx::query(
        "UPDATE security_keys SET revoked_at = $1 WHERE id = $2 AND revoked_at IS NULL",
    )
    .bind(revoked_at)
    .bind(&id)
    .execute(state.store.db()?)
    .await
    .map_err(StoreError::from)?
    .rows_affected();
    if changed == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such active key"));
    }
    state
        .events
        .append(
            Some(&device.device_id),
            "security_key.revoked",
            json!({ "keyId": id }),
        )
        .await?;
    Ok(Json(Revoked { revoked_at }))
}

/// Starts a signature over `challenge` by any of the active keys registered
/// from `page`.
///
/// The caller picks the challenge so the key signs what is being approved,
/// usually a hash of it. That hash must cover a fresh nonce too. A key that
/// keeps no counter would otherwise produce the same signature for the same
/// approval every time, and that signature would answer any ceremony issued
/// for it.
pub async fn begin_signing(
    state: &AppState,
    device_id: &str,
    page: &Page,
    challenge: [u8; 32],
) -> ApiResult<Ceremony> {
    let keys = keys_for_page(state, page).await?;
    if keys.is_empty() {
        return Err(ApiError::bad_request(format!(
            "no security key is registered on {}",
            page.origin.split("://").last().unwrap_or_default()
        ))
        .with_detail("register one from this address first"));
    }
    let challenge_id = store_challenge(state, Purpose::Sign, &challenge, device_id, page).await?;
    Ok(Ceremony {
        challenge_id,
        public_key: json!({
            "rpId": page.rp_id,
            "challenge": URL_SAFE_NO_PAD.encode(challenge),
            "allowCredentials": credential_descriptors(&keys),
            "userVerification": "required",
            "timeout": CEREMONY_TIMEOUT_MS,
            "hints": ["security-key"],
        }),
    })
}

/// What a browser's `PublicKeyCredential.toJSON()` holds for an assertion,
/// base64url throughout.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssertionBody {
    pub credential_id: String,
    pub authenticator_data: String,
    pub client_data_json: String,
    pub signature: String,
}

/// A signature that passed, by which key.
#[derive(Debug, Clone)]
pub struct Signed {
    pub key_id: String,
    pub sign_count: u32,
    /// The challenge the key signed, as given to [`begin_signing`].
    pub challenge: Vec<u8>,
}

/// Checks the browser's answer to [`begin_signing`] and records the key's
/// use. The challenge is taken whether or not the signature passes, so each
/// one is tried once.
pub async fn finish_signing(
    state: &AppState,
    device_id: &str,
    page: &Page,
    challenge_id: &str,
    body: &AssertionBody,
) -> ApiResult<Signed> {
    let challenge = take_challenge(state, challenge_id, Purpose::Sign, device_id, page).await?;
    let credential_id = decode_base64url(&body.credential_id, "credentialId")?;
    let authenticator_data = decode_base64url(&body.authenticator_data, "authenticatorData")?;
    let client_data_json = decode_base64url(&body.client_data_json, "clientDataJSON")?;
    let signature = decode_base64url(&body.signature, "signature")?;

    let key = keys_for_page(state, page)
        .await?
        .into_iter()
        .find(|key| key.credential_id == credential_id)
        .ok_or_else(|| ApiError::bad_request("that key isn't registered here, or was revoked"))?;
    // The column only ever holds a u32. If it somehow held more, treat the
    // key as having counted as far as it can, so every signature is refused.
    let stored_count = u32::try_from(key.sign_count).unwrap_or(u32::MAX);
    let sign_count = webauthn::verify_assertion(
        webauthn::Assertion {
            authenticator_data: &authenticator_data,
            client_data_json: &client_data_json,
            signature: &signature,
        },
        page.expected(&challenge),
        &key.public_key,
        stored_count,
    )
    .map_err(|refused| ApiError::bad_request(refused.0))?;

    // Conditional on the count read, so of two signatures checked at once
    // against the same stored count, only one moves it. A key that keeps no
    // counter stays at 0 and both pass, but each answered its own challenge.
    let updated = sqlx::query(
        "UPDATE security_keys SET sign_count = $1, last_used_at = $2
         WHERE id = $3 AND sign_count = $4 AND revoked_at IS NULL",
    )
    .bind(i64::from(sign_count))
    .bind(now_ms())
    .bind(&key.id)
    .bind(key.sign_count)
    .execute(state.store.db()?)
    .await
    .map_err(StoreError::from)?
    .rows_affected();
    if updated == 0 {
        return Err(ApiError::conflict(
            "the key was used or revoked while this signature was checked",
        ));
    }
    Ok(Signed {
        key_id: key.id,
        sign_count,
        challenge,
    })
}

#[derive(sqlx::FromRow)]
struct ActiveKey {
    id: String,
    credential_id: Vec<u8>,
    public_key: Vec<u8>,
    sign_count: i64,
}

/// The active keys that may sign for `page`: those registered from exactly its
/// origin. A browser lets any page on the host use a key, so without this
/// whatever runs on another localhost port could ask for a signature.
async fn keys_for_page(state: &AppState, page: &Page) -> ApiResult<Vec<ActiveKey>> {
    let keys = sqlx::query_as(
        "SELECT id, credential_id, public_key, sign_count FROM security_keys
         WHERE rp_id = $1 AND origin = $2 AND revoked_at IS NULL ORDER BY created_at",
    )
    .bind(&page.rp_id)
    .bind(&page.origin)
    .fetch_all(state.store.db()?)
    .await
    .map_err(StoreError::from)?;
    Ok(keys)
}

/// Every active key on the host, for telling a browser which ones it already
/// has.
async fn keys_on_host(state: &AppState, rp_id: &str) -> ApiResult<Vec<ActiveKey>> {
    let keys = sqlx::query_as(
        "SELECT id, credential_id, public_key, sign_count FROM security_keys
         WHERE rp_id = $1 AND revoked_at IS NULL ORDER BY created_at",
    )
    .bind(rp_id)
    .fetch_all(state.store.db()?)
    .await
    .map_err(StoreError::from)?;
    Ok(keys)
}

/// The keys as WebAuthn's `excludeCredentials` or `allowCredentials` lists
/// them.
fn credential_descriptors(keys: &[ActiveKey]) -> Vec<Value> {
    keys.iter()
        .map(
            |key| json!({ "type": "public-key", "id": URL_SAFE_NO_PAD.encode(&key.credential_id) }),
        )
        .collect()
}

async fn issue_challenge(
    state: &AppState,
    purpose: Purpose,
    device_id: &str,
    page: &Page,
) -> ApiResult<(String, [u8; 32])> {
    let mut challenge = [0u8; 32];
    rand::rng().fill_bytes(&mut challenge);
    let id = store_challenge(state, purpose, &challenge, device_id, page).await?;
    Ok((id, challenge))
}

/// Stores a challenge for one ceremony and returns its id. Clears out expired
/// challenges first, so the table holds only ones still answerable.
async fn store_challenge(
    state: &AppState,
    purpose: Purpose,
    challenge: &[u8],
    device_id: &str,
    page: &Page,
) -> ApiResult<String> {
    let db = state.store.db()?;
    let now = now_ms();
    sqlx::query("DELETE FROM security_key_challenges WHERE expires_at <= $1")
        .bind(now)
        .execute(db)
        .await
        .map_err(StoreError::from)?;
    let id = new_id();
    sqlx::query(
        "INSERT INTO security_key_challenges
             (id, purpose, challenge, rp_id, origin, device_id, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(&id)
    .bind(purpose.as_str())
    .bind(challenge)
    .bind(&page.rp_id)
    .bind(&page.origin)
    .bind(device_id)
    .bind(now + CEREMONY_TIMEOUT_MS)
    .execute(db)
    .await
    .map_err(StoreError::from)?;
    Ok(id)
}

/// Removes the challenge and returns it, if it was issued to this device,
/// for this purpose, on this page, and hasn't expired.
async fn take_challenge(
    state: &AppState,
    id: &str,
    purpose: Purpose,
    device_id: &str,
    page: &Page,
) -> ApiResult<Vec<u8>> {
    let challenge: Option<Vec<u8>> = sqlx::query_scalar(
        "DELETE FROM security_key_challenges
         WHERE id = $1 AND purpose = $2 AND device_id = $3 AND rp_id = $4 AND origin = $5
           AND expires_at > $6
         RETURNING challenge",
    )
    .bind(id)
    .bind(purpose.as_str())
    .bind(device_id)
    .bind(&page.rp_id)
    .bind(&page.origin)
    .bind(now_ms())
    .fetch_optional(state.store.db()?)
    .await
    .map_err(StoreError::from)?;
    challenge.ok_or_else(|| {
        ApiError::bad_request("that request expired or was already used: start again")
    })
}

fn decode_base64url(value: &str, field: &str) -> ApiResult<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(value.trim_end_matches('='))
        .map_err(|_| ApiError::bad_request(format!("{field} isn't base64url")))
}

#[cfg(test)]
mod tests {
    use super::Page;

    fn page(origin: &str) -> Option<Page> {
        Page::from_origin(
            origin,
            &[
                "https://mini.example.ts.net".to_string(),
                "https://Studio.Example.ts.net:443/".to_string(),
                "http://plain.example.ts.net".to_string(),
            ],
        )
    }

    #[test]
    fn a_page_is_localhost_or_a_listed_https_origin() {
        assert_eq!(
            page("http://localhost:1420"),
            Some(Page {
                origin: "http://localhost:1420".into(),
                rp_id: "localhost".into()
            })
        );
        assert_eq!(
            page("https://mini.example.ts.net").map(|p| p.rp_id),
            Some("mini.example.ts.net".into())
        );
        // A listed origin matches as a browser writes it.
        assert_eq!(
            page("https://studio.example.ts.net").map(|p| p.rp_id),
            Some("studio.example.ts.net".into())
        );
        // Not listed, not HTTPS (even when listed), an IP address, or not an
        // origin at all.
        assert_eq!(page("https://evil.example.com"), None);
        assert_eq!(page("http://mini.example.ts.net"), None);
        assert_eq!(page("http://plain.example.ts.net"), None);
        assert_eq!(page("https://mini.example.ts.net:8443"), None);
        assert_eq!(page("https://MINI.example.ts.net"), None);
        assert_eq!(page("http://127.0.0.1:7878"), None);
        assert_eq!(page("http://localhost:7878/settings"), None);
        assert_eq!(page("http://user@localhost:7878"), None);
        assert_eq!(page("null"), None);
        assert_eq!(page(""), None);
    }
}
