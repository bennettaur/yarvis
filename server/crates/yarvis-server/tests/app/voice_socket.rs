//! The turn detector relay (`/api/voice/turn-detector/socket`) over a real
//! socket, with a loopback WebSocket standing in for the detector.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio_tungstenite::tungstenite::Message;
use yarvis_server::app;
use yarvis_server::auth::{CloseReason, Scope, create_device};
use yarvis_server::features::voice::processes::{ChildEvent, ChildSink, VoiceProcesses, install};
use yarvis_server::features::voice::server::{LocalSpeechServer, SpeechServerDeps, record_file};
use yarvis_server::features::voice::turn_detector::{TurnDetector, TurnDetectorDeps};

use crate::common::features::Api;

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Serves the app on a loopback port and answers the relay's URL.
async fn serve(api: &Api) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app(api.state.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    format!("ws://{addr}/api/voice/turn-detector/socket")
}

/// A stand-in detector that answers text with `heard: <text>` and binary
/// reversed, so a reply proves the frame went through it.
async fn fake_detector() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(message)) = socket.next().await {
                    let reply = match message {
                        Message::Text(text) => Message::text(format!("heard: {text}")),
                        Message::Binary(bytes) => {
                            Message::binary(bytes.iter().rev().copied().collect::<Vec<u8>>())
                        }
                        _ => continue,
                    };
                    if socket.send(reply).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

/// Installs a turn detector for `api` that never spawns anything; with
/// `listening_on`, it reports itself running on that port.
pub fn install_detector(api: &Api, listening_on: Option<u16>) {
    let sinks: Arc<Mutex<Vec<ChildSink>>> = Arc::default();
    let turn_detector = TurnDetector::new(TurnDetectorDeps {
        spawn: {
            let sinks = sinks.clone();
            Arc::new(move |_, sink| {
                sinks.lock().unwrap().push(sink);
                Ok(Some(1))
            })
        },
        write_script: Arc::new(|| Ok("/tmp/turn_server.py".into())),
        new_token: Arc::new(|| "token".into()),
        kill: Arc::new(|_| {}),
        start_timeout: Duration::from_secs(60),
        report: Arc::new(|_, _| {}),
    });
    if let Some(port) = listening_on {
        turn_detector.start();
        let sink = sinks.lock().unwrap()[0].clone();
        sink(ChildEvent::Stdout(
            format!("YARVIS_TURN_READY {port}\n").into_bytes(),
        ));
    }
    let settings = api.state.settings.clone();
    let speech_server = LocalSpeechServer::new(
        settings.clone(),
        SpeechServerDeps {
            spawn: Arc::new(|_, _| Ok(None)),
            probe: Arc::new(|_| Box::pin(async { false })),
            hub_cache_dir: Arc::new(|| "/nonexistent-hub".into()),
            process_start_time: Arc::new(|_| Box::pin(async { Ok(None) })),
            listener_command: Arc::new(|_| Box::pin(async { None::<String> })),
            kill: Arc::new(|_| {}),
            instance: "main".into(),
            record_file: record_file(&settings),
            timing: Default::default(),
        },
    );
    install(
        &api.state,
        VoiceProcesses {
            speech_server,
            turn_detector,
        },
    );
}

async fn connect(url: &str, token: &str) -> Socket {
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let hello = json!({"type": "auth", "token": token});
    socket
        .send(Message::Text(hello.to_string().into()))
        .await
        .unwrap();
    socket
}

/// The next message, failing the test if none comes within a few seconds.
async fn next(socket: &mut Socket) -> Message {
    tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .expect("no message in time")
        .expect("socket ended")
        .expect("socket error")
}

async fn close_code(socket: &mut Socket) -> u16 {
    match next(socket).await {
        Message::Close(Some(frame)) => u16::from(frame.code),
        other => panic!("expected a close frame, got {other:?}"),
    }
}

async fn device(api: &Api, scopes: &[Scope]) -> (String, String) {
    create_device(&api.state.store, "test", "token", scopes, None)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_device_without_chat_is_closed_as_forbidden() {
    let api = Api::without_db().await;
    install_detector(&api, Some(fake_detector().await));
    let url = serve(&api).await;
    let (_, token) = device(&api, &[Scope::Read]).await;

    let mut socket = connect(&url, &token).await;
    assert_eq!(close_code(&mut socket).await, 4403);
}

#[tokio::test]
async fn relays_text_and_binary_frames_to_the_detector_and_its_replies_back() {
    let api = Api::without_db().await;
    install_detector(&api, Some(fake_detector().await));
    let url = serve(&api).await;
    let (_, token) = device(&api, &[Scope::Chat]).await;
    let mut socket = connect(&url, &token).await;

    socket.send(Message::text("speech")).await.unwrap();
    assert_eq!(next(&mut socket).await, Message::text("heard: speech"));

    socket.send(Message::binary(vec![1u8, 2, 3])).await.unwrap();
    assert_eq!(next(&mut socket).await, Message::binary(vec![3u8, 2, 1]));
}

#[tokio::test]
async fn revoking_the_device_closes_its_relay_as_unauthorized() {
    let api = Api::without_db().await;
    install_detector(&api, Some(fake_detector().await));
    let url = serve(&api).await;
    let (device_id, token) = device(&api, &[Scope::Chat]).await;
    let mut socket = connect(&url, &token).await;
    // A reply means the relay is pumping, so the revocation lands there.
    socket.send(Message::text("ping")).await.unwrap();
    assert_eq!(next(&mut socket).await, Message::text("heard: ping"));

    api.state.auth.announce_revocation(&device_id);
    assert_eq!(
        close_code(&mut socket).await,
        CloseReason::Unauthorized.code()
    );
}

#[tokio::test]
async fn with_no_detector_running_the_client_is_closed_with_an_internal_error() {
    let api = Api::without_db().await;
    install_detector(&api, None);
    let url = serve(&api).await;
    let (_, token) = device(&api, &[Scope::Chat]).await;

    let mut socket = connect(&url, &token).await;
    assert_eq!(close_code(&mut socket).await, CloseReason::Internal.code());
}
