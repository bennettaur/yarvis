//! What Bedrock needs from AWS: credentials, SigV4 request signing and the
//! binary event-stream framing `ConverseStream` answers in. Written here
//! rather than pulled from the AWS SDK, which would bring its whole runtime
//! for three small jobs.

use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

/// How Bedrock calls authenticate.
#[derive(Clone)]
pub enum BedrockAuth {
    /// A Bedrock API key, sent as a bearer token.
    ApiKey(String),
    SigV4(AwsCredentials),
}

impl std::fmt::Debug for BedrockAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ApiKey(_) => f.write_str("BedrockAuth::ApiKey(..)"),
            Self::SigV4(c) => write!(f, "BedrockAuth::SigV4({})", c.access_key_id),
        }
    }
}

#[derive(Clone)]
pub struct AwsCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

impl BedrockAuth {
    /// Reads `AWS_BEARER_TOKEN_BEDROCK`, or else `AWS_ACCESS_KEY_ID`,
    /// `AWS_SECRET_ACCESS_KEY` and `AWS_SESSION_TOKEN`. Shared-config profiles
    /// and SSO are not read: a caller that needs them resolves credentials
    /// itself and passes [`BedrockAuth::SigV4`].
    pub fn from_env() -> Option<Self> {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        if let Some(key) = var("AWS_BEARER_TOKEN_BEDROCK") {
            return Some(Self::ApiKey(key));
        }
        Some(Self::SigV4(AwsCredentials {
            access_key_id: var("AWS_ACCESS_KEY_ID")?,
            secret_access_key: var("AWS_SECRET_ACCESS_KEY")?,
            session_token: var("AWS_SESSION_TOKEN"),
        }))
    }
}

type HmacSha256 = Hmac<Sha256>;

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Percent-encodes everything but RFC 3986's unreserved characters, as SigV4
/// requires.
pub(crate) fn uri_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// `20150830T123600Z` and `20150830` for a moment in time.
fn amz_dates(time: SystemTime) -> (String, String) {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days, after Howard Hinnant's date algorithms.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let date = format!("{year:04}{month:02}{day:02}");
    let stamp = format!(
        "{date}T{:02}{:02}{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    );
    (stamp, date)
}

pub(crate) struct SignRequest<'a> {
    pub method: &'a str,
    /// The host, with the port when it isn't the scheme's default.
    pub host: &'a str,
    /// The request path as sent, already percent-encoded.
    pub path: &'a str,
    pub body: &'a [u8],
    pub region: &'a str,
    pub service: &'a str,
    pub time: SystemTime,
}

/// Signs a request with SigV4, returning the headers to add to it.
///
/// For every service but S3, SigV4 encodes each path segment once more, so a
/// model id sent as `anthropic.claude-sonnet-4-6-v1%3A0` is signed as
/// `…%253A0`.
pub(crate) fn sign(request: &SignRequest, credentials: &AwsCredentials) -> Vec<(String, String)> {
    let (amz_date, date) = amz_dates(request.time);
    let canonical_uri = request
        .path
        .split('/')
        .map(uri_encode)
        .collect::<Vec<_>>()
        .join("/");
    let mut headers = vec![
        ("host", request.host.to_string()),
        ("x-amz-date", amz_date.clone()),
    ];
    if let Some(token) = &credentials.session_token {
        headers.push(("x-amz-security-token", token.clone()));
    }
    headers.sort_by(|a, b| a.0.cmp(b.0));
    let canonical_headers: String = headers
        .iter()
        .map(|(name, value)| format!("{name}:{}\n", value.trim()))
        .collect();
    let signed_headers = headers
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(";");
    let canonical_request = format!(
        "{}\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{}",
        request.method,
        hex(&Sha256::digest(request.body))
    );
    let scope = format!("{date}/{}/{}/aws4_request", request.region, request.service);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical_request.as_bytes()))
    );
    let key = hmac(
        format!("AWS4{}", credentials.secret_access_key).as_bytes(),
        date.as_bytes(),
    );
    let key = hmac(&key, request.region.as_bytes());
    let key = hmac(&key, request.service.as_bytes());
    let key = hmac(&key, b"aws4_request");
    let signature = hex(&hmac(&key, string_to_sign.as_bytes()));
    let mut out = vec![
        (
            "authorization".to_string(),
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
                credentials.access_key_id
            ),
        ),
        ("x-amz-date".to_string(), amz_date),
    ];
    if let Some(token) = &credentials.session_token {
        out.push(("x-amz-security-token".to_string(), token.clone()));
    }
    out
}

