//! Read-only npm. `registry.npmjs.org` serves `npm install` and takes
//! `npm publish`, so a tunnel to it can't let one through without the
//! other, and a published package is a way out for anything the builder
//! read. The egress proxy answers a `CONNECT` to [`READ_ONLY_HOST`] itself
//! instead: it ends the builder's TLS with a certificate from
//! [`RegistryCa`], which the builder trusts through
//! [`crate::container::REGISTRY_CA_ENV`], and passes on only GET and HEAD,
//! without a body or credentials, over a TLS connection of its own to the
//! real registry.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use http::{Method, Request, Response, StatusCode};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, GeneralSubtree, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, NameConstraints,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::Instant;

use super::egress::{Watched, until_idle};
use super::http::{Body, HEAD_TIMEOUT, MAX_HEAD, relay, text};

/// The one registry host that is read-only rather than tunnelled.
pub const READ_ONLY_HOST: &str = "registry.npmjs.org";

/// The request headers a package manager's read needs. Not `authorization`
/// or `cookie`: a read needs no login, and a token is what a publish would
/// carry.
const FORWARDED_HEADERS: [&str; 5] = [
    "accept",
    "accept-encoding",
    "user-agent",
    "if-none-match",
    "if-modified-since",
];

/// The response headers passed back. The body is relayed as the registry
/// sent it, compressed or not.
fn kept_response_header(name: &str) -> bool {
    matches!(
        name,
        "content-type"
            | "content-encoding"
            | "content-length"
            | "etag"
            | "last-modified"
            | "cache-control"
            | "location"
            | "vary"
    )
}

/// The certificate authority the builder trusts for [`READ_ONLY_HOST`], and
/// the certificate the proxy answers with. One per server process, kept in
/// memory: a server restart makes a new one, and every session start writes
/// out the one in use. Its name constraint lets it sign for that one host,
/// so trusting it can't let anything stand in for another site.
pub struct RegistryCa {
    pem: String,
    server: Arc<rustls::ServerConfig>,
}

static REGISTRY_CA: OnceLock<Result<RegistryCa, String>> = OnceLock::new();

impl RegistryCa {
    pub fn shared() -> Result<&'static RegistryCa, String> {
        REGISTRY_CA
            .get_or_init(Self::generate)
            .as_ref()
            .map_err(Clone::clone)
    }

    /// The CA certificate, as the file [`crate::container::REGISTRY_CA_ENV`]
    /// names.
    pub fn pem(&self) -> &str {
        &self.pem
    }

    fn generate() -> Result<Self, String> {
        let failed = |e: rcgen::Error| format!("couldn't make the registry certificate: {e}");
        let ca_key = KeyPair::generate().map_err(failed)?;
        let mut ca = CertificateParams::new(Vec::<String>::new()).map_err(failed)?;
        ca.distinguished_name
            .push(DnType::CommonName, "Yarvis read-only npm");
        ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        ca.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        ca.name_constraints = Some(NameConstraints {
            permitted_subtrees: vec![GeneralSubtree::DnsName(READ_ONLY_HOST.into())],
            excluded_subtrees: Vec::new(),
        });
        let ca_cert = ca.self_signed(&ca_key).map_err(failed)?;
        let issuer = Issuer::new(ca, ca_key);
        let leaf_key = KeyPair::generate().map_err(failed)?;
        let mut leaf = CertificateParams::new(vec![READ_ONLY_HOST.to_string()]).map_err(failed)?;
        leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let leaf_cert = leaf.signed_by(&leaf_key, &issuer).map_err(failed)?;
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
        let mut server = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(vec![leaf_cert.der().clone()], key)
        .map_err(|e| format!("couldn't use the registry certificate: {e}"))?;
        // HTTP/1.1 only, which is what the proxy serves.
        server.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            pem: ca_cert.pem(),
            server: Arc::new(server),
        })
    }
}

/// What one builder connection to the registry is served with, made before
/// the proxy answers `200` so a failure can still be reported.
pub(super) struct Registry {
    ca: &'static RegistryCa,
    client: reqwest::Client,
}

impl Registry {
    /// `addresses` are the registry's, already checked to be public.
    pub(super) fn new(addresses: &[SocketAddr], step: Duration) -> Result<Self, String> {
        Ok(Self {
            ca: RegistryCa::shared()?,
            client: upstream_client(addresses, step)?,
        })
    }

    /// Serves the builder's requests, after the proxy said `200`, until it
    /// closes or nothing moves for `idle`.
    pub(super) async fn serve<S>(self, stream: S, step: Duration, idle: Duration)
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        serve(stream, self.ca, self.client, step, idle).await
    }
}

