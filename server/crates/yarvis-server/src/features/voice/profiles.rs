//! Saved voices (`sidecar/src/voice/profiles.ts`): a named text-to-speech
//! setup the user can switch replies to, or pick several of in the Voice
//! Studio.
//!
//! The settings live under `voiceProfiles` in `settings.json`. A cloning clip
//! does not: it is up to a few megabytes of audio, so it sits beside the
//! settings file as `voices/<id>.wav` and the profile only records that it
//! has one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use axum::body::Bytes;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::providers::{ResolvedSpeech, resolve_speech};
use super::speech::{
    SpeechAudio, SpeechClient, SpeechError, SynthesisExtras, SynthesizeInput, base64_work,
};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::settings::{SectionError, SectionUpdate, SettingsStore};

const SETTINGS_KEY: &str = "voiceProfiles";

/// Most saved voices kept. The Voice page lists them all and the studio
/// offers each one, so the cap keeps both usable and the settings file small.
pub const MAX_VOICE_PROFILES: usize = 100;

/// Largest clip accepted. Ten seconds of 48 kHz mono 16-bit WAV is under 1 MB.
pub const MAX_CLIP_BYTES: usize = 3 * 1024 * 1024;

/// Sample rates a cloning model handles. 44.1 kHz is left out on purpose:
/// MOSS-TTS-Nano accepts it without an error and then rambles for a minute.
const CLIP_SAMPLE_RATES: [u32; 3] = [16_000, 24_000, 48_000];

/// How a cloning clip reaches the speech server. mlx-audio reads `ref_audio`
/// as a path on its own disk; vLLM-Omni wants the audio itself as a data
/// URI. A path is only ever sent to a server on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RefAudioMode {
    #[default]
    Path,
    Inline,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceProfile {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub model: String,
    /// Provider-specific voice id. Cloning models ignore it.
    #[serde(default)]
    pub voice: String,
    #[serde(default)]
    pub has_clip: bool,
    #[serde(default)]
    pub ref_audio_mode: RefAudioMode,
    #[serde(default)]
    pub extras: SynthesisExtras,
    pub created_at: String,
    pub updated_at: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

pub struct VoiceProfileInput {
    pub name: String,
    pub provider: String,
    pub model: String,
    pub voice: String,
    pub ref_audio_mode: RefAudioMode,
    pub extras: SynthesisExtras,
}

#[derive(Default)]
pub struct VoiceProfilePatch {
    pub name: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub voice: Option<String>,
    pub ref_audio_mode: Option<RefAudioMode>,
    pub extras: Option<SynthesisExtras>,
    pub has_clip: Option<bool>,
}

type Section = BTreeMap<String, VoiceProfile>;

/// Folder holding the cloning clips, next to `settings.json` so a test that
/// moves one moves both.
pub fn voices_dir(settings: &SettingsStore) -> PathBuf {
    settings
        .path()
        .parent()
        .unwrap_or(Path::new("."))
        .join("voices")
}

/// Profile ids are lowercase UUIDs, and only that shape is ever joined onto
/// a path or looked up.
fn is_profile_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(b),
        })
}

pub fn clip_path(settings: &SettingsStore, id: &str) -> Result<PathBuf, String> {
    if !is_profile_id(id) {
        return Err(format!("invalid voice id: {id}"));
    }
    Ok(voices_dir(settings).join(format!("{id}.wav")))
}

fn now_iso() -> String {
    yarvis_db::Timestamp::now().to_js_string()
}

/// Oldest first.
pub async fn list_voice_profiles(
    settings: &SettingsStore,
) -> Result<Vec<VoiceProfile>, SectionError> {
    let section = settings
        .read_section_async::<Section>(SETTINGS_KEY)
        .await?
        .unwrap_or_default();
    let mut rows: Vec<VoiceProfile> = section.into_values().collect();
    rows.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(rows)
}

pub async fn get_voice_profile(
    settings: &SettingsStore,
    id: &str,
) -> Result<Option<VoiceProfile>, SectionError> {
    if !is_profile_id(id) {
        return Ok(None);
    }
    let section = settings.read_section_async::<Section>(SETTINGS_KEY).await?;
    Ok(section.and_then(|mut s| s.remove(id)))
}