/// One decoded event-stream message.
#[derive(Debug, PartialEq)]
pub(crate) struct EventMessage {
    /// `:event-type`, or for a failure its `:exception-type` or `:error-code`.
    pub event_type: String,
    /// An exception or error message rather than an event.
    pub is_exception: bool,
    /// An error message carries its text in `:error-message`, not the payload.
    pub error_message: Option<String>,
    pub payload: Vec<u8>,
}

/// An incremental decoder for AWS's binary event-stream framing: a 12-byte
/// prelude (total length, headers length, prelude CRC), the headers, the
/// payload and a trailing message CRC. The CRCs are not checked: the
/// connection is TLS, which already guards integrity.
#[derive(Default)]
pub(crate) struct EventStreamDecoder {
    buf: Vec<u8>,
}

/// Longest message accepted, well past anything Bedrock sends, so a corrupt
/// length can't make the decoder wait on gigabytes.
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

impl EventStreamDecoder {
    pub fn feed(&mut self, chunk: &[u8], out: &mut Vec<EventMessage>) -> Result<(), String> {
        self.buf.extend_from_slice(chunk);
        let mut start = 0;
        loop {
            let rest = &self.buf[start..];
            if rest.len() < 12 {
                break;
            }
            let total = u32::from_be_bytes(rest[0..4].try_into().unwrap()) as usize;
            let headers_len = u32::from_be_bytes(rest[4..8].try_into().unwrap()) as usize;
            if total < 16 + headers_len || total > MAX_MESSAGE_BYTES {
                return Err(format!("malformed event-stream message (length {total})"));
            }
            if rest.len() < total {
                break;
            }
            let headers = &rest[12..12 + headers_len];
            let payload = &rest[12 + headers_len..total - 4];
            out.push(parse_message(headers, payload)?);
            start += total;
        }
        self.buf.drain(..start);
        Ok(())
    }

    pub fn has_partial(&self) -> bool {
        !self.buf.is_empty()
    }
}

fn parse_message(mut headers: &[u8], payload: &[u8]) -> Result<EventMessage, String> {
    let malformed = || "malformed event-stream header".to_string();
    let mut event_type = None;
    let mut exception_type = None;
    let mut message_type = None;
    let mut error_code = None;
    let mut error_message = None;
    while !headers.is_empty() {
        let name_len = headers[0] as usize;
        let name = headers.get(1..1 + name_len).ok_or_else(malformed)?;
        let value_type = *headers.get(1 + name_len).ok_or_else(malformed)?;
        let rest = &headers[2 + name_len..];
        let (value, consumed) = match value_type {
            0 | 1 => (None, 0),
            2 => (None, 1),
            3 => (None, 2),
            4 => (None, 4),
            5 | 8 => (None, 8),
            9 => (None, 16),
            6 | 7 => {
                let len =
                    u16::from_be_bytes(rest.get(0..2).ok_or_else(malformed)?.try_into().unwrap())
                        as usize;
                let bytes = rest.get(2..2 + len).ok_or_else(malformed)?;
                (
                    (value_type == 7).then(|| String::from_utf8_lossy(bytes).into_owned()),
                    2 + len,
                )
            }
            _ => return Err(malformed()),
        };
        if rest.len() < consumed {
            return Err(malformed());
        }
        match (name, value) {
            (b":event-type", Some(v)) => event_type = Some(v),
            (b":exception-type", Some(v)) => exception_type = Some(v),
            (b":message-type", Some(v)) => message_type = Some(v),
            (b":error-code", Some(v)) => error_code = Some(v),
            (b":error-message", Some(v)) => error_message = Some(v),
            _ => {}
        }
        headers = &rest[consumed..];
    }
    let is_error = message_type.as_deref() == Some("error");
    let is_exception =
        is_error || message_type.as_deref() == Some("exception") || exception_type.is_some();
    let fallback = if is_error { "error" } else { "exception" };
    Ok(EventMessage {
        event_type: if is_exception {
            exception_type
                .or(error_code)
                .unwrap_or_else(|| fallback.into())
        } else {
            event_type.unwrap_or_default()
        },
        is_exception,
        error_message,
        payload: payload.to_vec(),
    })
}

