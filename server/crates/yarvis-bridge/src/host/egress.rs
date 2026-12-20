//! The egress channel: an `HTTPS_PROXY` that tunnels only to the package
//! registries, on 443, and only when the TLS server name matches the host
//! the `CONNECT` named.
//!
//! It can't see inside the TLS, so a request whose `Host` names another site
//! on the same CDN (domain fronting) gets through wherever the CDN allows it.
//! npm's registry is the exception: it is answered here, read-only
//! ([`super::read_only`]).

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::Instant;

use super::read_only::{self, READ_ONLY_HOST};
use super::sni;

/// Where a container builder may fetch dependencies from: crates, npm and
/// Bun packages (read-only), PyPI, rustup's toolchains and Bun's installer.
/// No GitHub, and not `crates.io` itself, the API `cargo publish` uses: the
/// index and downloads have hosts of their own.
pub const REGISTRY_HOSTS: [&str; 7] = [
    "static.crates.io",
    "index.crates.io",
    "registry.npmjs.org",
    "pypi.org",
    "files.pythonhosted.org",
    "static.rust-lang.org",
    "bun.sh",
];

/// The API goes through the model channel, which adds the credential.
const MODEL_API_HOST: &str = "api.anthropic.com";
const HTTPS_PORT: u16 = 443;
const MAX_CONNECT_HEAD: usize = 8 * 1024;
const STEP_TIMEOUT: Duration = Duration::from_secs(10);
/// A tunnel with nothing moving either way this long is closed. Package
/// managers open a new one when they need it.
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);

pub type ResolveFuture<'a> =
    Pin<Box<dyn Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'a>>;

/// Turns an allowed host into the addresses to connect to.
pub trait Resolve: Send + Sync {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a>;
}

/// The system resolver, keeping only public addresses, so a registry name
/// that resolves to this machine or the local network reaches nothing.
pub struct PublicDns;

impl Resolve for PublicDns {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
        Box::pin(async move {
            let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
                .await?
                .filter(|address| is_public(address.ip()))
                .collect();
            if addresses.is_empty() {
                return Err(std::io::Error::other("it has no public address"));
            }
            Ok(addresses)
        })
    }
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
                || a == 0
                || a >= 240
                // Shared address space (carrier NAT) and benchmarking.
                || (a == 100 && (64..128).contains(&b))
                || (a == 198 && (18..20).contains(&b))
                // IETF protocol assignments.
                || (a == 192 && b == 0 && c == 0))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let [first, second, ..] = v6.segments();
            // IPv4-compatible (::a.b.c.d), deprecated but still routed by
            // some stacks to the address it embeds.
            let v4_compatible = v6.segments()[..6].iter().all(|s| *s == 0);
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v4_compatible
                // Unique local, link-local, site-local and documentation.
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || (first & 0xffc0) == 0xfec0
                || first == 0x2001 && second == 0x0db8
                // Prefixes that carry an IPv4 address to a gateway: NAT64
                // (well-known and local-use), 6to4 and Teredo. The address
                // they reach can be anything.
                || first == 0x0064 && second == 0xff9b
                || first == 0x2002
                || first == 0x2001 && second == 0)
        }
    }
}

pub struct EgressPolicy {
    /// Exact host names, lower-case.
    pub allowed_hosts: Vec<String>,
    pub resolver: Arc<dyn Resolve>,
}

impl EgressPolicy {
    pub fn registries() -> Self {
        Self::hosts(&REGISTRY_HOSTS)
    }

    /// Exactly `hosts`, resolved to public addresses only.
    pub fn hosts(hosts: &[&str]) -> Self {
        Self {
            allowed_hosts: hosts.iter().map(|h| h.to_ascii_lowercase()).collect(),
            resolver: Arc::new(PublicDns),
        }
    }

    /// The host a `CONNECT` authority names, if the proxy may tunnel to it.
    fn check(&self, authority: &str) -> Result<String, String> {
        let (host, port) = authority
            .rsplit_once(':')
            .ok_or_else(|| format!("CONNECT {authority} names no port"))?;
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if port.parse::<u16>().ok() != Some(HTTPS_PORT) {
            return Err(format!("only port {HTTPS_PORT} is reachable, not {port}"));
        }
        if host == MODEL_API_HOST {
            return Err(format!(
                "{MODEL_API_HOST} is reached through ANTHROPIC_BASE_URL, not the proxy"
            ));
        }
        if !self.allowed_hosts.contains(&host) {
            return Err(format!(
                "{host} isn't reachable from a factory builder; the package registries are: {}",
                self.allowed_hosts.join(", ")
            ));
        }
        Ok(host)
    }
}

