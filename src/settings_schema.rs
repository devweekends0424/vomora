//! Persisted settings sub-schemas whose serde representation is part of the
//! user's existing `settings.json` format.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{OpenAiTtsMode, ShowPresetHotkey, StudioBackground, TtsBackend};

pub(crate) const MAX_MODEL_FIRST_PERSON_PROFILES: usize = 16;
pub(crate) const DEFAULT_WHISPER_INITIAL_PROMPT: &str = "AI VTuber、Bevy、VRM、VRM 1.0、VRMA、MToon、Spring Bone、TTS、LLM、MLX、Candle、Ollama、VOICEVOX、音声認識、口パク、係数";
pub(crate) const PREVIOUS_DEFAULT_WHISPER_INITIAL_PROMPT: &str = "AI VTuber、Bevy、VRM、VRM 1.0、VRMA、MToon、Spring Bone、TTS、LLM、MLX、Candle、Ollama、VOICEVOX、音声認識";
pub(crate) const LEGACY_DEFAULT_WHISPER_INITIAL_PROMPT: &str = "AI VTuber、Bevy、VRM、VRM 1.0、VRMA、MToon、Spring Bone、TTS、LLM、MLX、Candle、Ollama、VOICEVOX";
pub(crate) const MAX_WHISPER_INITIAL_PROMPT_CHARS: usize = 160;

/// Non-secret speech configuration captured by a show preset. API keys remain
/// in their existing global/environment settings and are not part of this schema.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub(super) struct ShowPresetTts {
    pub(super) backend: TtsBackend,
    pub(super) macos_voice: String,
    pub(super) macos_voice_pitch: u32,
    pub(super) macos_speaking_rate_wpm: u32,
    pub(super) voicevox_speaker: u32,
    pub(super) voicevox_pitch_hz: u32,
    pub(super) voicevox_pitch_scale: f32,
    pub(super) voicevox_speed_scale: f32,
    pub(super) mlx_audio_model: String,
    pub(super) mlx_audio_voice: String,
    pub(super) mlx_audio_lang_code: String,
    pub(super) mlx_audio_speed: f32,
    pub(super) mlx_audio_instruct: String,
    pub(super) irodori_tts_url: String,
    pub(super) irodori_tts_model: String,
    pub(super) irodori_tts_voice: String,
    pub(super) irodori_tts_caption: String,
    pub(super) irodori_tts_speed: f32,
    pub(super) openai_tts_model: String,
    #[serde(default)]
    pub(super) openai_tts_mode: OpenAiTtsMode,
    pub(super) openai_tts_voice: String,
    pub(super) openai_tts_instructions: String,
    pub(super) openai_tts_speed: f32,
    #[serde(default)]
    pub(super) openai_realtime_speed: Option<f32>,
    pub(super) sample_rate_hz: u32,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
pub(super) struct ShowPresetMetadata {
    pub(super) note: String,
    pub(super) tags: Vec<String>,
    pub(super) favorite: bool,
    pub(super) copied_from: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) imported_bgm_requested: bool,
    pub(super) origin: ShowPresetOrigin,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ShowPresetOrigin {
    #[default]
    Unlabeled,
    Custom,
    Starter(super::starter_presets::StarterId),
    Copy,
    Imported,
}

/// Saved show-scene data. Runtime application and UI behavior remain in the
/// parent module; this type preserves the existing settings serde schema.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub(super) struct ShowPreset {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) metadata: ShowPresetMetadata,
    pub(super) hotkey_slot: Option<ShowPresetHotkey>,
    pub(super) vrm_path: PathBuf,
    pub(super) persona_profile_id: String,
    /// Absent in legacy presets; applying those leaves the selected TTS config unchanged.
    pub(super) tts: Option<ShowPresetTts>,
    pub(super) studio_background: StudioBackground,
    pub(super) background_image_path: Option<String>,
    pub(super) bgm_path: Option<PathBuf>,
    pub(super) bgm_volume: f32,
    pub(super) bgm_loop: bool,
    pub(super) camera_distance: f32,
    pub(super) camera_target_height: f32,
    pub(super) camera_orbit_yaw_radians: Option<f32>,
    pub(super) camera_orbit_pitch_radians: Option<f32>,
    pub(super) first_person_enabled: bool,
    pub(super) first_person_pitch_degrees: f32,
    pub(super) first_person_forward_offset_metres: f32,
    pub(super) first_person_vertical_offset_metres: f32,
    pub(super) first_person_fov_degrees: f32,
    pub(super) motion_amplitude_percent: u32,
    pub(super) input_reactive_motion_percent: u32,
    pub(super) input_keyboard_motion_enabled: bool,
    pub(super) input_mouse_motion_enabled: bool,
    pub(super) spring_bone_vibration_percent: u32,
    pub(super) spring_wind_enabled: bool,
    pub(super) spring_wind_strength_mps2: f32,
    pub(super) spring_wind_yaw_degrees: f32,
    pub(super) idle_blink_enabled: bool,
    pub(super) idle_blink_interval_seconds: f32,
    pub(super) idle_blink_strength: f32,
    pub(super) idle_gaze_strength: f32,
    pub(super) idle_gaze_frequency_hz: f32,
    pub(super) idle_breathing_enabled: bool,
    pub(super) idle_breathing_strength: f32,
    pub(super) idle_breathing_frequency_hz: f32,
    pub(super) idle_weight_shift_strength: f32,
    pub(super) idle_weight_shift_frequency_hz: f32,
    pub(super) idle_shoulder_sway_strength: f32,
    pub(super) idle_shoulder_sway_frequency_hz: f32,
    pub(super) idle_arm_relaxation_strength: f32,
    pub(super) idle_heartbeat_enabled: bool,
    pub(super) idle_heartbeat_strength: f32,
    pub(super) idle_heartbeat_bpm: f32,
    pub(super) lip_sync_gain: f32,
    pub(super) lip_sync_floor: f32,
    pub(super) lip_sync_max_opening: f32,
    pub(super) lip_sync_response_hz: f32,
    pub(super) speech_start_nod_only: bool,
    pub(super) speaking_motion_strength: f32,
    pub(super) speaking_motion_frequency_hz: f32,
    pub(super) speaking_motion_amplitude_metres: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PersonaVoiceOrigin {
    SharedSnapshot,
    Explicit,
    Copied,
    ImportedDefault,
    #[serde(other)]
    Unknown,
}

