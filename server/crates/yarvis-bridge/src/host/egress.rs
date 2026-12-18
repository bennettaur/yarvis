//! The egress channel: an `HTTPS_PROXY` that tunnels only to the package
//! registries, on 443, and only when the TLS server name matches the host
//! the `CONNECT` named.
//!
//! It can't see inside the TLS, so a request whose `Host` names another site
//! on the same CDN (domain fronting) gets through wherever the CDN allows it.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::TcpStream;

use super::HostConfig;
use super::sni;

/// Where a container builder may fetch dependencies from: crates, npm and
/// Bun packages, PyPI, rustup's toolchains and Bun's installer. No GitHub.
pub const REGISTRY_HOSTS: [&str; 8] = [
    "crates.io",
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
            let [a, b, ..] = v4.octets();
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
                || (a == 198 && (18..20).contains(&b)))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // Unique local, link-local and documentation.
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || first == 0x2001 && v6.segments()[1] == 0x0db8)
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
        Self {
            allowed_hosts: REGISTRY_HOSTS.iter().map(|h| h.to_string()).collect(),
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
                "{host} isn't reachable from a factory container; the package registries are: {}",
                self.allowed_hosts.join(", ")
            ));
        }
        Ok(host)
    }
}

/// The request head and whatever arrived after it.
async fn read_head(stream: &mut DuplexStream) -> Result<(String, Vec<u8>), String> {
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

async fn answer(stream: &mut DuplexStream, status: &str, why: &str) {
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

pub(super) async fn serve(mut stream: DuplexStream, config: Arc<HostConfig>) {
    let policy = &config.egress;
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
    let _ = tokio::io::copy_bidirectional_with_sizes(
        &mut stream,
        &mut upstream,
        crate::container::COPY_BUFFER,
        crate::container::COPY_BUFFER,
    )
    .await;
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
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["151.101.0.1", "2a04:4e42::1", "::ffff:151.101.0.1"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }
}