/// The request head and whatever arrived after it.
async fn read_head(stream: &mut (impl AsyncRead + Unpin)) -> Result<(String, Vec<u8>), String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(end + 4);
            let head = String::from_utf8(buf).map_err(|_| "the request isn't text".to_string())?;
            return Ok((head, rest));
        }
        if buf.len() > MAX_CONNECT_HEAD {
            return Err("the request head is too large".into());
        }
        let n = stream.read(&mut chunk).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("the connection closed".into());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// The authority of a `CONNECT authority HTTP/1.x` line.
fn connect_target(head: &str) -> Result<&str, String> {
    let line = head.lines().next().unwrap_or("");
    let mut parts = line.split(' ');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("CONNECT"), Some(authority), Some(version), None)
            if version.starts_with("HTTP/1.") && !authority.is_empty() =>
        {
            Ok(authority)
        }
        _ => Err("the proxy takes only CONNECT".into()),
    }
}

async fn answer(stream: &mut (impl AsyncWrite + Unpin), status: &str, why: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{why}\n",
        why.len() + 1
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn connect(addresses: &[SocketAddr]) -> Option<TcpStream> {
    for address in addresses {
        if let Ok(Ok(socket)) =
            tokio::time::timeout(STEP_TIMEOUT, TcpStream::connect(address)).await
        {
            return Some(socket);
        }
    }
    None
}

/// Serves one proxy connection: a `CONNECT` to a host `policy` allows,
/// tunnelled, or for [`READ_ONLY_HOST`] answered read-only.
pub async fn serve<S>(mut stream: S, policy: &EgressPolicy)
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let (head, rest) = match tokio::time::timeout(STEP_TIMEOUT, read_head(&mut stream)).await {
        Ok(Ok(read)) => read,
        _ => return,
    };
    let authority = match connect_target(&head) {
        Ok(authority) => authority,
        Err(why) => return answer(&mut stream, "405 Method Not Allowed", &why).await,
    };
    let host = match policy.check(authority) {
        Ok(host) => host,
        Err(why) => return answer(&mut stream, "403 Forbidden", &why).await,
    };
    let resolved = tokio::time::timeout(STEP_TIMEOUT, policy.resolver.resolve(&host, HTTPS_PORT))
        .await
        .unwrap_or_else(|_| Err(std::io::Error::other("the lookup timed out")));
    let addresses = match resolved {
        Ok(addresses) => addresses,
        Err(e) => {
            return answer(
                &mut stream,
                "502 Bad Gateway",
                &format!("couldn't resolve {host}: {e}"),
            )
            .await;
        }
    };
    if host == READ_ONLY_HOST {
        // The TLS acceptor reads from the stream itself, so bytes already
        // read can't be handed to it. A client waits for the 200 before its
        // hello anyway.
        if !rest.is_empty() {
            return;
        }
        let registry = match read_only::Registry::new(&addresses, STEP_TIMEOUT) {
            Ok(registry) => registry,
            Err(e) => {
                tracing::warn!("[factory] couldn't serve the read-only registry: {e}");
                return answer(&mut stream, "502 Bad Gateway", &e).await;
            }
        };
        if stream
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .await
            .is_err()
        {
            return;
        }
        return registry.serve(stream, STEP_TIMEOUT, IDLE_TIMEOUT).await;
    }
    let Some(mut upstream) = connect(&addresses).await else {
        return answer(
            &mut stream,
            "502 Bad Gateway",
            &format!("couldn't connect to {host}"),
        )
        .await;
    };
    let _ = upstream.set_nodelay(true);
    if stream
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await
        .is_err()
    {
        return;
    }
    let hello = match sni::read_client_hello(&mut stream, rest, STEP_TIMEOUT).await {
        Ok(hello) => hello,
        Err(_) => return,
    };
    // A tunnel opened for one registry carries TLS for that registry only.
    if hello.server_name.as_deref() != Some(host.as_str()) {
        return;
    }
    if upstream.write_all(&hello.raw).await.is_err() {
        return;
    }
    copy_until_idle(&mut stream, &mut upstream, IDLE_TIMEOUT).await;
}

