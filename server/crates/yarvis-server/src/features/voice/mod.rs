//! Voice routes, mounted at `/voice`.
//!
//! The loop itself lives in the frontend: record, `POST /transcribe`, hand
//! the text to the chat stream, speak each finished sentence through
//! `POST /speak`. Keeping the two speech calls separate, rather than one
//! audio-in/audio-out endpoint, is what lets the reply start playing while
//! the model is still generating the rest of it.
//!
//! The speech server (`/server…`) and the turn detector (`/turn-detector…`)
//! are child processes (`server.rs`, `turn_detector.rs`). The detector's
//! address and token never leave the server: clients reach it through the
//! `/api/voice/turn-detector/socket` relay.

pub mod autostart;
pub mod config;
pub mod processes;
pub mod profiles;
pub mod providers;
pub mod server;
pub mod socket;
pub mod speech;
pub mod studio;
pub mod turn_detector;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use self::config::{VoiceConfig, VoiceConfigPatch, get_voice_config, save_voice_config};
use self::profiles::{
    ClipError, MAX_CLIP_BYTES, MAX_VOICE_PROFILES, ProfileSpeechError, RefAudioMode, VoiceProfile,
    VoiceProfileInput, VoiceProfilePatch,
};
use self::providers::{VoiceProviderInfo, available_voice_providers, resolve_speech_client};
use self::speech::{
    AudioBody, MAX_AUDIO_BYTES, MAX_SPEECH_CHARS, RESERVED_SYNTHESIS_FIELDS, SpeechAudio,
    SpeechError, SynthesisExtras, SynthesizeInput, TranscribeInput,
};
use self::studio::{StudioError, StudioRequest, StudioResult, StudioTake};
use super::{Patch, QueryPairs};
use crate::AppState;
use crate::error::{ApiError, ApiResult};

/// Reference clips are base64 inside JSON, so a few seconds of wav runs to
/// hundreds of kilobytes. This bounds the request without ruling out the
/// ~10 s clip a cloning model wants.
const MAX_REF_AUDIO_CHARS: usize = 4 * 1024 * 1024;

/// Most extras fields in one request. No speech server takes anywhere near
/// this many, and each one is stored with a saved voice.
const MAX_EXTRAS: usize = 32;

/// The most a JSON body may hold: a reference clip at its cap, plus room for
/// the other fields.
const MAX_JSON_BODY_BYTES: usize = MAX_REF_AUDIO_CHARS + 1024 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/providers", get(providers_route))
        .route("/config", get(get_config_route).patch(patch_config_route))
        .route("/transcribe", post(transcribe_route))
        .route("/speak", post(speak_route))
        .route("/voices", get(list_voices_route).post(create_voice_route))
        .route(
            "/voices/{id}",
            patch(update_voice_route).delete(delete_voice_route),
        )
        .route(
            "/voices/{id}/clip",
            get(get_clip_route)
                .put(put_clip_route)
                .delete(delete_clip_route),
        )
        .route("/voices/{id}/speak", post(speak_voice_route))
        .route("/studio/takes", get(list_takes_route))
        .route("/studio/generate", post(generate_route))
        .route("/studio/takes/{file}", get(get_take_route))
        .route("/studio/takes/{file}/save", post(save_take_route))
        .route(
            "/server",
            get(server_status_route).patch(server_settings_route),
        )
        .route("/server/start", post(server_start_route))
        .route("/server/stop", post(server_stop_route))
        .route("/server/models", get(server_models_route))
        .route("/server/models/download", post(server_download_route))
        .route("/server/provider", post(server_provider_route))
        .route("/turn-detector", get(turn_detector_status_route))
        .route("/turn-detector/start", post(turn_detector_start_route))
}

// --- Request checks. Lengths count code points.

fn too_long(field: &str, max: usize) -> ApiError {
    ApiError::bad_request(format!("{field} must be at most {max} characters"))
}

fn check_len(field: &str, value: &str, min: usize, max: usize) -> Result<(), ApiError> {
    let len = value.chars().count();
    if len < min {
        return Err(ApiError::bad_request(format!("{field} must not be empty")));
    }
    if len > max {
        return Err(too_long(field, max));
    }
    Ok(())
}

/// A field zod marked optional: absent is fine, `null` is not.
fn optional<T>(field: Patch<T>, name: &str) -> Result<Option<T>, ApiError> {
    match field {
        Patch::Absent => Ok(None),
        Patch::Null => Err(ApiError::bad_request(format!("{name} must not be null"))),
        Patch::Value(value) => Ok(Some(value)),
    }
}