#[cfg(test)]
pub(crate) fn encode_event(event_type: &str, message_type: &str, payload: &[u8]) -> Vec<u8> {
    let type_header = if message_type == "exception" {
        ":exception-type"
    } else {
        ":event-type"
    };
    encode_message(
        &[
            (type_header, event_type),
            (":message-type", message_type),
            (":content-type", "application/json"),
        ],
        payload,
    )
}

#[cfg(test)]
pub(crate) fn encode_message(fields: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
    let mut headers = Vec::new();
    for (name, value) in fields {
        headers.push(name.len() as u8);
        headers.extend_from_slice(name.as_bytes());
        headers.push(7);
        headers.extend_from_slice(&(value.len() as u16).to_be_bytes());
        headers.extend_from_slice(value.as_bytes());
    }
    let total = 12 + headers.len() + payload.len() + 4;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as u32).to_be_bytes());
    out.extend_from_slice(&(headers.len() as u32).to_be_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&headers);
    out.extend_from_slice(payload);
    out.extend_from_slice(&[0; 4]);
    out
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn signs_the_aws_test_suite_vanilla_get() {
        // `get-vanilla` from AWS's published SigV4 test suite.
        let credentials = AwsCredentials {
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            session_token: None,
        };
        let headers = sign(
            &SignRequest {
                method: "GET",
                host: "example.amazonaws.com",
                path: "/",
                body: b"",
                region: "us-east-1",
                service: "service",
                time: UNIX_EPOCH + Duration::from_secs(1_440_938_160),
            },
            &credentials,
        );
        assert_eq!(
            headers[0].1,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
        assert_eq!(headers[1], ("x-amz-date".into(), "20150830T123600Z".into()));
    }

    #[test]
    fn formats_dates_across_leap_years() {
        assert_eq!(
            amz_dates(UNIX_EPOCH + Duration::from_secs(951_782_400)).1,
            "20000229"
        );
        assert_eq!(amz_dates(UNIX_EPOCH).0, "19700101T000000Z");
    }

    #[test]
    fn decodes_messages_split_across_chunks() {
        let mut bytes = encode_event("contentBlockDelta", "event", br#"{"a":1}"#);
        bytes.extend(encode_event(
            "throttlingException",
            "exception",
            br#"{"message":"slow down"}"#,
        ));
        let mut decoder = EventStreamDecoder::default();
        let mut out = Vec::new();
        for chunk in bytes.chunks(7) {
            decoder.feed(chunk, &mut out).unwrap();
        }
        assert!(!decoder.has_partial());
        assert_eq!(
            out,
            [
                EventMessage {
                    event_type: "contentBlockDelta".into(),
                    is_exception: false,
                    error_message: None,
                    payload: br#"{"a":1}"#.to_vec(),
                },
                EventMessage {
                    event_type: "throttlingException".into(),
                    is_exception: true,
                    error_message: None,
                    payload: br#"{"message":"slow down"}"#.to_vec(),
                },
            ]
        );
    }

    #[test]
    fn refuses_a_corrupt_length() {
        let mut decoder = EventStreamDecoder::default();
        let mut bytes = vec![0xff; 12];
        bytes[4..8].copy_from_slice(&0u32.to_be_bytes());
        assert!(decoder.feed(&bytes, &mut Vec::new()).is_err());
    }
}