/// Copies both ways until either side closes or nothing has moved for `idle`.
async fn copy_until_idle(
    a: &mut (impl AsyncRead + AsyncWrite + Unpin),
    b: &mut (impl AsyncRead + AsyncWrite + Unpin),
    idle: Duration,
) {
    let moved = Arc::new(Mutex::new(Instant::now()));
    let mut a = Watched::new(a, moved.clone());
    let copying = tokio::io::copy_bidirectional_with_sizes(
        &mut a,
        b,
        crate::container::COPY_BUFFER,
        crate::container::COPY_BUFFER,
    );
    tokio::select! {
        _ = copying => {}
        _ = until_idle(&moved, idle) => {}
    }
}

/// Ends once `moved` is `idle` old.
pub(super) async fn until_idle(moved: &Mutex<Instant>, idle: Duration) {
    loop {
        let deadline = *moved.lock().unwrap_or_else(|e| e.into_inner()) + idle;
        if Instant::now() >= deadline {
            return;
        }
        tokio::time::sleep_until(deadline).await;
    }
}

/// A stream that records when bytes last moved through it. Every byte of a
/// connection passes through the builder's side, so watching it is enough.
pub(super) struct Watched<'a, S> {
    inner: &'a mut S,
    moved: Arc<Mutex<Instant>>,
}

impl<'a, S> Watched<'a, S> {
    pub(super) fn new(inner: &'a mut S, moved: Arc<Mutex<Instant>>) -> Self {
        Self { inner, moved }
    }

    fn touch(&self, moved: bool) {
        if moved {
            *self.moved.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Watched<'_, S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut *self.inner).poll_read(cx, buf);
        self.touch(buf.filled().len() > before);
        polled
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Watched<'_, S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let polled = Pin::new(&mut *self.inner).poll_write(cx, data);
        self.touch(matches!(polled, Poll::Ready(Ok(n)) if n > 0));
        polled
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_registry_on_443_passes() {
        let policy = EgressPolicy::registries();
        assert_eq!(
            policy.check("static.crates.io:443").unwrap(),
            "static.crates.io"
        );
        assert_eq!(policy.check("PyPI.org.:443").unwrap(), "pypi.org");
        for (authority, why) in [
            ("static.crates.io:80", "port"),
            ("static.crates.io", "port"),
            ("github.com:443", "isn't reachable"),
            ("api.github.com:443", "isn't reachable"),
            ("api.anthropic.com:443", "ANTHROPIC_BASE_URL"),
            ("crates.io.evil.example:443", "isn't reachable"),
            // The API host, which takes `cargo publish`.
            ("crates.io:443", "isn't reachable"),
            ("1.2.3.4:443", "isn't reachable"),
            ("[::1]:443", "isn't reachable"),
        ] {
            let error = policy.check(authority).unwrap_err();
            assert!(error.contains(why), "{authority}: {error}");
        }
    }

    #[test]
    fn the_proxy_takes_only_connect() {
        assert_eq!(
            connect_target("CONNECT pypi.org:443 HTTP/1.1\r\nHost: pypi.org\r\n").unwrap(),
            "pypi.org:443"
        );
        for head in [
            "GET http://pypi.org/ HTTP/1.1",
            "CONNECT pypi.org:443",
            "CONNECT  HTTP/1.1",
            "CONNECT pypi.org:443 HTTP/2 extra",
        ] {
            assert!(connect_target(head).is_err(), "{head}");
        }
    }

    #[test]
    fn private_and_special_addresses_are_not_public() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.64.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:192.168.1.1",
            "192.0.0.170",
            "64:ff9b::7f00:1",
            "64:ff9b:1::a00:1",
            "2002:7f00:1::1",
            "2001:0:4136:e378::1",
            "::127.0.0.1",
            "::8.8.8.8",
            "fec0::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["151.101.0.1", "2a04:4e42::1", "::ffff:151.101.0.1"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_tunnel_with_nothing_moving_is_closed() {
        let (mut container, mut ours) = tokio::io::duplex(1024);
        let (mut theirs, mut upstream) = tokio::io::duplex(1024);
        let copying = tokio::spawn(async move {
            copy_until_idle(&mut ours, &mut upstream, IDLE_TIMEOUT).await;
        });
        // Traffic keeps it open past the timeout.
        for _ in 0..3 {
            tokio::time::advance(IDLE_TIMEOUT / 2).await;
            container.write_all(b"x").await.unwrap();
            let mut byte = [0u8; 1];
            theirs.read_exact(&mut byte).await.unwrap();
        }
        assert!(!copying.is_finished());
        tokio::time::advance(IDLE_TIMEOUT).await;
        copying.await.unwrap();
        let mut rest = Vec::new();
        container.read_to_end(&mut rest).await.unwrap();
    }
}