/// `data:audio/<subtype>;base64,<payload>` and nothing else. A bare URL here
/// would make the server fetch on the model's behalf.
fn is_audio_data_uri(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("data:audio/") else {
        return false;
    };
    let Some((subtype, payload)) = rest.split_once(";base64,") else {
        return false;
    };
    let payload_body = payload.trim_end_matches('=');
    !subtype.is_empty()
        && subtype
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
        && !payload_body.is_empty()
        && payload_body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

fn check_ref_audio(value: &str) -> Result<(), ApiError> {
    if value.chars().count() > MAX_REF_AUDIO_CHARS {
        return Err(too_long("reference audio", MAX_REF_AUDIO_CHARS));
    }
    if !is_audio_data_uri(value) {
        return Err(ApiError::bad_request(
            "reference audio must be a base64 audio data URI",
        ));
    }
    Ok(())
}

/// Server-specific body fields. Values stay scalar: a nested object would be
/// unbounded, and no TTS server here needs one.
fn check_extras(extras: &SynthesisExtras) -> Result<(), ApiError> {
    if extras.len() > MAX_EXTRAS {
        return Err(ApiError::bad_request(format!(
            "extras may hold at most {MAX_EXTRAS} fields"
        )));
    }
    for (key, value) in extras {
        check_len("an extras key", key, 1, 64)?;
        match value {
            Value::String(s) => check_len("an extras value", s, 0, 4096)?,
            Value::Number(_) | Value::Bool(_) => {}
            _ => {
                return Err(ApiError::bad_request(format!(
                    "extras.{key} must be a string, number or boolean"
                )));
            }
        }
    }
    if RESERVED_SYNTHESIS_FIELDS
        .iter()
        .any(|key| extras.contains_key(*key))
    {
        return Err(ApiError::bad_request(format!(
            "these fields are set from the request itself: {}",
            RESERVED_SYNTHESIS_FIELDS.join(", ")
        )));
    }
    Ok(())
}

/// `xx` or `xx-YY`: an ISO-639-1 code, optionally with a region.
fn is_language_code(value: &str) -> bool {
    let bytes = value.as_bytes();
    let base = bytes.len() >= 2 && bytes[..2].iter().all(u8::is_ascii_lowercase);
    match bytes.len() {
        2 => base,
        5 => base && bytes[2] == b'-' && bytes[3..].iter().all(u8::is_ascii_alphabetic),
        _ => false,
    }
}

// --- Bodies.

async fn json_request<T: DeserializeOwned>(body: Body) -> ApiResult<T> {
    let bytes =
        super::read_body(body, MAX_JSON_BODY_BYTES, "the request body is too large").await?;
    super::json_body(&bytes)
}

fn declared_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
}