async fn serve<S>(
    mut stream: S,
    ca: &'static RegistryCa,
    client: reqwest::Client,
    step: Duration,
    idle: Duration,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let moved = Arc::new(Mutex::new(Instant::now()));
    let watched = Watched::new(&mut stream, moved.clone());
    let serving = async {
        let acceptor =
            tokio_rustls::LazyConfigAcceptor::new(rustls::server::Acceptor::default(), watched);
        let Ok(Ok(start)) = tokio::time::timeout(step, acceptor).await else {
            return;
        };
        // As for a tunnel: TLS for this registry only.
        if start.client_hello().server_name() != Some(READ_ONLY_HOST) {
            return;
        }
        let Ok(Ok(tls)) = tokio::time::timeout(step, start.into_stream(ca.server.clone())).await
        else {
            return;
        };
        let service = service_fn(move |request| {
            let client = client.clone();
            async move { Ok::<_, std::convert::Infallible>(forward(&client, request).await) }
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .max_buf_size(MAX_HEAD)
            .timer(hyper_util::rt::TokioTimer::new())
            .header_read_timeout(HEAD_TIMEOUT)
            .serve_connection(TokioIo::new(tls), service)
            .await;
    };
    tokio::select! {
        _ = serving => {}
        _ = until_idle(&moved, idle) => {}
    }
}

/// A client that reaches only the registry, at the addresses checked, with
/// no proxy and no redirects followed: a redirect goes back to the builder,
/// whose next request comes through the proxy again. One per builder
/// connection, since each is pinned to the addresses its own `CONNECT`
/// resolved and checked.
fn upstream_client(addresses: &[SocketAddr], step: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .http1_only()
        .resolve_to_addrs(READ_ONLY_HOST, addresses)
        .connect_timeout(step)
        .build()
        .map_err(|e| e.to_string())
}

/// Why a request isn't passed on, if it isn't.
fn refusal(request: &Request<Incoming>) -> Option<(StatusCode, String)> {
    let method = request.method();
    if *method != Method::GET && *method != Method::HEAD {
        return Some((
            StatusCode::METHOD_NOT_ALLOWED,
            format!(
                "{method} to {READ_ONLY_HOST} isn't allowed: a factory builder can install \
                 packages but not publish them"
            ),
        ));
    }
    let headers = request.headers();
    let has_body = headers.contains_key(http::header::TRANSFER_ENCODING)
        || headers
            .get(http::header::CONTENT_LENGTH)
            .is_some_and(|length| length.as_bytes() != b"0");
    if has_body {
        return Some((
            StatusCode::BAD_REQUEST,
            "a read from the registry carries no body".into(),
        ));
    }
    // Origin form only, so the path can't name another host.
    if request.uri().authority().is_some()
        || !request
            .uri()
            .path_and_query()
            .is_some_and(|p| p.as_str().starts_with('/'))
    {
        return Some((StatusCode::BAD_REQUEST, "the request names no path".into()));
    }
    None
}

async fn forward(client: &reqwest::Client, request: Request<Incoming>) -> Response<Body> {
    if let Some((status, why)) = refusal(&request) {
        return text(status, why);
    }
    let Some(path) = request.uri().path_and_query().map(|p| p.as_str()) else {
        return text(StatusCode::BAD_REQUEST, "the request names no path");
    };
    let mut upstream = client.request(
        request.method().clone(),
        format!("https://{READ_ONLY_HOST}{path}"),
    );
    for name in FORWARDED_HEADERS {
        for value in request.headers().get_all(name) {
            upstream = upstream.header(name, value.clone());
        }
    }
    relay(upstream.send().await, kept_response_header)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::pem::PemObject;

    #[test]
    fn the_ca_can_sign_only_for_the_registry() {
        let ca = RegistryCa::shared().unwrap();
        assert!(ca.pem().starts_with("-----BEGIN CERTIFICATE-----"));
        // The same one for every caller, so a session's file matches what
        // the proxy answers with.
        assert!(std::ptr::eq(ca, RegistryCa::shared().unwrap()));
        let der = rustls::pki_types::CertificateDer::from_pem_slice(ca.pem().as_bytes()).unwrap();
        let name_constraints_oid = [0x55, 0x1d, 0x1e];
        assert!(
            der.windows(3).any(|w| w == name_constraints_oid),
            "the CA has no name constraint"
        );
        assert!(
            der.windows(READ_ONLY_HOST.len())
                .any(|w| w == READ_ONLY_HOST.as_bytes())
        );
    }
}