/// Persisted character profile. Prompt bounds and card import/export validation
/// remain in the parent module so this type move does not alter those policies.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct PersonaProfile {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) call_name: String,
    pub(super) positive_prompt: String,
    pub(super) negative_prompt: String,
    /// None is a legacy setting. Resolve it once, before the user edits the prompt.
    #[serde(default)]
    pub(super) restrict_self_introduction: Option<bool>,
    /// Ferra-VRM character-card fields retained for interoperable export.
    #[serde(default)]
    pub(super) ferra_card: Option<FerraCharacterCard>,
    /// Missing in old settings; migration snapshots the current shared TTS configuration.
    pub(super) tts: Option<ShowPresetTts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) voice_origin: Option<PersonaVoiceOrigin>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct FerraCharacterCard {
    pub(super) persona: String,
    pub(super) speaking_style: String,
    pub(super) scenario: String,
    pub(super) greeting: String,
    pub(super) examples: String,
}

const PREVIOUS_DEFAULT_SYSTEM_PROMPT: &str =
    "あなたは配信者として自然に会話するAI VTuberです。返答は簡潔な日本語にしてください。";

/// Upgrade only the exact built-in prompt from older settings. Customized text
/// is retained and the returned value is still saved only by the normal save path.
pub(crate) fn migrate_system_prompt(prompt: &mut String, current_default: &str) {
    if prompt == PREVIOUS_DEFAULT_SYSTEM_PROMPT {
        *prompt = current_default.to_owned();
    }
}

pub(crate) fn normalize_whisper_initial_prompt(prompt: &str) -> String {
    prompt
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_WHISPER_INITIAL_PROMPT_CHARS)
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(crate) fn migrate_whisper_initial_prompt(prompt: &mut String) {
    // Do not use the truncated speech-input representation to decide
    // whether a saved phrase was customized.
    if prompt == PREVIOUS_DEFAULT_WHISPER_INITIAL_PROMPT
        || prompt == LEGACY_DEFAULT_WHISPER_INITIAL_PROMPT
    {
        *prompt = DEFAULT_WHISPER_INITIAL_PROMPT.to_owned();
    }
}

/// Per-VRM first-person camera framing stored inside `AppSettings`.
///
/// Keep `#[serde(default)]` and these values aligned with the legacy inline
/// definition so settings written by earlier builds continue to load.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub(crate) struct ModelFirstPersonFraming {
    pub(super) vrm_path: PathBuf,
    pub(super) pitch_degrees: f32,
    pub(super) forward_offset_metres: f32,
    pub(super) vertical_offset_metres: f32,
    pub(super) fov_degrees: f32,
}

impl Default for ModelFirstPersonFraming {
    fn default() -> Self {
        Self {
            vrm_path: PathBuf::new(),
            pitch_degrees: 22.0,
            forward_offset_metres: 0.0,
            vertical_offset_metres: 0.0,
            fov_degrees: 70.0,
        }
    }
}

pub(crate) fn safe_first_person_values(pitch: f32, forward: f32, vertical: f32, fov: f32) -> [f32; 4] {
    let defaults = ModelFirstPersonFraming::default();
    [
        super::finite_clamp(pitch, 0.0, 85.0, defaults.pitch_degrees),
        super::finite_clamp(forward, 0.0, 0.25, defaults.forward_offset_metres),
        super::finite_clamp(vertical, -0.20, 0.15, defaults.vertical_offset_metres),
        super::finite_clamp(fov, 40.0, 100.0, defaults.fov_degrees),
    ]
}

/// Normalize persisted per-model camera framings with the legacy policy:
/// discard empty paths, clamp non-finite/out-of-range values, keep the newest
/// duplicate path, and retain only the newest bounded set.
pub(crate) fn normalize_first_person_profiles(
    profiles: Vec<ModelFirstPersonFraming>,
) -> Vec<ModelFirstPersonFraming> {
    let mut normalized = Vec::new();
    for mut profile in profiles {
        if profile.vrm_path.as_os_str().is_empty() {
            continue;
        }
        [
            profile.pitch_degrees, profile.forward_offset_metres,
            profile.vertical_offset_metres, profile.fov_degrees,
        ] = safe_first_person_values(profile.pitch_degrees, profile.forward_offset_metres,
                                     profile.vertical_offset_metres, profile.fov_degrees);
        if let Some(previous) = normalized
            .iter()
            .position(|entry: &ModelFirstPersonFraming| entry.vrm_path == profile.vrm_path)
        {
            normalized.remove(previous);
        }
        normalized.push(profile);
    }
    if normalized.len() > MAX_MODEL_FIRST_PERSON_PROFILES {
        normalized.drain(..normalized.len() - MAX_MODEL_FIRST_PERSON_PROFILES);
    }
    normalized
}