fn content_type(headers: &HeaderMap) -> &str {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

// --- Responses.

/// A rejected URL, a mistyped model id, or a backend that refused the
/// request is the user's to fix (400); only a backend that failed to serve
/// it is a 502. Model and format are both free choices here, so this split
/// is the difference between "fix what you sent" and "the provider is down".
fn speech_failure(what: &str, error: SpeechError) -> ApiError {
    tracing::error!("[voice] {what} failed: {error}");
    let status = match error {
        SpeechError::Invalid(_) | SpeechError::Rejected(_) => StatusCode::BAD_REQUEST,
        SpeechError::Failed(_) => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(status, error.to_string())
}

fn profile_failure(what: &str, error: ProfileSpeechError) -> ApiError {
    match error {
        ProfileSpeechError::Api(e) => e,
        ProfileSpeechError::Speech(e) => speech_failure(what, e),
        ProfileSpeechError::Internal(cause) => ApiError::internal(cause),
    }
}

/// Audio types a response may carry. A provider is user-configured and may
/// be a local process, so its declared type is not echoed onto a response
/// served from the server's own origin unless it is an audio type.
fn safe_audio_type(content_type: &str) -> HeaderValue {
    let (essence, _) = content_type.split_once(';').unwrap_or((content_type, ""));
    let audio = essence.strip_prefix("audio/").is_some_and(|subtype| {
        !subtype.is_empty()
            && subtype
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
    });
    audio
        .then(|| HeaderValue::from_str(content_type).ok())
        .flatten()
        .unwrap_or_else(|| HeaderValue::from_static("audio/mpeg"))
}

fn audio_response(body: Body, content_type: &str) -> Response {
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, safe_audio_type(content_type));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn speech_response(audio: SpeechAudio) -> Response {
    let body = match audio.body {
        AudioBody::Whole(bytes) => Body::from(bytes),
        AudioBody::Streaming(stream) => Body::from_stream(stream),
    };
    audio_response(body, &audio.content_type)
}

/// A section that doesn't fit is logged here and answered 500, never read as
/// the defaults.
async fn voice_config(state: &AppState) -> ApiResult<VoiceConfig> {
    get_voice_config(&state.settings).await.map_err(|e| {
        tracing::warn!("[voice] the voiceConfig section can't be read: {e}");
        ApiError::from(e)
    })
}

// --- Providers and config.

async fn providers_route(State(state): State<AppState>) -> ApiResult<Json<Vec<VoiceProviderInfo>>> {
    Ok(Json(available_voice_providers(&state).await?))
}

/// The speech settings, shared by every surface.
async fn get_config_route(State(state): State<AppState>) -> ApiResult<Json<VoiceConfig>> {
    Ok(Json(voice_config(&state).await?))
}

/// Every field is optional so the settings UI can save one at a time.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigBody {
    #[serde(default)]
    stt_provider: Patch<String>,
    #[serde(default)]
    stt_model: Patch<String>,
    #[serde(default)]
    stt_language: Patch<String>,
    #[serde(default)]
    tts_provider: Patch<String>,
    #[serde(default)]
    tts_model: Patch<String>,
    #[serde(default)]
    tts_voice: Patch<String>,
    #[serde(default)]
    tts_ref_audio: Patch<String>,
    #[serde(default)]
    tts_extras: Patch<SynthesisExtras>,
    #[serde(default)]
    speak_replies: Patch<bool>,
    #[serde(default)]
    continuous: Patch<bool>,
    #[serde(default)]
    auto_stop: Patch<bool>,
    #[serde(default)]
    active_voice_id: Patch<String>,
    #[serde(default)]
    translation_provider: Patch<String>,
    #[serde(default)]
    translation_model: Patch<String>,
}

fn config_patch(body: ConfigBody) -> ApiResult<VoiceConfigPatch> {
    let short = |field: Patch<String>, name: &str, max: usize| -> ApiResult<Option<String>> {
        let value = optional(field, name)?;
        if let Some(value) = &value {
            check_len(name, value, 0, max)?;
        }
        Ok(value)
    };
    let stt_language = optional(body.stt_language, "sttLanguage")?;
    if let Some(language) = &stt_language
        && !language.is_empty()
        && !is_language_code(language)
    {
        return Err(ApiError::bad_request(
            "language must be an ISO-639-1 code, or blank",
        ));
    }
    // Blank clears the stored clip, so the data URI shape is only enforced
    // when there is something there.
    let tts_ref_audio = optional(body.tts_ref_audio, "ttsRefAudio")?;
    if let Some(clip) = tts_ref_audio.as_deref().filter(|c| !c.is_empty()) {
        check_ref_audio(clip)?;
    }
    let tts_extras = optional(body.tts_extras, "ttsExtras")?;
    if let Some(extras) = &tts_extras {
        check_extras(extras)?;
    }
    Ok(VoiceConfigPatch {
        stt_provider: short(body.stt_provider, "sttProvider", 128)?,
        stt_model: short(body.stt_model, "sttModel", 128)?,
        stt_language,
        tts_provider: short(body.tts_provider, "ttsProvider", 128)?,
        tts_model: short(body.tts_model, "ttsModel", 128)?,
        tts_voice: short(body.tts_voice, "ttsVoice", 128)?,
        tts_ref_audio,
        tts_extras,
        speak_replies: optional(body.speak_replies, "speakReplies")?,
        continuous: optional(body.continuous, "continuous")?,
        auto_stop: optional(body.auto_stop, "autoStop")?,
        active_voice_id: short(body.active_voice_id, "activeVoiceId", 64)?,
        translation_provider: short(body.translation_provider, "translationProvider", 128)?,
        translation_model: short(body.translation_model, "translationModel", 128)?,
    })
}

async fn patch_config_route(
    State(state): State<AppState>,
    body: Body,
) -> ApiResult<Json<VoiceConfig>> {
    let patch = config_patch(json_request(body).await?)?;
    let before = voice_config(&state).await?;
    let saved = save_voice_config(&state.settings, patch).await?;
    if saved.turns_voice_on(&before) {
        processes::processes(&state)
            .speech_server
            .request_auto_start()
            .await;
    }
    Ok(Json(saved))
}

// --- Speech.

/// Audio container types a browser recorder produces, plus the common uploads.
fn is_recording_type(content_type: &str) -> bool {
    let (essence, _) = content_type.split_once(';').unwrap_or((content_type, ""));
    let lower = essence.to_ascii_lowercase();
    lower.strip_prefix("audio/").is_some_and(|subtype| {
        matches!(
            subtype,
            "webm"
                | "ogg"
                | "wav"
                | "x-wav"
                | "wave"
                | "mpeg"
                | "mp3"
                | "mp4"
                | "m4a"
                | "x-m4a"
                | "flac"
                | "aac"
        )
    })
}

/// Transcribes one utterance. The audio is the raw request body rather than
/// a multipart upload: the browser already holds it as one Blob, and this
/// keeps the hop in the user's latency path free of encoding work on both ends.
async fn transcribe_route(
    State(state): State<AppState>,
    query: QueryPairs,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<Value>> {
    let provider = query.get("provider").filter(|p| !p.is_empty());
    let model = query.get("model").filter(|m| !m.is_empty());
    let (Some(provider), Some(model)) = (provider, model) else {
        return Err(ApiError::bad_request("provider and model are required"));
    };
    let language = query.get("language").filter(|l| !l.is_empty());
    if language.is_some_and(|l| !is_language_code(l)) {
        return Err(ApiError::bad_request("language must be an ISO-639-1 code"));
    }

    let content_type = content_type(&headers).to_string();
    if !is_recording_type(&content_type) {
        let shown = if content_type.is_empty() {
            "none"
        } else {
            &content_type
        };
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            format!("unsupported audio content type: {shown}"),
        ));
    }
    let too_big = format!("audio exceeds {MAX_AUDIO_BYTES} bytes");
    // Checked before the body is read, so the cap bounds what this process
    // buffers rather than only what it forwards.
    if declared_length(&headers).is_some_and(|n| n > MAX_AUDIO_BYTES as u64) {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, too_big));
    }
    // The provider resolves while the recording uploads. A body error still
    // answers first, as it would if the two ran in turn.
    let (audio, client) = tokio::join!(
        super::read_body(body, MAX_AUDIO_BYTES, &too_big),
        resolve_speech_client(&state, provider),
    );
    let audio = audio?;
    if audio.is_empty() {
        return Err(ApiError::bad_request("empty audio"));
    }
    let client = client?;
    let text = client
        .transcribe(TranscribeInput {
            audio,
            content_type: &content_type,
            model,
            language,
        })
        .await
        .map_err(|e| speech_failure("transcription", e))?;
    Ok(Json(serde_json::json!({ "text": text })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpeakBody {
    provider: String,
    model: String,
    text: String,
    #[serde(default)]
    voice: Patch<String>,
    #[serde(default)]
    ref_audio: Patch<String>,
    #[serde(default)]
    extras: Patch<SynthesisExtras>,
}

/// Synthesizes one chunk of the reply, answering with the provider's audio
/// as it arrives.
async fn speak_route(State(state): State<AppState>, body: Body) -> ApiResult<Response> {
    let body: SpeakBody = json_request(body).await?;
    check_len("provider", &body.provider, 1, usize::MAX)?;
    check_len("model", &body.model, 1, usize::MAX)?;
    check_len("text", &body.text, 1, MAX_SPEECH_CHARS)?;
    let voice = optional(body.voice, "voice")?;
    if let Some(voice) = &voice {
        check_len("voice", voice, 0, 128)?;
    }
    let ref_audio = optional(body.ref_audio, "refAudio")?;
    if let Some(clip) = &ref_audio {
        check_ref_audio(clip)?;
    }
    let extras = optional(body.extras, "extras")?;
    if let Some(extras) = &extras {
        check_extras(extras)?;
    }

    let client = resolve_speech_client(&state, &body.provider).await?;
    let audio = client
        .synthesize(SynthesizeInput {
            text: &body.text,
            model: &body.model,
            voice: voice.as_deref(),
            ref_audio: ref_audio.as_deref(),
            extras: extras.as_ref(),
        })
        .await
        .map_err(|e| speech_failure("synthesis", e))?;
    Ok(speech_response(audio))
}

// --- Saved voices.

fn voice_not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "voice not found")
}

