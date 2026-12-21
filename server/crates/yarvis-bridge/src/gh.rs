//! The container's `gh`: it sends its arguments to `/ingest/github-read`
//! through the bridge and prints what the server's `gh` printed. It holds no
//! GitHub token, and no Yarvis token either: the host side of the bridge
//! adds the session's credentials.

use std::io::Write;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Longer than the server's own `gh` timeout, so its answer arrives first.
const TIMEOUT: Duration = Duration::from_secs(150);
/// The server cuts a read's output at 4 MiB a stream; JSON escaping can
/// double that.
const MAX_RESPONSE: u64 = 20 * 1024 * 1024;

/// Runs one read and returns the exit code to leave with.
pub async fn run(args: Vec<String>, session_port: u16) -> i32 {
    match tokio::time::timeout(TIMEOUT, request(&args, session_port)).await {
        Ok(Ok(code)) => code,
        Ok(Err(why)) => {
            eprintln!("gh (Yarvis): {why}");
            1
        }
        Err(_) => {
            eprintln!("gh (Yarvis): Yarvis didn't answer in time");
            1
        }
    }
}

async fn request(args: &[String], port: u16) -> Result<i32, String> {
    let body = json!({ "args": args }).to_string();
    // HTTP/1.0, so the answer comes whole and ends when the connection does.
    let head = format!(
        "POST /ingest/github-read HTTP/1.0\r\nHost: 127.0.0.1\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    let mut socket = TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|e| format!("couldn't reach Yarvis: {e}"))?;
    socket
        .write_all(format!("{head}{body}").as_bytes())
        .await
        .map_err(|e| format!("couldn't reach Yarvis: {e}"))?;
    let mut response = Vec::new();
    socket
        .take(MAX_RESPONSE)
        .read_to_end(&mut response)
        .await
        .map_err(|e| format!("couldn't read Yarvis's answer: {e}"))?;
    let (status, body) = split_response(&response).ok_or("Yarvis's answer wasn't readable")?;
    let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        let why = parsed["error"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| String::from_utf8_lossy(body).into_owned());
        eprintln!("{why}");
        return Ok(1);
    }
    let (Some(stdout), Some(stderr), Some(code)) = (
        parsed["stdout"].as_str(),
        parsed["stderr"].as_str(),
        parsed["exitCode"].as_i64(),
    ) else {
        return Err("Yarvis's answer wasn't readable".into());
    };
    let _ = std::io::stdout().write_all(stdout.as_bytes());
    let _ = std::io::stderr().write_all(stderr.as_bytes());
    Ok(i32::try_from(code).unwrap_or(1))
}

/// The status code and body of a whole HTTP/1.x response.
fn split_response(response: &[u8]) -> Option<(u16, &[u8])> {
    let end = response.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&response[..end]).ok()?;
    let status = head.split(' ').nth(1)?.parse().ok()?;
    Some((status, &response[end + 4..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_response_splits_into_status_and_body() {
        assert_eq!(
            split_response(b"HTTP/1.0 200 OK\r\nA: b\r\n\r\n{\"x\":1}"),
            Some((200, b"{\"x\":1}".as_slice()))
        );
        assert_eq!(split_response(b"HTTP/1.0 200 OK\r\n"), None);
        assert_eq!(split_response(b"garbage\r\n\r\n"), None);
    }
}
