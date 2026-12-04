//! The static half of the outbound-URL guard: scheme, userinfo, literal-IP
//! ranges and loopback names, without resolving DNS.
//!
//! A custom provider's base URL is held to this check when it is saved and
//! again whenever a model is resolved from it, because requests to that URL
//! carry the user's API key and conversation. Resolving the host as well would
//! refuse a LAN hostname the user deliberately configured.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::{Host, Url};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UrlSafetyError(pub String);

#[derive(Debug, Clone, Copy, Default)]
pub struct OutboundUrlOptions {
    /// Permit loopback destinations (127.0.0.0/8, ::1, localhost,
    /// *.localhost). Set only for user-configured local providers such as a
    /// local Ollama server; every other private range stays blocked.
    pub allow_loopback: bool,
}

/// Private, loopback, link-local, CGNAT, multicast and the 0.0.0.0/8 catch-all.
fn is_private_v4(addr: Ipv4Addr) -> bool {
    let [a, b, ..] = addr.octets();
    a == 0
        || a == 10
        || a == 127
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 100 && (64..=127).contains(&b))
        || a >= 224
}

fn is_private_v6(addr: Ipv6Addr) -> bool {
    if addr.is_unspecified() || addr.is_loopback() {
        return true;
    }
    // An IPv4-mapped literal (::ffff:a.b.c.d) gets the v4 check, or it would
    // skip every IPv4 range.
    if let Some(v4) = addr.to_ipv4_mapped() {
        return is_private_v4(v4);
    }
    let first = addr.segments()[0];
    // Unique-local fc00::/7, link-local fe80::/10, and deprecated site-local fec0::/10.
    (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80 || (first & 0xffc0) == 0xfec0
}

fn is_private(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    }
}

fn is_loopback(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => v4.octets()[0] == 127,
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.octets()[0] == 127)
        }
    }
}

/// Names that always resolve to this machine.
fn is_loopback_hostname(host: &str) -> bool {
    host == "localhost"
        || host == "ip6-localhost"
        || host == "ip6-loopback"
        // `.localhost` is guaranteed to resolve to loopback (RFC 6761).
        || host.ends_with(".localhost")
}

fn host_ip(host: &Host<&str>) -> Option<IpAddr> {
    match host {
        Host::Ipv4(v4) => Some(IpAddr::V4(*v4)),
        Host::Ipv6(v6) => Some(IpAddr::V6(*v6)),
        Host::Domain(_) => None,
    }
}

/// True when a URL's host is this machine, judged without DNS: a loopback
/// literal or a name that always resolves to one.
pub fn is_loopback_url(input: &str) -> bool {
    let Ok(parsed) = Url::parse(input) else {
        return false;
    };
    match parsed.host() {
        Some(Host::Domain(name)) => is_loopback_hostname(&name.to_ascii_lowercase()),
        Some(host) => host_ip(&host).is_some_and(is_loopback),
        None => false,
    }
}