async fn list_voices_route(State(state): State<AppState>) -> ApiResult<Json<Vec<VoiceProfile>>> {
    Ok(Json(profiles::list_voice_profiles(&state.settings).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VoiceBody {
    #[serde(default)]
    name: Patch<String>,
    #[serde(default)]
    provider: Patch<String>,
    #[serde(default)]
    model: Patch<String>,
    #[serde(default)]
    voice: Patch<String>,
    #[serde(default)]
    ref_audio_mode: Patch<RefAudioMode>,
    #[serde(default)]
    extras: Patch<SynthesisExtras>,
}

/// Every field the body sent, checked. The name is trimmed, as zod's
/// `.trim()` did.
fn voice_patch(body: VoiceBody) -> ApiResult<VoiceProfilePatch> {
    let name = optional(body.name, "name")?.map(|n| speech::js_trim(&n).to_string());
    if let Some(name) = &name {
        check_len("name", name, 1, 64)?;
    }
    let provider = optional(body.provider, "provider")?;
    if let Some(provider) = &provider {
        check_len("provider", provider, 1, 128)?;
    }
    let model = optional(body.model, "model")?;
    if let Some(model) = &model {
        check_len("model", model, 1, 128)?;
    }
    let voice = optional(body.voice, "voice")?;
    if let Some(voice) = &voice {
        check_len("voice", voice, 0, 128)?;
    }
    let extras = optional(body.extras, "extras")?;
    if let Some(extras) = &extras {
        check_extras(extras)?;
    }
    Ok(VoiceProfilePatch {
        name,
        provider,
        model,
        voice,
        ref_audio_mode: optional(body.ref_audio_mode, "refAudioMode")?,
        extras,
        has_clip: None,
    })
}

async fn create_voice_route(State(state): State<AppState>, body: Body) -> ApiResult<Response> {
    let patch = voice_patch(json_request(body).await?)?;
    let required = |value: Option<String>, name: &str| {
        value.ok_or_else(|| ApiError::bad_request(format!("{name} is required")))
    };
    let input = VoiceProfileInput {
        name: required(patch.name, "name")?,
        provider: required(patch.provider, "provider")?,
        model: required(patch.model, "model")?,
        voice: patch.voice.unwrap_or_default(),
        ref_audio_mode: patch.ref_audio_mode.unwrap_or_default(),
        extras: patch.extras.unwrap_or_else(Map::new),
    };
    let Some(row) = profiles::create_voice_profile(&state.settings, input).await? else {
        return Err(ApiError::bad_request(format!(
            "you can keep at most {MAX_VOICE_PROFILES} saved voices; delete one first"
        )));
    };
    Ok((StatusCode::CREATED, Json(row)).into_response())
}

/// A rename must not reset the fields it didn't send, so nothing here has a
/// default.
async fn update_voice_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Json<VoiceProfile>> {
    let patch = voice_patch(json_request(body).await?)?;
    profiles::update_voice_profile(&state.settings, &id, patch)
        .await?
        .map(Json)
        .ok_or_else(voice_not_found)
}

async fn delete_voice_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    if !profiles::delete_voice_profile(&state.settings, &id).await? {
        return Err(voice_not_found());
    }
    // Replies would otherwise go silent pointing at a voice that no longer exists.
    if voice_config(&state).await?.active_voice_id == id {
        let clear = VoiceConfigPatch {
            active_voice_id: Some(String::new()),
            ..Default::default()
        };
        save_voice_config(&state.settings, clear).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Stores a cloning clip. The body is the WAV itself: the app converts both
/// a recording and an upload to 16 kHz mono WAV first, which is the rate
/// cloning models handle best.
async fn put_clip_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<VoiceProfile>> {
    let too_big = format!("the clip exceeds {MAX_CLIP_BYTES} bytes");
    if declared_length(&headers).is_some_and(|n| n > MAX_CLIP_BYTES as u64) {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, too_big));
    }
    let kind = content_type(&headers).to_ascii_lowercase();
    if !matches!(kind.as_str(), "audio/wav" | "audio/x-wav" | "audio/wave") {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "the clip must be sent as audio/wav",
        ));
    }
    let wav = super::read_body(body, MAX_CLIP_BYTES, &too_big).await?;
    match profiles::save_voice_clip(&state.settings, &id, wav).await {
        Ok(Some(row)) => Ok(Json(row)),
        Ok(None) => Err(voice_not_found()),
        Err(ClipError::Invalid(message)) => Err(ApiError::bad_request(message)),
        Err(ClipError::Api(e)) => Err(e),
    }
}

