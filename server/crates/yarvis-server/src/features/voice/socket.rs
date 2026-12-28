//! `GET /api/voice/turn-detector/socket` (WebSocket, `chat`): the audio of
//! continuous voice mode and auto-stop, relayed to the turn detector this server started on
//! loopback, so a browser on another machine can use it through the server's
//! own origin. The detector's address and token never leave the server.
//!
//! A browser can't set headers on a WebSocket, so the device authenticates
//! with its first message ([`crate::auth::authenticate_ws`]). Only then is
//! the detector's socket opened and frames relayed both ways.

use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{self, WebSocket, WebSocketUpgrade};
use axum::http::Uri;
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite;

use crate::AppState;
use crate::auth::{CloseReason, DeviceContext, Scope, authenticate_ws};

/// The detector is on loopback, so one that takes longer than this to
/// accept is down or restarting rather than slow.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// The largest message a client may send. The first one is parsed before
/// anyone is authenticated.
const MAX_CLIENT_MESSAGE: usize = 1024 * 1024;

pub async fn turn_detector_socket(
    State(state): State<AppState>,
    upgrade: WebSocketUpgrade,
) -> Response {
    upgrade
        .max_message_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |socket| relay_turn_detector(socket, state))
}

async fn relay_turn_detector(mut socket: WebSocket, state: AppState) {
    // Subscribed before authenticating, so a revocation that lands while the
    // token is being checked still closes this socket.
    let revoked = state.auth.subscribe_revocations();
    let Some((device, _)) = authenticate_ws(&mut socket, &state.auth, Scope::Chat).await else {
        return;
    };
    match connect_turn_detector(&state).await {
        Ok(upstream) => pump(socket, upstream, revoked, &device).await,
        Err(e) => {
            tracing::warn!("turn detector websocket: {e}");
            crate::auth::close(&mut socket, CloseReason::Internal).await;
        }
    }
}

/// Connects to the turn detector this server started, wherever it listens.
pub(crate) async fn connect_turn_detector(state: &AppState) -> Result<UpstreamSocket, String> {
    let url =
        super::processes::turn_detector_upstream(state).ok_or("the turn detector isn't running")?;
    // Only ever a loopback address the detector reported; never somewhere else.
    if !is_loopback_ws(&url) {
        return Err("the turn detector reported an address off loopback".into());
    }
    let connect = tokio_tungstenite::connect_async(url);
    let (socket, _) = tokio::time::timeout(CONNECT_TIMEOUT, connect)
        .await
        .map_err(|_| "timed out connecting to the turn detector".to_string())?
        .map_err(|e| e.to_string())?;
    Ok(socket)
}

/// `ws://127.0.0.1:<port>/…` and nothing else: no userinfo, which would move
/// the real host after an `@`.
fn is_loopback_ws(url: &str) -> bool {
    let Ok(uri) = url.parse::<Uri>() else {
        return false;
    };
    uri.scheme_str() == Some("ws")
        && uri.authority().is_some_and(|authority| {
            !authority.as_str().contains('@')
                && authority.host() == "127.0.0.1"
                && authority.port_u16().is_some()
        })
}

pub(crate) type UpstreamSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Relays frames both ways until either side closes or the device is revoked.
async fn pump(
    socket: WebSocket,
    upstream: UpstreamSocket,
    mut revoked: broadcast::Receiver<String>,
    device: &DeviceContext,
) {
    let (mut to_client, mut from_client) = socket.split();
    let (mut to_upstream, mut from_upstream) = upstream.split();
    loop {
        tokio::select! {
            message = from_client.next() => {
                let Some(Ok(message)) = message else { break };
                let closing = matches!(message, ws::Message::Close(_));
                if to_upstream.send(to_tungstenite(message)).await.is_err() || closing {
                    break;
                }
            }
            message = from_upstream.next() => {
                let Some(Ok(message)) = message else { break };
                let Some(message) = to_axum(message) else { continue };
                let closing = matches!(message, ws::Message::Close(_));
                if to_client.send(message).await.is_err() || closing {
                    break;
                }
            }
            id = revoked.recv() => match id {
                // A lagged receiver may have missed this device's revocation,
                // so it closes too and the client authenticates again.
                Ok(id) if id != device.device_id => {}
                Err(broadcast::error::RecvError::Closed) => {}
                _ => {
                    let frame = ws::CloseFrame {
                        code: CloseReason::Unauthorized.code(),
                        reason: "sign in first".into(),
                    };
                    let _ = to_client.send(ws::Message::Close(Some(frame))).await;
                    break;
                }
            },
        }
    }
    let _ = to_upstream.close().await;
}

fn to_tungstenite(message: ws::Message) -> tungstenite::Message {
    match message {
        ws::Message::Text(text) => tungstenite::Message::text(text.as_str()),
        ws::Message::Binary(bytes) => tungstenite::Message::binary(bytes),
        ws::Message::Ping(bytes) => tungstenite::Message::Ping(bytes),
        ws::Message::Pong(bytes) => tungstenite::Message::Pong(bytes),
        ws::Message::Close(frame) => {
            tungstenite::Message::Close(frame.map(|f| tungstenite::protocol::CloseFrame {
                code: f.code.into(),
                reason: f.reason.as_str().into(),
            }))
        }
    }
}

fn to_axum(message: tungstenite::Message) -> Option<ws::Message> {
    Some(match message {
        tungstenite::Message::Text(text) => ws::Message::Text(text.as_str().into()),
        tungstenite::Message::Binary(bytes) => ws::Message::Binary(bytes),
        tungstenite::Message::Ping(bytes) => ws::Message::Ping(bytes),
        tungstenite::Message::Pong(bytes) => ws::Message::Pong(bytes),
        tungstenite::Message::Close(frame) => ws::Message::Close(frame.map(|f| ws::CloseFrame {
            code: f.code.into(),
            reason: f.reason.as_str().into(),
        })),
        // Raw frames only appear when writing; a read never yields one.
        tungstenite::Message::Frame(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_turn_detector_must_be_on_loopback() {
        assert!(is_loopback_ws("ws://127.0.0.1:5123/?token=t"));
        for url in [
            "ws://127.0.0.1:5123@evil.example/?token=t",
            "ws://127.0.0.1/?token=t",
            "wss://127.0.0.1:5123/",
            "ws://127.0.0.10:5123/",
            "ws://evil.example:5123/",
        ] {
            assert!(!is_loopback_ws(url), "{url}");
        }
    }
}