/// Saves a new voice. `None` when [`MAX_VOICE_PROFILES`] are already saved.
pub async fn create_voice_profile(
    settings: &SettingsStore,
    input: VoiceProfileInput,
) -> Result<Option<VoiceProfile>, SectionError> {
    settings
        .with_section_async(SETTINGS_KEY, move |current: Option<Section>| {
            let mut section = current.unwrap_or_default();
            if section.len() >= MAX_VOICE_PROFILES {
                return (SectionUpdate::Keep, None);
            }
            let now = now_iso();
            let row = VoiceProfile {
                id: uuid::Builder::from_random_bytes(rand::random())
                    .into_uuid()
                    .to_string(),
                name: input.name,
                provider: input.provider,
                model: input.model,
                voice: input.voice,
                has_clip: false,
                ref_audio_mode: input.ref_audio_mode,
                extras: input.extras,
                created_at: now.clone(),
                updated_at: now,
                extra: Map::new(),
            };
            section.insert(row.id.clone(), row.clone());
            (SectionUpdate::Save(section), Some(row))
        })
        .await
}

pub async fn update_voice_profile(
    settings: &SettingsStore,
    id: &str,
    patch: VoiceProfilePatch,
) -> Result<Option<VoiceProfile>, SectionError> {
    if !is_profile_id(id) {
        return Ok(None);
    }
    let id = id.to_string();
    settings
        .with_section_async(SETTINGS_KEY, move |current: Option<Section>| {
            let mut section = current.unwrap_or_default();
            let Some(row) = section.get_mut(&id) else {
                return (SectionUpdate::Keep, None);
            };
            fn set<T>(slot: &mut T, value: Option<T>) {
                if let Some(value) = value {
                    *slot = value;
                }
            }
            set(&mut row.name, patch.name);
            set(&mut row.provider, patch.provider);
            set(&mut row.model, patch.model);
            set(&mut row.voice, patch.voice);
            set(&mut row.ref_audio_mode, patch.ref_audio_mode);
            set(&mut row.extras, patch.extras);
            set(&mut row.has_clip, patch.has_clip);
            row.updated_at = now_iso();
            let row = row.clone();
            (SectionUpdate::Save(section), Some(row))
        })
        .await
}

/// Removes the profile and its clip.
pub async fn delete_voice_profile(settings: &SettingsStore, id: &str) -> ApiResult<bool> {
    if !is_profile_id(id) {
        return Ok(false);
    }
    let key = id.to_string();
    let removed = settings
        .with_section_async(SETTINGS_KEY, move |current: Option<Section>| {
            let mut section = current.unwrap_or_default();
            if section.remove(&key).is_none() {
                return (SectionUpdate::Keep, false);
            }
            (SectionUpdate::Save(section), true)
        })
        .await?;
    if removed {
        remove_clip(settings, id).await?;
    }
    Ok(removed)
}

async fn remove_clip(settings: &SettingsStore, id: &str) -> ApiResult<()> {
    let path = clip_path(settings, id).map_err(ApiError::bad_request)?;
    match tokio::fs::remove_file(&path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ApiError::internal(e)),
    }
}

/// The sample rate from a PCM WAV header, or an error when the bytes are not
/// one. Only the fixed 44-byte canonical header is read, which is what the
/// app's own encoder (`src/lib/audioEncoding.ts`) writes.
pub fn wav_sample_rate(bytes: &[u8]) -> Result<u32, String> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("the clip must be a WAV file".into());
    }
    Ok(u32::from_le_bytes(
        bytes[24..28].try_into().expect("four bytes"),
    ))
}

/// Why a clip couldn't be stored.
pub enum ClipError {
    /// The clip is the problem: too big, not WAV, the wrong rate. A 400.
    Invalid(String),
    Api(ApiError),
}

impl From<SectionError> for ClipError {
    fn from(e: SectionError) -> Self {
        Self::Api(e.into())
    }
}