/// Serves the stored clip so the page can play back what it will clone from.
async fn get_clip_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    profiles::read_voice_clip(&state.settings, &id)
        .await?
        .map(|clip| audio_response(Body::from(clip), "audio/wav"))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no clip for that voice"))
}

async fn delete_clip_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<VoiceProfile>> {
    profiles::delete_voice_clip(&state.settings, &id)
        .await?
        .map(Json)
        .ok_or_else(voice_not_found)
}

#[derive(Deserialize)]
struct VoiceSpeakBody {
    text: String,
}

/// Speaks in a saved voice. The clip is read here, so it never travels
/// through the webview.
async fn speak_voice_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Response> {
    let body: VoiceSpeakBody = json_request(body).await?;
    check_len("text", &body.text, 1, MAX_SPEECH_CHARS)?;
    let profile = profiles::get_voice_profile(&state.settings, &id)
        .await?
        .ok_or_else(voice_not_found)?;
    let audio = profiles::speak_with_profile(&state, &profile, &body.text)
        .await
        .map_err(|e| profile_failure("synthesis", e))?;
    Ok(speech_response(audio))
}

// --- Studio.

fn take_not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "take not found")
}

async fn list_takes_route(State(state): State<AppState>) -> Json<Vec<StudioTake>> {
    Json(studio::list_takes(&state.settings).await)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StudioBody {
    text: String,
    voice_ids: Vec<String>,
    #[serde(default)]
    language: Patch<String>,
}

async fn generate_route(
    State(state): State<AppState>,
    body: Body,
) -> ApiResult<Json<StudioResult>> {
    let body: StudioBody = json_request(body).await?;
    let text = speech::js_trim(&body.text).to_string();
    check_len("text", &text, 1, MAX_SPEECH_CHARS)?;
    if body.voice_ids.is_empty() || body.voice_ids.len() > 12 {
        return Err(ApiError::bad_request("voiceIds must hold 1 to 12 voices"));
    }
    for id in &body.voice_ids {
        check_len("a voice id", id, 1, 64)?;
    }
    let language = optional(body.language, "language")?.filter(|l| !l.is_empty());
    if language
        .as_deref()
        .is_some_and(|l| !studio::is_language_name(l))
    {
        return Err(ApiError::bad_request(
            "language must be a name like French or pt-BR",
        ));
    }
    let request = StudioRequest {
        text,
        voice_ids: body.voice_ids,
        language,
    };
    match studio::generate_takes(&state, request).await {
        Ok(result) => Ok(Json(result)),
        Err(StudioError::Api(e)) => Err(e),
        Err(StudioError::Speech(e)) => Err(speech_failure("studio generation", e)),
    }
}

async fn get_take_route(
    State(state): State<AppState>,
    Path(file): Path<String>,
) -> ApiResult<Response> {
    let (take, audio) = studio::read_take(&state.settings, &file)
        .await?
        .ok_or_else(take_not_found)?;
    Ok(audio_response(Body::from(audio), &take.content_type))
}

async fn save_take_route(
    State(state): State<AppState>,
    Path(file): Path<String>,
) -> ApiResult<Json<StudioTake>> {
    studio::save_take(&state.settings, &file)
        .await?
        .map(Json)
        .ok_or_else(take_not_found)
}

// --- The local speech server and the turn detector.

async fn server_status_route(
    State(state): State<AppState>,
) -> ApiResult<Json<server::SpeechServerStatus>> {
    let processes = processes::processes(&state);
    Ok(Json(processes.speech_server.status().await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerSettingsBody {
    #[serde(default)]
    port: Patch<Value>,
    #[serde(default)]
    auto_start: Patch<bool>,
}

async fn server_settings_route(State(state): State<AppState>, body: Body) -> ApiResult<Response> {
    let body: ServerSettingsBody = json_request(body).await?;
    let port = match optional(body.port, "port")? {
        None => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|p| (1024..=65535).contains(p))
                .and_then(|p| u16::try_from(p).ok())
                .ok_or_else(|| {
                    ApiError::bad_request("port must be a whole number from 1024 to 65535")
                })?,
        ),
    };
    let auto_start = optional(body.auto_start, "autoStart")?;
    let processes = processes::processes(&state);
    if port.is_some()
        && matches!(
            processes.speech_server.status().await?.state,
            server::SpeechServerState::Running | server::SpeechServerState::Starting
        )
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "stop the speech server before changing its port",
        ));
    }
    server::save_speech_server_settings(&state.settings, port, auto_start).await?;
    match auto_start {
        Some(true) => processes.speech_server.request_auto_start().await,
        Some(false) => processes.speech_server.cancel_auto_start(),
        None => {}
    }
    Ok(Json(processes.speech_server.status().await?).into_response())
}