/// The static outbound-URL check. Returns the parsed URL on success.
pub fn validate_outbound_url(
    input: &str,
    options: OutboundUrlOptions,
) -> Result<Url, UrlSafetyError> {
    let refuse = |message: &str| Err(UrlSafetyError(message.to_string()));
    let Ok(parsed) = Url::parse(input) else {
        return refuse("invalid url");
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return refuse("only http(s) urls are allowed");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return refuse("urls with embedded credentials are not allowed");
    }
    let Some(host) = parsed.host() else {
        return refuse("url must have a host");
    };
    if let Some(ip) = host_ip(&host) {
        if is_private(ip) && !(options.allow_loopback && is_loopback(ip)) {
            return refuse("refusing to reach a private address");
        }
    } else if let Host::Domain(name) = host {
        let name = name.to_ascii_lowercase();
        if is_loopback_hostname(&name) && !options.allow_loopback {
            return refuse("refusing to reach a private address");
        }
        // `.local` is mDNS: another machine, not loopback, so it stays
        // blocked even when loopback is allowed.
        if name.ends_with(".local") {
            return refuse("refusing to reach a private address");
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: OutboundUrlOptions = OutboundUrlOptions {
        allow_loopback: false,
    };
    const LOOPBACK: OutboundUrlOptions = OutboundUrlOptions {
        allow_loopback: true,
    };

    fn host(url: &str, options: OutboundUrlOptions) -> String {
        validate_outbound_url(url, options)
            .unwrap()
            .host_str()
            .unwrap()
            .to_string()
    }

    fn refused(url: &str, options: OutboundUrlOptions) -> bool {
        validate_outbound_url(url, options).is_err()
    }

    #[test]
    fn accepts_a_plain_https_url() {
        assert_eq!(
            host("https://api.example.com/v1/chat", DEFAULT),
            "api.example.com"
        );
    }

    #[test]
    fn rejects_non_http_schemes() {
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/plain,hi",
        ] {
            assert!(refused(url, DEFAULT), "{url}");
        }
    }

    #[test]
    fn rejects_urls_with_embedded_credentials() {
        assert!(refused("http://user:pw@example.com/", DEFAULT));
        assert!(refused("http://user@example.com/", DEFAULT));
    }

    #[test]
    fn rejects_literal_loopback_addresses() {
        for url in [
            "http://127.0.0.1/",
            "http://127.255.255.255/",
            "http://[::1]/",
        ] {
            assert!(refused(url, DEFAULT), "{url}");
        }
    }

    #[test]
    fn rejects_rfc_1918_ranges() {
        for url in [
            "http://10.0.0.1/",
            "http://192.168.1.1/",
            "http://172.16.0.1/",
            "http://172.31.255.255/",
        ] {
            assert!(refused(url, DEFAULT), "{url}");
        }
    }

    #[test]
    fn rejects_link_local_and_cloud_metadata() {
        assert!(refused("http://169.254.169.254/", DEFAULT));
    }

    #[test]
    fn rejects_unique_local_and_link_local_ipv6() {
        for url in [
            "http://[fc00::1]/",
            "http://[fd12:3456::1]/",
            "http://[fe80::1]/",
        ] {
            assert!(refused(url, DEFAULT), "{url}");
        }
    }

    #[test]
    fn rejects_the_whole_deprecated_site_local_range() {
        for url in [
            "http://[fec0::1]/",
            "http://[fed0::1]/",
            "http://[feff::1]/",
        ] {
            assert!(refused(url, DEFAULT), "{url}");
        }
    }

    #[test]
    fn rejects_the_zero_network_and_cgnat() {
        for url in ["http://0.0.0.0/", "http://0.1.2.3/", "http://100.64.0.1/"] {
            assert!(refused(url, DEFAULT), "{url}");
        }
    }

    #[test]
    fn rejects_ipv4_mapped_literals_for_private_embedded_addresses() {
        for url in [
            "http://[::ffff:169.254.169.254]/",
            "http://[::ffff:10.0.0.1]/",
            "http://[::ffff:192.168.1.1]/",
            "http://[::ffff:127.0.0.1]/",
        ] {
            assert!(refused(url, DEFAULT), "{url}");
        }
    }

    #[test]
    fn accepts_ipv4_mapped_literals_for_public_embedded_addresses() {
        assert_eq!(
            host("http://[::ffff:8.8.8.8]/", DEFAULT),
            "[::ffff:808:808]"
        );
    }

    #[test]
    fn rejects_hostname_aliases_for_loopback() {
        for url in [
            "http://localhost/",
            "http://anything.local/",
            "http://anything.localhost/",
        ] {
            assert!(refused(url, DEFAULT), "{url}");
        }
    }

    #[test]
    fn accepts_public_ips_literally() {
        assert_eq!(host("http://8.8.8.8/", DEFAULT), "8.8.8.8");
        assert_eq!(
            host("https://[2001:4860:4860::8888]/", DEFAULT),
            "[2001:4860:4860::8888]"
        );
    }

    #[test]
    fn counts_loopback_addresses_and_names_as_this_machine() {
        for url in [
            "http://127.0.0.1:8000/v1",
            "http://127.0.0.2/v1",
            "http://[::1]:8000/v1",
            "http://[::ffff:127.0.0.1]/v1",
            "http://localhost:8000/v1",
            "http://LOCALHOST/v1",
            "http://ip6-localhost/v1",
            "http://ip6-loopback/v1",
            "http://speech.localhost/v1",
        ] {
            assert!(is_loopback_url(url), "{url}");
        }
    }

    #[test]
    fn counts_every_other_host_as_remote() {
        for url in [
            "https://speech.example.com/v1",
            "http://10.0.0.5:8000/v1",
            "http://[fe80::1]/v1",
            "http://localhost.example.com/v1",
            "http://mybox.local/v1",
            "not a url",
        ] {
            assert!(!is_loopback_url(url), "{url}");
        }
    }

    #[test]
    fn allow_loopback_accepts_loopback_literals_and_names() {
        assert_eq!(host("http://127.0.0.1:11434/", LOOPBACK), "127.0.0.1");
        assert_eq!(host("http://127.255.255.255/", LOOPBACK), "127.255.255.255");
        assert_eq!(host("http://[::1]:11434/", LOOPBACK), "[::1]");
        assert_eq!(host("http://localhost:11434/", LOOPBACK), "localhost");
        assert_eq!(
            host("http://ollama.localhost/", LOOPBACK),
            "ollama.localhost"
        );
    }

    #[test]
    fn allow_loopback_still_rejects_other_private_ranges() {
        for url in [
            "http://10.0.0.1/",
            "http://192.168.1.1/",
            "http://169.254.169.254/",
            "http://[fe80::1]/",
            "http://[::ffff:169.254.169.254]/",
            "http://anything.local/",
        ] {
            assert!(refused(url, LOOPBACK), "{url}");
        }
        assert_eq!(
            host("http://[::ffff:127.0.0.1]/", LOOPBACK),
            "[::ffff:7f00:1]"
        );
    }

    #[test]
    fn allow_loopback_still_enforces_scheme_and_credential_rules() {
        assert!(refused("file:///etc/passwd", LOOPBACK));
        assert!(refused("http://user:pw@127.0.0.1/", LOOPBACK));
    }
}