/// Stores a cloning clip for the profile, replacing any earlier one. `None`
/// when there is no such profile.
pub async fn save_voice_clip(
    settings: &SettingsStore,
    id: &str,
    wav: Bytes,
) -> Result<Option<VoiceProfile>, ClipError> {
    if get_voice_profile(settings, id).await?.is_none() {
        return Ok(None);
    }
    if wav.len() > MAX_CLIP_BYTES {
        return Err(ClipError::Invalid(format!(
            "the clip exceeds {MAX_CLIP_BYTES} bytes; a few seconds of speech is enough"
        )));
    }
    let rate = wav_sample_rate(&wav).map_err(ClipError::Invalid)?;
    if !CLIP_SAMPLE_RATES.contains(&rate) {
        return Err(ClipError::Invalid(format!(
            "the clip is {rate} Hz; use 16, 24 or 48 kHz"
        )));
    }
    let path = clip_path(settings, id).map_err(ClipError::Invalid)?;
    let dir = voices_dir(settings);
    write_private(&dir, &path, wav)
        .await
        .map_err(|e| ClipError::Api(ApiError::internal(e)))?;
    Ok(update_voice_profile(
        settings,
        id,
        VoiceProfilePatch {
            has_clip: Some(true),
            ..Default::default()
        },
    )
    .await?)
}

