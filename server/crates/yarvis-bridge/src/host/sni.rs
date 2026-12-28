//! Reads the server name a TLS client asks for, from its ClientHello, so the
//! egress proxy can hold it to the host the `CONNECT` named.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};

/// A ClientHello is a few hundred bytes, or a few kilobytes with large key
/// shares; past this the client isn't sending one.
const MAX_HELLO: usize = 64 * 1024;
const RECORD_HEADER: usize = 5;
const HANDSHAKE: u8 = 0x16;
const CLIENT_HELLO: u8 = 1;
const SERVER_NAME: u16 = 0;

/// The bytes a client sent up to the end of its ClientHello, which the proxy
/// passes on unchanged, and the server name in it.
pub(super) struct Hello {
    pub raw: Vec<u8>,
    pub server_name: Option<String>,
}

/// Reads TLS records from `stream`, after the `already` bytes that arrived
/// with the `CONNECT`, until the ClientHello is whole.
pub(super) async fn read_client_hello<R: AsyncRead + Unpin>(
    stream: &mut R,
    already: Vec<u8>,
    deadline: Duration,
) -> Result<Hello, String> {
    tokio::time::timeout(deadline, read_records(stream, already))
        .await
        .map_err(|_| "no TLS hello arrived".to_string())?
}

async fn read_records<R: AsyncRead + Unpin>(
    stream: &mut R,
    mut raw: Vec<u8>,
) -> Result<Hello, String> {
    let mut handshake = Vec::new();
    let mut offset = 0;
    loop {
        // A ClientHello can span records; their fragments join up.
        while raw.len() < offset + RECORD_HEADER {
            fill(stream, &mut raw).await?;
        }
        let header = &raw[offset..offset + RECORD_HEADER];
        if header[0] != HANDSHAKE {
            return Err("the connection didn't start with a TLS handshake".into());
        }
        let len = u16::from_be_bytes([header[3], header[4]]) as usize;
        let end = offset + RECORD_HEADER + len;
        while raw.len() < end {
            fill(stream, &mut raw).await?;
        }
        handshake.extend_from_slice(&raw[offset + RECORD_HEADER..end]);
        offset = end;
        if handshake.len() >= 4 {
            if handshake[0] != CLIENT_HELLO {
                return Err("the first handshake message isn't a ClientHello".into());
            }
            let body = u32::from_be_bytes([0, handshake[1], handshake[2], handshake[3]]) as usize;
            if handshake.len() >= 4 + body {
                return Ok(Hello {
                    server_name: server_name(&handshake[4..4 + body]),
                    raw,
                });
            }
        }
    }
}

async fn fill<R: AsyncRead + Unpin>(stream: &mut R, raw: &mut Vec<u8>) -> Result<(), String> {
    if raw.len() >= MAX_HELLO {
        return Err("the TLS hello is too large".into());
    }
    let mut chunk = [0u8; 4096];
    let n = stream
        .read(&mut chunk)
        .await
        .map_err(|e| format!("couldn't read the TLS hello: {e}"))?;
    if n == 0 {
        return Err("the connection closed before its TLS hello".into());
    }
    raw.extend_from_slice(&chunk[..n]);
    Ok(())
}

/// A cursor that answers `None` rather than reading past the end.
struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.data.len() < n {
            return None;
        }
        let (head, rest) = self.data.split_at(n);
        self.data = rest;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }

    fn vec8(&mut self) -> Option<&'a [u8]> {
        let len = self.u8()? as usize;
        self.take(len)
    }

    fn vec16(&mut self) -> Option<&'a [u8]> {
        let len = self.u16()? as usize;
        self.take(len)
    }
}

/// The host name in a ClientHello body (the handshake message without its
/// type and length), lower-cased.
pub(super) fn server_name(body: &[u8]) -> Option<String> {
    let mut hello = Reader { data: body };
    hello.take(2 + 32)?; // version, random
    hello.vec8()?; // session id
    hello.vec16()?; // cipher suites
    hello.vec8()?; // compression methods
    let mut extensions = Reader {
        data: hello.vec16()?,
    };
    while !extensions.data.is_empty() {
        let kind = extensions.u16()?;
        let data = extensions.vec16()?;
        if kind != SERVER_NAME {
            continue;
        }
        let mut list = Reader {
            data: Reader { data }.vec16()?,
        };
        while !list.data.is_empty() {
            let name_type = list.u8()?;
            let name = list.vec16()?;
            if name_type == 0 {
                return std::str::from_utf8(name).ok().map(str::to_ascii_lowercase);
            }
        }
        return None;
    }
    None
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::Arc;

    use super::*;

    /// A real ClientHello, as rustls writes one for `name`.
    pub(crate) fn client_hello(name: &str) -> Vec<u8> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        let mut client = rustls::ClientConnection::new(
            Arc::new(config),
            rustls::pki_types::ServerName::try_from(name.to_string()).unwrap(),
        )
        .unwrap();
        let mut out = Vec::new();
        client.write_tls(&mut out).unwrap();
        out
    }

    #[tokio::test]
    async fn reads_the_name_from_a_real_hello() {
        let bytes = client_hello("Static.Crates.io");
        let hello = read_client_hello(&mut bytes.as_slice(), Vec::new(), Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(hello.server_name.as_deref(), Some("static.crates.io"));
        assert_eq!(hello.raw, bytes);
    }

    #[tokio::test]
    async fn a_hello_split_across_records_and_reads_still_parses() {
        let bytes = client_hello("pypi.org");
        // Re-frame the one record as two.
        let fragment = &bytes[RECORD_HEADER..];
        let (a, b) = fragment.split_at(fragment.len() / 2);
        let mut split = Vec::new();
        for part in [a, b] {
            split.extend_from_slice(&[HANDSHAKE, 3, 1]);
            split.extend_from_slice(&(part.len() as u16).to_be_bytes());
            split.extend_from_slice(part);
        }
        let (first, rest) = split.split_at(3);
        let hello = read_client_hello(
            &mut rest.to_vec().as_slice(),
            first.to_vec(),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        assert_eq!(hello.server_name.as_deref(), Some("pypi.org"));
        assert_eq!(hello.raw, split);
    }

    #[tokio::test]
    async fn anything_but_a_hello_is_refused() {
        for bytes in [
            b"GET / HTTP/1.1\r\n\r\n".to_vec(),
            vec![HANDSHAKE, 3, 1, 0, 4, 2, 0, 0, 0],
        ] {
            assert!(
                read_client_hello(&mut bytes.as_slice(), Vec::new(), Duration::from_secs(1))
                    .await
                    .is_err()
            );
        }
    }

    #[test]
    fn a_truncated_body_has_no_name() {
        let bytes = client_hello("pypi.org");
        let body = &bytes[RECORD_HEADER + 4..];
        for cut in [0, 10, 40, body.len() - 3] {
            assert_eq!(server_name(&body[..cut]), None, "{cut}");
        }
    }
}
