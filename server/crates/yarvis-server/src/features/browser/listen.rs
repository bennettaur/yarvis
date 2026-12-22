//! Audio the side panel captures from a tab, such as a meeting, turned into
//! text it can send as chat messages. Mounted at `/browser/chat/listen`.
//!
//! The panel can only make requests through its native host, so there is no
//! socket to stream over. Instead `POST /` opens a capture and answers with an
//! event stream; the audio arrives in small pieces on `POST /{id}/audio`, and
//! `POST /{id}/finish` ends it once the last words are transcribed. Closing
//! the event stream drops the capture at once.
//!
//! The pieces go to continuous voice mode's turn detector, and each finished
//! turn to the speech-to-text provider set in Settings. No audio is stored.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::post;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::chat::event_stream;
use super::routes::BrowserToken;
use crate::AppState;
use crate::error::ApiError;
use crate::features::read_body;
use crate::features::voice::config::get_voice_config;
use crate::features::voice::processes::processes;
use crate::features::voice::providers::resolve_speech_client;
use crate::features::voice::socket::{UpstreamSocket, connect_turn_detector};
use crate::features::voice::speech::{SpeechClient, TranscribeInput, wav_header};
use crate::features::voice::turn_detector::TurnDetectorState;

/// What the turn detector takes: 16 kHz mono 16-bit samples.
const SAMPLE_RATE: u32 = 16_000;

/// About 24 s of audio as base64 JSON. The panel posts a fraction of a second
/// at a time, more when it is catching up.
const MAX_AUDIO_BODY_BYTES: usize = 1024 * 1024;

/// The detector refuses a message over 256 KiB.
const DETECTOR_MESSAGE_BYTES: usize = 64 * 1024;

const AUDIO_BUFFER: usize = 32;
const EVENT_BUFFER: usize = 64;

const DETECTOR_LOST: &str = "Lost the connection to turn detection.";

/// Finished turns waiting for speech to text. Bounded, so a provider that
/// can't keep up loses turns rather than filling memory: most are well under
/// 1 MB, and the longest is 2 MB.
const TURN_BUFFER: usize = 32;

const DETECTOR_POLL: Duration = Duration::from_millis(250);

/// How long the detector gets to take a piece of audio, and to hand over the
/// last turn once asked.
const DETECTOR_TIMEOUT: Duration = Duration::from_secs(10);

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/", post(listen))
        .route("/{id}/audio", post(audio))
        .route("/{id}/finish", post(finish))
}

enum Input {
    Audio(Bytes),
    Finish,
}

/// The captures in progress, by id.
#[derive(Clone, Default)]
pub struct Listeners(Arc<Mutex<HashMap<Uuid, mpsc::Sender<Input>>>>);

impl Listeners {
    fn lock(&self) -> MutexGuard<'_, HashMap<Uuid, mpsc::Sender<Input>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn open(&self, input: mpsc::Sender<Input>) -> OpenListener {
        let id = Uuid::from_u128(rand::random());
        self.lock().insert(id, input);
        OpenListener {
            listeners: self.clone(),
            id,
        }
    }

    async fn send(&self, id: &str, input: Input) -> Result<(), ApiError> {
        let gone = || ApiError::new(StatusCode::NOT_FOUND, "Yarvis is no longer listening.");
        let id = Uuid::parse_str(id).map_err(|_| ApiError::bad_request("invalid id"))?;
        let sender = self.lock().get(&id).cloned().ok_or_else(gone)?;
        sender.send(input).await.map_err(|_| gone())
    }
}

/// Takes its capture off the list when it ends, however it ends.
struct OpenListener {
    listeners: Listeners,
    id: Uuid,
}