async fn server_start_route(
    State(state): State<AppState>,
) -> ApiResult<Json<server::SpeechServerStatus>> {
    let processes = processes::processes(&state);
    Ok(Json(processes.speech_server.start().await?))
}

async fn server_stop_route(
    State(state): State<AppState>,
) -> ApiResult<Json<server::SpeechServerStatus>> {
    let processes = processes::processes(&state);
    Ok(Json(processes.speech_server.stop().await?))
}

async fn server_models_route(State(state): State<AppState>) -> Json<Vec<server::LocalModelStatus>> {
    Json(processes::processes(&state).speech_server.models())
}

#[derive(Deserialize)]
struct DownloadBody {
    model: String,
}

async fn server_download_route(State(state): State<AppState>, body: Body) -> ApiResult<Response> {
    let body: DownloadBody = json_request(body).await?;
    check_len("model", &body.model, 1, 128)?;
    let processes = processes::processes(&state);
    let state = processes
        .speech_server
        .download(&body.model)
        .map_err(ApiError::bad_request)?;
    Ok((StatusCode::ACCEPTED, Json(state)).into_response())
}

/// Registers the server as a speech provider, so the pickers can offer its
/// models.
async fn server_provider_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let processes = processes::processes(&state);
    let status = processes.speech_server.status().await?;
    match status.state {
        server::SpeechServerState::Occupied => Err(ApiError::new(
            StatusCode::CONFLICT,
            "another program answers on this port; choose a different one",
        )),
        // Only a port mlx-audio is answering on now becomes a provider,
        // since a loopback provider is trusted with clip paths.
        server::SpeechServerState::Running | server::SpeechServerState::External => {
            let provider_id = processes.speech_server.ensure_provider(status.port).await?;
            Ok(Json(serde_json::json!({ "providerId": provider_id })))
        }
        _ => Err(ApiError::new(
            StatusCode::CONFLICT,
            "start the speech server first",
        )),
    }
}