/// Writes `bytes` to `path` readable only by the user, in a folder only the
/// user can list. A symlink at `path` is refused rather than written through.
pub(super) async fn write_private(dir: &Path, path: &Path, bytes: Bytes) -> std::io::Result<()> {
    let (dir, path) = (dir.to_path_buf(), path.to_path_buf());
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        ensure_private_dir(&dir)?;
        open_private(&path, false)?.write_all(&bytes)
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Creates `dir` if it is missing and makes it 0700 either way, so a folder
/// an older build created with looser permissions is tightened too. A
/// symlink in its place is refused.
pub(super) fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    if !std::fs::symlink_metadata(dir)?.is_dir() {
        return Err(std::io::Error::other(format!(
            "{} is not a folder",
            dir.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Opens `path` for writing, readable only by the user, without following a
/// symlink at it. `exclusive` refuses a file that already exists; otherwise
/// an existing file is truncated.
pub(super) fn open_private(path: &Path, exclusive: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if exclusive {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    // An earlier file keeps its old mode through `open`.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// The profile's stored clip, or `None` when the profile is unknown or has none.
pub async fn read_voice_clip(settings: &SettingsStore, id: &str) -> ApiResult<Option<Vec<u8>>> {
    let Some(profile) = get_voice_profile(settings, id).await? else {
        return Ok(None);
    };
    if !profile.has_clip {
        return Ok(None);
    }
    let path = clip_path(settings, id).map_err(ApiError::bad_request)?;
    match tokio::fs::read(&path).await {
        Ok(bytes) => Ok(Some(bytes)),
        // A clip deleted by hand leaves hasClip set; that is still "no clip".
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ApiError::internal(e)),
    }
}

pub async fn delete_voice_clip(
    settings: &SettingsStore,
    id: &str,
) -> ApiResult<Option<VoiceProfile>> {
    if get_voice_profile(settings, id).await?.is_none() {
        return Ok(None);
    }
    remove_clip(settings, id).await?;
    Ok(update_voice_profile(
        settings,
        id,
        VoiceProfilePatch {
            has_clip: Some(false),
            ..Default::default()
        },
    )
    .await?)
}

/// The `ref_audio` value for a profile's clip, in the form its server reads.
/// `loopback` says whether that server runs on this machine. A remote server
/// gets the audio even in path mode: a path is useless to it and would hand it
/// the user's home folder, account name included.
pub async fn ref_audio_for(
    settings: &SettingsStore,
    profile: &VoiceProfile,
    loopback: bool,
) -> Result<Option<String>, ProfileSpeechError> {
    if !profile.has_clip {
        return Ok(None);
    }
    let clip = if sends_path(profile, loopback) {
        None
    } else {
        Some(read_clip_file(settings, profile).await)
    };
    ref_audio_value(settings, profile, loopback, clip).await
}

fn sends_path(profile: &VoiceProfile, loopback: bool) -> bool {
    profile.ref_audio_mode == RefAudioMode::Path && loopback
}

async fn read_clip_file(
    settings: &SettingsStore,
    profile: &VoiceProfile,
) -> Result<Vec<u8>, ProfileSpeechError> {
    let path = clip_path(settings, &profile.id).map_err(ApiError::bad_request)?;
    Ok(tokio::fs::read(&path)
        .await
        .map_err(|e| SpeechError::Failed(format!("couldn't read the voice's clip: {e}")))?)
}

/// [`ref_audio_for`] with the clip already read, or `None` when it wasn't
/// needed. A path-mode voice on loopback ignores `clip`.
async fn ref_audio_value(
    settings: &SettingsStore,
    profile: &VoiceProfile,
    loopback: bool,
    clip: Option<Result<Vec<u8>, ProfileSpeechError>>,
) -> Result<Option<String>, ProfileSpeechError> {
    if !profile.has_clip {
        return Ok(None);
    }
    if sends_path(profile, loopback) {
        let path = clip_path(settings, &profile.id).map_err(ApiError::bad_request)?;
        return Ok(Some(path.to_string_lossy().into_owned()));
    }
    let bytes = match clip {
        Some(clip) => clip?,
        None => read_clip_file(settings, profile).await?,
    };
    let uri = base64_work(bytes.len(), move || {
        let mut uri = String::with_capacity(22 + bytes.len().div_ceil(3) * 4);
        uri.push_str("data:audio/wav;base64,");
        BASE64.encode_string(&bytes, &mut uri);
        uri
    })
    .await;
    Ok(Some(uri))
}

/// A saved voice that couldn't speak: a request or store problem, or the
/// speech call itself.
#[derive(Debug)]
pub enum ProfileSpeechError {
    Api(ApiError),
    Speech(SpeechError),
    /// A store or file failure. A route answers it as a plain 500 and logs
    /// the cause; the studio lists the cause beside the voice that failed.
    Internal(String),
}

impl From<ApiError> for ProfileSpeechError {
    fn from(e: ApiError) -> Self {
        Self::Api(e)
    }
}

impl From<SpeechError> for ProfileSpeechError {
    fn from(e: SpeechError) -> Self {
        Self::Speech(e)
    }
}

impl ProfileSpeechError {
    /// A copy of this error, for the studio, which reports one provider's
    /// failure against every voice on it.
    pub fn duplicate(&self) -> Self {
        match self {
            Self::Api(e) => Self::Api(ApiError::new(e.status, e.error.clone())),
            Self::Speech(e) => Self::Speech(e.clone()),
            Self::Internal(cause) => Self::Internal(cause.clone()),
        }
    }

    /// The message alone, for a studio failure listed beside the takes.
    pub fn message(&self) -> String {
        match self {
            Self::Api(e) => e.error.clone(),
            Self::Speech(e) => e.to_string(),
            Self::Internal(cause) => cause.clone(),
        }
    }
}

/// Speaks `text` in a saved voice. The clip is read while the provider
/// resolves; a path-mode voice on loopback then leaves it unused.
pub async fn speak_with_profile(
    state: &AppState,
    profile: &VoiceProfile,
    text: &str,
) -> Result<SpeechAudio, ProfileSpeechError> {
    let clip = async {
        match profile.has_clip {
            true => Some(read_clip_file(&state.settings, profile).await),
            false => None,
        }
    };
    let (speech, clip) = tokio::join!(resolve_speech(state, &profile.provider), clip);
    let speech = speech?;
    let ref_audio = ref_audio_value(&state.settings, profile, speech.loopback, clip).await?;
    synthesize_as(&speech.client, profile, text, ref_audio).await
}

/// [`speak_with_profile`] with a provider already resolved, for the studio,
/// which resolves each provider once per batch.
pub async fn speak_with_resolved(
    settings: &SettingsStore,
    speech: &ResolvedSpeech,
    profile: &VoiceProfile,
    text: &str,
) -> Result<SpeechAudio, ProfileSpeechError> {
    let ref_audio = ref_audio_for(settings, profile, speech.loopback).await?;
    synthesize_as(&speech.client, profile, text, ref_audio).await
}

async fn synthesize_as(
    client: &SpeechClient,
    profile: &VoiceProfile,
    text: &str,
    ref_audio: Option<String>,
) -> Result<SpeechAudio, ProfileSpeechError> {
    Ok(client
        .synthesize(SynthesizeInput {
            text,
            model: &profile.model,
            voice: Some(profile.voice.as_str()).filter(|v| !v.is_empty()),
            ref_audio: ref_audio.as_deref(),
            extras: Some(&profile.extras),
        })
        .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_ids_are_lowercase_uuids() {
        assert!(is_profile_id("0b5f3c8e-1d2a-4c3b-9e8f-7a6b5c4d3e2f"));
        assert!(!is_profile_id("0B5F3C8E-1D2A-4C3B-9E8F-7A6B5C4D3E2F"));
        assert!(!is_profile_id("constructor"));
        assert!(!is_profile_id("../0b5f3c8e-1d2a-4c3b-9e8f-7a6b5c4d3e2"));
    }
}