impl Drop for OpenListener {
    fn drop(&mut self) {
        self.listeners.lock().remove(&self.id);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ListenEvent {
    /// Ready for audio under this id.
    Listening {
        id: Uuid,
    },
    SpeechStart,
    /// What was said in one finished turn. Empty when it was only noise, so
    /// the panel still learns that the speech it was told about is over.
    Turn {
        text: String,
    },
    /// Something was missed, but the capture goes on.
    Warning {
        message: String,
    },
    /// The capture ended early.
    Error {
        message: String,
    },
    Done,
}

struct Transcriber {
    client: SpeechClient,
    model: String,
    language: Option<String>,
}

impl Transcriber {
    async fn from_settings(state: &AppState) -> Result<Self, ApiError> {
        let config = get_voice_config(&state.settings).await?;
        if config.stt_provider.is_empty() || config.stt_model.is_empty() {
            return Err(ApiError::bad_request(
                "Pick a speech to text provider and model in Yarvis under Settings → Voice first.",
            ));
        }
        Ok(Self {
            client: resolve_speech_client(state, &config.stt_provider).await?,
            model: config.stt_model,
            language: Some(config.stt_language).filter(|l| !l.is_empty()),
        })
    }

    async fn transcribe(&self, pcm: &[u8]) -> Result<String, String> {
        let mut wav = wav_header(pcm.len(), SAMPLE_RATE).to_vec();
        wav.extend_from_slice(pcm);
        self.client
            .transcribe(TranscribeInput {
                audio: wav.into(),
                content_type: "audio/wav",
                model: &self.model,
                language: self.language.as_deref(),
            })
            .await
            .map(|text| text.trim().to_string())
            .map_err(|e| {
                tracing::error!("[browser] transcription failed: {e}");
                e.to_string()
            })
    }
}

async fn listen(_: BrowserToken, State(state): State<AppState>) -> Result<Response, ApiError> {
    let transcriber = Transcriber::from_settings(&state).await?;
    let (events, received) = mpsc::channel(EVENT_BUFFER);
    let cancel = CancellationToken::new();
    let cancelled = cancel.clone();
    tokio::spawn(async move {
        let outcome = tokio::select! {
            outcome = run_capture(&state, &transcriber, &events) => outcome,
            _ = cancelled.cancelled() => return,
        };
        let last = match outcome {
            Ok(()) => ListenEvent::Done,
            Err(message) => {
                tracing::warn!("[browser] listening stopped: {message}");
                ListenEvent::Error { message }
            }
        };
        let _ = events.send(last).await;
    });
    Ok(event_stream(received, cancel))
}

/// Runs one capture until the panel finishes it or the detector goes away.
async fn run_capture(
    state: &AppState,
    transcriber: &Transcriber,
    events: &mpsc::Sender<ListenEvent>,
) -> Result<(), String> {
    let detector = start_detector(state).await?;
    let (input_tx, input_rx) = mpsc::channel(AUDIO_BUFFER);
    let listener = state.browser.listeners.open(input_tx);
    let _ = events
        .send(ListenEvent::Listening { id: listener.id })
        .await;
    let (turns_tx, turns_rx) = mpsc::channel(TURN_BUFFER);
    // Side by side, so audio keeps flowing while a turn is transcribed.
    let (heard, ()) = tokio::join!(
        hear(detector, input_rx, turns_tx, events),
        transcribe_turns(transcriber, turns_rx, events),
    );
    heard
}

async fn start_detector(state: &AppState) -> Result<UpstreamSocket, String> {
    let voice = processes(state);
    let mut status = voice.turn_detector.start();
    while status.state == TurnDetectorState::Starting {
        tokio::time::sleep(DETECTOR_POLL).await;
        status = voice.turn_detector.status();
    }
    if status.state != TurnDetectorState::Running {
        let why = status
            .error
            .or_else(|| status.log.last().cloned())
            .unwrap_or_else(|| "it stopped".into());
        return Err(format!("Turn detection didn't start: {why}"));
    }
    connect_turn_detector(state).await
}

/// Bounded, since a detector that stops reading would otherwise hold the
/// capture open with nothing coming out of it.
async fn send_to_detector(detector: &mut UpstreamSocket, message: Message) -> Result<(), String> {
    match tokio::time::timeout(DETECTOR_TIMEOUT, detector.send(message)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(DETECTOR_LOST.into()),
        Err(_) => Err("Turn detection stopped responding.".into()),
    }
}

/// Passes audio to the detector and queues each turn it finishes. Returns
/// once the panel has finished and the last turn is queued.
async fn hear(
    mut detector: UpstreamSocket,
    mut input: mpsc::Receiver<Input>,
    turns: mpsc::Sender<Bytes>,
    events: &mpsc::Sender<ListenEvent>,
) -> Result<(), String> {
    // A `turn` event is always followed by one binary message with its audio.
    let mut turn_announced = false;
    let mut flush_deadline: Option<Instant> = None;
    loop {
        tokio::select! {
            received = input.recv(), if flush_deadline.is_none() => match received {
                Some(Input::Audio(mut pcm)) => {
                    while !pcm.is_empty() {
                        let piece = pcm.split_to(pcm.len().min(DETECTOR_MESSAGE_BYTES));
                        send_to_detector(&mut detector, Message::Binary(piece)).await?;
                    }
                }
                Some(Input::Finish) | None => {
                    send_to_detector(&mut detector, Message::text("flush")).await?;
                    flush_deadline = Some(Instant::now() + DETECTOR_TIMEOUT);
                }
            },
            message = detector.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    let event: Value = serde_json::from_str(&text).unwrap_or_default();
                    match event["type"].as_str() {
                        Some("speech_start") => {
                            let _ = events.send(ListenEvent::SpeechStart).await;
                        }
                        Some("turn") => turn_announced = true,
                        Some("flushed") => return Ok(()),
                        _ => {}
                    }
                }
                Some(Ok(Message::Binary(pcm))) => {
                    if std::mem::take(&mut turn_announced) && turns.try_send(pcm).is_err() {
                        let message = "Speech to text is falling behind, so some of what was said was skipped.";
                        let _ = events.send(ListenEvent::Warning { message: message.into() }).await;
                    }
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => return Err(DETECTOR_LOST.into()),
                Some(Ok(_)) => {}
            },
            _ = tokio::time::sleep_until(flush_deadline.unwrap_or_else(Instant::now)),
                if flush_deadline.is_some() => {
                    return Err("Turn detection didn't finish the last words in time.".into());
                }
        }
    }
}

/// One at a time, so the text arrives in the order it was said.
async fn transcribe_turns(
    transcriber: &Transcriber,
    mut turns: mpsc::Receiver<Bytes>,
    events: &mpsc::Sender<ListenEvent>,
) {
    while let Some(pcm) = turns.recv().await {
        let event = match transcriber.transcribe(&pcm).await {
            Ok(text) => ListenEvent::Turn { text },
            Err(message) => ListenEvent::Warning { message },
        };
        let _ = events.send(event).await;
    }
}

#[derive(Deserialize)]
struct AudioBody {
    /// Base64 little-endian 16-bit samples, 16 kHz mono.
    pcm: String,
}

/// Answers once the detector's queue has room, which is what paces the panel.
async fn audio(
    _: BrowserToken,
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Body,
) -> Result<Json<Value>, ApiError> {
    let body = read_body(body, MAX_AUDIO_BODY_BYTES, "too much audio at once").await?;
    let parsed: AudioBody =
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("invalid audio"))?;
    let pcm = STANDARD
        .decode(parsed.pcm)
        .map_err(|_| ApiError::bad_request("invalid audio"))?;
    let input = Input::Audio(pcm.into());
    state.browser.listeners.send(&id, input).await?;
    Ok(Json(json!({ "delivered": true })))
}

async fn finish(
    _: BrowserToken,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    state.browser.listeners.send(&id, Input::Finish).await?;
    Ok(Json(json!({ "delivered": true })))
}