/// The turn detector for continuous mode and auto-stop: its state, without its address or token.
async fn turn_detector_status_route(
    State(state): State<AppState>,
) -> Json<turn_detector::TurnDetectorStatus> {
    Json(processes::processes(&state).turn_detector.status())
}

async fn turn_detector_start_route(
    State(state): State<AppState>,
) -> Json<turn_detector::TurnDetectorStatus> {
    Json(processes::processes(&state).turn_detector.start())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_uris() {
        assert!(is_audio_data_uri("data:audio/wav;base64,AAAA"));
        assert!(is_audio_data_uri("data:audio/x-wav;base64,AA=="));
        assert!(!is_audio_data_uri("https://example.com/clip.wav"));
        assert!(!is_audio_data_uri("data:text/html;base64,AAAA"));
        assert!(!is_audio_data_uri("data:audio/wav;base64,"));
        assert!(!is_audio_data_uri("data:audio/wav;base64,AA=A"));
    }

    #[test]
    fn language_codes() {
        assert!(is_language_code("en"));
        assert!(is_language_code("en-US"));
        assert!(is_language_code("pt-br"));
        assert!(!is_language_code("english"));
        assert!(!is_language_code("EN"));
    }

    #[test]
    fn audio_types() {
        assert_eq!(safe_audio_type("audio/wav"), "audio/wav");
        assert_eq!(
            safe_audio_type("audio/L16;rate=24000"),
            "audio/L16;rate=24000"
        );
        assert_eq!(safe_audio_type("text/html"), "audio/mpeg");
        assert_eq!(safe_audio_type(""), "audio/mpeg");
        assert!(is_recording_type("audio/webm;codecs=opus"));
        assert!(is_recording_type("AUDIO/WAV"));
        assert!(!is_recording_type("application/json"));
    }
}
