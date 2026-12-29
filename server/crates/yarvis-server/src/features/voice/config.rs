//! The speech settings every surface shares, kept as one object under
//! `voiceConfig` in `settings.json`. They live there rather than in the
//! frontend because the Telegram bot runs in the server and needs the same
//! settings.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::speech::SynthesisExtras;
use crate::settings::{SectionError, SectionUpdate, SettingsStore};

const SETTINGS_KEY: &str = "voiceConfig";

/// Continuous mode replaced `handsFree`. Its value isn't carried over:
/// continuous mode listens while the reply plays too, which is more than
/// anyone who turned hands-free on agreed to.
const RETIRED_KEYS: [&str; 1] = ["handsFree"];

/// The stored settings merged onto the defaults. Blank providers mean "not
/// set up", which the UI reports rather than failing a request over.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VoiceConfig {
    pub stt_provider: String,
    pub stt_model: String,
    pub stt_language: String,
    pub tts_provider: String,
    pub tts_model: String,
    pub tts_voice: String,
    pub tts_ref_audio: String,
    pub tts_extras: SynthesisExtras,
    pub speak_replies: bool,
    /// Keep the microphone open and send each turn when the turn detector
    /// judges it finished.
    pub continuous: bool,
    /// End a push-to-talk recording when the turn detector judges the turn
    /// finished. Continuous mode takes precedence.
    pub auto_stop: bool,
    /// A saved voice replies are spoken in. Blank uses the `tts*` fields, so
    /// a setup from before saved voices keeps working.
    pub active_voice_id: String,
    /// Chat model the Voice Studio translates with. Blank until the user picks one.
    pub translation_provider: String,
    pub translation_model: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            stt_provider: String::new(),
            stt_model: String::new(),
            stt_language: String::new(),
            tts_provider: String::new(),
            tts_model: String::new(),
            tts_voice: String::new(),
            tts_ref_audio: String::new(),
            tts_extras: Map::new(),
            speak_replies: true,
            continuous: false,
            auto_stop: false,
            active_voice_id: String::new(),
            translation_provider: String::new(),
            translation_model: String::new(),
            extra: Map::new(),
        }
    }
}

impl VoiceConfig {
    fn without_retired_keys(mut self) -> Self {
        for key in RETIRED_KEYS {
            self.extra.remove(key);
        }
        self
    }

    /// Whether this config turns on speech that `before` didn't use: spoken
    /// replies, continuous mode, auto-stop, or a different backend. The settings page
    /// saves a provider before its model, so a backend counts once it has both.
    pub fn turns_voice_on(&self, before: &Self) -> bool {
        let picked = |now: [&str; 2], then: [&str; 2]| now != then && !now.contains(&"");
        (self.speak_replies && !before.speak_replies)
            || (self.continuous && !before.continuous)
            || (self.auto_stop && !before.auto_stop)
            || picked(
                [&self.stt_provider, &self.stt_model],
                [&before.stt_provider, &before.stt_model],
            )
            || picked(
                [&self.tts_provider, &self.tts_model],
                [&before.tts_provider, &before.tts_model],
            )
            || (!self.active_voice_id.is_empty() && self.active_voice_id != before.active_voice_id)
    }
}

/// A partial update: each field the request sent. Blank is meaningful (it
/// clears a selection), so absent and empty differ.
#[derive(Debug, Clone, Default)]
pub struct VoiceConfigPatch {
    pub stt_provider: Option<String>,
    pub stt_model: Option<String>,
    pub stt_language: Option<String>,
    pub tts_provider: Option<String>,
    pub tts_model: Option<String>,
    pub tts_voice: Option<String>,
    pub tts_ref_audio: Option<String>,
    pub tts_extras: Option<SynthesisExtras>,
    pub speak_replies: Option<bool>,
    pub continuous: Option<bool>,
    pub auto_stop: Option<bool>,
    pub active_voice_id: Option<String>,
    pub translation_provider: Option<String>,
    pub translation_model: Option<String>,
}

impl VoiceConfigPatch {
    fn apply(self, config: &mut VoiceConfig) {
        fn set<T>(slot: &mut T, value: Option<T>) {
            if let Some(value) = value {
                *slot = value;
            }
        }
        set(&mut config.stt_provider, self.stt_provider);
        set(&mut config.stt_model, self.stt_model);
        set(&mut config.stt_language, self.stt_language);
        set(&mut config.tts_provider, self.tts_provider);
        set(&mut config.tts_model, self.tts_model);
        set(&mut config.tts_voice, self.tts_voice);
        set(&mut config.tts_ref_audio, self.tts_ref_audio);
        set(&mut config.tts_extras, self.tts_extras);
        set(&mut config.speak_replies, self.speak_replies);
        set(&mut config.continuous, self.continuous);
        set(&mut config.auto_stop, self.auto_stop);
        set(&mut config.active_voice_id, self.active_voice_id);
        set(&mut config.translation_provider, self.translation_provider);
        set(&mut config.translation_model, self.translation_model);
    }
}

/// The stored settings merged onto the defaults, or the defaults when none
/// have been saved. A section that doesn't fit is an error, never read as
/// the defaults, so the next save can't replace it.
pub async fn get_voice_config(settings: &SettingsStore) -> Result<VoiceConfig, SectionError> {
    Ok(settings
        .read_section_async::<VoiceConfig>(SETTINGS_KEY)
        .await?
        .unwrap_or_default()
        .without_retired_keys())
}

/// Merges `patch` onto the stored config (or the defaults) and writes the
/// whole result back.
pub async fn save_voice_config(
    settings: &SettingsStore,
    patch: VoiceConfigPatch,
) -> Result<VoiceConfig, SectionError> {
    settings
        .with_section_async(SETTINGS_KEY, move |current: Option<VoiceConfig>| {
            let mut next = current.unwrap_or_default().without_retired_keys();
            patch.apply(&mut next);
            (SectionUpdate::Save(next.clone()), next)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voice(change: impl FnOnce(&mut VoiceConfig)) -> VoiceConfig {
        let mut config = VoiceConfig {
            speak_replies: false,
            stt_provider: "custom:a".into(),
            stt_model: "listen".into(),
            ..Default::default()
        };
        change(&mut config);
        config
    }

    #[test]
    fn turning_speech_on_or_picking_a_backend_turns_voice_on() {
        let before = voice(|_| {});
        assert!(voice(|c| c.speak_replies = true).turns_voice_on(&before));
        assert!(voice(|c| c.continuous = true).turns_voice_on(&before));
        assert!(voice(|c| c.auto_stop = true).turns_voice_on(&before));
        assert!(voice(|c| c.stt_provider = "custom:b".into()).turns_voice_on(&before));
        assert!(voice(|c| c.stt_model = "other".into()).turns_voice_on(&before));
        assert!(voice(|c| c.active_voice_id = "v".into()).turns_voice_on(&before));
        let speaks = voice(|c| {
            c.tts_provider = "custom:a".into();
            c.tts_model = "speak".into();
        });
        assert!(speaks.turns_voice_on(&before));
    }

    #[test]
    fn other_saves_dont_turn_voice_on() {
        let before = voice(|c| c.active_voice_id = "v".into());
        assert!(!before.turns_voice_on(&before));
        assert!(!voice(|_| {}).turns_voice_on(&before));
        assert!(!voice(|c| c.stt_provider.clear()).turns_voice_on(&before));
        assert!(!voice(|c| c.stt_language = "en".into()).turns_voice_on(&before));
        let no_model_yet = voice(|c| c.tts_provider = "custom:a".into());
        assert!(!no_model_yet.turns_voice_on(&before));
    }
}
