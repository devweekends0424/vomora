//! Local VRMs and an explicitly saved cast setup.
use super::{
    AppSettings, AvatarCamera, AvatarMainCamera, AvatarState, AvatarViewMode, ChatState,
    PendingShowPresetApply, UiLanguage, VrmAssetRoot, dialogue, egui, speech_playback_active,
    is_generic_mouth_open_expression, mouth_vowel_index, shape_lip_sync_level, vrm_load_rejection,
};
use super::stage_framing::{BodyTurn, CastArrangement, CastLayout, CastPerformance, cast_performance, reorder_member};
use bevy::{
    asset::{LoadState, RecursiveDependencyLoadState},
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on, poll_once},
};
use bevy_vrm1::prelude::{LeftFootBoneEntity, RightFootBoneEntity, LeftToesBoneEntity, RightToesBoneEntity, RestGlobalTransform, RestWorldTransform, ExpressionEntityMap, ProceduralBlinkWeight, HeadBoneEntity, Initialized, PartnerSpeechWeight, Vrm, VrmAsset, VrmHandle};
use bevy::window::PrimaryWindow;
use bevy_egui::EguiContexts;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const CAST_SET_VERSION: u32 = 1;
const PRESET_BOOK_FORMAT: u32 = 2;
const LEGACY_PRESET_NAME: &str = "Last cast setup";
const MAX_PRESET_NAME_CHARS: usize = 40;
const MAX_PRESET_MEMO_CHARS: usize = 100;
const CAST_SET_MAX_BYTES: u64 = 1_048_576;
const LOAD_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Component)]
pub(super) struct Partner;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CameraShot {
    #[default]
    Manual,
    Wide,
    Overhead,
    OutlineOnly,
    Selected,
    SelectedLeft,
    SelectedRight,
    Follow,
    FollowInstant,
    FollowShoulderLeft,
    FollowShoulderRight,
}

impl CameraShot {
    fn label(self, language: UiLanguage) -> &'static str {
        let tr = |ja, en| language.text(ja, en);
        match self {
            CameraShot::Manual => tr("手動", "Manual"),
            CameraShot::Wide => tr("全員", "Wide"),
            CameraShot::Overhead => tr("真上から", "Overhead"),
            CameraShot::OutlineOnly => tr("輪郭のみ", "Outline only"),
            CameraShot::Selected => tr("選んだ人", "Selected"),
            CameraShot::SelectedLeft => tr("斜め左", "Left diagonal"),
            CameraShot::SelectedRight => tr("斜め右", "Right diagonal"),
            CameraShot::Follow => tr("話者を追う", "Follow speaker"),
            CameraShot::FollowInstant => tr("瞬時切替", "Instant follow"),
            CameraShot::FollowShoulderLeft => tr("左肩越し", "Follow over left shoulder"),
            CameraShot::FollowShoulderRight => tr("右肩越し", "Follow over right shoulder"),
        }
    }

    fn close_selection(self) -> bool {
        matches!(self, Self::Selected | Self::SelectedLeft | Self::SelectedRight)
    }

    pub(super) fn follows_speaker(self) -> bool {
        matches!(self, Self::Follow | Self::FollowInstant | Self::FollowShoulderLeft | Self::FollowShoulderRight)
    }
}

struct CastImportReview {
    path: PathBuf,
    result: Result<super::vrm_metadata::ImportReview, String>,
}

fn approved_import_paths(rows: Vec<CastImportReview>) -> impl Iterator<Item = PathBuf> {
    rows.into_iter().filter(|row| row.result.as_ref().is_ok_and(super::vrm_metadata::ImportReview::can_load))
        .map(|row| row.path)
}

enum Request {
    New(PathBuf),
    Restore(SavedMember),
    Retry(RetryGuest),
}

#[derive(Clone)]
struct RetryGuest {
    member: SavedMember,
    insert_at_front: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SavedMember {
    path: PathBuf,
    slot: usize,
    display_name: String,
    voice: dialogue::ActorVoice,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct SavedOrbit {
    distance: f32,
    target_height: f32,
    yaw: f32,
    pitch: f32,
}

impl From<&AvatarCamera> for SavedOrbit {
    fn from(camera: &AvatarCamera) -> Self {
        Self {
            distance: camera.distance,
            target_height: camera.target_height,
            yaw: camera.orbit_yaw_radians,
            pitch: camera.orbit_pitch_radians,
        }
    }
}

impl SavedOrbit {
    fn apply(self, camera: &mut AvatarCamera) {
        camera.distance = super::finite_clamp(
            self.distance, super::MIN_CAMERA_DISTANCE, super::MAX_CAMERA_DISTANCE, camera.distance,
        );
        camera.target_height = super::finite_clamp(self.target_height, 0.5, 1.5, camera.target_height);
        if self.yaw.is_finite() {
            camera.orbit_yaw_radians = self.yaw.rem_euclid(std::f32::consts::TAU);
        }
        if self.pitch.is_finite() {
            camera.orbit_pitch_radians = self.pitch.clamp(
                -super::CAMERA_MAX_PITCH_RADIANS, super::CAMERA_MAX_PITCH_RADIANS,
            );
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct CastSet {
    version: u32,
    lead_path: PathBuf,
    lead_name: String,
    dialogue_voices: [dialogue::Voice; 2],
    camera: CameraShot,
    #[serde(default)]
    orbit: Option<SavedOrbit>,
    #[serde(default)]
    layout: CastLayout,
    selected_slot: usize,
    role_b_slot: Option<usize>,
    members: Vec<SavedMember>,
}

impl CastSet {
    fn overwrite_fields(&self, language: UiLanguage) -> [String; 4] {
        let names = std::iter::once(0).chain(self.members.iter().map(|m| m.slot))
            .map(|slot| role_label(self, slot)).collect::<Vec<_>>().join(", ");
        let voices = self.dialogue_voices.iter().map(dialogue::Voice::cast_engine_label)
            .chain(self.members.iter().map(|m| m.voice.cast_engine_label()))
            .collect::<Vec<_>>().join(", ");
        let shot = self.camera.label(language);
        [names, (self.members.len() + 1).to_string(), voices, shot.into()]
    }

    fn differs_from_saved(&self, saved: &Self) -> bool {
        let orbit_changed = saved.orbit.is_some_and(|old| self.orbit.is_none_or(|new| {
            let mut normalized = AvatarCamera::default();
            old.apply(&mut normalized);
            let old = SavedOrbit::from(&normalized);
            (old.distance - new.distance).abs() > 1e-4
                || (old.target_height - new.target_height).abs() > 1e-4
                || (old.yaw - new.yaw).abs() > 1e-4
                || (old.pitch - new.pitch).abs() > 1e-4
        }));
        let saved_b = saved.role_b_slot.or_else(|| saved.members.first().map(|m| m.slot));
        self.lead_path != saved.lead_path
            || self.lead_name != saved.lead_name
            || self.dialogue_voices != saved.dialogue_voices
            || self.camera != saved.camera
            || (matches!(self.camera, CameraShot::Selected | CameraShot::SelectedLeft | CameraShot::SelectedRight)
                && self.selected_slot != saved.selected_slot)
            || (self.layout.spacing - saved.layout.spacing).abs() > 1e-4
            || self.layout.mirrored != saved.layout.mirrored
            || self.layout.arrangement != saved.layout.arrangement
            || self.layout.arc_degrees != saved.layout.arc_degrees
            || self.layout.margins != saved.layout.margins
            || self.role_b_slot != saved_b
            || self.members != saved.members
            || orbit_changed
    }
}

#[derive(Clone, Copy)]
enum SaveStatus {
    Saved,
    Unreadable,
    SaveFailed,
    WriteDisabled,
    NameRequired,
    NameExists,
    LoadingPreset,
    CancelledPreset,
    AppearanceLoading,
    AppearanceApplied,
    Applied,
    MissingAsset,
    LoadFailed,
    RelinkLoading,
    RelinkFailed,
    Recovered,
    RecoveryFailed,
    TemplateLoaded,
    TemplateExported,
    TemplateFileFailed,
}

fn cast_set_path() -> Option<PathBuf> {
    super::config_path().map(|p| p.with_file_name("cast-set.json"))
}

fn read_cast_bytes(path: &Path) -> Result<Option<Vec<u8>>, ()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        _ => return Err(()),
    }
    let mut file = std::fs::File::open(path).map_err(|_| ())?;
    let mut bytes = Vec::new();
    file.by_ref().take(CAST_SET_MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|_| ())?;
    if bytes.len() as u64 > CAST_SET_MAX_BYTES { return Err(()); }
    Ok(Some(bytes))
}

#[cfg(test)]
fn load_set(path: &Path) -> Result<Option<CastSet>, ()> {
    read_cast_bytes(path)?.map(|bytes| decode_set(&bytes)).transpose()
}

#[cfg(test)]
fn decode_set(bytes: &[u8]) -> Result<CastSet, ()> {
    if bytes.len() as u64 > CAST_SET_MAX_BYTES { return Err(()); }
    validate_set(serde_json::from_slice(bytes).map_err(|_| ())?)
}

#[cfg(test)]
fn save_set_to(path: &Path, set: &CastSet) -> Result<(), SaveStatus> {
    // Refuse to overwrite damaged, unrecognised or future-version settings.
    load_set(path).map_err(|_| SaveStatus::Unreadable)?;
    let bytes = serde_json::to_vec_pretty(set).map_err(|_| SaveStatus::SaveFailed)?;
    decode_set(&bytes).map_err(|_| SaveStatus::SaveFailed)?;
    super::write_settings_atomically(path, &bytes).map_err(|_| SaveStatus::SaveFailed)
}

fn validate_set(mut set: CastSet) -> Result<CastSet, ()> {
    let mut seen = HashSet::new();
    if set.version != CAST_SET_VERSION
        || !set.lead_path.is_absolute()
        || vrm_load_rejection(&set.lead_path, false).is_some()
        || set.members.iter().any(|m| {
            m.slot < 2 || m.slot == usize::MAX || !seen.insert(m.slot)
                || !m.path.is_absolute() || vrm_load_rejection(&m.path, false).is_some()
        })
    {
        return Err(());
    }
    set.layout.normalize();
    set.lead_name = set.lead_name.chars().take(24).collect();
    for voice in &mut set.dialogue_voices {
        voice.normalize_saved();
    }
    for member in &mut set.members {
        member.display_name = member.display_name.chars().take(24).collect();
        member.voice.normalize_saved();
    }
    if !seen.contains(&set.selected_slot) {
        set.selected_slot = 0;
    }
    set.role_b_slot = set.role_b_slot.filter(|slot| seen.contains(slot));
    Ok(set)
}

#[derive(Clone, Serialize, Deserialize)]
struct NamedPreset {
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    memo: String,
    setup: CastSet,
}

#[derive(Clone, Serialize, Deserialize)]
struct PresetBook {
    format: u32,
    #[serde(default = "restore_enabled")]
    restore_on_start: bool,
    active: Option<String>,
    presets: Vec<NamedPreset>,
}

fn restore_enabled() -> bool { true }

impl Default for PresetBook {
    fn default() -> Self {
        Self { format: PRESET_BOOK_FORMAT, restore_on_start: true, active: None, presets: Vec::new() }
    }
}

fn valid_preset_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.chars().count() <= MAX_PRESET_NAME_CHARS
        && !name.chars().any(char::is_control)
}

fn keyboard_preset_index(
    selected: Option<usize>, count: usize, descending: bool,
) -> Option<usize> {
    if count == 0 { return None; }
    let selected = selected.filter(|&index| index < count);
    Some(match (selected, descending) {
        (None, true) => count - 1,
        (None, false) => 0,
        (Some(index), true) => index.saturating_sub(1),
        (Some(index), false) => index.saturating_add(1).min(count - 1),
    })
}

fn valid_memo(memo: &str) -> bool {
    memo.chars().count() <= MAX_PRESET_MEMO_CHARS && !memo.chars().any(char::is_control)
}

impl NamedPreset {
    fn matches_search(&self, query: &str) -> bool {
        query.is_empty() || self.name.to_lowercase().contains(query) || self.memo.to_lowercase().contains(query)
    }
}

impl PresetBook {
    fn decode(bytes: &[u8]) -> Result<Self, ()> {
        if bytes.len() as u64 > CAST_SET_MAX_BYTES { return Err(()); }
        let document: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| ())?;
        if document.get("format").is_none() {
            let setup = validate_set(serde_json::from_value(document).map_err(|_| ())?)?;
            return Ok(Self {
                format: PRESET_BOOK_FORMAT,
                restore_on_start: true,
                active: Some(LEGACY_PRESET_NAME.into()),
                presets: vec![NamedPreset { name: LEGACY_PRESET_NAME.into(), memo: String::new(), setup }],
            });
        }
        let mut book: Self = serde_json::from_value(document).map_err(|_| ())?;
        if book.format != PRESET_BOOK_FORMAT { return Err(()); }
        let mut names = HashSet::new();
        for preset in &mut book.presets {
            if !valid_preset_name(&preset.name) || !valid_memo(&preset.memo) || !names.insert(preset.name.to_lowercase()) {
                return Err(());
            }
            preset.setup = validate_set(preset.setup.clone())?;
        }
        if book.active.as_deref().is_some_and(|name| book.find(name).is_none()) {
            return Err(());
        }
        Ok(book)
    }

    fn read(path: &Path) -> Result<Self, ()> {
        read_cast_bytes(path)?.map_or_else(|| Ok(Self::default()), |bytes| Self::decode(&bytes))
    }

    fn find(&self, name: &str) -> Option<&NamedPreset> {
        self.presets.iter().find(|preset| preset.name == name)
    }

    fn store(&mut self, name: &str, setup: CastSet, replace: bool) -> Result<(), SaveStatus> {
        if !valid_preset_name(name) { return Err(SaveStatus::NameRequired); }
        let setup = validate_set(setup).map_err(|_| SaveStatus::SaveFailed)?;
        if let Some(preset) = self.presets.iter_mut().find(|p| p.name.to_lowercase() == name.to_lowercase()) {
            if !replace || preset.name != name { return Err(SaveStatus::NameExists); }
            preset.setup = setup;
        } else if replace {
            return Err(SaveStatus::SaveFailed);
        } else {
            self.presets.push(NamedPreset { name: name.into(), memo: String::new(), setup });
        }
        self.active = Some(name.into());
        Ok(())
    }

    fn check_new_name(&self, name: &str, except: Option<&str>) -> Result<(), SaveStatus> {
        if !valid_preset_name(name) { return Err(SaveStatus::NameRequired); }
        if self.presets.iter().any(|p| Some(p.name.as_str()) != except && p.name.to_lowercase() == name.to_lowercase()) {
            return Err(SaveStatus::NameExists);
        }
        Ok(())
    }

    fn duplicate(&mut self, original: &str, name: &str) -> Result<(), SaveStatus> {
        self.check_new_name(name, None)?;
        let mut preset = self.find(original).ok_or(SaveStatus::SaveFailed)?.clone();
        preset.name = name.into();
        self.presets.push(preset);
        Ok(())
    }

    fn rename(&mut self, original: &str, name: &str) -> Result<(), SaveStatus> {
        self.check_new_name(name, Some(original))?;
        let preset = self.presets.iter_mut().find(|p| p.name == original).ok_or(SaveStatus::SaveFailed)?;
        preset.name = name.into();
        if self.active.as_deref() == Some(original) { self.active = Some(name.into()); }
        Ok(())
    }

    fn remove(&mut self, name: &str) -> Result<RemovedPreset, SaveStatus> {
        let index = self.presets.iter().position(|p| p.name == name).ok_or(SaveStatus::SaveFailed)?;
        let was_active = self.active.as_deref() == Some(name);
        if was_active { self.active = None; }
        Ok(RemovedPreset { preset: self.presets.remove(index), index, was_active })
    }

    fn undo_remove(&mut self, undo: &RemovedPreset) -> Result<(), SaveStatus> {
        self.check_new_name(&undo.preset.name, None)?;
        self.presets.insert(undo.index.min(self.presets.len()), undo.preset.clone());
        // Do not override a preset saved/applied after the deletion.
        if undo.was_active && self.active.is_none() { self.active = Some(undo.preset.name.clone()); }
        Ok(())
    }

    fn relink(&mut self, preset_name: &str, slot: usize, expected: &Path, path: PathBuf) -> Result<(), SaveStatus> {
        let preset = self.presets.iter_mut().find(|p| p.name == preset_name).ok_or(SaveStatus::RelinkFailed)?;
        let target = if slot == 0 { &mut preset.setup.lead_path } else {
            &mut preset.setup.members.iter_mut().find(|m| m.slot == slot).ok_or(SaveStatus::RelinkFailed)?.path
        };
        if target != expected || target.is_file()
            || !path.is_absolute() || !path.is_file() || vrm_load_rejection(&path, false).is_some()
        {
            return Err(SaveStatus::RelinkFailed);
        }
        *target = path;
        Ok(())
    }

    fn set_memo(&mut self, name: &str, memo: &str) -> Result<(), SaveStatus> {
        if !valid_memo(memo) { return Err(SaveStatus::SaveFailed); }
        self.presets.iter_mut().find(|p| p.name == name).ok_or(SaveStatus::SaveFailed)?.memo = memo.into();
        Ok(())
    }

    fn remember(&mut self, name: &str) -> Result<(), SaveStatus> {
        if self.find(name).is_none() { return Err(SaveStatus::SaveFailed); }
        self.active = Some(name.into());
        Ok(())
    }

    fn write(&self, path: &Path) -> Result<(), SaveStatus> {
        let current = read_cast_bytes(path).map_err(|_| SaveStatus::Unreadable)?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|_| SaveStatus::SaveFailed)?;
        Self::decode(&bytes).map_err(|_| SaveStatus::SaveFailed)?;
        if let Some(current) = current {
            Self::decode(&current).map_err(|_| SaveStatus::Unreadable)?;
            let current_document: serde_json::Value =
                serde_json::from_slice(&current).map_err(|_| SaveStatus::Unreadable)?;
            if current_document.get("format").is_none() {
                Self::preserve_legacy_bytes(path, &current)?;
            }
        }
        super::write_settings_atomically(path, &bytes).map_err(|_| SaveStatus::SaveFailed)
    }

    fn preserve_legacy_bytes(path: &Path, bytes: &[u8]) -> Result<(), SaveStatus> {
        let stem = path.file_stem().ok_or(SaveStatus::SaveFailed)?;
        let mut backup_name = stem.to_os_string();
        backup_name.push(".legacy-v1.json");
        let backup = path.with_file_name(backup_name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&backup) {
            Ok(mut file) => {
                use std::io::Write;
                let result = file.write_all(bytes).and_then(|_| file.sync_all());
                drop(file);
                if result.is_err() {
                    let _ = std::fs::remove_file(&backup);
                    return Err(SaveStatus::SaveFailed);
                }
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                // A retry after failure may find its own exact backup. Never
                // replace a different or unreadable file, including a link.
                match read_cast_bytes(&backup) {
                    Ok(Some(existing)) if existing == bytes => Ok(()),
                    _ => Err(SaveStatus::Unreadable),
                }
            }
            Err(_) => Err(SaveStatus::SaveFailed),
        }
    }
}

fn recover_preset_book(path: &Path) -> Result<PresetBook, SaveStatus> {
    use std::io::Write;
    let invalid = read_cast_bytes(path).map_err(|_| SaveStatus::RecoveryFailed)?
        .ok_or(SaveStatus::RecoveryFailed)?;
    if PresetBook::decode(&invalid).is_ok() {
        return Err(SaveStatus::RecoveryFailed);
    }
    // A valid JSON book with an unsupported schema belongs to a different
    // release. Do not treat it as corruption and replace it.
    if let Ok(document) = serde_json::from_slice::<serde_json::Value>(&invalid)
        && document.get("format").is_some_and(|format| format.as_u64() != Some(PRESET_BOOK_FORMAT.into()))
    {
        return Err(SaveStatus::RecoveryFailed);
    }
    let bytes = read_cast_bytes(&path.with_extension("legacy-v1.json")).map_err(|_| SaveStatus::RecoveryFailed)?
        .ok_or(SaveStatus::RecoveryFailed)?;
    let restored = PresetBook::decode(&bytes).map_err(|_| SaveStatus::RecoveryFailed)?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| SaveStatus::RecoveryFailed)?.as_nanos();
    let quarantine = path.with_extension(format!("damaged-{}-{stamp}.json", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&quarantine).map_err(|_| SaveStatus::RecoveryFailed)?;
    if file.write_all(&invalid).and_then(|()| file.sync_all()).is_err() {
        let _ = std::fs::remove_file(&quarantine);
        return Err(SaveStatus::RecoveryFailed);
    }
    // Refuse to replace a book that was fixed/changed during recovery.
    if read_cast_bytes(path).ok().flatten().as_deref() != Some(invalid.as_slice()) {
        return Err(SaveStatus::RecoveryFailed);
    }
    super::write_settings_atomically(path, &bytes).map_err(|_| SaveStatus::RecoveryFailed)?;
    Ok(restored)
}

// Explicit allowlist: shared files have no paths, free text, voices,
// account configuration, or embedded assets. Local voices are chosen anew.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PortableCast {
    version: u32,
    camera: CameraShot,
    #[serde(default)]
    screen_layout: CastLayout,
    selected_slot: usize,
    role_b_slot: Option<usize>,
    partner_slots: Vec<usize>,
}

impl PortableCast {
    fn from_saved(set: &CastSet) -> Self {
        Self {
            version: 1, camera: set.camera, screen_layout: set.layout, selected_slot: set.selected_slot,
            role_b_slot: set.role_b_slot,
            partner_slots: set.members.iter().map(|m| m.slot).collect(),
        }
    }

    fn builtin(role_count: usize) -> Self {
        Self {
            version: 1,
            camera: if role_count == 1 { CameraShot::Manual } else { CameraShot::Wide },
            screen_layout: CastLayout::default(),
            selected_slot: 0,
            role_b_slot: (role_count > 1).then_some(2),
            partner_slots: (2..=role_count).collect(),
        }
    }

    fn validate(&self) -> Result<(), ()> {
        let mut unique = HashSet::new();
        if self.version != 1 || self.partner_slots.len() > 64
            || self.partner_slots.iter().any(|&slot| slot < 2 || slot == usize::MAX || !unique.insert(slot))
            || (self.selected_slot != 0 && !unique.contains(&self.selected_slot))
            || self.role_b_slot.is_some_and(|slot| !unique.contains(&slot))
        {
            return Err(());
        }
        Ok(())
    }

    fn read(path: &Path) -> Result<Self, ()> {
        let bytes = read_cast_bytes(path)?.ok_or(())?;
        let saved: Self = serde_json::from_slice(&bytes).map_err(|_| ())?;
        saved.validate()?;
        Ok(saved)
    }

    fn write_new(&self, path: &Path) -> Result<(), ()> {
        use std::io::Write;
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|_| ())?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path).map_err(|_| ())?;
        if file.write_all(&bytes).and_then(|()| file.sync_all()).is_err() {
            let _ = std::fs::remove_file(path);
            return Err(());
        }
        Ok(())
    }
}

struct PortableDraft {
    layout: PortableCast,
    paths: Vec<Option<PathBuf>>,
}

impl PortableDraft {
    fn from_layout(layout: PortableCast) -> Self {
        Self { paths: vec![None; 1 + layout.partner_slots.len()], layout }
    }

    fn to_local_set(&self, voices: [dialogue::Voice; 2]) -> Option<CastSet> {
        self.layout.validate().ok()?;
        let paths: Vec<_> = self.paths.iter().map(|path| path.as_ref().filter(|path| {
            path.is_absolute() && path.is_file() && vrm_load_rejection(path, false).is_none()
        })).collect::<Option<_>>()?;
        let lead = paths.first()?;
        let members = self.layout.partner_slots.iter().zip(paths.iter().skip(1))
            .map(|(&slot, path)| SavedMember {
                path: (*path).to_path_buf(), slot, display_name: String::new(),
                voice: dialogue::ActorVoice::new(slot),
            }).collect();
        Some(CastSet {
            version: CAST_SET_VERSION, lead_path: (*lead).to_path_buf(),
            lead_name: String::new(), dialogue_voices: voices, camera: self.layout.camera,
            orbit: None, layout: self.layout.screen_layout,
            selected_slot: self.layout.selected_slot, role_b_slot: self.layout.role_b_slot,
            members,
        })
    }
}

// The restart preference identifies a stored configuration, not necessarily
// the stage the operator is editing. This link belongs to this process only.
#[derive(Default)]
struct LivePresetIdentity {
    applied: Option<String>,
    startup: Option<(String, PathBuf)>,
}

impl LivePresetIdentity {
    fn plan_startup(&mut self, book: &PresetBook) -> Option<NamedPreset> {
        self.startup = None;
        let chosen = book.restore_on_start.then(|| book.active.as_deref()).flatten()
            .and_then(|name| book.find(name)).cloned();
        if let Some(preset) = chosen.as_ref().filter(|preset| preset.setup.lead_path.is_file()) {
            self.startup = Some((preset.name.clone(), preset.setup.lead_path.clone()));
        }
        chosen
    }

    fn finish_startup(&mut self, lead: Option<&Path>, finished: bool, failed: bool) {
        if !finished { return; }
        if let Some((name, expected)) = self.startup.take()
            && !failed && lead == Some(expected.as_path())
        {
            self.applied = Some(name);
        }
    }

    fn applied(&mut self, name: &str) {
        self.startup = None;
        self.applied = Some(name.into());
    }

    fn save_target<'a>(&'a self, book: &PresetBook) -> Option<&'a str> {
        self.applied.as_deref().filter(|name| book.find(name).is_some())
    }

    fn rename(&mut self, from: &str, to: &str) {
        if self.applied.as_deref() == Some(from) { self.applied = Some(to.into()); }
        if let Some((name, _)) = &mut self.startup
            && name == from
        {
            *name = to.into();
        }
    }

    fn remove(&mut self, name: &str) {
        if self.applied.as_deref() == Some(name) { self.applied = None; }
        if self.startup.as_ref().is_some_and(|(pending_name, _)| pending_name == name) {
            self.startup = None;
        }
    }
}

struct RemovedPreset {
    preset: NamedPreset,
    index: usize,
    was_active: bool,
}

#[derive(Default)]
enum SwitchPhase {
    #[default]
    Preflight,
    Staging,
}

struct StagedRole {
    slot: usize,
    entity: Entity,
    handle: Handle<VrmAsset>,
}

struct PendingSwitch {
    preset: NamedPreset,
    phase: SwitchPhase,
    since: Instant,
    staged: Vec<StagedRole>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoadProblem { Missing, Invalid, Asset, Dependencies, Timeout }

impl LoadProblem {
    fn label(self, language: UiLanguage) -> &'static str {
        let (ja, en) = match self {
            Self::Missing => ("VRMが見つかりません。", "VRM file is missing."),
            Self::Invalid => ("対応するVRMを選んでください。", "Choose a supported VRM file."),
            Self::Asset => ("VRMの読み込みに失敗しました。", "VRM asset load failed."),
            Self::Dependencies => ("付属素材を読み込めません。", "A dependent asset could not load."),
            Self::Timeout => ("準備の制限時間に達しました。", "Initialization timed out."),
        };
        language.text(ja, en)
    }
}

// The VrmAsset loader reuses the GLTF path for ordinary labeled material loads.
// Keep that path inside the asset root rather than bypassing Bevy's path check.
fn cast_asset_path(asset_root: Option<&Path>, source: &Path) -> Result<String, LoadProblem> {
    super::create_vrm_asset_alias(asset_root.ok_or(LoadProblem::Asset)?, source)
        .map_err(|_| LoadProblem::Asset)
}

fn preflight_cast_assets<'a>(
    asset_root: Option<&Path>,
    paths: impl IntoIterator<Item = (usize, usize, &'a Path)>,
) -> Result<Vec<(usize, usize, String)>, Vec<(usize, LoadProblem)>> {
    let mut aliases = Vec::new();
    let mut failed = Vec::new();
    for (index, slot, path) in paths {
        match cast_asset_path(asset_root, path) {
            Ok(alias) => aliases.push((index, slot, alias)),
            Err(problem) => failed.push((slot, problem)),
        }
    }
    if failed.is_empty() { Ok(aliases) } else { Err(failed) }
}

fn observed_load_problem(asset_failed: bool, dependency_failed: bool, ready: bool, timed_out: bool) -> Option<LoadProblem> {
    if asset_failed { Some(LoadProblem::Asset) }
    else if dependency_failed { Some(LoadProblem::Dependencies) }
    else if timed_out && !ready { Some(LoadProblem::Timeout) }
    else { None }
}

#[derive(Clone)]
struct SwapRole {
    slot: usize,
    original: Entity,
    path: PathBuf,
}

struct AppearanceSwap {
    roles: [SwapRole; 2],
    staged: Vec<StagedRole>,
    since: Instant,
}

#[derive(Debug, PartialEq, Eq)]
enum SwitchReadiness { Waiting, Ready, Failed(Vec<usize>) }

fn switch_readiness(roles: impl Iterator<Item = (usize, bool, bool)>, timed_out: bool) -> SwitchReadiness {
    let mut failed = Vec::new();
    let mut waiting = false;
    for (slot, ready, asset_failed) in roles {
        if asset_failed || (!ready && timed_out) { failed.push(slot); }
        waiting |= !ready;
    }
    if !failed.is_empty() { SwitchReadiness::Failed(failed) }
    else if waiting { SwitchReadiness::Waiting }
    else { SwitchReadiness::Ready }
}

struct RelinkRole {
    preset_name: String,
    slot: usize,
    expected: PathBuf,
    picker: Task<Option<rfd::FileHandle>>,
}

struct PendingRelinkAsset {
    preset_name: String,
    slot: usize,
    expected: PathBuf,
    path: PathBuf,
    handle: Handle<VrmAsset>,
    since: Instant,
}

enum TemplateFileAction {
    Import,
    Export(PortableCast),
    SetRole(usize),
}

struct TemplateFilePicker {
    action: TemplateFileAction,
    task: Task<Option<rfd::FileHandle>>,
}

#[derive(Clone, Copy)]
struct PositionEdit {
    slot: usize,
    entity: Entity,
    offset: Vec3,
}

#[derive(Clone, Copy)]
pub(super) enum SpeechOnStage {
    Silent,
    Lead,
    Guest(Entity),
}

impl SpeechOnStage {
    pub(super) fn observe(chat: &ChatState) -> Self {
        if chat.audio_muted || !speech_playback_active(chat)
            || chat.speech_cancel.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire)) {
            Self::Silent
        } else {
            dialogue::active_actor(chat).map_or(Self::Lead, Self::Guest)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RoleKey { slot: usize, entity: Option<Entity> }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct AuditionRequest { role: RoleKey, visual_entity: Entity }

impl AuditionRequest {
    pub(super) fn slot(self) -> usize { self.role.slot }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryState { Queued, Initializing, Visible, Failed, Away }

impl EntryState {
    fn label(self, language: UiLanguage) -> &'static str {
        match self {
            Self::Queued => language.text("待ち行列", "Queued"),
            Self::Initializing => language.text("読み込み・初期化待ち", "Loading / initializing"),
            Self::Visible => language.text("表示条件を確認", "Visibility prerequisites met"),
            Self::Failed => language.text("読み込み失敗", "Load failed"),
            Self::Away => language.text("一時退場", "Offstage"),
        }
    }
}

struct EntryRows {
    rows: std::collections::BTreeMap<usize, EntryState>,
    unassigned_queued: usize,
}

impl EntryRows {
    fn summary(&self) -> (usize, usize) {
        (self.rows.values().filter(|state| **state == EntryState::Visible).count(),
            self.rows.len() + self.unassigned_queued)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActorTextState { Ready, Speaking, Muted, Away }

impl ActorTextState {
    fn label(self, language: UiLanguage) -> &'static str {
        match self {
            Self::Ready => language.text("待機中", "Ready"),
            Self::Speaking => language.text("発話中", "Speaking"),
            Self::Muted => language.text("ミュート", "Muted"),
            Self::Away => language.text("一時退場", "Offstage"),
        }
    }
}

#[derive(Resource, Default)]
pub(super) struct Stage {
    pub(super) camera_shot: CameraShot,
    pub(super) manual_camera_generation: u64,
    pub(super) camera_preview_generation: u64,
    pub(super) reduce_camera_motion: bool,
    compare_same_light: bool,
    camera_turn_rate: Option<u16>,
    camera_near: Option<f32>,
    camera_far: Option<f32>,
    guides_open: bool,
    show_floor_grid: bool,
    align_guest_floor: bool,
    prevent_floor_sink: bool,
    guest_static_assets: HashMap<PathBuf, Handle<VrmAsset>>,
    show_safe_area: bool,
    pub(super) bust_height: i8,
    pub(super) follow_silence_secs: Option<u8>,
    pub(super) listen_to_speaker: bool,
    pub(super) start_without_saved_avatar: bool,
    pub(super) prefer_vrma_face: bool,
    turn_toward_speaker: bool,
    show_stage_names: bool,
    highlight_speaker: bool,
    contrast_outline: bool,
    position_offsets: HashMap<usize, Vec3>,
    position_edit: Option<PositionEdit>,
    position_editor_focused: bool,
    confirmed_visible: HashSet<Entity>,
    camera_visible_cast: Option<usize>,
    load_relief_opt_in: bool,
    load_relief: super::frame_pacing::LoadRelief,
    last_relief_sample: f64,
    pub(super) layout: CastLayout,
    members: Vec<Member>,
    role_b: Option<Entity>,
    lead_muted: bool,
    legacy_b_muted: bool,
    loading: Option<Pending>,
    picker: Option<Task<Option<Vec<rfd::FileHandle>>>>,
    import_review_task: Option<Task<Vec<CastImportReview>>>,
    import_review_rows: Vec<CastImportReview>,
    requests: VecDeque<Request>,
    desired_b_slot: Option<usize>,
    save_status: Option<SaveStatus>,
    unavailable_lead: bool,
    remove: Option<Entity>,
    cancel_loading: bool,
    cancel_switch: bool,
    add_at_front: bool,
    front_inserted: usize,
    away: HashSet<Entity>,
    voice_copy_source: Option<usize>,
    completed: usize,
    failed: usize,
    legacy_failed: usize,
    pub(super) layout_revision: u64,
    next_slot: usize,
    selected_slot: usize,
    primary_display_name: String,
    restore_guest_title: Option<GuestTitleRequest>,
    title_restore_note: Option<&'static str>,
    preset_book: PresetBook,
    live_preset: LivePresetIdentity,
    preset_selection: Option<String>,
    preset_draft: String,
    preset_filter: String,
    memo_target: Option<String>,
    memo_draft: String,
    pending_delete: Option<String>,
    deleted_preset: Option<RemovedPreset>,
    pending_switch: Option<PendingSwitch>,
    appearance_swap: Option<AppearanceSwap>,
    swap_target: Option<usize>,
    load_problems: Vec<(usize, LoadProblem)>,
    retry_guests: BTreeMap<usize, RetryGuest>,
    switch_after_edit: Option<String>,
    overwrite_confirmation: Option<String>,
    failed_switch_roles: Vec<String>,
    recovery_dismissed: bool,
    confirm_recovery: bool,
    relink_picker: Option<RelinkRole>,
    relink_asset: Option<PendingRelinkAsset>,
    portable_draft: Option<PortableDraft>,
    template_picker: Option<TemplateFilePicker>,
}

struct Member {
    entity: Entity,
    path: PathBuf,
    name: String,
    display_name: String,
    slot: usize,
    voice: dialogue::ActorVoice,
    temporarily_muted: bool,
}

pub(super) fn stable_role_label(role: &str, name: &str) -> String {
    let name = name.trim();
    if name.is_empty() || name == role { role.to_owned() } else { format!("{role} · {name}") }
}

fn slot_display_label(slot: usize, name: &str) -> String {
    stable_role_label(&dialogue::speaker_label(slot), name)
}

fn cast_picker_option(ui: &mut egui::Ui, slot: usize, label: &str, selected: bool, language: UiLanguage) -> egui::Response {
    let ordinal = slot.saturating_add(1);
    let name = if language == UiLanguage::Japanese {
        format!("役 {ordinal}：{label} · {}", if selected { "選択中" } else { "未選択" })
    } else {
        format!("Role {ordinal}: {label} · {}", if selected { "Selected" } else { "Not selected" })
    };
    ui.push_id(("cast-pick-slot", slot), |ui| ui.radio(selected, name)).inner
}

#[test]
fn v0934_same_name_pick_options_have_distinct_accessible_labels() {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let output = ctx.run_ui(egui::RawInput::default(), |ui| {
        assert!(!cast_picker_option(ui, 0, "ユキ", true, UiLanguage::English).clicked());
        assert!(!cast_picker_option(ui, 1, "ユキ", false, UiLanguage::English).clicked());
    });
    let tree = output.platform_output.accesskit_update.unwrap();
    for (label, expected) in [("Role 1: ユキ · Selected", true), ("Role 2: ユキ · Not selected", false)] {
        let (_, node) = tree.nodes.iter().find(|(_, node)| node.label() == Some(label)).unwrap();
        assert_eq!(format!("{:?}", node.toggled()), if expected { "Some(True)" } else { "Some(False)" });
    }
}

impl Member {
    fn display_name(&self) -> &str {
        let name = self.display_name.trim();
        if name.is_empty() {
            Path::new(&self.name).file_stem().and_then(|stem| stem.to_str())
                .map(str::trim).filter(|stem| !stem.is_empty()).unwrap_or("Avatar")
        } else {
            name
        }
    }
}

struct GuestTitleRequest {
    slot: usize,
    actor: Entity,
    path: PathBuf,
    expected_name: String,
    task: Task<Option<String>>,
}

fn apply_model_title(display_name: &mut String, name: Option<&str>) -> bool {
    let Some(name) = name.map(str::trim).filter(|name| !name.is_empty() && !name.chars().any(char::is_control)) else {
        return false;
    };
    *display_name = name.chars().take(120).collect();
    true
}

struct Pending {
    member: Member,
    insert_at_front: bool,
    handle: Handle<VrmAsset>,
    since: Instant,
}

impl Stage {
    pub(super) fn startup(
        enabled: bool,
        settings: &mut AppSettings,
        camera: &mut AvatarCamera,
    ) -> (Self, Option<PathBuf>) {
        let mut state = Self::default();
        if !enabled {
            state.save_status = Some(SaveStatus::WriteDisabled);
            return (state, None);
        }
        let Some(path) = cast_set_path() else {
            return (state, None);
        };
        match PresetBook::read(&path) {
            Ok(book) => {
                state.preset_selection = book.active.clone();
                let selected = state.live_preset.plan_startup(&book);
                state.start_without_saved_avatar = !book.restore_on_start;
                state.preset_book = book;
                if state.start_without_saved_avatar { return (state, None); }
                let Some(preset) = selected else { return (state, None); };
                let lead = preset.setup.lead_path.clone();
                state.unavailable_lead = !lead.is_file();
                if state.unavailable_lead { return (state, None); }
                state.restore(preset.setup, settings, camera);
                (state, Some(lead))
            }
            Err(()) => {
                state.save_status = Some(SaveStatus::Unreadable);
                (state, None)
            }
        }
    }

    fn restore(&mut self, set: CastSet, settings: &mut AppSettings, camera: &mut AvatarCamera) {
        settings.dialogue_voices = set.dialogue_voices;
        self.lead_muted = false;
        self.legacy_b_muted = false;
        self.primary_display_name = set.lead_name;
        self.camera_shot = set.camera;
        self.layout = set.layout;
        if let Some(orbit) = set.orbit { orbit.apply(camera); }
        self.selected_slot = set.selected_slot;
        self.desired_b_slot = set.role_b_slot;
        self.next_slot = set.members.iter().map(|m| m.slot + 1).max().unwrap_or(2);
        self.requests = set.members.into_iter().map(Request::Restore).collect();
        self.completed = 0;
        self.failed = 0;
    }

    fn capture(&self, lead: &Path, voices: [dialogue::Voice; 2], camera: &AvatarCamera) -> CastSet {
        CastSet {
            version: CAST_SET_VERSION,
            lead_path: lead.to_owned(),
            lead_name: self.primary_display_name.clone(),
            dialogue_voices: voices,
            camera: self.camera_shot,
            orbit: Some(camera.into()),
            layout: self.layout,
            selected_slot: self.selected_slot,
            role_b_slot: self.members.iter()
                .find(|member| self.role_b == Some(member.entity))
                .map(|member| member.slot),
            members: self.members.iter().map(|member| SavedMember {
                path: member.path.clone(),
                slot: member.slot,
                display_name: member.display_name.clone(),
                voice: member.voice.clone(),
            }).collect(),
        }
    }

    fn save_named(&mut self, name: &str, setup: CastSet, replace: bool) -> Result<(), SaveStatus> {
        let path = cast_set_path().ok_or(SaveStatus::SaveFailed)?;
        let mut book = PresetBook::read(&path).map_err(|_| SaveStatus::Unreadable)?;
        book.store(name, setup, replace)?;
        book.write(&path)?;
        self.preset_selection = Some(name.into());
        self.preset_book = book;
        self.live_preset.applied(name);
        self.unavailable_lead = false;
        Ok(())
    }

    fn edit_book<T>(
        &mut self, edit: impl FnOnce(&mut PresetBook) -> Result<T, SaveStatus>,
    ) -> Result<T, SaveStatus> {
        let path = cast_set_path().ok_or(SaveStatus::SaveFailed)?;
        let mut book = PresetBook::read(&path).map_err(|_| SaveStatus::Unreadable)?;
        let value = edit(&mut book)?;
        book.write(&path)?;
        self.preset_book = book;
        Ok(value)
    }

    fn begin_switch(&mut self, name: &str) {
        let Some(preset) = self.preset_book.find(name).cloned() else { return; };
        self.pending_switch = Some(PendingSwitch {
            preset, phase: SwitchPhase::Preflight, since: Instant::now(), staged: Vec::new(),
        });
        self.switch_after_edit = None;
        self.failed_switch_roles.clear();
        self.load_problems.clear();
        self.save_status = Some(SaveStatus::LoadingPreset);
    }

    pub(super) fn switching(&self) -> bool { self.pending_switch.is_some() || self.appearance_swap.is_some() }

    pub(super) fn blocks_restart(&self) -> bool {
        self.switching() || self.loading_count() != 0 || self.picker.is_some()
            || self.switch_after_edit.is_some()
            || self.relink_picker.is_some() || self.relink_asset.is_some()
            || self.template_picker.is_some()
    }

    pub(super) fn outline_enabled(&self) -> bool {
        self.highlight_speaker || self.camera_shot == CameraShot::OutlineOnly
    }

    fn outline_actor(&self, speech: SpeechOnStage, lead: Option<Entity>) -> Option<Entity> {
        if !self.outline_enabled() { return None; }
        match speech {
            SpeechOnStage::Silent => None,
            SpeechOnStage::Lead => lead,
            SpeechOnStage::Guest(entity) => Some(entity).filter(|actor| self.is_active_partner(*actor)),
        }
    }

    pub(super) fn preview_partner(&self) -> Option<Entity> {
        self.selected_camera_actor().or_else(|| self.on_stage_members().next().map(|m| m.entity))
    }

    fn on_stage_members(&self) -> impl Iterator<Item = &Member> {
        self.members.iter().filter(|member| !self.away.contains(&member.entity))
    }

    pub(super) fn first_other_partner(&self, excluded: Entity) -> Option<Entity> {
        self.on_stage_members().find(|member| member.entity != excluded).map(|member| member.entity)
    }

    pub(super) fn is_active_partner(&self, entity: Entity) -> bool {
        self.on_stage_members().any(|member| member.entity == entity)
    }

    pub(super) fn extras_in_view(&self, view: &AvatarViewMode) -> usize {
        if view.first_person { 0 } else { self.on_stage_members().count() }
    }

    fn set_away(&mut self, slot: usize, away: bool) -> bool {
        let Some(actor) = self.members.iter().find(|actor| actor.slot == slot) else { return false; };
        let changed = if away { self.away.insert(actor.entity) } else { self.away.remove(&actor.entity) };
        if changed { self.layout_revision = self.layout_revision.wrapping_add(1); }
        changed
    }

    fn copy_actor_voice(&mut self, from: usize, to: usize) -> bool {
        if from == to { return false; }
        let Some(voice) = self.members.iter().find(|actor| actor.slot == from).map(|actor| actor.voice.clone()) else { return false; };
        let Some(target) = self.members.iter_mut().find(|actor| actor.slot == to) else { return false; };
        target.voice = voice;
        true
    }

    fn visible_speech_slot(&self, speech: SpeechOnStage) -> Option<usize> {
        match speech {
            SpeechOnStage::Silent => None,
            SpeechOnStage::Lead => Some(0),
            SpeechOnStage::Guest(entity) => self.on_stage_members().find(|actor| actor.entity == entity).map(|actor| actor.slot),
        }
    }

    fn selected_role_key(&self) -> Option<RoleKey> {
        if self.selected_slot == 0 { return Some(RoleKey { slot: 0, entity: None }); }
        let actor = self.members.iter().find(|actor| actor.slot == self.selected_slot)?;
        Some(RoleKey { slot: actor.slot, entity: Some(actor.entity) })
    }

    fn selected_member_for_edit(&mut self, role: RoleKey) -> Option<&mut Member> {
        if self.selected_role_key()? != role { return None; }
        self.members.iter_mut().find(|actor| actor.slot == role.slot && Some(actor.entity) == role.entity)
    }

    pub(super) fn audition_request(&self, lead: Option<Entity>) -> Option<AuditionRequest> {
        let role = self.selected_role_key()?;
        let entity = role.entity.or(lead)?;
        (!self.speaker_muted(role.slot) && self.confirmed_visible.contains(&entity))
            .then_some(AuditionRequest { role, visual_entity: entity })
    }

    fn entry_rows(&self, lead: Option<Entity>) -> EntryRows {
        let mut rows = std::collections::BTreeMap::new();
        for (slot, _) in &self.load_problems { rows.insert(*slot, EntryState::Failed); }
        if let Some(lead) = lead {
            rows.insert(0, if self.confirmed_visible.contains(&lead) { EntryState::Visible } else { EntryState::Initializing });
        }
        for actor in &self.members {
            rows.insert(actor.slot, if self.away.contains(&actor.entity) { EntryState::Away }
                else if self.confirmed_visible.contains(&actor.entity) { EntryState::Visible }
                else { EntryState::Initializing });
        }
        if let Some(candidate) = &self.loading {
            rows.entry(candidate.member.slot).or_insert(EntryState::Initializing);
        }
        let mut unassigned_queued = 0;
        for request in &self.requests {
            match request {
                Request::Restore(saved) => { rows.entry(saved.slot).or_insert(EntryState::Queued); }
                Request::Retry(retry) => { rows.entry(retry.member.slot).or_insert(EntryState::Queued); }
                Request::New(_) => unassigned_queued += 1,
            }
        }
        if let Some(switch) = &self.pending_switch {
            let planned = std::iter::once(0).chain(switch.preset.setup.members.iter().map(|member| member.slot));
            for slot in planned {
                rows.entry(slot).or_insert_with(|| if switch.staged.iter().any(|r| r.slot == slot) {
                    EntryState::Initializing
                } else { EntryState::Queued });
            }
        }
        EntryRows { rows, unassigned_queued }
    }

    fn actor_status_rows(&self, speech: SpeechOnStage, language: UiLanguage) -> Vec<String> {
        let mut slots = vec![self.selected_slot];
        if let Some(audible) = self.visible_speech_slot(speech) && audible != self.selected_slot {
            slots.push(audible);
        }
        slots.into_iter().map(|slot| format!("{}: {}", dialogue::speaker_label(slot), self.actor_text_state(slot, speech).label(language))).collect()
    }

    fn actor_text_state(&self, slot: usize, speech: SpeechOnStage) -> ActorTextState {
        if self.slot_away(slot) { ActorTextState::Away }
        else if self.speaker_muted(slot) { ActorTextState::Muted }
        else if matches!((slot, speech), (0, SpeechOnStage::Lead))
            || matches!(speech, SpeechOnStage::Guest(actor) if self.actor_voice(slot).is_some_and(|(entity, _)| entity == actor))
        { ActorTextState::Speaking } else { ActorTextState::Ready }
    }

    fn selected_position_edit(&self) -> Option<PositionEdit> {
        let actor = self.members.iter().find(|actor| actor.slot == self.selected_slot)?;
        Some(PositionEdit {
            slot: actor.slot, entity: actor.entity,
            offset: self.position_offsets.get(&actor.slot).copied().unwrap_or(Vec3::ZERO),
        })
    }

    fn apply_position_edit(&mut self) -> bool {
        let Some(draft) = self.position_edit else { return false; };
        if !draft.offset.is_finite() || draft.offset.abs().max_element() > 5.0
            || !self.members.iter().any(|m| m.slot == draft.slot && m.entity == draft.entity) {
            return false;
        }
        self.position_offsets.insert(draft.slot, draft.offset);
        self.cancel_position_edit();
        true
    }

    fn cancel_position_edit(&mut self) {
        self.position_editor_focused = false;
        if self.position_edit.take().is_some() {
            self.layout_revision = self.layout_revision.wrapping_add(1);
        }
    }

    fn proposed_position(&self, index: usize, actor: &Member) -> Vec3 {
        let offset = self.position_edit.filter(|draft| draft.slot == actor.slot && draft.entity == actor.entity
            && draft.offset.is_finite() && draft.offset.abs().max_element() <= 5.0)
            .map(|draft| draft.offset)
            .or_else(|| self.position_offsets.get(&actor.slot).copied()).unwrap_or(Vec3::ZERO);
        member_position(self.layout, index, self.on_stage_members().count()).translation + offset
    }

    pub(super) fn bounds_in_view(&self, view: &AvatarViewMode) -> (f32, f32) {
        if view.first_person { return (0.0, 0.0); }
        self.on_stage_members().enumerate().map(|(i, actor)| self.proposed_position(i, actor).x)
            .fold((0.0_f32, 0.0_f32), |(low, high), x| (low.min(x), high.max(x)))
    }

    fn focus_front(&mut self) {
        if self.selected_slot == 0 || self.selected_camera_actor().is_some() {
            self.camera_shot = CameraShot::Selected;
        }
    }

    fn note_load_problem(&mut self, slot: usize, problem: LoadProblem) {
        const LIMIT: usize = 64;
        self.load_problems.retain(|(existing, _)| *existing != slot);
        if self.load_problems.len() >= LIMIT { self.load_problems.remove(0); }
        self.load_problems.push((slot, problem));
    }

    fn guest_asset(&self, path: &Path, load: impl FnOnce() -> Handle<VrmAsset>) -> Handle<VrmAsset> {
        self.guest_static_assets.get(path).cloned().unwrap_or_else(load)
    }

    fn retry_timed_out_guest(&mut self, slot: usize) -> bool {
        if self.switching() || self.loading_count() != 0
            || self.members.iter().any(|actor| actor.slot == slot) { return false; }
        let Some(retry) = self.retry_guests.remove(&slot) else { return false; };
        self.load_problems.retain(|(failed, _)| *failed != slot);
        self.failed = self.failed.saturating_sub(1);
        self.requests.push_back(Request::Retry(retry));
        true
    }

    fn settle_guest_observation(&mut self, commands: &mut Commands, observed: Entity,
        readiness: super::PrimaryVrmReadiness, problem: Option<LoadProblem>) -> Option<PathBuf>
    {
        let pending = self.loading.as_ref().filter(|pending| pending.member.entity == observed)?;
        let slot = pending.member.slot;
        let retry = (readiness == super::PrimaryVrmReadiness::Failed && problem == Some(LoadProblem::Timeout))
            .then(|| RetryGuest {
                member: SavedMember { path: pending.member.path.clone(), slot,
                    display_name: pending.member.display_name.clone(), voice: pending.member.voice.clone() },
                insert_at_front: pending.insert_at_front,
            });
        let failed_path = self.finish_guest_candidate(commands, observed, readiness);
        if failed_path.is_some() && let Some(problem) = problem { self.note_load_problem(slot, problem); }
        if let Some(retry) = retry {
            if self.retry_guests.len() >= 64 { self.retry_guests.pop_first(); }
            self.retry_guests.insert(slot, retry);
        }
        failed_path
    }

    fn cancel_guest_additions(&mut self, commands: &mut Commands) {
        self.requests.clear();
        if let Some(pending) = self.loading.take() {
            // ChildOf descendants are removed together with the staging root.
            commands.entity(pending.member.entity).try_despawn();
        }
    }

    fn begin_appearance_swap(&mut self, first: usize, second: usize) -> bool {
        if self.switching() || self.loading_count() != 0 || first == second { return false; }
        let capture = |slot| self.members.iter().find(|member| member.slot == slot)
            .map(|actor| SwapRole { slot, original: actor.entity, path: actor.path.clone() });
        let (Some(a), Some(b)) = (capture(first), capture(second)) else { return false; };
        self.appearance_swap = Some(AppearanceSwap { roles: [a, b], staged: Vec::new(), since: Instant::now() });
        self.load_problems.clear();
        self.save_status = Some(SaveStatus::AppearanceLoading);
        true
    }
    fn actor_picker_rows(&self) -> Vec<(usize, String)> {
        std::iter::once((0, slot_display_label(0, self.primary_display_name())))
            .chain(self.members.iter().map(|member| (member.slot, slot_display_label(member.slot, member.display_name()))))
            .collect()
    }

    fn select_actor_slot(&mut self, slot: usize) -> bool {
        if slot != 0 && !self.members.iter().any(|member| member.slot == slot) {
            return false;
        }
        if self.selected_slot != slot { self.cancel_position_edit(); }
        self.selected_slot = slot;
        true
    }

    fn shot_status(&self, report: &super::SilentCameraPreview, language: UiLanguage) -> (String, String) {
        let shot = self.camera_shot;
        let label = shot.label(language);
        let requested = if shot.close_selection() {
            let name = self.members.iter().find(|member| member.slot == self.selected_slot)
                .map_or(self.primary_display_name(), |member| member.display_name());
            format!("{label} ({})", slot_display_label(self.selected_slot, name))
        } else { label.to_owned() };
        let actual = if report.active {
            language.text("無音プレビュー", "Silent preview")
        } else {
            report.actual.map_or(language.text("未確定", "Pending"), |actual| actual.mode.label(language))
        };
        (requested, actual.to_owned())
    }

    pub(super) fn selected_camera_slot(&self) -> usize { self.selected_slot }

    pub(super) fn comparison_shot(&self) -> Option<CameraShot> {
        (self.compare_same_light && self.on_stage_members().next().is_some()).then_some(CameraShot::Wide)
    }

    pub(super) fn auto_camera_range(&self) -> (f32, f32) {
        let near = self.camera_near.unwrap_or(0.5).clamp(0.25, 15.0);
        let far = self.camera_far.unwrap_or(150.0).clamp(2.0, 200.0).max(near);
        (near, far)
    }

    pub(super) fn close_stage_guide_panel(&mut self) {
        if self.guides_open { self.guides_open = false; }
    }

    pub(super) fn camera_turn_rate(&self) -> u16 {
        self.camera_turn_rate.unwrap_or(super::stage_framing::DEFAULT_CAMERA_DEGREES_PER_SEC)
    }

    pub(super) fn operator_arm_target(&self, lead: Option<Entity>) -> Option<Entity> {
        if self.selected_slot == 0 { lead } else { self.selected_camera_actor() }
    }

    pub(super) fn selected_camera_actor(&self) -> Option<Entity> {
        self.on_stage_members().find(|member| member.slot == self.selected_slot)
            .map(|member| member.entity)
    }

    pub(super) fn primary_display_name(&self) -> &str {
        self.primary_display_name.trim()
    }

    pub(super) fn actor_slots(&self) -> impl Iterator<Item = (usize, &str)> {
        self.on_stage_members().map(|member| (member.slot, member.display_name()))
    }

    fn voice_member(&self, slot: usize) -> Option<&Member> {
        self.members.iter().find(|member| {
            if slot == 1 {
                self.role_b == Some(member.entity)
            } else {
                member.slot == slot
            }
        })
    }

    pub(super) fn caption_identity(&self, slot: usize) -> (usize, &str) {
        if slot == 0 {
            return (1, self.primary_display_name());
        }
        self.voice_member(slot)
            .map_or((slot.max(2), ""), |member| (member.slot, member.display_name.trim()))
    }

    pub(super) fn actor_voice(&self, slot: usize) -> Option<(Entity, &dialogue::ActorVoice)> {
        self.voice_member(slot).filter(|member| !self.away.contains(&member.entity))
            .map(|member| (member.entity, &member.voice))
    }

    pub(super) fn slot_away(&self, slot: usize) -> bool {
        self.voice_member(slot).is_some_and(|member| self.away.contains(&member.entity))
    }

    pub(super) fn speaker_muted(&self, slot: usize) -> bool {
        if slot == 0 {
            self.lead_muted
        } else {
            self.voice_member(slot)
                .map_or(slot == 1 && self.legacy_b_muted,
                    |member| member.temporarily_muted || self.away.contains(&member.entity))
        }
    }

    fn loading_count(&self) -> usize {
        self.requests.len() + usize::from(self.loading.is_some())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImportBlock { LiveTurn, Adding, Switching, Picker, Other }

fn import_block(live: bool, adding: bool, switching: bool, picker: bool, other: bool) -> Option<ImportBlock> {
    if switching { Some(ImportBlock::Switching) }
    else if adding { Some(ImportBlock::Adding) }
    else if live { Some(ImportBlock::LiveTurn) }
    else if picker { Some(ImportBlock::Picker) }
    else if other { Some(ImportBlock::Other) }
    else { None }
}

fn reusable_lead(active: Option<&Path>, target: &Path) -> bool {
    active == Some(target)
}

fn preset_role_counts(set: &CastSet, active_lead: Option<&Path>) -> (usize, usize) {
    let reused = usize::from(reusable_lead(active_lead, &set.lead_path));
    // The existing loader can reuse the lead only. Every guest is a separate
    // instance even when multiple roles reference the same model asset.
    (1 + set.members.len() - reused, reused)
}

fn discard_staged(commands: &mut Commands, staged: impl IntoIterator<Item = StagedRole>) {
    for role in staged { commands.entity(role.entity).try_despawn(); }
}

fn cancel_staged_switch(stage: &mut Stage, commands: &mut Commands) -> bool {
    let preset = stage.pending_switch.take();
    let appearance = stage.appearance_swap.take();
    if preset.is_none() && appearance.is_none() { return false; }
    if let Some(preset) = preset { discard_staged(commands, preset.staged); }
    if let Some(appearance) = appearance { discard_staged(commands, appearance.staged); }
    stage.failed_switch_roles.clear();
    stage.load_problems.clear();
    stage.save_status = Some(SaveStatus::CancelledPreset);
    true
}

fn candidate_observations(
    staged: &[StagedRole], server: &AssetServer, initialized: &Query<(), With<Initialized>>, timed_out: bool,
) -> Vec<(usize, bool, Option<LoadProblem>)> {
    staged.iter().map(|role| {
        let id = role.handle.id();
        let ready = initialized.contains(role.entity) && server.is_loaded_with_dependencies(id);
        let reason = observed_load_problem(
            matches!(server.get_load_state(id), Some(LoadState::Failed(_))),
            matches!(server.get_recursive_dependency_load_state(id), Some(RecursiveDependencyLoadState::Failed(_))),
            ready, timed_out,
        );
        (role.slot, ready, reason)
    }).collect()
}

fn finish_appearance_swap(stage: &mut Stage, commands: &mut Commands, swap: AppearanceSwap, readiness: SwitchReadiness) -> bool {
    if readiness != SwitchReadiness::Ready {
        discard_staged(commands, swap.staged);
        return false;
    }
    let indices = swap.roles.each_ref().map(|role| {
        stage.members.iter().position(|member| member.slot == role.slot && member.entity == role.original && member.path == role.path)
    });
    let candidates = swap.roles.each_ref().map(|role| swap.staged.iter().find(|candidate| candidate.slot == role.slot).map(|c| c.entity));
    let ([Some(a), Some(b)], [Some(new_a), Some(new_b)]) = (indices, candidates) else {
        discard_staged(commands, swap.staged);
        return false;
    };
    if a == b || new_a == new_b || swap.staged.len() != 2 {
        discard_staged(commands, swap.staged);
        return false;
    }
    // All early returns occur before editing either live role.
    for (index, replacement, path) in [(a, new_a, &swap.roles[1].path), (b, new_b, &swap.roles[0].path)] {
        let actor = &mut stage.members[index];
        let former = actor.entity;
        if stage.away.remove(&former) { stage.away.insert(replacement); }
        if stage.role_b == Some(former) { stage.role_b = Some(replacement); }
        if stage.remove == Some(former) { stage.remove = None; }
        actor.entity = replacement;
        actor.path = path.clone();
        commands.entity(former).try_despawn();
    }
    stage.layout_revision = stage.layout_revision.wrapping_add(1);
    true
}

fn poll_appearance(
    stage: &mut Stage, commands: &mut Commands, server: &AssetServer,
    initialized: &Query<(), With<Initialized>>, asset_root: Option<&Path>,
) {
    let Some(mut swap) = stage.appearance_swap.take() else { return; };
    if swap.staged.is_empty() {
        for (index, role) in swap.roles.iter().enumerate() {
            let path = &swap.roles[1 - index].path;
            if !path.is_file() { stage.note_load_problem(role.slot, LoadProblem::Missing); }
            else if vrm_load_rejection(path, false).is_some() { stage.note_load_problem(role.slot, LoadProblem::Invalid); }
        }
        if !stage.load_problems.is_empty() {
            stage.save_status = Some(SaveStatus::LoadFailed);
            return;
        }
        let paths = swap.roles.iter().enumerate().map(|(index, role)| {
            (index, role.slot, swap.roles[1 - index].path.as_path())
        });
        let aliases = match preflight_cast_assets(asset_root, paths) {
            Ok(aliases) => aliases,
            Err(failed) => {
                for (slot, problem) in failed { stage.note_load_problem(slot, problem); }
                stage.save_status = Some(SaveStatus::LoadFailed);
                return;
            }
        };
        for (_, slot, alias) in aliases {
            let handle = server.load::<VrmAsset>(alias);
            let entity = commands.spawn((Partner, VrmHandle(handle.clone()), Visibility::Hidden, Transform::default())).id();
            swap.staged.push(StagedRole { slot, entity, handle });
        }
        swap.since = Instant::now();
        stage.appearance_swap = Some(swap);
        return;
    }
    let states = candidate_observations(&swap.staged, server, initialized, swap.since.elapsed() > LOAD_TIMEOUT);
    let readiness = switch_readiness(states.iter().map(|(slot, ready, why)| (*slot, *ready, why.is_some())), false);
    if readiness == SwitchReadiness::Waiting {
        stage.appearance_swap = Some(swap);
    } else {
        for (slot, _, problem) in states { if let Some(problem) = problem { stage.note_load_problem(slot, problem); } }
        stage.save_status = Some(if finish_appearance_swap(stage, commands, swap, readiness) {
            SaveStatus::AppearanceApplied
        } else { SaveStatus::LoadFailed });
    }
}

pub(super) enum AuditionError { StaleRole, FixedOutputMissing, VoiceUnavailable }

pub(super) fn admit_audition<T>(
    stage: &Stage,
    request: AuditionRequest,
    lead: Option<Entity>,
    settings: &AppSettings,
    inventory: Option<&[super::AudioOutputDeviceChoice]>,
    launch: impl FnOnce(usize, AppSettings) -> T,
) -> Result<T, AuditionError> {
    if stage.audition_request(lead) != Some(request) { return Err(AuditionError::StaleRole); }
    if let Some(id) = settings.tts_output_device_id.as_deref()
        && inventory.is_some_and(|devices| super::output_refresh::saved_output(devices, id).is_none())
    {
        return Err(AuditionError::FixedOutputMissing);
    }
    let slot = request.slot();
    let route = dialogue::local_audition_voice(settings, stage, slot).map_err(|_| AuditionError::VoiceUnavailable)?;
    Ok(launch(slot, route))
}

pub(super) fn paint_audition_target(
    ui: &mut egui::Ui, stage: &Stage, avatar: &AvatarState, language: UiLanguage,
    voice_settings: &AppSettings, enabled: bool,
) -> Option<AuditionRequest> {
    let lead = avatar.path.as_ref().and_then(|_| avatar.entities.last().copied());
    let target = stage.audition_request(lead);
    let slot = stage.selected_slot;
    let role = stage.actor_picker_rows().into_iter().find(|(candidate, _)| *candidate == slot)
        .map_or_else(|| dialogue::speaker_label(slot), |(_, label)| label);
    let voice = target.and_then(|_| dialogue::local_audition_voice(voice_settings, stage, slot).ok());
    let engine = voice.as_ref().map(|route| route.tts_backend.label()).unwrap_or(language.text("準備未確認", "Not ready"));
    let destination = if voice_settings.tts_output_device_id.is_some() {
        language.text("固定の出力先", "Fixed output")
    } else { language.text("自動で出力を選択", "Automatic output selection") };
    ui.small(format!("{}: {role} · {engine} · {destination}", language.text("試聴する役", "Audition target")));
    if ui.add_enabled(enabled && voice.is_some(), egui::Button::new(language.text("この役を試聴", "Audition this role"))).clicked() {
        target
    } else { None }
}

pub(super) fn inspect_visible_stage(
    mut stage: ResMut<Stage>, avatar: Res<AvatarState>, roots: Query<&Visibility, With<Initialized>>,
) {
    let confirmed = stage.members.iter().map(|member| member.entity)
        .chain(avatar.path.as_ref().and_then(|_| avatar.entities.last().copied()))
        .filter(|entity| roots.get(*entity).is_ok_and(|visibility| *visibility != Visibility::Hidden))
        .collect::<HashSet<_>>();
    if stage.confirmed_visible != confirmed { stage.confirmed_visible = confirmed; }
}

fn visible_cast_roots(
    meshes: impl IntoIterator<Item=Entity>, roots: &HashSet<Entity>, mut parent: impl FnMut(Entity) -> Option<Entity>,
) -> usize {
    let mut visible = HashSet::new();
    for mut entity in meshes {
        for _ in 0..128 {
            if roots.contains(&entity) { visible.insert(entity); break; }
            let Some(next) = parent(entity) else { break; };
            entity = next;
        }
    }
    visible.len()
}

pub(super) fn inspect_stage_camera_visibility(
    mut stage: ResMut<Stage>,
    cameras: Query<(&Camera,&bevy::camera::visibility::VisibleEntities),With<AvatarMainCamera>>,
    parents: Query<&ChildOf>,
) {
    let visible = cameras.iter().find(|(camera,_)| camera.is_active).map(|(_,vis)| {
        visible_cast_roots(
            vis.get(std::any::TypeId::of::<Mesh3d>()).iter().copied(), &stage.confirmed_visible,
            |entity| parents.get(entity).ok().map(ChildOf::parent),
        )
    });
    if stage.camera_visible_cast != visible { stage.camera_visible_cast = visible; }
}

pub(super) fn update_cast_load_relief(mut stage: ResMut<Stage>, telemetry: Res<super::StudioTelemetry>, time: Res<Time>) {
    let elapsed = time.elapsed_secs_f64();
    if !stage.load_relief_opt_in {
        stage.load_relief = Default::default();
    } else if elapsed - stage.last_relief_sample >= 0.25 {
        stage.last_relief_sample = elapsed;
        let visible = stage.camera_visible_cast;
        stage.load_relief.sample(visible,telemetry.fps);
    }
}

impl Stage {
    pub(super) fn load_relief_level(&self) -> u8 {
        if self.load_relief_opt_in { self.load_relief.level() } else { 0 }
    }
}

#[test]
fn v0487_four_listed_but_only_one_cast_root_in_stage_camera_counts_as_one() {
    let mut world = World::new();
    let roots: Vec<_> = (0..4).map(|_| world.spawn_empty().id()).collect();
    let a1 = world.spawn_empty().id();
    let a2 = world.spawn_empty().id();
    let ui_mesh = world.spawn_empty().id();
    let tree = HashMap::from([(a1,roots[2]),(a2,roots[2])]);
    let count = visible_cast_roots([a1,a2,ui_mesh],&roots.into_iter().collect(),|e| tree.get(&e).copied());
    assert_eq!(count,1);
    assert_eq!(cast_performance(count,Some(22.0)),CastPerformance::Stable);
}

const STAGE_SHOT_TAB_ORDER: [CameraShot;11] = [
    CameraShot::Manual, CameraShot::Wide, CameraShot::Overhead, CameraShot::OutlineOnly,
    CameraShot::Selected, CameraShot::SelectedLeft, CameraShot::SelectedRight, CameraShot::Follow,
    CameraShot::FollowInstant, CameraShot::FollowShoulderLeft, CameraShot::FollowShoulderRight,
];

fn shot_help(shot: CameraShot, language: UiLanguage) -> (&'static str,&'static str) {
    let note = match shot {
        CameraShot::Manual => language.text("向きとズームを手動で調整。", "Adjust orbit and zoom manually."),
        CameraShot::Wide => language.text("舞台の出演者全員を写す。", "Frame the full cast."),
        CameraShot::Overhead => language.text("舞台を上から俯瞰。", "Look down on the stage."),
        CameraShot::OutlineOnly => language.text("画角を固定し、話者の輪郭を表示。", "Keep the shot and outline the speaker."),
        CameraShot::Selected | CameraShot::SelectedLeft | CameraShot::SelectedRight =>
            language.text("選択した出演者をクローズアップ。", "Use a close-up of the selected actor."),
        CameraShot::Follow | CameraShot::FollowInstant | CameraShot::FollowShoulderLeft | CameraShot::FollowShoulderRight =>
            language.text("話者に合わせて画角を切り替える。", "Change framing with the speaker."),
    };
    (shot.label(language),note)
}

#[test]
fn v0501_all_shot_names_use_same_catalog_in_help_and_status() {
    for language in [UiLanguage::Japanese,UiLanguage::English] {
        let mut seen = HashSet::new();
        for shot in STAGE_SHOT_TAB_ORDER {
            let (name,note) = shot_help(shot,language);
            assert_eq!(name,shot.label(language));
            assert!(seen.insert(name) && !note.is_empty());
        }
        assert_eq!(seen.len(),11);
    }
}

fn draw_stage_shot_controls(ui: &mut egui::Ui, selected: &mut CameraShot, language: UiLanguage)
    -> Vec<(egui::Id,egui::Rect)>
{
    ui.label(language.text("ステージ視点", "Stage camera"));
    let mut controls = Vec::with_capacity(STAGE_SHOT_TAB_ORDER.len());
    ui.horizontal_wrapped(|ui| {
        for shot in STAGE_SHOT_TAB_ORDER {
            let response = ui.push_id(("stage-shot",shot), |ui| {
                let (label,note) = shot_help(shot,language);
                ui.add(egui::Button::selectable(*selected == shot,label).wrap()).on_hover_text(note)
            }).inner;
            controls.push((response.id,response.rect));
            if response.clicked() { *selected = shot; }
            if response.gained_focus() { response.scroll_to_me(Some(egui::Align::Center)); }
        }
    });
    controls
}

#[cfg(test)]
fn fixture_stage_shot_controls(ctx: &egui::Context, width: f32, height: f32, event: Option<egui::Event>)
    -> Vec<(egui::Id,egui::Rect)>
{
    let mut controls = Vec::new();
    let _ = ctx.run_ui(egui::RawInput {screen_rect:Some(egui::Rect::from_min_size(
        egui::Pos2::ZERO,egui::vec2(width,height))), events:event.into_iter().collect(), ..Default::default()},
        |ui| {
            controls = draw_stage_shot_controls(ui,&mut CameraShot::Manual,UiLanguage::English);
        });
    controls
}

#[test]
fn v0498_stage_tab_order_is_stable_after_wrapping_at_600_points() {
    let ctx = egui::Context::default();
    let controls = fixture_stage_shot_controls(&ctx,600.0,450.0,None);
    assert_eq!(controls.len(),STAGE_SHOT_TAB_ORDER.len());
    assert!(controls.last().unwrap().1.center().y > controls[0].1.center().y);
    ctx.memory_mut(|mem| mem.request_focus(controls[0].0));
    for (id,_) in controls.into_iter().skip(1) {
        fixture_stage_shot_controls(&ctx,600.0,450.0,Some(egui::Event::Key {
            key:egui::Key::Tab,physical_key:Some(egui::Key::Tab),pressed:true,repeat:false,modifiers:egui::Modifiers::NONE,
        }));
        assert_eq!(ctx.memory(|mem| mem.focused()),Some(id));
    }
}

#[test]
fn v0499_narrow_portrait_at_double_text_size_keeps_key_controls_inside() {
    let ctx = egui::Context::default();
    ctx.all_styles_mut(|style| { for font in style.text_styles.values_mut() { font.size *= 2.0; } });
    let width = 250.0;
    let controls = fixture_stage_shot_controls(&ctx,width,720.0,None);
    for &(id,rect) in &controls[..2] {
        assert!(rect.left() >= 0.0 && rect.right() <= width && rect.bottom() <= 720.0);
        ctx.memory_mut(|mem| mem.request_focus(id));
        fixture_stage_shot_controls(&ctx,width,720.0,None);
        assert_eq!(ctx.memory(|mem| mem.focused()),Some(id));
    }
}

pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut Stage,
    avatar: &AvatarState,
    language: UiLanguage,
    cast_locked: bool,
    speech: SpeechOnStage,
    dialogue_voices: [dialogue::Voice; 2],
    camera: &AvatarCamera,
    other_switch_pending: bool,
    first_person: bool,
    camera_result: &super::SilentCameraPreview,
    fps: Option<f64>,
    voicevox: dialogue::CastVoicevoxStyles<'_>,
    audition_settings: &AppSettings,
    audition_enabled: bool,
) -> Option<AuditionRequest> {
    let mut audition = None;
    let tr = |ja, en| language.text(ja, en);
    egui::CollapsingHeader::new(tr("共演アバター", "Cast avatars")).show(ui, |ui| {
        let primary_name = avatar.path.as_deref().and_then(|p| p.file_name())
            .map(|name| name.to_string_lossy());
        let primary_model = primary_name.as_deref().unwrap_or(tr("現在のアバター", "Current avatar"));
        let remaining = state.loading_count();
        let switching = state.switching();
        let blocker = import_block(cast_locked, remaining != 0, switching,
            state.picker.is_some() || state.relink_picker.is_some() || state.template_picker.is_some()
                || state.import_review_task.is_some() || !state.import_review_rows.is_empty(),
            other_switch_pending || state.relink_asset.is_some() || avatar.handle.is_some());
        let available = blocker.is_none();
        if let Some(blocker) = blocker {
            ui.small(match blocker {
                ImportBlock::LiveTurn => tr("発話・会話の終了までキャストを変更できません。", "Finish the current turn before changing the cast."),
                ImportBlock::Adding => tr("追加準備中です。追加は中止できます。", "Adding cast members. You can cancel adding."),
                ImportBlock::Switching => tr("候補を準備中です。切り替えを取り消せます。", "Preparing the candidate cast. You can cancel the switch."),
                ImportBlock::Picker => tr("ファイル選択を終えるまで操作できません。", "Finish the open file picker first."),
                ImportBlock::Other => tr("別の読み込み処理が終わるまで待ってください。", "Wait for the other load to finish."),
            });
        }
        ui.add_enabled_ui(available, |ui| {
            ui.checkbox(&mut state.add_at_front, tr("新しい出演者を先頭に追加", "Add new guests at the front"));
        });
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(available, egui::Button::new(tr("VRMを追加（複数選択可）", "Add VRMs (multi-select)"))).clicked() {
                let dialog = rfd::AsyncFileDialog::new()
                    .add_filter("VRM avatar", &["vrm"])
                    .set_title(tr("共演者のVRM 1.0を選択", "Choose cast VRM 1.0 files"))
                    .pick_files();
                state.picker = Some(AsyncComputeTaskPool::get().spawn(dialog));
            }
            if let Some(path) = avatar.path.as_ref()
                && ui.add_enabled(available, egui::Button::new(tr("Aと同じモデルを追加", "Add another copy of A"))).clicked()
            {
                state.completed = 0;
                state.front_inserted = 0;
                state.load_problems.clear();
                state.failed = 0;
                state.legacy_failed = 0;
                state.requests.push_back(Request::New(path.clone()));
            }
            if switching && ui.button(tr("切り替えを中止", "Cancel cast switch")).clicked() {
                state.cancel_switch = true;
            }
            if ui.add_enabled(remaining > 0 && !switching, egui::Button::new(tr("追加を中止", "Cancel adding"))).clicked() {
                state.cancel_loading = true;
            }
        });
        if state.import_review_task.is_some() || !state.import_review_rows.is_empty() {
            ui.group(|ui| {
                ui.strong(tr("共演VRM：取り込み前の確認", "Cast VRMs: review before import"));
                if state.import_review_task.is_some() {
                    ui.small(tr("ヘッダーとメタデータを確認中", "Checking headers and metadata"));
                }
                egui::ScrollArea::vertical().id_salt("cast-vrm-import-review").max_height(210.0).show(ui, |ui| {
                    for (index, row) in state.import_review_rows.iter().enumerate() {
                        ui.push_id(index, |ui| {
                            ui.label(format!("{} {}", tr("候補", "Candidate"), index + 1));
                            super::vrm_metadata::show_import_review(ui, &row.result, language);
                            ui.separator();
                        });
                    }
                });
                let count = state.import_review_rows.iter()
                    .filter(|row| row.result.as_ref().is_ok_and(super::vrm_metadata::ImportReview::can_load)).count();
                let safe = !cast_locked && !switching && !other_switch_pending && avatar.handle.is_none()
                    && state.loading_count() == 0 && !state.unavailable_lead;
                if ui.add_enabled(count != 0 && safe, egui::Button::new(format!("{} {count}",
                    tr("VRM 1.0を取り込む", "Import VRM 1.0:")))).clicked() {
                    state.completed = 0;
                    state.front_inserted = 0;
                    state.failed = 0;
                    state.legacy_failed = 0;
                    state.load_problems.clear();
                    state.requests.extend(approved_import_paths(std::mem::take(&mut state.import_review_rows)).map(Request::New));
                }
                if ui.small_button(tr("確認を閉じる", "Discard review")).clicked() {
                    state.import_review_rows.clear();
                    state.import_review_task = None;
                }
            });
        }
        if remaining > 0 || state.failed > 0 {
            ui.label(format!(
                "{}: {} / {}: {} / {}: {}",
                tr("追加済み", "Added"), state.completed,
                tr("残り", "Remaining"), remaining,
                tr("読込失敗（VRM 1.0を確認）", "Failed (check VRM 1.0)"), state.failed
            ));
        }
        if state.legacy_failed > 0 {
            ui.small(tr(super::vrm_metadata::LEGACY_VRM_HINT_JA, super::vrm_metadata::LEGACY_VRM_HINT_EN));
        }
        ui.add_enabled_ui(!cast_locked && !switching, |ui| {
            let mut restore = None;
            let name_field = |ui: &mut egui::Ui, slot, name: &mut String, can_restore| {
                ui.push_id(("cast-name", slot), |ui| {
                    ui.horizontal(|ui| {
                        let role = ui.label(dialogue::speaker_label(slot));
                        let response = ui.add(egui::TextEdit::singleline(name).desired_width(160.0).char_limit(120)
                            .hint_text(tr("名前を入力", "Enter name"))).labelled_by(role.id);
                        if response.gained_focus() { response.scroll_to_me(Some(egui::Align::Center)); }
                        if response.lost_focus() && name.trim().is_empty() { name.clear(); }
                        ui.add_enabled(can_restore, egui::Button::new(tr("モデル名に戻す", "Use model name"))).clicked()
                    }).inner
                }).inner
            };
            let lead_title = avatar.metadata_info.as_ref().and_then(|info| info.get("metadata"))
                .and_then(super::vrm_metadata::declared_model_title);
            egui::ScrollArea::vertical().id_salt("cast-name-roster").max_height(156.0)
                .show(ui, |ui| {
                    if name_field(ui, 0, &mut state.primary_display_name, lead_title.is_some()) {
                        apply_model_title(&mut state.primary_display_name, lead_title);
                    }
                    for member in &mut state.members {
                        if name_field(ui, member.slot, &mut member.display_name, state.restore_guest_title.is_none()) {
                            restore = Some((member.slot, member.entity, member.path.clone(), member.display_name.clone()));
                        }
                    }
                });
            if let Some((slot, actor, path, expected_name)) = restore {
                let source = path.clone();
                state.restore_guest_title = Some(GuestTitleRequest { slot, actor, path, expected_name,
                    task: AsyncComputeTaskPool::get().spawn(async move { super::vrm_metadata::inspect_model_title(&source) }) });
                state.title_restore_note = None;
            }
            if state.restore_guest_title.is_some() {
                ui.small(tr("モデル内の名前を確認中", "Reading the model name"));
            } else if state.title_restore_note.is_some() {
                ui.small(tr("モデル名なし、または編集中に役が変わりました。表示名はそのままです。",
                    "No usable title or the cast changed while reading. The display name was kept."));
            }
        });
        draw_stage_shot_controls(ui,&mut state.camera_shot,language);
        ui.collapsing(tr("舞台カメラの短いヘルプ", "Quick stage camera help"), |ui| {
            for shot in STAGE_SHOT_TAB_ORDER {
                let (label, help) = shot_help(shot,language);
                ui.label(format!("{label}: {help}"));
            }
        });
        ui.small(tr(
            "「話者を追う」は短い相槌で画角を変えず、会話後に全員へ戻ります。「瞬時切替」は発話者が変わるとすぐ切り替えます。「選んだ人」は下の選択と連動。OBSにも同じ画角が出ます。一人称表示中は手動です。",
            "Follow speaker ignores short interjections and returns to wide after the exchange. Instant follow cuts as the speaker changes. Selected actor follows the choice below. OBS shares the framing. First-person view uses manual framing.",
        ));
        if ui.add_enabled(!first_person && state.camera_shot.follows_speaker(),
            egui::Button::new(tr("手動を5秒優先", "Use manual for 5 s")))
            .on_hover_text(tr("手動で向きとズームを操作。5秒で話者追従に戻ります。保存しません。",
                "Adjust orbit or zoom manually, then resume speaker following after five seconds. Not saved."))
            .clicked() {
            state.manual_camera_generation = state.manual_camera_generation.wrapping_add(1);
        }
        ui.add_enabled_ui(!first_person && state.on_stage_members().next().is_some(), |ui| {
            ui.checkbox(&mut state.compare_same_light, tr("同じ照明で並べて比較", "Compare side by side in the same light"));
        });
        if state.comparison_shot().is_some() {
            ui.small(tr("一時的に全員の画角へ。舞台の照明・背景はそのまま、切ると元の画角に戻ります。",
                "Temporarily use the wide shot under the same lighting and background. Off restores the previous shot."));
        }
        ui.checkbox(&mut state.reduce_camera_motion, tr("カメラの補間をしない", "Cut without camera interpolation"));
        if !state.reduce_camera_motion {
            ui.add(egui::Slider::new(state.camera_turn_rate.get_or_insert(super::stage_framing::DEFAULT_CAMERA_DEGREES_PER_SEC), 30..=360)
                .text(tr("回転上限 °/秒", "Max rotation °/s")));
        }
        let (requested, actual) = state.shot_status(camera_result, language);
        ui.small(format!("{}: {requested} · {}: {actual} · {}: {}", tr("指定", "Requested"),
            tr("実際", "Actual"), tr("切替回数", "Cuts this session"), camera_result.transitions.moved));
        if ui.add_enabled(!first_person && !cast_locked && !switching && state.on_stage_members().next().is_some(),
            egui::Button::new(tr("カメラ切替を無音で試す", "Preview camera cut silently")))
            .on_hover_text(tr("操作画面でA→Bを試すと、約1.6秒で元の画角へ戻ります。アバター単体出力の画角は変更しません。",
                "Preview A to B for 1.6 s, then restore. Avatar-only output keeps its framing."))
            .clicked() {
            state.camera_preview_generation = state.camera_preview_generation.wrapping_add(1);
        }
        if matches!(state.camera_shot, CameraShot::Selected | CameraShot::SelectedLeft | CameraShot::SelectedRight) {
            ui.add(egui::Slider::new(&mut state.bust_height, -100..=100)
                .text(tr("寄りの高さ", "Close-up height")));
        }
        ui.add(egui::Slider::new(state.follow_silence_secs.get_or_insert(3), 1..=10)
            .text(tr("無音で全員に戻すまで（秒）", "Silence before returning wide (s)")));
        if matches!(state.camera_shot, CameraShot::FollowShoulderLeft | CameraShot::FollowShoulderRight) {
            ui.small(tr("聞き手に選んだ人の肩越しで話者を写します。適切な聞き手がいなければ正面寄りになります。",
                "Uses the selected listener's shoulder. Without a suitable listener, uses a front close-up."));
        }
        ui.checkbox(&mut state.listen_to_speaker, tr("聞き手の視線を話者へ", "Listeners look toward the speaker"))
            .on_hover_text(tr(
                "会話で実際に発話している間だけ、対応するモデルの目線を動かします。顔追跡・VMCの視線が有効な間はその視線を優先します。",
                "Moves supported eye gaze during dialogue playback. Active face tracking or VMC gaze takes precedence.",
            ));
        let rows = state.actor_picker_rows();
        let active_label = rows.iter().find(|(slot, _)| *slot == state.selected_slot)
            .map_or_else(|| rows[0].1.clone(), |(_, label)| label.clone());
        let role_picker = egui::ComboBox::from_id_salt("cast-number-menu")
            .selected_text(active_label).width(260.0)
            .show_ui(ui, |ui| {
                for (slot, label) in rows {
                    let clicked = cast_picker_option(ui, slot, &label, slot == state.selected_slot, language).clicked();
                    if clicked { state.select_actor_slot(slot); }
                }
            });
        if role_picker.response.gained_focus() { role_picker.response.scroll_to_me(Some(egui::Align::Center)); }
        for text in state.actor_status_rows(speech, language) { ui.small(text); }
        audition = paint_audition_target(ui, state, avatar, language, audition_settings,
            audition_enabled && !cast_locked && !switching);
        ui.small(tr("試聴音は出力先に流れます。配信側でその音を拾う設定の場合は先に確認してください。",
            "Audition audio uses the selected output. Check whether your stream captures that output."));
        if ui.add_enabled(!first_person && (state.selected_slot == 0 || state.selected_camera_actor().is_some()),
            egui::Button::new(tr("選んだ人に正面から寄る", "Front close-up of selected actor"))).clicked() {
            state.focus_front();
        }
        ui.add_enabled_ui(!cast_locked && !switching, |ui| {
            let role_key = state.selected_role_key();
            let role_b = state.role_b;
            if let Some(member) = role_key.and_then(|role| state.selected_member_for_edit(role)) {
                let entity = member.entity;
                let (assign_b, remove) = ui.push_id(member.entity.to_bits(), |ui| {
                    ui.label(member.path.file_name().unwrap_or_default().to_string_lossy().as_ref());
                    member.voice.show(ui, language, voicevox);
                    ui.checkbox(&mut member.temporarily_muted, tr("この人を一時ミュート", "Temporarily mute this actor"))
                        .on_hover_text(tr(
                            "次の台本・ロールプレイから、音声と字幕を出さずにこの役の順番を飛ばします。保存しません。",
                            "Upcoming dialogue and roleplay skip this actor's audio and live captions. Not saved.",
                        ));
                    ui.horizontal_wrapped(|ui| {
                        (ui.radio(role_b == Some(entity), tr("B役にも使う", "Also use as B")).clicked(),
                         ui.small_button(tr("外す", "Remove")).clicked())
                    }).inner
                }).inner;
                if assign_b { state.role_b = Some(entity); state.desired_b_slot = None; }
                if remove { state.remove = Some(entity); }
            } else {
                ui.label(primary_model);
                ui.small(tr("主役の声は「会話台本・複数話者」で設定します。",
                    "Set the lead voice under Dialogue script."));
                ui.checkbox(&mut state.lead_muted, tr("主役を一時ミュート", "Temporarily mute the lead"))
                    .on_hover_text(tr("台本・ロールプレイの音声と字幕のみ。通常チャットには影響しません。",
                                     "Dialogue and roleplay audio and live captions only. Normal chat is unaffected."));
                if state.voice_member(1).is_none() {
                    ui.checkbox(&mut state.legacy_b_muted, tr("B役を一時ミュート", "Temporarily mute B"));
                }
            }
        });
        if state.selected_slot != 0 {
            let target = state.selected_slot;
            if let Some(actor) = state.members.iter().find(|actor| actor.slot == target) {
                let mut away = state.away.contains(&actor.entity);
                ui.add_enabled_ui(!cast_locked && !switching, |ui| {
                    if ui.checkbox(&mut away, tr("一時退場", "Temporarily offstage")).changed() {
                        state.set_away(target, away);
                    }
                    ui.collapsing(tr("別の役から声だけ複製", "Copy only another role's voice"), |ui| {
                        for actor in state.members.iter().filter(|actor| actor.slot != target) {
                            ui.selectable_value(&mut state.voice_copy_source, Some(actor.slot),
                                slot_display_label(actor.slot, actor.display_name()));
                        }
                        if let Some(from) = state.voice_copy_source {
                            if ui.add_enabled(from != target, egui::Button::new(tr("声の設定だけを複製", "Copy voice settings only"))).clicked() {
                                state.copy_actor_voice(from, target);
                            }
                        }
                    });
                });
            }
        }
        if state.selected_slot != 0 && !cast_locked && available {
            let current = state.selected_slot;
            ui.collapsing(tr("外見だけを交換", "Swap appearance only"), |ui| {
                for actor in state.members.iter().filter(|role| role.slot != current) {
                    ui.selectable_value(&mut state.swap_target, Some(actor.slot), slot_display_label(actor.slot, actor.display_name()));
                }
                if let Some(target) = state.swap_target {
                    ui.small(format!("{} ↔ {} · {}", dialogue::speaker_label(current), dialogue::speaker_label(target),
                        tr("名前・声・役番号は維持", "Names, voices and role numbers stay")));
                    if ui.add_enabled(target != current, egui::Button::new(tr("この2人の外見を交換", "Swap these two appearances"))).clicked() {
                        state.begin_appearance_swap(current, target);
                    }
                }
            });
        }
        let status_lead = avatar.path.as_ref().and_then(|_| avatar.entities.last().copied());
        let entries = state.entry_rows(status_lead);
        let (visible, expected) = entries.summary();
        egui::CollapsingHeader::new(format!("{}: {visible}/{expected}",
            tr("表示条件を確認した出演枠", "Cast slots meeting visibility prerequisites")))
            .show(ui, |ui| {
                ui.small(tr("初期化と表示設定を確認します。実際の描画ピクセルの測定ではありません。",
                    "Checks initialization and visibility state, not rendered pixels."));
                for (slot, status) in entries.rows { ui.small(format!("{}: {}", dialogue::speaker_label(slot), status.label(language))); }
                if entries.unassigned_queued != 0 {
                    ui.small(format!("{}: {}", EntryState::Queued.label(language), entries.unassigned_queued));
                }
            });
        egui::CollapsingHeader::new(tr("画面の負荷", "Stage performance")).show(ui, |ui| {
            let visible = state.camera_visible_cast;
            let reported_fps = fps.filter(|fps| fps.is_finite() && *fps > 0.0);
            let fps_label = reported_fps.map_or_else(
                || tr("測定待ち", "Waiting for sample").to_owned(), |value| format!("{value:.1}"),
            );
            let count = visible.map_or_else(|| tr("未確認","Unknown").to_owned(), |n| n.to_string());
            ui.label(format!("{}: {count} · FPS: {fps_label}",
                tr("舞台カメラの描画候補", "Cast in stage camera draw list")));
            ui.small(tr("カメラの描画候補を数えています。遮蔽後のピクセル数やVRAMは測定していません。",
                "Counts camera draw candidates, not unoccluded pixels or VRAM."));
            if let Some(visible) = visible
                && cast_performance(visible,reported_fps) == CastPerformance::ConsiderReducingLoad
            {
                ui.small(tr("描画候補が3体以上で30 FPS未満です。軽量なVRMや小さい出力サイズを試してください。",
                    "Below 30 FPS with at least three cast draw candidates. Try a lighter model or smaller output."));
            }
            ui.checkbox(&mut state.load_relief_opt_in,tr("待機中だけ段階的に負荷を抑える（今の起動中のみ）",
                "Gradually reduce idle load (this launch only)"));
            if state.load_relief_opt_in {
                ui.label(format!("{}: {}/3",tr("現在の抑制段階", "Current relief level"),state.load_relief_level()));
                ui.small(tr("安定後に一段ずつ元へ戻ります。設定値や出演者、発話中の更新は変えません。",
                    "Returns one step at a time after recovery. Does not change settings, cast, or speaking cadence."));
            }
        });
        let layout_panel = egui::CollapsingHeader::new(tr("配置", "Layout")).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut state.show_floor_grid, tr("床の目印", "Floor grid"));
                ui.checkbox(&mut state.show_safe_area, tr("余白のガイド", "Margin guide"));
                ui.checkbox(&mut state.prevent_floor_sink, tr("動いている足が床に沈むのを抑える", "Keep moving feet above floor"))
                    .on_hover_text(tr("共演者だけ。床下の足ボーンを見て、浅い分だけ高さを補正します。",
                        "Guests only. Corrects shallow penetration using foot bones."));
                if ui.checkbox(&mut state.align_guest_floor, tr("共演者の足元を床に合わせる", "Align guest feet to floor"))
                    .on_hover_text(tr("初期の足ボーンが取得できるモデルのみ。靴底の形状は判定しません。",
                        "Uses rest foot bones where available; does not detect the shoe mesh.")).changed() {
                    state.layout_revision = state.layout_revision.wrapping_add(1);
                }
            });
            ui.small(tr("編集画面だけに表示します。アバター単体出力には含めません。",
                "Only shown in the editor, not in avatar-only output."));
            ui.add(egui::Slider::new(&mut state.layout.margins.left,0..=25)
                .suffix("%").text(tr("全員ショットの左余白", "Wide-shot left margin")));
            ui.add(egui::Slider::new(&mut state.layout.margins.right,0..=25)
                .suffix("%").text(tr("全員ショットの右余白", "Wide-shot right margin")));
            ui.small(tr("余白は全員ショットの画角に反映。枠線は編集用だけです。",
                "Margins adjust the wide shot. The drawn guide is editor-only."));
            let (near, far) = state.auto_camera_range();
            let mut new_near = near;
            let mut new_far = far;
            if ui.add(egui::Slider::new(&mut new_near, 0.25..=15.0_f32.min(far))
                .text(tr("自動カメラ 最短 (m)", "Auto camera nearest (m)"))).changed() { state.camera_near = Some(new_near); }
            if ui.add(egui::Slider::new(&mut new_far, near.max(2.0)..=200.0)
                .text(tr("自動カメラ 最遠 (m)", "Auto camera farthest (m)"))).changed() { state.camera_far = Some(new_far); }
            ui.add_enabled_ui(!switching && remaining == 0 && !cast_locked, |ui| {
                ui.checkbox(&mut state.show_stage_names, tr("プレビューに名前を表示", "Show names on preview"));
                ui.checkbox(&mut state.highlight_speaker, tr("プレビューで話者を囲む", "Outline the speaker on preview"))
                    .on_hover_text(tr(
                        "操作画面の目印です。Syphon・アバターのみの録画には含めません。",
                        "Operator guide only; not included in Syphon or avatar-only recordings.",
                    ));
                if state.outline_enabled() {
                    ui.checkbox(&mut state.contrast_outline, tr("白黒の二重輪郭", "High-contrast double outline"));
                }
                ui.checkbox(&mut state.turn_toward_speaker, tr("体を話者へ少し向ける", "Turn slightly toward speaker"))
                    .on_hover_text(tr(
                        "オフは正面。VMCのルート・ボーン入力がオンの間は主役を動かしません。",
                        "Off preserves the original front pose. The lead yields to VMC root or bone input.",
                    ));
                let old_arrangement = state.layout.arrangement;
                let old_arc = state.layout.arc_degrees;
                egui::ComboBox::from_id_salt("cast-layout-arrangement")
                    .selected_text(match old_arrangement {
                        CastArrangement::Row => tr("横一列", "Single row"),
                        CastArrangement::CenterHost => tr("中央に司会・左右にゲスト", "Centered host, guests on both sides"),
                        CastArrangement::Arc => tr("弧状", "Arc"),
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut state.layout.arrangement, CastArrangement::Row, tr("横一列", "Single row"));
                        ui.selectable_value(&mut state.layout.arrangement, CastArrangement::CenterHost, tr("中央に司会・左右にゲスト", "Centered host, guests on both sides"));
                        ui.selectable_value(&mut state.layout.arrangement, CastArrangement::Arc, tr("弧状", "Arc"));
                    });
                if state.layout.arrangement == CastArrangement::Arc {
                    ui.add(egui::Slider::new(&mut state.layout.arc_degrees,20..=140)
                        .suffix("°").text(tr("弧の角度", "Arc angle")));
                }
                let arrangement_changed = old_arrangement != state.layout.arrangement || old_arc != state.layout.arc_degrees;
                let spacing_changed = ui.add(
                    egui::Slider::new(&mut state.layout.spacing, CastLayout::MIN_SPACING..=CastLayout::MAX_SPACING)
                        .text(tr("出演者の間隔", "Cast spacing")),
                ).changed();
                let mirror_changed = ui.checkbox(&mut state.layout.mirrored, tr("左右反転", "Mirror left/right")).changed();
                let reordered = show_reorder_controls(ui, state, language).is_some_and(|(_, changed)| changed);
                show_position_editor(ui, state, language);
                if let Some((index, actor)) = state.on_stage_members().enumerate().find(|(_, m)| m.slot == state.selected_slot) {
                    ui.small(host_distance_label(state.proposed_position(index, actor), language));
                }
                if arrangement_changed || spacing_changed || mirror_changed || reordered {
                    state.layout_revision = state.layout_revision.wrapping_add(1);
                }
            });
        });
        state.guides_open = layout_panel.fully_open();
        ui.small(tr(
            "番号は台本と即興で使います。名前を変えても番号は変わりません。",
            "Use numbers in scripts and roleplay. Renaming doesn't change the number.",
        ));
        ui.separator();
        let preset_label = ui.label(tr("共演プリセット", "Cast presets"));
        let unreadable = matches!(state.save_status, Some(SaveStatus::Unreadable | SaveStatus::RecoveryFailed));
        if unreadable && !state.recovery_dismissed {
            ui.small(tr("保存済み共演を読み込めません。何もしなければ元のファイルを保持します。",
                "Saved cast data could not be read. The original file is preserved."));
            if state.confirm_recovery {
                ui.label(tr("旧版バックアップで復旧しますか？ 読めないファイルは別名で保存し、舞台は変更しません。",
                    "Restore the legacy backup? The unreadable file is kept separately; the live stage is unchanged."));
                ui.horizontal(|ui| {
                    if ui.button(tr("復旧する", "Restore backup")).clicked() {
                        let recovered = cast_set_path().ok_or(SaveStatus::RecoveryFailed)
                            .and_then(|path| recover_preset_book(&path));
                        match recovered {
                            Ok(book) => {
                                state.preset_selection = book.active.clone();
                                state.preset_book = book;
                                state.live_preset = LivePresetIdentity::default();
                                state.save_status = Some(SaveStatus::Recovered);
                            }
                            Err(status) => state.save_status = Some(status),
                        }
                        state.confirm_recovery = false;
                    }
                    if ui.button(tr("戻る", "Back")).clicked() { state.confirm_recovery = false; }
                });
            } else {
                ui.horizontal_wrapped(|ui| {
                    let backup_exists = cast_set_path().is_some_and(|path| path.with_extension("legacy-v1.json").is_file());
                    if ui.add_enabled(backup_exists, egui::Button::new(tr("バックアップから復旧…", "Restore from backup…"))).clicked() {
                        state.confirm_recovery = true;
                    }
                    if ui.button(tr("共演を読み込まず続ける", "Continue without saved cast")).clicked() {
                        state.recovery_dismissed = true;
                    }
                });
            }
        }
        let disk_enabled = !unreadable && !matches!(state.save_status, Some(SaveStatus::WriteDisabled));
        let can_edit = available && !cast_locked && disk_enabled
            && avatar.handle.is_none() && avatar.pending_path.is_none() && avatar.picker.is_none();
        ui.add_enabled_ui(can_edit, |ui| {
            let active = if state.preset_book.restore_on_start {
                state.preset_book.active.as_deref().unwrap_or(tr("通常のアバター", "Usual avatar"))
            } else {
                tr("空の舞台", "Empty cast")
            };
            ui.small(format!("{}: {active}", tr("次回起動", "Restore at startup")));
            if state.preset_book.presets.iter().any(|p| !p.memo.is_empty()) || !state.preset_filter.is_empty() {
                ui.add(egui::TextEdit::singleline(&mut state.preset_filter).char_limit(MAX_PRESET_MEMO_CHARS)
                    .hint_text(tr("名前・用途メモで検索", "Search names and notes")));
            }
            let filter = state.preset_filter.trim().to_lowercase();
            let picker = egui::ComboBox::from_id_salt("cast-preset-picker")
                .selected_text(state.preset_selection.as_deref().unwrap_or(tr("プリセットを選択", "Select preset")))
                .show_ui(ui, |ui| {
                    let mut found = false;
                    for preset in state.preset_book.presets.iter().filter(|p| p.matches_search(&filter)) {
                        found = true;
                        ui.selectable_value(&mut state.preset_selection, Some(preset.name.clone()), &preset.name)
                            .on_hover_text(&preset.memo);
                    }
                    if !found && !filter.is_empty() { ui.label(tr("一致なし", "No matches")); }
                });
            let picker_response = picker.response.labelled_by(preset_label.id);
            if picker_response.gained_focus() { picker_response.scroll_to_me(Some(egui::Align::Center)); }
            if picker.inner.is_none() && picker_response.has_focus() {
                let direction = ui.input_mut(|input| {
                    // Exact no-modifier policy: never compete with app/global shortcuts.
                    if input.modifiers != egui::Modifiers::NONE { return None; }
                    if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) { Some(true) }
                    else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) { Some(false) }
                    else { None }
                });
                if let Some(descending) = direction {
                    let mut visible = state.preset_book.presets.iter().filter(|p| p.matches_search(&filter));
                    let current = visible.clone().position(|p| Some(&p.name) == state.preset_selection.as_ref());
                    if let Some(index) = keyboard_preset_index(current, visible.clone().count(), descending)
                        && let Some(item) = visible.nth(index)
                    {
                        state.preset_selection = Some(item.name.clone());
                    }
                }
            }
            let selected = state.preset_selection.as_deref()
                .filter(|name| state.preset_book.find(name).is_some()).map(str::to_owned);
            let has_lead = avatar.path.as_deref().is_some_and(Path::is_file);
            let live_name = state.live_preset.save_target(&state.preset_book).map(str::to_owned);
            let dirty = avatar.path.as_deref().and_then(|path| {
                let saved = state.preset_book.find(live_name.as_deref()?)?;
                let current = state.capture(path, dialogue_voices, camera);
                current.differs_from_saved(&saved.setup).then_some(current)
            });
            if dirty.is_some() {
                ui.small(tr("現在の舞台に未保存の変更があります。", "The current cast has unsaved changes."));
            }
            if let Some(destination) = state.switch_after_edit.clone() {
                ui.label(format!("{}: {destination}", tr("切り替え先", "Switch to")));
                if let Some(source) = live_name.as_deref() {
                    ui.small(format!("{}: {source}", tr("保存先（現在の共演）", "Save into (live cast)")));
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.add_enabled(dirty.is_some() && has_lead, egui::Button::new(tr("保存して切替", "Save and switch"))).clicked()
                        && let (Some(active), Some(current)) = (live_name.as_deref(), dirty.clone())
                    {
                        match state.save_named(active, current, true) {
                            Ok(()) => state.begin_switch(&destination),
                            Err(status) => state.save_status = Some(status),
                        }
                    } else if ui.button(tr("変更を破棄して切替", "Discard and switch")).clicked() {
                        // Do not mutate the live stage now. The pending switch
                        // still runs the complete VM-052 preflight transaction.
                        state.begin_switch(&destination);
                    } else if ui.button(tr("戻る", "Back")).clicked() {
                        state.switch_after_edit = None;
                    }
                });
                return;
            }

            if let Some(name) = state.overwrite_confirmation.clone() {
                if let (Some(path), Some(saved)) = (avatar.path.as_deref(), state.preset_book.find(&name)) {
                    let current = state.capture(path, dialogue_voices, camera);
                    ui.label(format!("{}: {name}", tr("上書き前の比較", "Review before overwriting")));
                    let before = saved.setup.overwrite_fields(language);
                    let after = current.overwrite_fields(language);
                    let labels = [tr("役名", "Role names"), tr("人数", "Cast size"), tr("音声方式", "Voice engines"), tr("視点", "Camera shot")];
                    for ((key, before), after) in labels.into_iter().zip(before).zip(after) {
                        if before == after {
                            ui.small(format!("{key}: {before}"));
                        } else {
                            ui.label(format!("{key}: {before} → {after}"));
                        }
                    }
                    ui.small(tr("役のVRMや声の細かい設定も、現在の舞台で置き換えます。",
                        "The current cast also replaces the saved VRMs and detailed voice settings."));
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(has_lead, egui::Button::new(tr("確認して上書き", "Confirm overwrite"))).clicked() {
                            let result = state.save_named(&name, current, true);
                            state.save_status = Some(result.err().unwrap_or(SaveStatus::Saved));
                            if matches!(state.save_status, Some(SaveStatus::Saved)) { state.overwrite_confirmation = None; }
                        }
                        if ui.button(tr("戻る", "Back")).clicked() { state.overwrite_confirmation = None; }
                    });
                } else {
                    state.overwrite_confirmation = None;
                }
                return;
            }
            if let Some(preset) = selected.as_ref().and_then(|name| state.preset_book.find(name)) {
                let live_lead = (!avatar.entities.is_empty()).then_some(avatar.path.as_deref()).flatten();
                let (new, reused) = preset_role_counts(&preset.setup, live_lead);
                ui.small(format!("{}: {new} · {}: {reused} · {}: {}",
                    tr("新規読込", "New instances"), tr("再利用", "Reused"), tr("切替後の人数", "Total cast"), new + reused));
                let missing: Vec<_> = std::iter::once((0, &preset.setup.lead_path))
                    .chain(preset.setup.members.iter().map(|m| (m.slot, &m.path)))
                    .filter(|(_, path)| !path.is_file())
                    .map(|(slot, path)| (slot, role_label(&preset.setup, slot), path.clone()))
                    .collect();
                if !missing.is_empty() {
                    ui.small(tr("不足するVRMだけを選び直せます。保存済みの名前・声・画角はそのままです。",
                        "Relink only the missing VRM. Saved names, voices, and camera are kept."));
                }
                for (slot, role, expected) in missing {
                    if ui.button(format!("{}: {role}", tr("VRMを再リンク", "Relink VRM"))).clicked()
                        && let Some(preset_name) = selected.clone()
                    {
                        let dialog = rfd::AsyncFileDialog::new()
                            .add_filter("VRM avatar", &["vrm"])
                            .set_title(tr("この役のVRMを選択", "Choose a VRM for this role"))
                            .pick_file();
                        state.relink_picker = Some(RelinkRole {
                            preset_name, slot, expected,
                            picker: AsyncComputeTaskPool::get().spawn(dialog),
                        });
                        break;
                    }
                }
            }
            ui.horizontal_wrapped(|ui| {
                let apply = ui.add_enabled(selected.is_some(), egui::Button::new(tr("切り替え", "Apply preset")));
                if apply.gained_focus() { apply.scroll_to_me(Some(egui::Align::Center)); }
                if apply.clicked() && let Some(destination) = selected.as_deref()
                {
                    if dirty.is_some() { state.switch_after_edit = Some(destination.to_owned()); }
                    else { state.begin_switch(destination); }
                }
                if ui.add_enabled(selected.is_some() && has_lead, egui::Button::new(tr("選択中を上書き…", "Update selected…"))).clicked() {
                    state.overwrite_confirmation = selected.clone();
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::TextEdit::singleline(&mut state.preset_draft)
                    .char_limit(MAX_PRESET_NAME_CHARS)
                    .hint_text(tr("新規名（例：雑談）", "New name (e.g. Just chatting)")));
                if ui.add_enabled(has_lead && !state.preset_draft.trim().is_empty(), egui::Button::new(
                    tr("新規保存", "Save new"),
                )).clicked() && let Some(path) = avatar.path.as_deref() {
                    let name = state.preset_draft.trim().to_owned();
                    let setup = state.capture(path, dialogue_voices, camera);
                    state.save_status = Some(state.save_named(&name, setup, false).err().unwrap_or(SaveStatus::Saved));
                    if matches!(state.save_status, Some(SaveStatus::Saved)) { state.preset_draft.clear(); }
                }
            });
            ui.collapsing(tr("プリセットの管理", "Manage presets"), |ui| {
                let mut restore_on_start = state.preset_book.restore_on_start;
                if ui.checkbox(&mut restore_on_start, tr("次回起動で共演を復元", "Restore cast on launch")).changed() {
                    let result = state.edit_book(|book| {
                        book.restore_on_start = restore_on_start;
                        Ok(())
                    });
                    state.save_status = Some(result.err().unwrap_or(SaveStatus::Saved));
                }
                ui.small(tr("オフにすると空の舞台で起動します。保存済みプリセットは残ります。",
                    "Turn this off to start with an empty cast. Saved presets are kept."));
                let destination = state.preset_draft.trim().to_owned();
                let named = selected.is_some() && !destination.is_empty();
                ui.small(tr("複製先・変更後の名前は上の新規名欄に入力します。", "Enter the copy or replacement name above."));
                ui.horizontal_wrapped(|ui| {
                    let duplicate = ui.add_enabled(named, egui::Button::new(tr("複製", "Duplicate"))).clicked();
                    let rename = ui.add_enabled(named, egui::Button::new(tr("名前を変更", "Rename"))).clicked();
                    if let Some(source) = selected.as_deref() && (duplicate || rename) {
                        let result = state.edit_book(|book| if duplicate {
                            book.duplicate(source, &destination)
                        } else {
                            book.rename(source, &destination)
                        });
                        state.save_status = Some(result.err().unwrap_or(SaveStatus::Saved));
                        if matches!(state.save_status, Some(SaveStatus::Saved)) {
                            if rename && !duplicate { state.live_preset.rename(source, &destination); }
                            state.preset_selection = Some(destination);
                            state.preset_draft.clear();
                        }
                    }
                    if ui.add_enabled(selected.is_some(), egui::Button::new(tr("削除…", "Delete…"))).clicked() {
                        state.pending_delete = selected.clone();
                    }
                    let undo_name = state.deleted_preset.as_ref().map(|undo| undo.preset.name.as_str());
                    if let Some(undo_name) = undo_name
                        && ui.button(format!("{}: {undo_name}", tr("削除を取り消す", "Undo deletion"))).clicked()
                        && let Some(undo) = state.deleted_preset.take()
                    {
                        match state.edit_book(|book| book.undo_remove(&undo)) {
                            Ok(()) => {
                                state.preset_selection = Some(undo.preset.name);
                                state.save_status = Some(SaveStatus::Saved);
                            }
                            Err(status) => {
                                state.deleted_preset = Some(undo);
                                state.save_status = Some(status);
                            }
                        }
                    }
                });
                ui.collapsing(tr("空のひな型と共有", "Empty templates and sharing"), |ui| {
                    ui.small(tr("ひな型にはVRMや声素材はありません。保存前に各役に手元のVRMを割り当てます。",
                        "Templates have no VRMs or voice assets. Assign your own VRM to each role before saving."));
                    ui.horizontal_wrapped(|ui| {
                        for (count, ja, en) in [
                            (1, "1人雑談", "Solo chat"), (2, "2人対話", "Two-person dialogue"),
                            (3, "3人ロールプレイ", "Three-person roleplay"),
                        ] {
                            if ui.button(tr(ja, en)).clicked() {
                                state.portable_draft = Some(PortableDraft::from_layout(PortableCast::builtin(count)));
                            }
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(tr("ひな型ファイルを開く", "Open template file")).clicked() {
                            let dialog = rfd::AsyncFileDialog::new().add_filter("vomora cast template", &["json"]).pick_file();
                            state.template_picker = Some(TemplateFilePicker {
                                action: TemplateFileAction::Import, task: AsyncComputeTaskPool::get().spawn(dialog),
                            });
                        }
                        if ui.add_enabled(selected.is_some(), egui::Button::new(tr("匿名ひな型を書き出す", "Export anonymous template"))).clicked()
                            && let Some(preset) = selected.as_ref().and_then(|name| state.preset_book.find(name))
                        {
                            let dialog = rfd::AsyncFileDialog::new().add_filter("vomora cast template", &["json"])
                                .set_file_name("vomora-cast-template.json").save_file();
                            state.template_picker = Some(TemplateFilePicker {
                                action: TemplateFileAction::Export(PortableCast::from_saved(&preset.setup)),
                                task: AsyncComputeTaskPool::get().spawn(dialog),
                            });
                        }
                    });
                    ui.small(tr("共有されるのは役番号・配置・視点だけです。名前・メモ・素材のパス・声・台本・キーは含みません。",
                        "Only role numbers, arrangement, and the camera shot are shared. No names, notes, asset paths, voices, scripts, or keys."));
                    if let Some(draft) = state.portable_draft.as_ref() {
                        let mut choose = None;
                        let slots = std::iter::once(0).chain(draft.layout.partner_slots.iter().copied());
                        for ((index, slot), path) in slots.enumerate().zip(&draft.paths) {
                            let role = dialogue::speaker_label(slot);
                            let filename = path.as_ref().and_then(|p| p.file_name()).map(|name| name.to_string_lossy());
                            if ui.button(format!("{role}: {}", filename.as_deref().unwrap_or(tr("VRMを選ぶ", "Choose VRM")))).clicked() {
                                choose = Some(index);
                            }
                        }
                        if let Some(index) = choose {
                            let task = rfd::AsyncFileDialog::new().add_filter("VRM avatar", &["vrm"]).pick_file();
                            state.template_picker = Some(TemplateFilePicker {
                                action: TemplateFileAction::SetRole(index), task: AsyncComputeTaskPool::get().spawn(task),
                            });
                        }
                        let setup = draft.to_local_set(dialogue_voices);
                        ui.add(egui::TextEdit::singleline(&mut state.preset_draft).char_limit(MAX_PRESET_NAME_CHARS)
                            .hint_text(tr("ひな型から作る新規名", "New preset name from template")));
                        ui.horizontal_wrapped(|ui| {
                            let name = state.preset_draft.trim().to_owned();
                            if ui.add_enabled(setup.is_some() && !name.is_empty(),
                                egui::Button::new(tr("別名で保存", "Save as new preset"))).clicked()
                                && let Some(setup) = setup
                            {
                                let result = state.edit_book(|book| {
                                    book.check_new_name(&name, None)?;
                                    let active = book.active.clone();
                                    book.store(&name, setup, false)?;
                                    book.active = active;
                                    Ok(())
                                });
                                state.save_status = Some(result.err().unwrap_or(SaveStatus::Saved));
                                if matches!(state.save_status, Some(SaveStatus::Saved)) {
                                    state.portable_draft = None;
                                    state.preset_selection = Some(name);
                                    state.preset_draft.clear();
                                }
                            }
                            if ui.button(tr("ひな型を閉じる", "Close template")).clicked() { state.portable_draft = None; }
                        });
                    }
                });
                if let Some(name) = selected.as_deref() {
                    if state.memo_target.as_deref() != Some(name) {
                        state.memo_target = Some(name.into());
                        state.memo_draft = state.preset_book.find(name).map(|p| p.memo.clone()).unwrap_or_default();
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut state.memo_draft).char_limit(MAX_PRESET_MEMO_CHARS)
                            .hint_text(tr("用途メモ（例：OBSあり）", "Optional note (e.g. Includes OBS)")));
                        let memo = state.memo_draft.trim().to_owned();
                        let changed = state.preset_book.find(name).is_some_and(|p| p.memo != memo);
                        if ui.add_enabled(changed && valid_memo(&memo), egui::Button::new(tr("メモを保存", "Save note"))).clicked() {
                            let result = state.edit_book(|book| book.set_memo(name, &memo));
                            state.save_status = Some(result.err().unwrap_or(SaveStatus::Saved));
                        }
                    });
                }
                if let Some(name) = state.pending_delete.clone() {
                    ui.label(format!("{} 「{name}」?", tr("削除するプリセット:", "Preset to delete:")));
                    if state.preset_book.restore_on_start && state.preset_book.active.as_deref() == Some(&name) {
                        ui.small(tr(
                            "次回は共演プリセットを復元せず、通常のアバター設定で起動します。",
                            "Next launch uses the usual avatar settings without restoring a cast preset.",
                        ));
                    }
                    ui.small(tr("VRMファイルや現在の舞台は変更しません。", "VRM files and the current stage are unchanged."));
                    ui.horizontal(|ui| {
                        if ui.button(tr("確定して削除", "Confirm deletion")).clicked() {
                            match state.edit_book(|book| book.remove(&name)) {
                                Ok(undo) => {
                                    state.live_preset.remove(&name);
                                    if state.preset_selection.as_deref() == Some(&name) {
                                        state.preset_selection = None;
                                    }
                                    state.pending_delete = None;
                                    state.deleted_preset = Some(undo);
                                    state.save_status = Some(SaveStatus::Saved);
                                }
                                Err(status) => state.save_status = Some(status),
                            }
                        }
                        if ui.button(tr("戻る", "Back")).clicked() { state.pending_delete = None; }
                    });
                }
            });
        });
        ui.small(tr(
            "復元がオンなら最後に保存・適用したプリセットを次回起動で使用します。台本、会話履歴、APIキーは含みません。",
            "When restore is enabled, the last saved or applied preset is used on launch. Scripts, chat history, and API keys are excluded.",
        ));
        if state.unavailable_lead {
            ui.label(tr("保存した主役VRMが見つかりません。再選択してください。",
                "The saved lead VRM is missing. Select it again."));
        }
        if !state.failed_switch_roles.is_empty() && matches!(state.save_status, Some(SaveStatus::LoadFailed | SaveStatus::MissingAsset)) {
            ui.label(format!("{}: {}", tr("準備できなかった役", "Roles not ready"), state.failed_switch_roles.join(", ")));
        }
        for &(slot, problem) in &state.load_problems {
            ui.small(format!("{}: {}", dialogue::speaker_label(slot), problem.label(language)));
        }
        let retry_slot = state.retry_guests.keys().copied().find(|slot| {
            ui.push_id(("retry-cast-slot", slot), |ui| ui.add_enabled(
                !cast_locked && !other_switch_pending && !state.switching() && state.loading_count() == 0,
                egui::Button::new(format!("{} {}", tr("時間切れの枠を再試行:", "Retry timed-out slot:"), dialogue::speaker_label(*slot)))
            ).clicked()).inner
        });
        if let Some(slot) = retry_slot { state.retry_timed_out_guest(slot); }
        if let Some(status) = state.save_status {
            ui.label(match status {
                SaveStatus::Saved => tr("共演セットを保存しました。", "Cast setup saved."),
                SaveStatus::Unreadable => tr(
                    "共演セットを読めません。保存済みデータは変更していません。",
                    "Could not read the saved cast setup. The existing file was not changed.",
                ),
                SaveStatus::SaveFailed => tr("共演セットの保存に失敗しました。", "Could not save the cast setup."),
                SaveStatus::NameRequired => tr("名前を確認してください。", "Enter a valid preset name."),
                SaveStatus::NameExists => tr("同じ名前があります。別名か上書きを選んでください。",
                    "That name is taken. Choose another name or update the selected preset."),
                SaveStatus::LoadingPreset => tr("プリセットのVRMを読み込み中…", "Loading preset avatars…"),
                SaveStatus::CancelledPreset => tr("切り替えを中止しました。現在の舞台はそのままです。",
                    "Switch cancelled. The current cast is unchanged."),
                SaveStatus::AppearanceLoading => tr("二人の外見を準備中です。元の舞台を維持します。", "Staging two appearances. The current cast stays visible."),
                SaveStatus::AppearanceApplied => tr("外見だけを交換しました。", "Appearances swapped; cast roles are unchanged."),
                SaveStatus::Applied => tr("プリセットを切り替えました。", "Cast preset applied."),
                SaveStatus::MissingAsset => tr("VRMが見つかりません。現在のセットは変更していません。",
                    "A VRM file is missing. The current cast was kept."),
                SaveStatus::TemplateLoaded => tr("ひな型を開きました。役のVRMを設定して別名保存してください。",
                    "Template opened. Assign VRMs to the roles, then save as a new preset."),
                SaveStatus::TemplateExported => tr("匿名ひな型を書き出しました。", "Anonymous template exported."),
                SaveStatus::TemplateFileFailed => tr("ファイルを扱えませんでした。既存ファイルは変更していません。",
                    "Could not use the file. Existing files were not changed."),
                SaveStatus::Recovered => tr("設定は復旧しました。使うにはプリセットを切り替えてください。",
                    "Settings restored. Apply a preset when ready."),
                SaveStatus::RecoveryFailed => tr("復旧できませんでした。現在のファイルは変更していません。",
                    "Could not restore the backup. The current file was not changed."),
                SaveStatus::RelinkLoading => tr("再リンクするVRMを確認中…", "Checking the replacement VRM…"),
                SaveStatus::RelinkFailed => tr(
                    "VRMを再リンクできませんでした。保存済みのセットは変更していません。",
                    "Could not relink the VRM. The saved preset was kept.",
                ),
                SaveStatus::LoadFailed => tr(
                    "VRMを準備できませんでした。現在の舞台と次回起動の設定は変更していません。",
                    "Could not prepare all preset avatars. The current cast and startup selection were kept.",
                ),
                SaveStatus::WriteDisabled => tr(
                    "VRM指定起動中は共演セットの読み書きを行いません。",
                    "Cast setup is not read or written when a VRM is specified at launch.",
                ),
            });
        }
    });
    audition
}

fn host_distance_label(position: Vec3, language: UiLanguage) -> String {
    let direction = if position.x < -0.005 { language.text("左", "left") }
        else if position.x > 0.005 { language.text("右", "right") }
        else { language.text("中央", "center") };
    format!("{}: {:.2} · {direction}", language.text("司会者からの距離（舞台単位）", "Distance from host (stage units)"), position.length())
}

fn show_reorder_controls(ui: &mut egui::Ui, stage: &mut Stage, language: UiLanguage) -> Option<(egui::Id, bool)> {
    let slot = stage.selected_slot;
    let index = stage.members.iter().position(|member| member.slot == slot)?;
    let label = slot_display_label(slot, stage.members[index].display_name());
    Some(ui.push_id(("cast-reorder-slot", slot), |ui| ui.horizontal(|ui| {
        let anchor = ui.selectable_label(true, label);
        let earlier = ui.add_enabled(index > 0, egui::Button::new(language.text("並びを前へ", "Move earlier")));
        let later = ui.add_enabled(index + 1 < stage.members.len(),
            egui::Button::new(language.text("並びを後ろへ", "Move later")));
        let step = if earlier.clicked() { -1 } else if later.clicked() { 1 } else { 0 };
        let changed = step != 0 && reorder_member(&mut stage.members, index, step);
        if changed { anchor.request_focus(); }
        (anchor.id, changed)
    }).inner).inner)
}

fn stage_axis_name(axis: usize, language: UiLanguage) -> &'static str {
    match axis {
        0 => language.text("X 左右","X horizontal"),
        1 => language.text("Y 高さ","Y height"),
        _ => language.text("Z 奥行き","Z depth"),
    }
}

fn stage_position_slider(ui: &mut egui::Ui, axis: usize, value: &mut f32, language: UiLanguage)
    -> (egui::Response, String)
{
    let label = stage_axis_name(axis,language);
    let response = ui.add(egui::Slider::new(value,-5.0..=5.0).text(label)
        .step_by(0.02).fixed_decimals(2));
    // Readable focus feedback and slider accessibility share the same label and value.
    let readout = format!("{label}: {:.2}",*value);
    if response.has_focus() {
        ui.small(&readout).labelled_by(response.id);
    }
    (response,readout)
}

#[test]
fn v0500_keyboard_position_axis_and_value_share_the_same_focus_readout() {
    let ctx = egui::Context::default();
    let mut value = 0.0_f32;
    let mut readout = String::new();
    let mut id = None;
    let input = |event: Option<egui::Event>| egui::RawInput {
        screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(600.0,300.0))),
        events:event.into_iter().collect(),..Default::default()
    };
    let _ = ctx.run_ui(input(None),|ui| {
        let (response,_) = stage_position_slider(ui,1,&mut value,UiLanguage::Japanese);
        id = Some(response.id);
    });
    ctx.memory_mut(|mem| mem.request_focus(id.unwrap()));
    let _ = ctx.run_ui(input(Some(egui::Event::Key {key:egui::Key::ArrowRight,
        physical_key:Some(egui::Key::ArrowRight),pressed:true,repeat:false,modifiers:egui::Modifiers::NONE})),|ui| {
        let (_, label) = stage_position_slider(ui,1,&mut value,UiLanguage::Japanese);
        readout = label;
    });
    assert!(value > 0.0);
    assert_eq!(readout,format!("Y 高さ: {value:.2}"));
}

fn show_position_editor(ui: &mut egui::Ui, stage: &mut Stage, language: UiLanguage) {
    if stage.position_edit.is_none() {
        if let Some(candidate) = stage.selected_position_edit()
            && ui.button(language.text("選んだ役の座標を編集", "Edit selected role position")).clicked()
        { stage.position_edit = Some(candidate); }
        return;
    }
    if stage.position_editor_focused
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        stage.cancel_position_edit();
        return;
    }
    let Some(draft) = stage.position_edit.as_mut() else { return; };
    let (changed, focused) = ui.push_id(("cast-position-edit", draft.slot), |ui| {
        let title = ui.label(format!("{}: {}", language.text("編集中の役", "Editing role"),
            dialogue::speaker_label(draft.slot)));
        let mut changed = false;
        let mut focused = title.has_focus();
        for (axis, offset) in [&mut draft.offset.x,&mut draft.offset.y,&mut draft.offset.z].into_iter().enumerate() {
            let (field,_) = stage_position_slider(ui,axis,offset,language);
            focused |= field.has_focus() || field.lost_focus();
            changed |= field.changed();
        }
        (changed, focused)
    }).inner;
    if changed { stage.layout_revision = stage.layout_revision.wrapping_add(1); }
    let apply = ui.button(language.text("座標を確定", "Apply position"));
    let cancel = ui.button(language.text("座標編集を取り消す", "Discard position edit"));
    stage.position_editor_focused = focused || apply.has_focus() || cancel.has_focus();
    let escape = stage.position_editor_focused && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    if escape || cancel.clicked() { stage.cancel_position_edit(); }
    else if apply.clicked() { stage.apply_position_edit(); }
}

fn role_label(set: &CastSet, slot: usize) -> String {
    let name = if slot == 0 { Some(set.lead_name.as_str()) } else {
        set.members.iter().find(|m| m.slot == slot).map(|m| m.display_name.as_str())
    };
    let number = dialogue::speaker_label(slot);
    match name.filter(|v| !v.is_empty()) {
        Some(name) => format!("#{number} {name}"),
        None => format!("#{number}"),
    }
}

pub(super) fn poll_switch(
    mut commands: Commands,
    server: Res<AssetServer>,
    asset_root: Res<VrmAssetRoot>,
    initialized: Query<(), With<Initialized>>,
    mut avatar: ResMut<AvatarState>,
    mut camera: ResMut<AvatarCamera>,
    mut settings: ResMut<AppSettings>,
    chat: Res<ChatState>,
    show: Res<PendingShowPresetApply>,
    mut stage: ResMut<Stage>,
) {
    if stage.live_preset.startup.is_some() {
        let finished = stage.loading_count() == 0 && avatar.handle.is_none()
            && avatar.pending_path.is_none() && avatar.pending_entity.is_none();
        let failed = stage.failed != 0;
        stage.live_preset.finish_startup(avatar.path.as_deref(), finished, failed);
    }
    if std::mem::take(&mut stage.cancel_switch) {
        cancel_staged_switch(&mut stage, &mut commands);
        return;
    }
    if show.preset.is_some() || dialogue::is_running(&chat) || chat.roleplay.busy()
        || chat.pending.is_some() || chat.speech_pending.is_some() || chat.stt_pending.is_some()
    {
        return;
    }
    if stage.appearance_swap.is_some() {
        poll_appearance(&mut stage, &mut commands, &server, &initialized, asset_root.0.as_deref());
        return;
    }
    let Some(mut pending) = stage.pending_switch.take() else { return; };
    let set = &pending.preset.setup;
    match pending.phase {
        SwitchPhase::Preflight => {
            let paths = std::iter::once((0, &set.lead_path))
                .chain(set.members.iter().map(|m| (m.slot, &m.path)));
            let missing: Vec<_> = paths.clone().filter(|(_, path)| !path.is_file()).map(|(slot, _)| slot).collect();
            for &slot in &missing { stage.note_load_problem(slot, LoadProblem::Missing); }
            stage.failed_switch_roles = missing.into_iter().map(|slot| role_label(set, slot)).collect();
            if !stage.failed_switch_roles.is_empty() {
                stage.save_status = Some(SaveStatus::MissingAsset);
                return;
            }
            // Keep the original enumerate index for guest positioning even when reusing the lead.
            let candidates = paths.enumerate().filter_map(|(index, (slot, path))| {
                let reuse = slot == 0 && !avatar.entities.is_empty() && reusable_lead(avatar.path.as_deref(), path);
                (!reuse).then_some((index, slot, path.as_path()))
            });
            let aliases = match preflight_cast_assets(asset_root.0.as_deref(), candidates) {
                Ok(aliases) => aliases,
                Err(failed) => {
                    stage.failed_switch_roles = failed.iter().map(|(slot, _)| role_label(set, *slot)).collect();
                    for (slot, problem) in failed { stage.note_load_problem(slot, problem); }
                    stage.save_status = Some(SaveStatus::LoadFailed);
                    return;
                }
            };
            for (index, slot, alias) in aliases {
                let handle = server.load::<VrmAsset>(alias);
                let entity = if slot == 0 {
                    let entity = super::spawn_vrm_entity(&mut commands, handle.clone(), Visibility::Hidden);
                    commands.entity(entity).insert(Partner); // Keep lead-only systems on the live root.
                    entity
                } else {
                    commands.spawn((
                        Partner, VrmHandle(handle.clone()), Visibility::Hidden, member_position(set.layout, index - 1, set.members.len()),
                    )).id()
                };
                pending.staged.push(StagedRole { slot, entity, handle });
            }
            pending.phase = SwitchPhase::Staging;
            pending.since = Instant::now();
        }
        SwitchPhase::Staging => {
            let states = candidate_observations(&pending.staged, &server, &initialized, pending.since.elapsed() > LOAD_TIMEOUT);
            let readiness = switch_readiness(states.iter().map(|(slot, ready, problem)| (*slot, *ready, problem.is_some())), false);
            match readiness {
                SwitchReadiness::Waiting => {}
                SwitchReadiness::Failed(slots) => {
                    for (slot, _, problem) in states { if let Some(problem) = problem { stage.note_load_problem(slot, problem); } }
                    stage.failed_switch_roles = slots.into_iter().map(|slot| role_label(set, slot)).collect();
                    for role in pending.staged.drain(..) { commands.entity(role.entity).try_despawn(); }
                    stage.save_status = Some(SaveStatus::LoadFailed);
                    return;
                }
                SwitchReadiness::Ready => {
                    // No live or persistent changes until ALL candidate roots
                    // have initialized. No second asynchronous asset load.
                    if avatar.handle.is_some() || avatar.pending_path.is_some() || avatar.picker.is_some() {
                        for role in pending.staged.drain(..) { commands.entity(role.entity).try_despawn(); }
                        stage.save_status = Some(SaveStatus::LoadFailed);
                        return;
                    }
                    let saved = cast_set_path().and_then(|path| {
                        let mut book = PresetBook::read(&path).ok()?;
                        book.remember(&pending.preset.name).ok()?;
                        book.write(&path).ok()?;
                        Some(book)
                    });
                    // If the preset file became unwriteable, keep both live
                    // and saved selections rather than applying a partial transaction.
                    let Some(book) = saved else {
                        for role in pending.staged.drain(..) { commands.entity(role.entity).try_despawn(); }
                        stage.save_status = Some(SaveStatus::SaveFailed);
                        return;
                    };
                    for member in stage.members.drain(..) { commands.entity(member.entity).try_despawn(); }
                    stage.role_b = None;
                    stage.away.clear();
                    stage.position_offsets.clear();
                    stage.cancel_position_edit();
                    stage.remove = None;
                    stage.restore(set.clone(), &mut settings, &mut camera);
                    stage.requests.clear();
                    stage.retry_guests.clear();
                    stage.guest_static_assets.clear();
                    stage.unavailable_lead = false;
                    for role in pending.staged.drain(..) {
                        if role.slot == 0 {
                            // Keep the ready candidate hidden until the primary monitor commits
                            // the promotion and retirement of the former root together.
                            avatar.pending_entity = Some(role.entity);
                            avatar.pending_path = Some(set.lead_path.clone());
                            avatar.handle = Some(role.handle);
                        } else if let Some(member) = set.members.iter().find(|m| m.slot == role.slot) {
                            stage.members.push(Member {
                                entity: role.entity, path: member.path.clone(),
                                name: member.path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                                display_name: member.display_name.clone(), slot: role.slot, voice: member.voice.clone(),
                                temporarily_muted: false,
                            });
                        }
                    }
                    stage.role_b = set.role_b_slot.and_then(|slot| stage.members.iter().find(|m| m.slot == slot))
                        .or_else(|| stage.members.first()).map(|m| m.entity);
                    stage.desired_b_slot = None;
                    stage.layout_revision = stage.layout_revision.wrapping_add(1);
                    stage.preset_book = book;
                    stage.live_preset.applied(&pending.preset.name);
                    stage.save_status = Some(SaveStatus::Applied);
                    return;
                }
            }
        }
    }
    stage.pending_switch = Some(pending);
}

pub(super) fn poll(
    mut commands: Commands,
    server: Res<AssetServer>,
    asset_root: Res<VrmAssetRoot>,
    initialized: Query<(), With<Initialized>>,
    mut stage: ResMut<Stage>,
) {
    if let Some(chosen) = stage.template_picker.as_mut().and_then(|work| block_on(poll_once(&mut work.task)))
        && let Some(work) = stage.template_picker.take()
        && let Some(file) = chosen
    {
        match work.action {
            TemplateFileAction::Import => match PortableCast::read(file.path()) {
                Ok(layout) => {
                    stage.portable_draft = Some(PortableDraft::from_layout(layout));
                    stage.save_status = Some(SaveStatus::TemplateLoaded);
                }
                Err(()) => stage.save_status = Some(SaveStatus::TemplateFileFailed),
            },
            TemplateFileAction::Export(layout) => {
                stage.save_status = Some(if layout.write_new(file.path()).is_ok() {
                    SaveStatus::TemplateExported
                } else {
                    SaveStatus::TemplateFileFailed
                });
            }
            TemplateFileAction::SetRole(index) => {
                let path = file.path();
                if path.is_absolute() && path.is_file() && vrm_load_rejection(path, false).is_none()
                    && let Some(slot) = stage.portable_draft.as_mut().and_then(|draft| draft.paths.get_mut(index))
                {
                    *slot = Some(path.to_path_buf());
                } else {
                    stage.save_status = Some(SaveStatus::TemplateFileFailed);
                }
            }
        }
    }
    if let Some(chosen) = stage.relink_picker.as_mut().and_then(|work| block_on(poll_once(&mut work.picker)))
        && let Some(work) = stage.relink_picker.take()
        && let Some(file) = chosen
    {
        let path = file.path().to_path_buf();
        if path.is_absolute() && path.is_file() && vrm_load_rejection(&path, false).is_none()
            && let Ok(alias) = cast_asset_path(asset_root.0.as_deref(), &path)
        {
            let handle = server.load::<VrmAsset>(alias);
            stage.relink_asset = Some(PendingRelinkAsset {
                preset_name: work.preset_name, slot: work.slot, expected: work.expected, path,
                handle, since: Instant::now(),
            });
            stage.save_status = Some(SaveStatus::RelinkLoading);
        } else {
            stage.save_status = Some(SaveStatus::RelinkFailed);
        }
    }
    if let Some(work) = stage.relink_asset.take() {
        if server.is_loaded_with_dependencies(work.handle.id()) {
            let result = stage.edit_book(|book| book.relink(&work.preset_name, work.slot, &work.expected, work.path));
            stage.save_status = Some(result.err().unwrap_or(SaveStatus::Saved));
        } else if work.since.elapsed() > LOAD_TIMEOUT
            || matches!(server.get_load_state(work.handle.id()), Some(LoadState::Failed(_)))
            || matches!(server.get_recursive_dependency_load_state(work.handle.id()), Some(RecursiveDependencyLoadState::Failed(_)))
        {
            stage.save_status = Some(SaveStatus::RelinkFailed);
        } else {
            stage.relink_asset = Some(work);
        }
    }
    if std::mem::take(&mut stage.cancel_loading) {
        stage.cancel_guest_additions(&mut commands);
    }
    if let Some(entity) = stage.remove.take() {
        if stage.remove_ready_actor(entity) {
            commands.entity(entity).try_despawn();
        }
    }
    if let Some(pending) = stage.restore_guest_title.as_mut()
        && let Some(title) = block_on(poll_once(&mut pending.task))
        && let Some(pending) = stage.restore_guest_title.take() {
        let applied = stage.members.iter_mut().find(|member| member.slot == pending.slot
            && member.entity == pending.actor && member.path == pending.path
            && member.display_name == pending.expected_name)
            .is_some_and(|member| apply_model_title(&mut member.display_name, title.as_deref()));
        if !applied { stage.title_restore_note = Some("title_not_restored"); }
    }
    if !stage.guest_static_assets.is_empty() {
        let stage = &mut *stage;
        stage.guest_static_assets.retain(|path, _| stage.members.iter().any(|member| &member.path == path));
    }
    if let Some(picker) = stage.picker.as_mut()
        && let Some(selected) = block_on(poll_once(picker))
    {
        stage.picker = None;
        if let Some(selected) = selected {
            let paths = selected.into_iter().map(|file| file.path().to_path_buf()).collect::<Vec<_>>();
            stage.import_review_task = Some(AsyncComputeTaskPool::get().spawn(async move {
                paths.into_iter().map(|path| CastImportReview {
                    result: super::vrm_metadata::review_import(&path), path,
                }).collect()
            }));
        }
    }
    if let Some(task) = stage.import_review_task.as_mut()
        && let Some(rows) = block_on(poll_once(task)) {
        stage.import_review_task = None;
        stage.import_review_rows = rows;
    }
    if let Some(pending) = stage.loading.as_ref() {
        let id = pending.handle.id();
        let entity = pending.member.entity;
        let ready = initialized.contains(entity) && server.is_loaded_with_dependencies(id);
        let problem = observed_load_problem(
            matches!(server.get_load_state(id), Some(LoadState::Failed(_))),
            matches!(server.get_recursive_dependency_load_state(id), Some(RecursiveDependencyLoadState::Failed(_))),
            ready, pending.since.elapsed() > LOAD_TIMEOUT,
        );
        let readiness = super::primary_vrm_readiness(ready, ready, problem.is_some(), false);
        if readiness == super::PrimaryVrmReadiness::Waiting { return; }
        let failed_path = stage.settle_guest_observation(&mut commands, entity, readiness, problem);
        if let Some(path) = failed_path {
            if super::vrm_metadata::is_legacy_vrm(&path) { stage.legacy_failed += 1; }
        }
    }
    // Start at most one model per frame and wait until it is initialized
    // before starting the next. Never remove ready actors on a load failure.
    let Some(request) = stage.requests.pop_front() else {
        stage.desired_b_slot = None;
        if !stage.members.iter().any(|member| member.slot == stage.selected_slot) {
            stage.selected_slot = 0;
        }
        return;
    };
    let insert_at_front = match &request {
        Request::New(_) => stage.add_at_front,
        Request::Retry(retry) => retry.insert_at_front,
        Request::Restore(_) => false,
    };
    let (path, slot, display_name, voice) = match request {
        Request::Restore(saved) | Request::Retry(RetryGuest { member: saved, .. }) =>
            (saved.path, saved.slot, saved.display_name, saved.voice),
        Request::New(path) => {
            let slot = stage.next_slot.max(2);
            let Some(next_slot) = slot.checked_add(1) else {
                stage.failed += 1;
                return;
            };
            stage.next_slot = next_slot;
            (path, slot, String::new(), dialogue::ActorVoice::new(slot))
        }
    };
    let failure = if vrm_load_rejection(&path, false).is_some() { Some(LoadProblem::Invalid) }
        else if !path.is_file() { Some(LoadProblem::Missing) } else { None };
    if let Some(problem) = failure {
        stage.note_load_problem(slot, problem);
        stage.failed += 1;
        return;
    }
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    // The paths originate in the picker, the current A, or the explicitly saved local set.
    let alias = match cast_asset_path(asset_root.0.as_deref(), &path) {
        Ok(alias) => alias,
        Err(problem) => {
            stage.note_load_problem(slot, problem);
            stage.failed += 1;
            return;
        }
    };
    let handle = stage.guest_asset(&path, || server.load::<VrmAsset>(alias));
    let entity = spawn_guest_asset(&mut commands, handle.clone(), member_position(stage.layout, stage.members.len(), stage.members.len() + 1));
    stage.loading = Some(Pending {
        insert_at_front,
        member: Member {
            entity,
            path,
            name,
            display_name,
            slot,
            voice,
            temporarily_muted: false,
        },
        handle,
        since: Instant::now(),
    });
}

impl Stage {
    fn remove_ready_actor(&mut self, entity: Entity) -> bool {
        let Some(index) = self.members.iter().position(|member| member.entity == entity) else {
            return false;
        };
        if self.selected_slot == self.members[index].slot {
            // Use the visible layout before removal, including a mirrored row or host-centered stage.
            let mut order = std::iter::once((0, 0.0)).chain(self.members.iter().enumerate()
                .map(|(index, member)| (member.slot, self.layout.guest_x(index))))
                .collect::<Vec<_>>();
            order.sort_by(|a, b| a.1.total_cmp(&b.1));
            if let Some(idx) = order.iter().position(|(slot, _)| *slot == self.selected_slot) {
                self.selected_slot = order.get(idx + 1)
                    .or_else(|| idx.checked_sub(1).and_then(|left| order.get(left)))
                    .map_or(0, |(slot, _)| *slot);
            }
        }
        let removed = self.members.remove(index);
        self.away.remove(&entity);
        self.position_offsets.remove(&removed.slot);
        if self.position_edit.is_some_and(|draft| draft.entity == entity) { self.cancel_position_edit(); }
        self.front_inserted = self.front_inserted.saturating_sub(usize::from(index < self.front_inserted));
        self.layout_revision = self.layout_revision.wrapping_add(1);
        if self.role_b == Some(entity) {
            self.role_b = self.members.first().map(|member| member.entity);
        }
        true
    }

    fn finish_guest_candidate(&mut self, commands: &mut Commands, observed: Entity, readiness: super::PrimaryVrmReadiness) -> Option<PathBuf> {
        use super::PrimaryVrmReadiness;
        if readiness == PrimaryVrmReadiness::Waiting
            || self.loading.as_ref().is_none_or(|pending| pending.member.entity != observed) {
            return None;
        }
        let pending = self.loading.take()?;
        if readiness == PrimaryVrmReadiness::Failed {
            commands.entity(pending.member.entity).try_despawn();
            self.failed += 1;
            return Some(pending.member.path);
        }
        let entity = pending.member.entity;
        let index = if pending.insert_at_front { self.front_inserted.min(self.members.len()) } else { self.members.len() };
        commands.entity(entity).insert(member_position(self.layout, index, self.members.len() + 1));
        if self.desired_b_slot == Some(pending.member.slot) {
            self.role_b = Some(entity);
            self.desired_b_slot = None;
        } else {
            self.role_b.get_or_insert(entity);
        }
        self.guest_static_assets.insert(pending.member.path.clone(), pending.handle);
        self.members.insert(index, pending.member);
        if pending.insert_at_front { self.front_inserted = index + 1; }
        self.layout_revision = self.layout_revision.wrapping_add(1);
        self.completed += 1;
        None
    }
}

fn spawn_guest_asset(commands: &mut Commands, handle: Handle<VrmAsset>, transform: Transform) -> Entity {
    commands.spawn((Partner, VrmHandle(handle), Visibility::Hidden, transform)).id()
}

fn floor_correction(rest_root: &RestWorldTransform, feet: [Option<Vec3>; 2]) -> Option<f32> {
    let root_y = rest_root.translation().y;
    let [Some(left), Some(right)] = feet else { return None; };
    let (a, b) = (left.y - root_y, right.y - root_y);
    if !left.is_finite() || !right.is_finite() || !a.is_finite() || !b.is_finite()
        || a.abs().max(b.abs()) > 0.35 || (a - b).abs() > 0.25 { return None; }
    Some(-a.min(b))
}

fn member_position(layout: CastLayout, index: usize, extras: usize) -> Transform {
    Transform::from_translation(layout.guest_position(index,extras))
}

pub(super) fn apply_layout(
    stage: Res<Stage>,
    mut partners: Query<&mut Transform, With<Partner>>,
    foot_bones: Query<(&RestWorldTransform, Option<&LeftToesBoneEntity>, Option<&RightToesBoneEntity>,
        Option<&LeftFootBoneEntity>, Option<&RightFootBoneEntity>), With<Partner>>,
    rest: Query<&RestGlobalTransform>,
    mut applied: Local<Option<u64>>,
) {
    if *applied == Some(stage.layout_revision) {
        return;
    }
    for (index, member) in stage.on_stage_members().enumerate() {
        if let Ok(mut transform) = partners.get_mut(member.entity) {
            let mut position = stage.proposed_position(index, member);
            if stage.align_guest_floor
                && let Ok((root, lt, rt, lf, rf)) = foot_bones.get(member.entity) {
                let world = |entity: Entity| rest.get(entity).ok().map(|t| t.translation());
                let left = lt.and_then(|e| world(e.0)).or_else(|| lf.and_then(|e| world(e.0)));
                let right = rt.and_then(|e| world(e.0)).or_else(|| rf.and_then(|e| world(e.0)));
                position.y += floor_correction(root, [left, right]).unwrap_or(0.0);
            }
            transform.translation = position;
        }
    }
    *applied = Some(stage.layout_revision);
}

#[derive(Clone, Copy)]
pub(super) struct FloorLift {
    base_y: f32,
    applied_y: f32,
}

fn lift_for_floor(root_y: f32, feet: [Option<f32>; 2], previous: Option<FloorLift>,
    enabled: bool) -> Option<FloorLift> {
    let owned = previous.filter(|value| (value.applied_y - root_y).abs() <= 1e-4);
    let base_y = owned.map_or(root_y, |value| value.base_y);
    if !enabled { return owned.map(|_| FloorLift { base_y, applied_y:base_y }); }
    let [Some(left), Some(right)] = feet else { return owned.map(|_| FloorLift { base_y, applied_y:base_y }); };
    if ![root_y,left,right].iter().all(|v| v.is_finite()) { return None; }
    let already = root_y - base_y;
    let raw_floor_gap = left.min(right) - already;
    // Degenerate rigs are not silently pulled around by the floor guide.
    let lift = if (-0.15..0.0).contains(&raw_floor_gap) { -raw_floor_gap } else { 0.0 };
    Some(FloorLift { base_y, applied_y:base_y + lift })
}

pub(super) fn guard_guest_floor(
    stage: Res<Stage>,
    feet: Query<(Entity, Option<&LeftToesBoneEntity>, Option<&RightToesBoneEntity>,
        Option<&LeftFootBoneEntity>, Option<&RightFootBoneEntity>), (With<Partner>, With<Initialized>)>,
    mut transforms: ParamSet<(
        bevy::transform::helper::TransformHelper,
        Query<&mut Transform, (With<Partner>, Without<ChildOf>)>,
    )>,
    mut previous: Local<HashMap<Entity, FloorLift>>,
) {
    previous.retain(|entity, _| feet.contains(*entity));
    if !stage.prevent_floor_sink && previous.is_empty() { return; }
    for (actor, lt, rt, lf, rf) in &feet {
        let enabled = stage.prevent_floor_sink && stage.is_active_partner(actor);
        if !enabled && !previous.contains_key(&actor) { continue; }
        let samples = {
            let helper = transforms.p0();
            let y = |entity| helper.compute_global_transform(entity).ok().map(|t| t.translation().y);
            [lt.and_then(|e| y(e.0)).or_else(|| lf.and_then(|e| y(e.0))),
                rt.and_then(|e| y(e.0)).or_else(|| rf.and_then(|e| y(e.0)))]
        };
        let mut roots = transforms.p1();
        let Ok(mut root) = roots.get_mut(actor) else { continue; };
        if let Some(next) = lift_for_floor(root.translation.y, samples, previous.get(&actor).copied(), enabled) {
            if (root.translation.y - next.applied_y).abs() > 1e-5 { root.translation.y = next.applied_y; }
            if enabled && (next.base_y - next.applied_y).abs() > 1e-5 { previous.insert(actor, next); }
            else { previous.remove(&actor); }
        }
    }
}

pub(super) fn visibility(
    stage: Res<Stage>,
    view: Res<AvatarViewMode>,
    mut partners: Query<&mut Visibility, With<Partner>>,
    mut last: Local<Option<(u64, bool)>>,
) {
    // Run only after cast/visibility changes; the camera uses just the count
    // and members that are still loading remain hidden.
    let key = (stage.layout_revision, view.first_person);
    if *last == Some(key) {
        return;
    }
    *last = Some(key);
    for member in &stage.members {
        let target = if view.first_person || stage.away.contains(&member.entity) {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        };
        if let Ok(mut visibility) = partners.get_mut(member.entity)
            && *visibility != target
        {
            *visibility = target;
        }
    }
}

#[derive(Default)]
pub(super) struct PartnerMouth {
    active_root: Option<Entity>,
    smoothed: f32,
    touched: HashSet<Entity>,
}

fn partner_mouth_targets(
    map: &ExpressionEntityMap, active: usize, weight: f32,
) -> Vec<(Entity, f32)> {
    let mouth = |name: &bevy_vrm1::prelude::VrmExpression| {
        mouth_vowel_index(&name.0).is_some() || is_generic_mouth_open_expression(&name.0)
    };
    let candidate = map.0.keys()
        .filter(|name| mouth(name))
        .min_by_key(|name| (match mouth_vowel_index(&name.0) {
            Some(index) if index == active => 0, Some(_) => 1, None => 2,
        }, &name.0));
    let mut mapped = HashMap::new();
    for (name, &entity) in map.0.iter().filter(|(name,_)| mouth(name)) {
        let value = if active != 6 && candidate == Some(name) { weight } else { 0.0 };
        let slot: &mut f32 = mapped.entry(entity).or_insert(0.0);
        *slot = (*slot).max(value);
    }
    mapped.into_iter().collect()
}

fn partner_mouth_diff(
    touched: &HashSet<Entity>, next: &[(Entity,f32)],
) -> (Vec<Entity>,HashSet<Entity>) {
    let keeping: HashSet<_> = next.iter().map(|(entity,_)| *entity).collect();
    (touched.difference(&keeping).copied().collect(),keeping)
}

pub(super) fn animate_partner(
    mut commands: Commands,
    time: Res<Time>,
    settings: Res<AppSettings>,
    chat: Res<ChatState>,
    view: Res<AvatarViewMode>,
    stage: Res<Stage>,
    roots: Query<&ExpressionEntityMap, (With<Partner>, With<Initialized>)>,
    applied: Query<(), With<PartnerSpeechWeight>>,
    mut last: Local<PartnerMouth>,
) {
    let speech = chat.visible_speech();
    let root = (!chat.audio_muted && !view.first_person && speech.playback_active())
        .then(|| dialogue::active_actor(&chat).filter(|entity| stage.is_active_partner(*entity))).flatten();
    if last.active_root != root { last.smoothed = 0.0; }
    let targets = root.and_then(|root| roots.get(root).ok()).map_or_else(Vec::new,|map| {
        let active = speech.vowel as usize;
        let desired = if active == 6 { 0.0 } else {
            shape_lip_sync_level(speech.amplitude, settings.lip_sync_gain, settings.lip_sync_floor)
                * settings.lip_sync_max_opening.clamp(0.0,1.0)
        };
        let blend = 1.0 - (-settings.lip_sync_response_hz.clamp(1.0,30.0) * time.delta_secs()).exp();
        last.smoothed += (desired - last.smoothed) * blend.clamp(0.0,1.0);
        partner_mouth_targets(map,active,last.smoothed)
    });
    let (clear,keeping) = partner_mouth_diff(&last.touched,&targets);
    for entity in clear {
        if applied.contains(entity) { commands.entity(entity).remove::<PartnerSpeechWeight>(); }
    }
    for (entity,weight) in targets { commands.entity(entity).insert(PartnerSpeechWeight(weight)); }
    last.touched = keeping;
    last.active_root = root;
}

#[test]
fn v0486_stopped_partner_clears_every_owned_mouth_shape_but_not_other_expressions() {
    use bevy_vrm1::prelude::VrmExpression;
    let mut world = World::new();
    let ids: Vec<_> = (0..5).map(|_| world.spawn_empty().id()).collect();
    let [aa,ih,jaw,blink,other]: [Entity;5] = ids.try_into().unwrap();
    let map = ExpressionEntityMap([
        (VrmExpression::from("aa"), aa),(VrmExpression::from("ih"), ih),
        (VrmExpression::from("mouthOpen"),jaw),(VrmExpression::from("blink"),blink),
    ].into_iter().collect());
    let first: HashMap<_,_> = partner_mouth_targets(&map,0,0.8).into_iter().collect();
    assert_eq!(first.get(&aa),Some(&0.8));
    let second = partner_mouth_targets(&map,1,0.6);
    assert!(second.contains(&(ih,0.6)) && second.contains(&(aa,0.0)));
    let (_, keeping) = partner_mouth_diff(&HashSet::new(),&second);
    let (clear,empty) = partner_mouth_diff(&keeping,&[]);
    assert!(empty.is_empty());
    assert!(clear.contains(&aa) && clear.contains(&ih) && clear.contains(&jaw));
    assert!(!clear.contains(&blink) && !clear.contains(&other));
}

// A position in the cast, not a model asset or list position, seeds the
// phase. The separate component doesn't write or reset manual/speech weights.
pub(super) fn animate_waiting_partner_blink(
    mut commands: Commands,
    time: Res<Time>,
    settings: Res<AppSettings>,
    chat: Res<ChatState>,
    view: Res<AvatarViewMode>,
    stage: Res<Stage>,
    roots: Query<&ExpressionEntityMap, (With<Partner>, With<Initialized>)>,
    existing: Query<(), With<ProceduralBlinkWeight>>,
    mut previous: Local<std::collections::HashSet<Entity>>,
) {
    let mut next = std::collections::HashSet::new();
    if !view.first_person && settings.idle_blink_enabled {
        let speaking = if chat.audio_muted {None} else {dialogue::active_actor(&chat)};
        for member in stage.on_stage_members().filter(|member| Some(member.entity) != speaking) {
            let Ok(map) = roots.get(member.entity) else { continue; };
            let weight = super::avatar_motion::idle_blink_for_slot(time.elapsed_secs_f64(), &settings, member.slot);
            if weight <= 0.0 { continue; }
            let has_combined = map.0.keys().any(|name| name.0.eq_ignore_ascii_case("blink"));
            for (name, &entity) in &map.0 {
                if name.0.eq_ignore_ascii_case("blink") || (!has_combined
                    && (name.0.eq_ignore_ascii_case("blinkLeft") || name.0.eq_ignore_ascii_case("blinkRight")))
                {
                    next.insert(entity);
                    commands.entity(entity).insert(ProceduralBlinkWeight(weight));
                }
            }
        }
    }
    for &entity in previous.difference(&next) {
        if existing.contains(entity) {
            commands.entity(entity).remove::<ProceduralBlinkWeight>();
        }
    }
    *previous = next;
}

fn outline_strokes(high_contrast: bool) -> Vec<egui::Stroke> {
    if high_contrast {
        vec![egui::Stroke::new(7.0, egui::Color32::BLACK), egui::Stroke::new(3.0, egui::Color32::WHITE)]
    } else {
        vec![egui::Stroke::new(1.5, egui::Color32::from_rgb(255, 207, 95))]
    }
}

fn operator_head_point(root: Vec3, observed_head: Option<Vec3>) -> Vec3 {
    observed_head.filter(|point| point.is_finite()).unwrap_or(root + Vec3::Y * 1.5)
}

#[derive(Debug, PartialEq)]
struct EditorGuides {
    grid: bool,
    safe: Option<egui::Rect>,
}

fn stage_guides(operator: bool, open: bool, wide: bool, grid: bool, safe: bool, viewport: egui::Rect) -> EditorGuides {
    let enabled = operator && open && viewport.is_finite() && viewport.is_positive();
    EditorGuides {
        grid: enabled && wide && grid,
        safe: (enabled && safe).then(|| egui::Rect::from_center_size(viewport.center(), viewport.size() * 0.90)),
    }
}

fn paint_stage_guides(
    painter: &egui::Painter,
    guides: EditorGuides,
    grid: impl Iterator<Item = [egui::Pos2; 2]>,
) {
    let stroke = egui::Stroke::new(1.0, egui::Color32::from_white_alpha(140));
    if guides.grid {
        for line in grid { painter.line_segment(line, stroke); }
    }
    if let Some(safe) = guides.safe {
        painter.rect_stroke(safe, 0.0, stroke, egui::StrokeKind::Inside);
    }
}

pub(super) fn show_cast_overlay(
    mut contexts: EguiContexts,
    stage: Res<Stage>,
    avatar: Res<AvatarState>,
    view: Res<AvatarViewMode>,
    chat: Res<ChatState>,
    shot: Res<super::SilentCameraPreview>,
    camera: Single<(&Camera, &GlobalTransform), With<AvatarMainCamera>>,
    window: Single<&Window, With<PrimaryWindow>>,
    bodies: Query<(&GlobalTransform, Option<&HeadBoneEntity>), (With<Vrm>, With<Initialized>)>,
    globals: Query<&GlobalTransform>,
) {
    if (!stage.show_stage_names && !stage.outline_enabled() && !stage.guides_open) || view.first_person {
        return;
    }
    let (lens, camera_pose) = *camera;
    let Some(viewport) = lens.logical_viewport_rect() else { return };
    let Ok(ctx) = contexts.ctx_mut() else { return };
    let scale = window.scale_factor() / ctx.pixels_per_point();
    let pos = |p: Vec2| egui::pos2(p.x * scale, p.y * scale);
    let clip = egui::Rect::from_min_max(pos(viewport.min), pos(viewport.max)).shrink(2.0);
    let painter = ctx
        .layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::new("cast-operator-overlay")))
        .with_clip_rect(clip);
    let wide = !shot.active && shot.actual.is_some_and(|shot| shot.mode == CameraShot::Wide);
    let viewport = egui::Rect::from_min_max(pos(viewport.min), pos(viewport.max));
    let mut guides = stage_guides(true, stage.guides_open, wide, stage.show_floor_grid, stage.show_safe_area,viewport);
    if let Some(rect) = &mut guides.safe {
        let (left,right) = stage.layout.margins.sides();
        rect.min.x = viewport.min.x + left * viewport.width();
        rect.max.x = viewport.max.x - right * viewport.width();
    }
    let grid = super::stage_framing::floor_segments(stage.bounds_in_view(&view))
        .filter_map(|(a, b)| Some([pos(lens.world_to_viewport(camera_pose, a).ok()?),
            pos(lens.world_to_viewport(camera_pose, b).ok()?)]));
    paint_stage_guides(&painter, guides, grid);
    let lead = avatar.entities.last().copied();
    let audible = stage.outline_actor(SpeechOnStage::observe(&chat), lead);
    let actors = lead.into_iter().map(|entity| (entity, 0, stage.primary_display_name()))
        .chain(stage.on_stage_members().map(|member| (member.entity, member.slot, member.display_name())));
    for (entity, slot, name) in actors {
        let Ok((root, head)) = bodies.get(entity) else { continue };
        let head = head.and_then(|head| globals.get(head.0).ok()).map(GlobalTransform::translation);
        let point = operator_head_point(root.translation(), head);
        let Ok(face) = lens.world_to_viewport(camera_pose, point) else { continue };
        if !clip.contains(pos(face)) {
            continue;
        }
        let is_speaker = audible == Some(entity);
        if is_speaker
            && let Ok(feet) = lens.world_to_viewport(camera_pose, root.translation())
            && let Some((low, high)) = super::stage_framing::speaker_outline(face, feet)
        {
            let rect = egui::Rect::from_min_max(pos(low), pos(high));
            for stroke in outline_strokes(stage.contrast_outline) {
                painter.rect_stroke(rect, 5.0, stroke, if stage.contrast_outline {
                    egui::StrokeKind::Middle
                } else {
                    egui::StrokeKind::Inside
                });
            }
        }
        if stage.show_stage_names {
            let name = slot_display_label(slot, name);
            let anchor = pos(face) - egui::vec2(0.0, 19.0);
            let text = painter.layout_no_wrap(
                name, egui::FontId::proportional(14.0), egui::Color32::WHITE,
            );
            let label = egui::Rect::from_center_size(anchor, text.size() + egui::vec2(12.0, 6.0));
            painter.rect_filled(label, 4.0, egui::Color32::from_black_alpha(212));
            painter.galley(anchor - text.size() * 0.5, text, egui::Color32::WHITE);
        }
    }
}

pub(super) fn turn_cast_toward_speaker(
    stage: Res<Stage>,
    view: Res<AvatarViewMode>,
    chat: Res<ChatState>,
    avatar: Res<AvatarState>,
    settings: Res<AppSettings>,
    time: Res<Time>,
    mut bodies: Query<(Entity, &mut Transform, Has<Partner>), (With<Vrm>, With<Initialized>)>,
    mut yaw_state: Local<HashMap<Entity, BodyTurn>>,
) {
    let lead = avatar.entities.last().copied();
    let speaking = if stage.turn_toward_speaker && !view.first_person && !chat.audio_muted
        && dialogue::is_running(&chat) && speech_playback_active(&chat)
        && !chat.speech_cancel.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire))
    {
        dialogue::active_actor(&chat).or(lead).and_then(|entity| {
            if Some(entity) != lead && !stage.is_active_partner(entity) { return None; }
            let (_, transform, _) = bodies.get(entity).ok()?;
            Some((entity, transform.translation))
        })
    } else {
        None
    };

    yaw_state.retain(|entity, _| bodies.contains(*entity));
    for (entity, mut transform, partner) in &mut bodies {
        let is_lead = lead == Some(entity) && !partner;
        if !is_lead && !partner {
            continue;
        }
        let owns_now = stage.turn_toward_speaker && !view.first_person
            && (!partner || stage.is_active_partner(entity))
            && !(is_lead && (settings.vmc_root_input_enabled || settings.vmc_bone_input_enabled));
        if !owns_now && !yaw_state.contains_key(&entity) {
            continue;
        }
        let speaker_position = speaking
            .filter(|(speaker, _)| *speaker != entity)
            .map(|(_, position)| position);
        let driver = yaw_state.entry(entity).or_default();
        let desired = driver.desired_yaw(speaker_position, transform.translation, transform.rotation);
        if let Some(rotation) = driver.update(transform.rotation, desired, time.delta_secs(), !owns_now) {
            transform.rotation = rotation;
        }
        if !owns_now {
            yaw_state.remove(&entity);
        }
    }
}

#[cfg(test)]
mod cast_set_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn cast_vrm_alias_keeps_embedded_label_relative_and_collision_fails_batch() {
        let base = std::env::temp_dir().join(format!(
            "vomora-cast-vrm-alias-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
        ));
        std::fs::create_dir(&base).unwrap();
        let root = base.join("assets");
        let first = base.join("actor#one.vrm");
        let second = base.join("actor-two.vrm");
        std::fs::write(&first, b"one").unwrap();
        std::fs::write(&second, b"two").unwrap();

        assert_eq!(cast_asset_path(None, &first), Err(LoadProblem::Asset));
        let alias = cast_asset_path(Some(&root), &first).unwrap();
        assert!(Path::new(&alias).starts_with("vrm"));
        assert!(!Path::new(&alias).is_absolute());
        assert_eq!(root.join(&alias).canonicalize().unwrap(), first.canonicalize().unwrap());
        assert_eq!(cast_asset_path(Some(&root), &first).unwrap(), alias);
        let labeled = bevy::asset::AssetPath::from(alias.clone()).with_label("Material0/std");
        assert_eq!(labeled.path(), Path::new(&alias));
        assert_eq!(labeled.label(), Some("Material0/std"));
        assert!(!labeled.path().is_absolute());

        let occupied = root.join(cast_asset_path(Some(&root), &second).unwrap());
        std::fs::remove_file(&occupied).unwrap();
        std::fs::write(&occupied, b"existing").unwrap();
        assert_eq!(
            preflight_cast_assets(Some(&root), [(1, 2, first.as_path()), (2, 3, second.as_path())]),
            Err(vec![(3, LoadProblem::Asset)]),
        );
        assert_eq!(std::fs::read(occupied).unwrap(), b"existing");
        assert_eq!(std::fs::read(second).unwrap(), b"two");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_mute_moves_with_the_actor_and_b_alias_not_with_the_slot() {
        let mut world = World::new();
        let first = world.spawn_empty().id();
        let next = world.spawn_empty().id();
        let mut stage = Stage {
            role_b: Some(first),
            lead_muted: true,
            ..Default::default()
        };
        let member = |entity, temporarily_muted| Member {
            entity,
            slot: 2,
            path: PathBuf::from("fixture.vrm"),
            name: String::new(),
            display_name: String::new(),
            voice: dialogue::ActorVoice::new(2),
            temporarily_muted,
        };
        stage.members.push(member(first, true));
        assert!(stage.speaker_muted(0));
        assert!(stage.speaker_muted(1));
        assert!(stage.speaker_muted(2));
        stage.members[0] = member(next, false);
        assert!(!stage.speaker_muted(1));
        assert!(!stage.speaker_muted(2));
    }


    pub(super) fn sample_set() -> CastSet {
        let dir = std::env::temp_dir();
        CastSet {
            version: CAST_SET_VERSION,
            lead_path: dir.join("lead.vrm"),
            lead_name: "ユキ".into(),
            dialogue_voices: dialogue::DEFAULT_VOICES,
            camera: CameraShot::Selected,
            orbit: Some(SavedOrbit { distance: 3.0, target_height: 1.2, yaw: 0.4, pitch: 0.2 }),
            layout: CastLayout::default(),
            selected_slot: 4,
            role_b_slot: Some(4),
            members: vec![2, 4].into_iter().map(|slot| SavedMember {
                path: dir.join("guest.vrm"),
                slot,
                display_name: format!("ゲスト {slot}"),
                voice: dialogue::ActorVoice::new(slot),
            }).collect(),
        }
    }

    #[test]
    fn cast_set_round_trips_stable_slots_names_voices_and_camera() {
        let set = sample_set();
        let bytes = serde_json::to_vec(&set).unwrap();
        let restored = decode_set(&bytes).unwrap();
        assert_eq!(restored.lead_name, "ユキ");
        assert_eq!(restored.selected_slot, 4);
        assert_eq!(restored.role_b_slot, Some(4));
        assert_eq!(restored.camera, CameraShot::Selected);
        assert_eq!(restored.members.iter().map(|m| m.slot).collect::<Vec<_>>(), [2, 4]);
        assert_eq!(serde_json::to_vec(&restored).unwrap(), bytes);
    }

    #[test]
    fn cast_set_restores_manual_camera_and_clamps_invalid_ranges() {
        let mut set = sample_set();
        set.camera = CameraShot::Manual;
        set.orbit = Some(SavedOrbit { distance: 999.0, target_height: -2.0, yaw: -0.5, pitch: 4.0 });
        let restored = decode_set(&serde_json::to_vec(&set).unwrap()).unwrap();
        let mut camera = AvatarCamera::default();
        restored.orbit.unwrap().apply(&mut camera);
        assert_eq!(restored.camera, CameraShot::Manual);
        assert_eq!(camera.distance, super::super::MAX_CAMERA_DISTANCE);
        assert_eq!(camera.target_height, 0.5);
        assert!((camera.orbit_yaw_radians - (std::f32::consts::TAU - 0.5)).abs() < 1e-6);
        assert_eq!(camera.orbit_pitch_radians, super::super::CAMERA_MAX_PITCH_RADIANS);
    }

    #[test]
    fn cast_set_missing_selection_and_b_fall_back_without_renumbering() {
        let mut set = sample_set();
        set.selected_slot = 3;
        set.role_b_slot = Some(3);
        let restored = decode_set(&serde_json::to_vec(&set).unwrap()).unwrap();
        assert_eq!(restored.selected_slot, 0);
        assert_eq!(restored.role_b_slot, None);
        assert_eq!(restored.members[1].slot, 4);
        assert_ne!(restored.members[0].slot, restored.members[1].slot);
    }

    #[test]
    fn cast_set_save_reload_replace_and_protect_damaged_file() {
        let base = std::env::temp_dir().join(format!(
            "vomora-cast-set-test-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let path = base.join("cast-set.json");
        assert!(matches!(load_set(&path), Ok(None)));
        let mut set = sample_set();
        assert!(save_set_to(&path, &set).is_ok());
        assert_eq!(load_set(&path).unwrap().unwrap().lead_name, "ユキ");
        set.lead_name = "アオ".into();
        assert!(save_set_to(&path, &set).is_ok());
        assert_eq!(load_set(&path).unwrap().unwrap().lead_name, "アオ");
        let damaged = b"{partial";
        std::fs::write(&path, damaged).unwrap();
        assert!(matches!(save_set_to(&path, &set), Err(SaveStatus::Unreadable)));
        assert_eq!(std::fs::read(&path).unwrap(), damaged);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn named_presets_stay_separate_and_restore_the_last_applied() {
        let mut book = PresetBook::default();
        let mut chat = sample_set();
        chat.camera = CameraShot::Wide;
        assert!(book.store("雑談", chat, false).is_ok());
        let mut roleplay = sample_set();
        roleplay.lead_name = "アオ".into();
        roleplay.camera = CameraShot::Follow;
        assert!(book.store("3人ロールプレイ", roleplay, false).is_ok());
        assert_eq!(book.active.as_deref(), Some("3人ロールプレイ"));
        let mut candidate = sample_set();
        candidate.lead_name = "別の名前".into();
        assert!(matches!(book.store("雑談", candidate.clone(), false), Err(SaveStatus::NameExists)));
        assert_eq!(book.find("雑談").unwrap().setup.lead_name, "ユキ");
        assert!(book.store("雑談", candidate, true).is_ok());
        assert_eq!(book.find("3人ロールプレイ").unwrap().setup.lead_name, "アオ");
        assert!(book.remember("3人ロールプレイ").is_ok());
        assert!(book.remember("missing").is_err());
        let restored = PresetBook::decode(&serde_json::to_vec(&book).unwrap()).unwrap();
        assert_eq!(restored.active.as_deref(), Some("3人ロールプレイ"));
        assert_eq!(restored.find("3人ロールプレイ").unwrap().setup.camera, CameraShot::Follow);
        assert_eq!(restored.find("雑談").unwrap().setup.lead_name, "別の名前");
    }

    #[test]
    fn duplicate_is_independent_and_rename_preserves_active_roundtrip() {
        let mut book = PresetBook::default();
        book.store("Original", sample_set(), false).ok().unwrap();
        book.duplicate("Original", "Copy").ok().unwrap();
        assert_eq!(book.active.as_deref(), Some("Original"));
        let mut modified = book.find("Copy").unwrap().setup.clone();
        modified.lead_name = "アオ".into();
        book.store("Copy", modified, true).ok().unwrap();
        assert_eq!(book.find("Original").unwrap().setup.lead_name, "ユキ");
        assert!(matches!(book.rename("Copy", "ORIGINAL"), Err(SaveStatus::NameExists)));
        book.rename("Copy", "新しい名前").ok().unwrap();
        let reread = PresetBook::decode(&serde_json::to_vec(&book).unwrap()).unwrap();
        assert_eq!(reread.active.as_deref(), Some("新しい名前"));
        assert_eq!(reread.find("新しい名前").unwrap().setup.lead_name, "アオ");
        assert!(reread.find("Copy").is_none());
    }

    #[test]
    fn deleting_active_has_no_implicit_fallback_and_undo_respects_new_selection() {
        let mut book = PresetBook::default();
        book.store("B", sample_set(), false).ok().unwrap();
        book.store("A", sample_set(), false).ok().unwrap();
        let removed = book.remove("A").ok().unwrap();
        assert_eq!(book.active, None);
        let mut reread = PresetBook::decode(&serde_json::to_vec(&book).unwrap()).unwrap();
        reread.undo_remove(&removed).ok().unwrap();
        assert_eq!(reread.active.as_deref(), Some("A"));
        book.remember("B").ok().unwrap();
        book.undo_remove(&removed).ok().unwrap();
        assert_eq!(book.active.as_deref(), Some("B"));
        assert!(matches!(book.undo_remove(&removed), Err(SaveStatus::NameExists)));
    }

    #[test]
    fn startup_restore_remains_on_for_old_books_and_off_preserves_presets() {
        let mut book = PresetBook::default();
        book.store("A", sample_set(), false).ok().unwrap();
        let mut old = serde_json::to_value(&book).unwrap();
        old.as_object_mut().unwrap().remove("restore_on_start");
        assert!(PresetBook::decode(&serde_json::to_vec(&old).unwrap()).unwrap().restore_on_start);
        book.restore_on_start = false;
        let reread = PresetBook::decode(&serde_json::to_vec(&book).unwrap()).unwrap();
        assert!(!reread.restore_on_start);
        assert_eq!(reread.active.as_deref(), Some("A"));
        assert!(reread.find("A").is_some());
    }

    #[test]
    fn relinking_updates_only_the_missing_role_and_keeps_the_startup_selection() {
        let mut book = PresetBook::default();
        book.store("A", sample_set(), false).ok().unwrap();
        let dir = tempfile_path_for_relink();
        std::fs::create_dir(&dir).unwrap();
        let before = dir.join("missing.vrm");
        book.presets[0].setup.members[0].path = before.clone();
        let old = serde_json::to_value(book.find("A").unwrap()).unwrap();
        let candidate = dir.join("replacement.vrm");
        std::fs::write(&candidate, b"fixture: book-level test only, not a VRM asset").unwrap();
        assert!(book.relink("A", 4, &before, candidate.clone()).is_err());
        assert!(book.relink("A", 2, &before, candidate.clone()).is_ok());
        assert!(book.relink("A", 2, &before, candidate).is_err());
        let mut updated = serde_json::to_value(book.find("A").unwrap()).unwrap();
        updated["setup"]["members"][0]["path"] = serde_json::to_value(before).unwrap();
        assert_eq!(updated, old);
        assert_eq!(book.active.as_deref(), Some("A"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn tempfile_path_for_relink() -> PathBuf {
        std::env::temp_dir().join(format!("vomora-relink-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()))
    }

    #[test]
    fn saved_cast_checks_role_voice_and_camera_changes_without_float_noise() {
        let mut saved = sample_set();
        let mut updated = saved.clone();
        // Match the normalized orbit representation exactly on load.
        let mut camera = AvatarCamera::default();
        saved.orbit.unwrap().apply(&mut camera);
        updated.orbit = Some(SavedOrbit::from(&camera));
        assert!(!updated.differs_from_saved(&saved));
        updated.members[0].display_name = "新しい役".into();
        assert!(updated.differs_from_saved(&saved));
        saved.members[0].display_name = "新しい役".into();
        updated.members[0].voice = dialogue::ActorVoice::new(3);
        assert!(updated.differs_from_saved(&saved));
        saved.members[0].voice = dialogue::ActorVoice::new(3);
        updated.camera = CameraShot::Follow;
        assert!(updated.differs_from_saved(&saved));
    }

    #[test]
    fn recovery_archives_corrupt_bytes_and_refuses_future_schema() {
        let dir = tempfile_path_for_relink();
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("cast-set.json");
        let expected_backup = serde_json::to_vec(&sample_set()).unwrap();
        std::fs::write(path.with_extension("legacy-v1.json"), &expected_backup).unwrap();
        std::fs::write(&path, b"{broken").unwrap();
        let book = recover_preset_book(&path).ok().unwrap();
        assert_eq!(book.active.as_deref(), Some(LEGACY_PRESET_NAME));
        assert_eq!(std::fs::read(&path).unwrap(), expected_backup);
        let backup = std::fs::read_dir(&dir).unwrap().filter_map(Result::ok)
            .find(|entry| entry.file_name().to_string_lossy().contains(".damaged-")).unwrap();
        assert_eq!(std::fs::read(backup.path()).unwrap(), b"{broken");
        let future = br#"{"format":900,"presets":[]}"#;
        std::fs::write(&path, future).unwrap();
        assert!(recover_preset_book(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), future);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn memo_search_roundtrips_without_changing_active_and_rejects_controls() {
        let mut book = PresetBook::default();
        book.store("A", sample_set(), false).ok().unwrap();
        book.store("B", sample_set(), false).ok().unwrap();
        assert!(book.set_memo("A", "OBSあり").is_ok());
        assert!(book.set_memo("A", "avoid\ncontrols").is_err());
        assert_eq!(book.active.as_deref(), Some("B"));
        let restored = PresetBook::decode(&serde_json::to_vec(&book).unwrap()).unwrap();
        assert!(restored.find("A").unwrap().matches_search("obs"));
        assert!(!restored.find("B").unwrap().matches_search("obs"));
    }

    #[test]
    fn keyboard_selection_stays_inside_visible_presets_and_does_not_wrap() {
        assert_eq!(keyboard_preset_index(None, 0, false), None);
        assert_eq!(keyboard_preset_index(None, 4, true), Some(3));
        assert_eq!(keyboard_preset_index(None, 4, false), Some(0));
        assert_eq!(keyboard_preset_index(Some(2), 4, true), Some(1));
        assert_eq!(keyboard_preset_index(Some(3), 4, false), Some(3));
        assert_eq!(keyboard_preset_index(Some(0), 4, true), Some(0));
    }

    #[test]
    fn v0684_portable_cast_rejects_secret_and_machine_path_fields_in_import() {
        let outline = PortableCast::builtin(2);
        let serialized = serde_json::to_value(&outline).unwrap();
        for (field, value) in [("api_key", "synthetic-key"), ("lead_path", "/synthetic/actor.vrm"),
                               ("endpoint", "http://127.0.0.1:12345"), ("lead_name", "synthetic-name")] {
            let mut extra = serialized.clone();
            extra[field] = value.into();
            assert!(serde_json::from_value::<PortableCast>(extra).is_err());
        }
        let imported = serde_json::from_value::<PortableCast>(serialized).unwrap();
        let draft = PortableDraft::from_layout(imported);
        assert_eq!(draft.paths, vec![None, None]);
    }

    #[test]
    fn portable_cast_is_allowlisted_and_empty_until_local_vrms_are_assigned() {
        for (count, slots) in [(1, vec![]), (2, vec![2]), (3, vec![2, 3])] {
            let layout = PortableCast::builtin(count);
            assert_eq!(layout.partner_slots, slots);
            let draft = PortableDraft::from_layout(layout);
            assert_eq!(draft.paths.len(), count);
            assert!(draft.to_local_set(dialogue::DEFAULT_VOICES).is_none());
        }
        let mut saved = sample_set();
        saved.lead_path = PathBuf::from("/fixture-private/private.vrm");
        saved.lead_name = "private_name".into();
        saved.layout.spacing = 1.8;
        let outline = PortableCast::from_saved(&saved);
        let exported = serde_json::to_value(&outline).unwrap();
        let keys: HashSet<_> = exported.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, HashSet::from(["version", "camera", "screen_layout", "selected_slot", "role_b_slot", "partner_slots"]));
        assert!(!exported.to_string().contains("private"));
        let dir = tempfile_path_for_relink();
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("shared.json");
        outline.write_new(&path).unwrap();
        assert!(outline.write_new(&path).is_err());
        let read = PortableCast::read(&path).unwrap();
        assert_eq!(read.partner_slots, vec![2, 4]);
        let mut draft = PortableDraft::from_layout(read);
        for (i, place) in draft.paths.iter_mut().enumerate() {
            let fixture = dir.join(format!("local-{i}.vrm"));
            std::fs::write(&fixture, b"local path fixture only").unwrap();
            *place = Some(fixture);
        }
        let local = draft.to_local_set(dialogue::DEFAULT_VOICES).unwrap();
        assert_eq!(local.members.iter().map(|m| m.slot).collect::<Vec<_>>(), vec![2, 4]);
        assert_eq!(local.layout.spacing, 1.8);
        assert!(local.lead_path.starts_with(&dir));
        assert!(local.lead_name.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restart_stays_blocked_while_dirty_stage_switch_is_waiting_or_preflighting() {
        let mut stage = Stage::default();
        let mut book = PresetBook::default();
        book.store("A", sample_set(), false).ok().unwrap();
        stage.preset_book = book;
        assert!(!stage.blocks_restart());
        stage.switch_after_edit = Some("A".into());
        assert!(stage.blocks_restart());
        stage.begin_switch("A");
        assert!(stage.switch_after_edit.is_none());
        assert!(stage.blocks_restart());
        stage.pending_switch.as_mut().unwrap().phase = SwitchPhase::Staging;
        assert!(stage.blocks_restart());
        stage.pending_switch.take();
        assert!(!stage.blocks_restart());
    }

    #[test]
    fn unapplied_startup_choice_is_not_a_dirty_save_target() {
        let mut book = PresetBook::default();
        book.store("A", sample_set(), false).ok().unwrap();
        book.store("B", sample_set(), false).ok().unwrap();
        book.remember("A").ok().unwrap();
        book.restore_on_start = false;
        let mut live = LivePresetIdentity::default();
        assert!(live.plan_startup(&book).is_none());
        let mut manual_cast = sample_set();
        manual_cast.lead_name = "Different manual cast".into();
        assert!(manual_cast.differs_from_saved(&book.find("A").unwrap().setup));
        assert!(live.save_target(&book).is_none());
        assert_eq!(book.find("A").unwrap().setup.lead_name, "ユキ");

        // After B actually applies, saving changes belongs to B. A later
        // restart preference update must not retarget those edits to A.
        live.applied("B");
        assert_eq!(live.save_target(&book), Some("B"));
        book.rename("B", "Renamed").ok().unwrap();
        live.rename("B", "Renamed");
        assert_eq!(live.save_target(&book), Some("Renamed"));
        let undo = book.remove("Renamed").ok().unwrap();
        live.remove("Renamed");
        book.undo_remove(&undo).ok().unwrap();
        assert!(live.save_target(&book).is_none());
    }

    #[test]
    fn startup_identity_waits_for_success_and_does_not_bind_a_fallback_lead() {
        let dir = tempfile_path_for_relink();
        std::fs::create_dir(&dir).unwrap();
        let lead = dir.join("fixture.vrm");
        std::fs::write(&lead, b"local path fixture").unwrap();
        let mut set = sample_set();
        set.lead_path = lead.clone();
        let mut book = PresetBook::default();
        book.store("A", set, false).ok().unwrap();
        let mut live = LivePresetIdentity::default();
        assert!(live.plan_startup(&book).is_some());
        live.finish_startup(Some(&lead), false, false);
        assert!(live.save_target(&book).is_none());
        live.finish_startup(Some(&lead), true, true);
        assert!(live.save_target(&book).is_none());
        live.plan_startup(&book);
        live.finish_startup(Some(Path::new("fallback.vrm")), true, false);
        assert!(live.save_target(&book).is_none());
        live.plan_startup(&book);
        live.finish_startup(Some(&lead), true, false);
        assert_eq!(live.save_target(&book), Some("A"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_single_setup_migrates_without_discarding_actors() {
        let data = serde_json::to_vec(&sample_set()).unwrap();
        let mut book = PresetBook::decode(&data).unwrap();
        assert_eq!(book.active.as_deref(), Some(LEGACY_PRESET_NAME));
        assert!(book.store("Roleplay", sample_set(), false).is_ok());
        assert!(matches!(book.store("roleplay", sample_set(), false), Err(SaveStatus::NameExists)));
        assert_eq!(book.find(LEGACY_PRESET_NAME).unwrap().setup.members.len(), 2);
        assert_eq!(book.find(LEGACY_PRESET_NAME).unwrap().setup.selected_slot, 4);
    }

    #[test]
    fn first_book_save_preserves_original_legacy_file_and_does_not_replace_backup() {
        let base = std::env::temp_dir().join(format!(
            "vomora-cast-legacy-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir(&base).unwrap();
        let path = base.join("cast-set.json");
        let backup = base.join("cast-set.legacy-v1.json");
        let mut old = serde_json::to_vec_pretty(&sample_set()).unwrap();
        old.push(b'\n');
        std::fs::write(&path, &old).unwrap();
        std::fs::write(&backup, b"previous backup").unwrap();
        let mut book = PresetBook::read(&path).unwrap();
        assert!(book.store("Wide", sample_set(), false).is_ok());
        assert!(matches!(book.write(&path), Err(SaveStatus::Unreadable)));
        assert_eq!(std::fs::read(&path).unwrap(), old);
        assert_eq!(std::fs::read(&backup).unwrap(), b"previous backup");
        std::fs::remove_file(&backup).unwrap();
        assert!(book.write(&path).is_ok());
        assert_eq!(std::fs::read(&backup).unwrap(), old);
        assert_eq!(PresetBook::read(&path).unwrap().active.as_deref(), Some("Wide"));
        assert!(book.write(&path).is_ok());
        assert_eq!(std::fs::read(&backup).unwrap(), old);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn book_file_roundtrip_does_not_replace_damaged_or_future_data() {
        let base = std::env::temp_dir().join(format!(
            "vomora-cast-book-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let path = base.join("cast-set.json");
        let mut book = PresetBook::read(&path).unwrap();
        assert!(book.store("Wide", sample_set(), false).is_ok());
        assert!(book.write(&path).is_ok());
        assert_eq!(PresetBook::read(&path).unwrap().active.as_deref(), Some("Wide"));
        for data in [b"{partial".as_slice(), br#"{"format":900,"presets":[]}"#.as_slice()] {
            std::fs::write(&path, data).unwrap();
            assert!(matches!(book.write(&path), Err(SaveStatus::Unreadable)));
            assert_eq!(std::fs::read(&path).unwrap(), data);
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn cast_set_rejects_wrong_version_duplicate_slots_and_relative_paths() {
        let mut set = sample_set();
        set.version += 1;
        assert!(decode_set(&serde_json::to_vec(&set).unwrap()).is_err());
        set.version = CAST_SET_VERSION;
        set.members[1].slot = set.members[0].slot;
        assert!(decode_set(&serde_json::to_vec(&set).unwrap()).is_err());
        set.members[1].slot = 4;
        set.members[1].path = PathBuf::from("guest.vrm");
        assert!(decode_set(&serde_json::to_vec(&set).unwrap()).is_err());
        assert!(decode_set(b"{truncated").is_err());
        assert!(decode_set(&vec![b' '; CAST_SET_MAX_BYTES as usize + 1]).is_err());
    }
}

#[cfg(test)]
mod switch_readiness_tests {
    use super::*;

    #[test]
    fn one_broken_guest_reports_only_its_slot_before_commit() {
        assert_eq!(
            switch_readiness([(0, true, false), (2, false, true), (3, false, false)].into_iter(), false),
            SwitchReadiness::Failed(vec![2]),
        );
    }

    #[test]
    fn initialization_timeout_identifies_only_pending_roles() {
        let roles = [(0, true, false), (2, false, false), (3, true, false)];
        assert_eq!(switch_readiness(roles.into_iter(), false), SwitchReadiness::Waiting);
        assert_eq!(switch_readiness(roles.into_iter(), true), SwitchReadiness::Failed(vec![2]));
    }

    #[test]
    fn all_candidates_ready_and_an_unchanged_sole_lead_can_commit() {
        assert_eq!(switch_readiness([(0, true, false), (3, true, false)].into_iter(), false), SwitchReadiness::Ready);
        assert_eq!(switch_readiness(std::iter::empty(), false), SwitchReadiness::Ready);
    }
}

#[test]
fn persona_identity_fixture_same_display_name_keeps_distinct_role_and_voice_slots() {
    let mut world = World::new();
    let first = world.spawn_empty().id();
    let second = world.spawn_empty().id();
    let actor = |id, slot| Member {
        entity: id, slot, path: PathBuf::new(), name: "model.vrm".to_owned(),
        display_name: "ユキ".to_owned(), voice: dialogue::ActorVoice::new(slot),
        temporarily_muted:false,
    };
    let mut stage = Stage::default();
    stage.members = vec![actor(first, 2), actor(second, 4)];
    stage.role_b = Some(second);
    assert_eq!(slot_display_label(2, "ユキ"), "2 · ユキ");
    assert_eq!(slot_display_label(4, "ユキ"), "4 · ユキ");
    assert_eq!(stable_role_label("B","ユキ"), "B · ユキ");
    assert_eq!(stage.actor_voice(2).unwrap().0, first);
    assert_eq!(stage.actor_voice(4).unwrap().0, second);
    assert_eq!(stage.actor_voice(1).unwrap().0, second);
    assert_eq!(stage.caption_identity(1), (4, "ユキ"));
    let turns = dialogue::classified_roleplay_turns("2: はじめます。\n4: 続けます。", &[2,4]).ok().unwrap();
    assert_eq!(turns.iter().map(|turn| stage.actor_voice(turn.slot).unwrap().0).collect::<Vec<_>>(), [first,second]);
    stage.members[0].display_name = "別名".into();
    assert_eq!(stage.actor_voice(2).unwrap().0, first);
    assert_eq!(stage.actor_voice(1).unwrap().0, second);
}

#[cfg(test)]
fn synthetic_member(entity: Entity, slot: usize, name: &str, display_name: &str) -> Member {
    Member {
        entity, slot, name: name.into(), path: PathBuf::from(name), display_name: display_name.into(),
        voice: dialogue::ActorVoice::new(slot), temporarily_muted: false,
    }
}

#[test]
fn v0335_loading_guest_never_enters_ready_roles_until_initialized_with_dependencies() {
    use bevy::ecs::system::RunSystemOnce;
    let mut world = World::new();
    let old = world.spawn((Partner, Visibility::Inherited)).id();
    let loading = world.spawn((Partner, Visibility::Hidden)).id();
    let start = Instant::now();
    let mut stage = Stage::default();
    stage.members.push(synthetic_member(old, 2, "ready.vrm", "ユキ"));
    stage.loading = Some(Pending {
        insert_at_front: false,
        member: synthetic_member(loading, 3, "future.vrm", "ユキ"),
        handle: Handle::default(), since: start,
    });
    world.insert_resource(stage);
    world.run_system_once(move |mut commands: Commands, mut stage: ResMut<Stage>| {
        let one_second = Duration::from_secs(1);
        assert!(stage.loading.as_ref().unwrap().since + one_second < stage.loading.as_ref().unwrap().since + LOAD_TIMEOUT);
        // Fake one second of delay: even an initialized candidate without ready dependencies is not eligible.
        let readiness = super::primary_vrm_readiness(true, false, false, one_second > LOAD_TIMEOUT);
        assert_eq!(stage.finish_guest_candidate(&mut commands, loading, readiness), None);
    }).unwrap();
    let stage = world.resource::<Stage>();
    assert_eq!(stage.actor_slots().map(|(slot, _)| slot).collect::<Vec<_>>(), [2]);
    assert_eq!(stage.actor_voice(2).unwrap().0, old);
    assert!(stage.actor_voice(3).is_none());
    assert_eq!(world.get::<Visibility>(loading), Some(&Visibility::Hidden));
    let turns = dialogue::classified_roleplay_turns("2: 既存の役です。", &[2]).ok().unwrap();
    assert_eq!(stage.actor_voice(turns[0].slot).unwrap().0, old);
    assert!(dialogue::prepare_voices(&AppSettings::default(), stage, [3]).is_err());
    world.run_system_once(move |mut commands: Commands, mut stage: ResMut<Stage>| {
        let readiness = super::primary_vrm_readiness(true, true, true, false);
        assert!(stage.finish_guest_candidate(&mut commands, loading, readiness).is_some());
    }).unwrap();
    let stage = world.resource::<Stage>();
    assert_eq!(stage.actor_slots().map(|(slot, _)| slot).collect::<Vec<_>>(), [2]);
    assert!(world.get_entity(old).is_ok() && world.get_entity(loading).is_err());
}

#[test]
fn v0336_removal_selects_visible_right_neighbor_else_left_in_both_orientations() {
    let mut world = World::new();
    let ids: Vec<_> = (0..3).map(|_| world.spawn_empty().id()).collect();
    let make_stage = |mirrored| {
        let mut stage = Stage::default();
        stage.layout.mirrored = mirrored;
        stage.members = ids.iter().enumerate().map(|(i, &entity)| synthetic_member(entity, i + 2, "sample.vrm", "同名")).collect();
        stage
    };
    let mut normal = make_stage(false);
    normal.select_actor_slot(3);
    assert!(normal.remove_ready_actor(ids[1]));
    assert_eq!(normal.selected_camera_actor(), Some(ids[2]));
    assert!(normal.remove_ready_actor(ids[2]));
    assert_eq!(normal.selected_camera_actor(), Some(ids[0]));
    let mut mirrored = make_stage(true);
    mirrored.select_actor_slot(3);
    assert!(mirrored.remove_ready_actor(ids[1]));
    assert_eq!(mirrored.selected_camera_actor(), Some(ids[0]));
    assert!(!mirrored.select_actor_slot(3));
    assert_eq!(mirrored.selected_camera_actor(), Some(ids[0]));
}

#[test]
fn v0338_same_display_names_have_distinct_picker_rows_and_stable_focus() {
    let mut world = World::new();
    let one = world.spawn_empty().id();
    let two = world.spawn_empty().id();
    let mut stage = Stage::default();
    stage.members = vec![synthetic_member(one, 2, "first.vrm", "ユキ"), synthetic_member(two, 4, "second.vrm", "ユキ")];
    assert_eq!(stage.actor_picker_rows(), [(0, "1".into()), (2, "2 · ユキ".into()), (4, "4 · ユキ".into())]);
    assert!(stage.select_actor_slot(2));
    assert_eq!(stage.selected_camera_actor(), Some(one));
    assert!(stage.select_actor_slot(4));
    stage.members.reverse();
    assert_eq!(stage.selected_camera_actor(), Some(two));
}

#[test]
fn v0339_unicode_blank_custom_names_restore_nonblank_picker_fallback() {
    let mut world = World::new();
    let entity = world.spawn_empty().id();
    for blank in ["", "   ", "　　", " \t　 "] {
        let mut stage = Stage { primary_display_name: blank.into(), ..Default::default() };
        stage.members.push(synthetic_member(entity, 2, "初期モデル.VRM", blank));
        assert_eq!(stage.actor_picker_rows(), [(0, "1".into()), (2, "2 · 初期モデル".into())]);
        assert_eq!(stage.actor_slots().next().unwrap(), (2, "初期モデル"));
    }
    let nameless = synthetic_member(entity, 2, "", "　");
    assert_eq!(nameless.display_name(), "Avatar");
}

#[test]
fn v0340_front_insertion_keeps_selected_entity_for_two_new_guests() {
    use bevy::ecs::system::RunSystemOnce;
    let mut world = World::new();
    let live = (0..3).map(|i| synthetic_member(world.spawn_empty().id(), 2+i, "model.vrm", "ユキ")).collect::<Vec<_>>();
    let selected = live[2].entity;
    let stage = Stage { members: live, selected_slot: 4, ..Default::default() };
    world.insert_resource(stage);
    for slot in [6, 7] {
        let entity = world.spawn_empty().id();
        world.resource_mut::<Stage>().loading = Some(Pending {
            insert_at_front: true, member: synthetic_member(entity, slot, "new.vrm", "ユキ"),
            handle: Handle::default(), since: Instant::now(),
        });
        world.run_system_once(|mut commands: Commands, mut stage: ResMut<Stage>| {
            let entity = stage.loading.as_ref().unwrap().member.entity;
            stage.finish_guest_candidate(&mut commands, entity, super::PrimaryVrmReadiness::Ready);
        }).unwrap();
        assert_eq!(world.resource::<Stage>().selected_camera_actor(), Some(selected));
    }
    assert_eq!(world.resource::<Stage>().actor_slots().map(|(slot, _)| slot).collect::<Vec<_>>(), [6, 7, 2, 3, 4]);
}

#[test]
fn v0341_three_identical_model_paths_still_count_as_three_distinct_cast_roles() {
    let mut set = cast_set_tests::sample_set();
    for role in &mut set.members { role.path = set.lead_path.clone(); }
    assert_eq!(preset_role_counts(&set, Some(&set.lead_path)), (2, 1));
    assert_eq!(preset_role_counts(&set, Some(Path::new("another.vrm"))), (3, 0));
    assert_eq!(preset_role_counts(&set, None), (3, 0));
}

#[test]
fn v0342_cancel_staged_import_removes_only_candidates_and_block_reason_is_distinct() {
    use bevy::ecs::system::RunSystemOnce;
    let mut world = World::new();
    let live = world.spawn((Partner, Visibility::Inherited)).id();
    let candidate = world.spawn((Partner, Visibility::Hidden)).id();
    let mut stage = Stage::default();
    stage.members.push(synthetic_member(live, 2, "live.vrm", "ユキ"));
    stage.pending_switch = Some(PendingSwitch {
        preset: NamedPreset { name: "candidate".into(), memo: String::new(), setup: cast_set_tests::sample_set() },
        phase: SwitchPhase::Staging, since: Instant::now(),
        staged: vec![StagedRole { slot: 3, entity: candidate, handle: Handle::default() }],
    });
    assert_eq!(import_block(true, false, true, false, false), Some(ImportBlock::Switching));
    assert_eq!(import_block(false, true, false, false, false), Some(ImportBlock::Adding));
    assert_eq!(import_block(true, false, false, false, false), Some(ImportBlock::LiveTurn));
    assert_eq!(import_block(false, false, false, true, false), Some(ImportBlock::Picker));
    assert_eq!(import_block(false, false, false, false, false), None);
    world.insert_resource(stage);
    world.run_system_once(|mut stage: ResMut<Stage>, mut commands: Commands| {
        assert!(cancel_staged_switch(&mut stage, &mut commands));
    }).unwrap();
    let stage = world.resource::<Stage>();
    assert!(stage.pending_switch.is_none() && matches!(stage.save_status, Some(SaveStatus::CancelledPreset)));
    assert_eq!(stage.actor_voice(2).unwrap().0, live);
    assert!(world.get_entity(candidate).is_err() && world.get_entity(live).is_ok());
}

#[test]
fn v0343_temporary_exit_excludes_role_until_the_same_identity_returns() {
    use bevy::ecs::system::RunSystemOnce;
    let mut world = World::new();
    let first = world.spawn((Partner, Visibility::Inherited, Transform::default())).id();
    let second = world.spawn((Partner, Visibility::Inherited, Transform::default())).id();
    let mut stage = Stage { role_b: Some(first), selected_slot: 2, ..Default::default() };
    stage.members = vec![synthetic_member(first, 2, "a.vrm", "ユキ"), synthetic_member(second, 4, "b.vrm", "ユキ")];
    assert!(stage.set_away(2, true));
    assert_eq!(stage.actor_slots().map(|(slot, _)| slot).collect::<Vec<_>>(), [4]);
    assert!(!stage.is_active_partner(first) && stage.is_active_partner(second));
    assert!(stage.selected_camera_actor().is_none());
    assert_eq!(stage.extras_in_view(&AvatarViewMode::default()), 1);
    assert!(stage.actor_voice(2).is_none() && stage.speaker_muted(2) && stage.speaker_muted(1));
    assert_eq!(stage.actor_picker_rows()[1].1, "2 · ユキ");
    world.insert_resource(stage);
    world.init_resource::<AvatarViewMode>();
    world.run_system_once(visibility).unwrap();
    world.run_system_once(apply_layout).unwrap();
    assert_eq!(world.get::<Visibility>(first), Some(&Visibility::Hidden));
    assert_eq!(world.get::<Visibility>(second), Some(&Visibility::Inherited));
    assert_eq!(world.get::<Transform>(second).unwrap().translation.x, CastLayout::default().guest_x(0));
    assert!(world.resource_mut::<Stage>().set_away(2, false));
    world.run_system_once(visibility).unwrap();
    let stage = world.resource::<Stage>();
    assert_eq!(stage.selected_camera_actor(), Some(first));
    assert_eq!(stage.actor_voice(2).unwrap().0, first);
    assert_eq!(stage.actor_slots().next().unwrap(), (2, "ユキ"));
    assert_eq!(world.get::<Visibility>(first), Some(&Visibility::Inherited));
}

#[test]
fn v0344_voice_copy_is_independent_and_preserves_names_models_and_mute() {
    let mut world = World::new();
    let one = world.spawn_empty().id();
    let two = world.spawn_empty().id();
    let mut stage = Stage::default();
    stage.members = vec![synthetic_member(one, 2, "one.vrm", "ユキ"), synthetic_member(two, 4, "two.vrm", "アオ")];
    stage.members[1].temporarily_muted = true;
    let source = stage.members[0].voice.clone();
    assert!(stage.copy_actor_voice(2, 4));
    assert!(stage.members[1].voice == source);
    let edited = dialogue::ActorVoice::new(5);
    assert!(edited != source);
    stage.members[1].voice = edited;
    assert!(stage.members[0].voice == source);
    assert_eq!(stage.members[0].display_name, "ユキ");
    assert_eq!(stage.members[1].display_name, "アオ");
    assert_eq!(stage.members[1].path, Path::new("two.vrm"));
    assert!(stage.members[1].temporarily_muted);
    assert!(!stage.copy_actor_voice(2, 2) && !stage.copy_actor_voice(8, 4));
}

#[test]
fn v0345_ten_cancellations_remove_candidate_roots_and_children_only() {
    use bevy::ecs::system::RunSystemOnce;
    let mut world = World::new();
    let live = world.spawn(Visibility::Inherited).id();
    world.spawn((ChildOf(live), Visibility::Inherited));
    let mut stage = Stage::default();
    stage.members.push(synthetic_member(live, 2, "live.vrm", "ユキ"));
    world.insert_resource(stage);
    // The mock render tree carries Visibility, unlike ECS system/resource bookkeeping.
    let mut visible_entities = world.query_filtered::<Entity, With<Visibility>>();
    let baseline = visible_entities.iter(&world).count();
    for iteration in 0..10 {
        let root = world.spawn(Visibility::Hidden).id();
        let child = world.spawn((ChildOf(root), Visibility::Inherited)).id();
        let grandchild = world.spawn((ChildOf(child), Visibility::Inherited)).id();
        {
            let mut stage = world.resource_mut::<Stage>();
            if iteration % 2 == 0 {
                stage.loading = Some(Pending { member: synthetic_member(root, 3, "pending.vrm", "guest"),
                    insert_at_front: false, handle: Handle::default(), since: Instant::now() });
            } else {
                stage.pending_switch = Some(PendingSwitch {
                    preset: NamedPreset { name:"mock".into(), memo:String::new(), setup:cast_set_tests::sample_set() },
                    phase: SwitchPhase::Staging, since: Instant::now(),
                    staged: vec![StagedRole { slot:3, entity:root, handle:Handle::default() }],
                });
            }
        }
        world.run_system_once(move |mut commands: Commands, mut stage: ResMut<Stage>| {
            if iteration % 2 == 0 { stage.cancel_guest_additions(&mut commands); }
            else { assert!(cancel_staged_switch(&mut stage, &mut commands)); }
        }).unwrap();
        assert!(world.get_entity(root).is_err() && world.get_entity(child).is_err() && world.get_entity(grandchild).is_err());
        assert_eq!(visible_entities.iter(&world).count(), baseline);
        assert!(world.get_entity(live).is_ok());
    }
}

#[test]
fn v0346_late_a_readiness_is_not_applicable_to_pending_b() {
    use bevy::ecs::system::RunSystemOnce;
    let mut world = World::new();
    let act_a = world.spawn(Visibility::Hidden).id();
    world.insert_resource(Stage { loading: Some(Pending {
        member: synthetic_member(act_a, 2, "a.vrm", "A"),
        insert_at_front: false, handle: Handle::default(), since: Instant::now(),
    }), ..Default::default() });
    world.run_system_once(|mut commands: Commands, mut stage: ResMut<Stage>| stage.cancel_guest_additions(&mut commands)).unwrap();
    let act_b = world.spawn(Visibility::Hidden).id();
    world.resource_mut::<Stage>().loading = Some(Pending {
        member: synthetic_member(act_b, 2, "b.vrm", "B"),
        insert_at_front: false, handle: Handle::default(), since: Instant::now(),
    });
    world.run_system_once(move |mut commands: Commands, mut stage: ResMut<Stage>| {
        stage.finish_guest_candidate(&mut commands, act_a, super::PrimaryVrmReadiness::Ready);
        assert!(stage.members.is_empty());
        assert_eq!(stage.loading.as_ref().unwrap().member.entity, act_b);
        stage.finish_guest_candidate(&mut commands, act_b, super::PrimaryVrmReadiness::Ready);
        stage.finish_guest_candidate(&mut commands, act_a, super::PrimaryVrmReadiness::Ready);
    }).unwrap();
    let stage = world.resource::<Stage>();
    assert_eq!(stage.actor_voice(2).unwrap().0, act_b);
    assert_eq!(stage.members[0].path, Path::new("b.vrm"));
}

#[test]
fn v0347_failed_slots_retain_separate_localized_reasons_beside_success() {
    let observations = [
        (2, observed_load_problem(true, false, false, false)),
        (4, observed_load_problem(false, true, false, false)),
        (5, observed_load_problem(false, false, true, false)),
    ];
    let mut stage = Stage::default();
    for (slot, reason) in observations {
        if let Some(reason) = reason { stage.note_load_problem(slot, reason); }
    }
    let labels = stage.load_problems.iter().map(|(slot, problem)| (*slot, problem.label(UiLanguage::English))).collect::<Vec<_>>();
    assert_eq!(labels, [(2, "VRM asset load failed."), (4, "A dependent asset could not load.")]);
    assert_eq!(observed_load_problem(false, false, false, true), Some(LoadProblem::Timeout));
}

#[test]
fn v0348_appearance_swap_is_atomic_and_keeps_roles_voices_names_and_b_alias() {
    use bevy::ecs::system::RunSystemOnce;
    let mut world = World::new();
    let a = world.spawn(Visibility::Inherited).id();
    let b = world.spawn(Visibility::Inherited).id();
    let new_a = world.spawn(Visibility::Hidden).id();
    let new_b = world.spawn(Visibility::Hidden).id();
    let old_a = synthetic_member(a, 2, "A.vrm", "ユキ");
    let old_b = synthetic_member(b, 4, "B.vrm", "アオ");
    let voice_a = old_a.voice.clone();
    let voice_b = old_b.voice.clone();
    world.insert_resource(Stage { members: vec![old_a, old_b], role_b: Some(b), selected_slot: 4, ..Default::default() });
    world.run_system_once(move |mut commands: Commands, mut stage: ResMut<Stage>| {
        assert!(stage.begin_appearance_swap(2, 4));
        let mut swap = stage.appearance_swap.take().unwrap();
        let failed = commands.spawn(Visibility::Hidden).id();
        swap.staged = vec![StagedRole { slot: 2, entity: failed, handle: Handle::default() }];
        assert!(!finish_appearance_swap(&mut stage, &mut commands, swap, SwitchReadiness::Failed(vec![4])));
        assert_eq!(stage.members[0].entity, a);
        assert_eq!(stage.members[1].entity, b);
        assert!(stage.begin_appearance_swap(2, 4));
        let mut swap = stage.appearance_swap.take().unwrap();
        swap.staged = vec![
            StagedRole { slot:2, entity:new_a, handle:Handle::default() },
            StagedRole { slot:4, entity:new_b, handle:Handle::default() },
        ];
        assert!(finish_appearance_swap(&mut stage, &mut commands, swap, SwitchReadiness::Ready));
    }).unwrap();
    let stage = world.resource::<Stage>();
    assert_eq!((stage.members[0].slot, stage.members[0].display_name.as_str(), stage.members[0].path.as_path()), (2, "ユキ", Path::new("B.vrm")));
    assert_eq!((stage.members[1].slot, stage.members[1].display_name.as_str(), stage.members[1].path.as_path()), (4, "アオ", Path::new("A.vrm")));
    assert!(stage.members[0].voice == voice_a && stage.members[1].voice == voice_b);
    assert_eq!(stage.actor_voice(1).unwrap().0, new_b);
    assert_eq!(stage.selected_camera_actor(), Some(new_b));
    assert!(world.get_entity(a).is_err() && world.get_entity(b).is_err());
}

#[test]
fn v0349_front_action_keeps_existing_actor_selection_and_arrangement() {
    let mut world = World::new();
    let lead_guest = world.spawn_empty().id();
    let selected = world.spawn_empty().id();
    let mut stage = Stage { camera_shot: CameraShot::Manual, selected_slot: 3,
        members: vec![synthetic_member(lead_guest, 2, "a.vrm", "A"), synthetic_member(selected, 3, "b.vrm", "B")], ..Default::default()
    };
    let position = stage.layout.guest_x(1);
    stage.focus_front();
    assert!(stage.camera_shot == CameraShot::Selected);
    assert_eq!(stage.selected_camera_actor(), Some(selected));
    assert_eq!(stage.layout.guest_x(1), position);
    assert_eq!(stage.actor_voice(2).unwrap().0, lead_guest);
}

#[test]
fn v0350_speaking_ready_muted_and_away_have_distinct_plain_text_labels() {
    let mut world = World::new();
    let live = world.spawn_empty().id();
    let mut stage = Stage::default();
    stage.members.push(synthetic_member(live, 2, "demo.vrm", "ユキ"));
    let status = |stage: &Stage, speech| stage.actor_text_state(2, speech).label(UiLanguage::English);
    let mut labels = vec![status(&stage, SpeechOnStage::Silent), status(&stage, SpeechOnStage::Guest(live))];
    assert_eq!(stage.actor_status_rows(SpeechOnStage::Guest(live), UiLanguage::English),
        ["1: Ready", "2: Speaking"]);
    stage.members[0].temporarily_muted = true;
    labels.push(status(&stage, SpeechOnStage::Guest(live)));
    assert!(stage.set_away(2, true));
    labels.push(status(&stage, SpeechOnStage::Guest(live)));
    let context = egui::Context::default();
    let output = context.run_ui(egui::RawInput::default(), |ui| {
        for label in &labels { ui.small(*label); }
    });
    let drawn = output.shapes.iter().filter_map(|shape| {
        if let egui::Shape::Text(text) = &shape.shape { Some(text.galley.job.text.as_str()) } else { None }
    }).collect::<Vec<_>>();
    assert_eq!(drawn, ["Ready", "Speaking", "Muted", "Offstage"]);
}

fn stage_key(key: egui::Key, pressed: bool) -> egui::Event {
    egui::Event::Key {
        key, physical_key: Some(key), pressed, repeat: false, modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn v0351_tab_and_enter_reorder_the_same_actor_and_return_focus_to_its_anchor() {
    let mut world = World::new();
    let slots = (2..=4).map(|slot| synthetic_member(world.spawn_empty().id(), slot, "same.vrm", "ユキ")).collect::<Vec<_>>();
    let selected = slots[2].entity;
    let mut stage = Stage { members: slots, selected_slot: 4, ..Default::default() };
    let context = egui::Context::default();
    let mut anchor = None;
    let mut changed = false;
    let mut frame = |events| {
        let _ = context.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            let (id, moved) = show_reorder_controls(ui, &mut stage, UiLanguage::English).unwrap();
            anchor = Some(id);
            changed = moved;
        });
        (anchor.unwrap(), changed)
    };
    let (stable_anchor, _) = frame(Vec::new());
    for key in [egui::Key::Tab, egui::Key::Tab] {
        frame(vec![stage_key(key, true)]);
        frame(vec![stage_key(key, false)]);
    }
    let (_, changed) = frame(vec![stage_key(egui::Key::Enter, true)]);
    if changed {
        assert_eq!(context.memory(|memory| memory.focused()), Some(stable_anchor));
    }
    drop(frame);
    assert!(changed, "Tab then Enter should activate the enabled earlier button");
    assert_eq!(stage.members.iter().map(|m| m.slot).collect::<Vec<_>>(), [2, 4, 3]);
    assert_eq!(stage.selected_camera_actor(), Some(selected));
}

#[test]
fn v0352_escape_discards_live_preview_on_all_axes_without_changing_committed_offset() {
    let mut world = World::new();
    let actor = world.spawn_empty().id();
    let mut stage = Stage { selected_slot: 4, ..Default::default() };
    stage.members.push(synthetic_member(actor, 4, "actor.vrm", "B"));
    let original = Vec3::new(0.2, 0.3, 0.4);
    stage.position_offsets.insert(4, original);
    stage.position_edit = Some(PositionEdit { slot:4, entity:actor, offset:Vec3::new(1.0, 2.0, 3.0) });
    stage.position_editor_focused = true;
    assert_eq!(stage.proposed_position(0, &stage.members[0]), Vec3::new(stage.layout.guest_x(0) + 1.0, 2.0, 3.0));
    let context = egui::Context::default();
    let _ = context.run_ui(egui::RawInput { events: vec![stage_key(egui::Key::Escape, true)], ..Default::default() }, |ui| {
        show_position_editor(ui, &mut stage, UiLanguage::English);
    });
    assert!(stage.position_edit.is_none());
    assert_eq!(stage.position_offsets[&4], original);
    assert_eq!(stage.proposed_position(0, &stage.members[0]), Vec3::new(stage.layout.guest_x(0) + 0.2, 0.3, 0.4));
}

#[test]
fn v0353_symmetric_actors_have_equal_distance_and_opposite_direction() {
    let layout = CastLayout { arrangement: CastArrangement::CenterHost, ..Default::default() };
    let left = host_distance_label(Vec3::new(layout.guest_x(0), 0.0, 0.0), UiLanguage::English);
    let right = host_distance_label(Vec3::new(layout.guest_x(1), 0.0, 0.0), UiLanguage::English);
    assert_eq!(left, "Distance from host (stage units): 1.38 · left");
    assert_eq!(right, "Distance from host (stage units): 1.38 · right");
}

#[test]
fn v0354_operator_outline_has_visible_edges_on_both_white_and_black() {
    let high = outline_strokes(true);
    assert_eq!((high[0].color, high[1].color), (egui::Color32::BLACK, egui::Color32::WHITE));
    assert!(high[0].width > high[1].width && high[1].width > 1.0);
    for backdrop in [egui::Color32::BLACK, egui::Color32::WHITE] {
        assert!(high.iter().any(|stroke| stroke.color != backdrop));
    }
    assert_eq!(outline_strokes(false).len(), 1);
}

#[test]
fn v0355_audition_preview_and_fake_launch_use_current_exact_role_and_output_uid() {
    let mut world = World::new();
    let a = world.spawn_empty().id();
    let b = world.spawn_empty().id();
    let mut stage = Stage { selected_slot: 4, members: vec![
        synthetic_member(a, 2, "a.vrm", "ユキ"), synthetic_member(b, 4, "b.vrm", "ユキ"),
    ], confirmed_visible: [a, b].into_iter().collect(), ..Default::default() };
    let target = stage.audition_request(None).unwrap();
    assert_eq!(target.slot(), 4);
    assert_eq!(stage.actor_picker_rows()[2].1, "4 · ユキ");
    let fixed = AppSettings { tts_output_device_id: Some("USB:rear".into()), ..Default::default() };
    let fake = |id: &str| super::AudioOutputDeviceChoice {
        id: id.into(), label: "Same USB output".into(),
        #[cfg(target_os = "macos")] wired_fallback: true,
    };
    let rear = [fake("USB:rear")];
    let front = [fake("USB:front")];
    let ran = std::cell::Cell::new(0);
    let admit = |stage: &Stage, settings: &AppSettings, inventory: &[super::AudioOutputDeviceChoice]| {
        admit_audition(stage, target, None, settings, Some(inventory), |slot, route| {
            ran.set(ran.get() + 1);
            (slot, route.tts_output_device_id)
        })
    };
    assert_eq!(admit(&stage, &fixed, &rear).ok(), Some((4, Some("USB:rear".into()))));
    assert!(matches!(admit(&stage, &fixed, &front), Err(AuditionError::FixedOutputMissing)));
    assert_eq!(ran.get(), 1);
    let automatic = AppSettings { tts_output_device_id: None, ..fixed.clone() };
    assert_eq!(admit(&stage, &automatic, &front).ok(), Some((4, None)));
    let selected_front = AppSettings { tts_output_device_id: Some("USB:front".into()), ..fixed };
    assert_eq!(admit(&stage, &selected_front, &front).ok(), Some((4, Some("USB:front".into()))));
    assert_eq!(ran.get(), 3);
    stage.select_actor_slot(2);
    assert!(matches!(admit(&stage, &selected_front, &front), Err(AuditionError::StaleRole)));
    stage.select_actor_slot(4);
    stage.set_away(4, true);
    assert!(matches!(admit(&stage, &selected_front, &front), Err(AuditionError::StaleRole)));
    assert_eq!(ran.get(), 3);
}

#[test]
fn v0356_speaking_guest_without_face_or_head_still_has_speech_text_and_outline_anchor() {
    let mut world = World::new();
    let guest = world.spawn_empty().id();
    let stage = Stage { members: vec![synthetic_member(guest, 2, "empty-face.vrm", "B")], ..Default::default() };
    assert!(world.get::<ExpressionEntityMap>(guest).is_none());
    assert!(world.get::<HeadBoneEntity>(guest).is_none());
    assert_eq!(stage.actor_status_rows(SpeechOnStage::Guest(guest), UiLanguage::English), ["1: Ready", "2: Speaking"]);
    let root = Vec3::new(2.0, 0.0, 0.0);
    assert_eq!(operator_head_point(root, None), Vec3::new(2.0, 1.5, 0.0));
    assert!(super::stage_framing::speaker_outline(Vec2::new(30.0, 20.0), Vec2::new(30.0, 100.0)).is_some());
}

#[test]
fn v0357_voice_edit_is_bound_to_slot_and_entity_even_after_reorder() {
    let mut world = World::new();
    let one = world.spawn_empty().id();
    let two = world.spawn_empty().id();
    let replacement = world.spawn_empty().id();
    let mut stage = Stage { members: vec![synthetic_member(one, 2, "x.vrm", "ユキ"),
        synthetic_member(two, 4, "y.vrm", "ユキ")], selected_slot: 4, ..Default::default() };
    let key = stage.selected_role_key().unwrap();
    let original = stage.members[0].voice.clone();
    stage.members.reverse();
    let edit = stage.selected_member_for_edit(key).unwrap();
    assert_eq!(edit.path, Path::new("y.vrm"));
    edit.voice = dialogue::ActorVoice::new(5);
    assert!(stage.members.iter().find(|m| m.slot == 2).unwrap().voice == original);
    stage.members[0].entity = replacement;
    assert!(stage.selected_member_for_edit(key).is_none());
}

#[test]
fn v0358_loading_role_does_not_reach_visible_evidence_until_committed_and_revealed() {
    use bevy::ecs::system::RunSystemOnce;
    let mut world = World::new();
    let old = world.spawn((Visibility::Inherited, Initialized)).id();
    let pending = world.spawn((Visibility::Hidden, Initialized)).id();
    let stage = Stage {
        members: vec![synthetic_member(old, 2, "ready.vrm", "ユキ")],
        loading: Some(Pending { insert_at_front:false,
            member:synthetic_member(pending, 3, "pending.vrm", "B"),
            handle:Handle::default(), since: Instant::now() }),
        ..Default::default()
    };
    world.insert_resource(AvatarState::default());
    world.insert_resource(stage);
    world.run_system_once(inspect_visible_stage).unwrap();
    let rows = world.resource::<Stage>().entry_rows(None);
    assert_eq!(rows.rows[&2], EntryState::Visible);
    assert_eq!(rows.rows[&3], EntryState::Initializing);
    assert_eq!(rows.summary(), (1, 2));
    world.run_system_once(move |mut commands: Commands, mut stage: ResMut<Stage>| {
        stage.finish_guest_candidate(&mut commands, pending, super::PrimaryVrmReadiness::Ready);
    }).unwrap();
    world.run_system_once(inspect_visible_stage).unwrap();
    assert_eq!(world.resource::<Stage>().entry_rows(None).rows[&3], EntryState::Initializing);
    world.entity_mut(pending).insert(Visibility::Inherited);
    world.run_system_once(inspect_visible_stage).unwrap();
    assert_eq!(world.resource::<Stage>().entry_rows(None).summary(), (2, 2));
}

#[test]
fn v0359_stage_check_counts_three_visible_prerequisites_out_of_five_roles() {
    use bevy::ecs::system::RunSystemOnce;
    let mut world = World::new();
    let mut stage = Stage::default();
    for slot in [2, 3, 4] {
        let id = world.spawn((Visibility::Inherited, Initialized)).id();
        stage.members.push(synthetic_member(id, slot, "avatar.vrm", ""));
    }
    stage.note_load_problem(5, LoadProblem::Missing);
    stage.note_load_problem(6, LoadProblem::Dependencies);
    world.insert_resource(AvatarState::default());
    world.insert_resource(stage);
    world.run_system_once(inspect_visible_stage).unwrap();
    let entries = world.resource::<Stage>().entry_rows(None);
    assert_eq!(entries.summary(), (3, 5));
    assert_eq!(entries.rows[&5], EntryState::Failed);
    assert_eq!(entries.rows[&6], EntryState::Failed);
}

#[cfg(test)]
fn mock_camera_world(shot: CameraShot) -> (World, Schedule, Entity, Entity, Entity, Entity, Transform) {
    let mut world = World::new();
    world.init_resource::<AvatarCamera>();
    world.init_resource::<AvatarViewMode>();
    world.init_resource::<ChatState>();
    world.init_resource::<Time>();
    world.init_resource::<super::SilentCameraPreview>();
    let a = world.spawn((Vrm, Initialized, GlobalTransform::IDENTITY)).id();
    let b = world.spawn((Vrm, Initialized, Partner, GlobalTransform::from_translation(Vec3::X * 2.0))).id();
    world.insert_resource(Stage {
        camera_shot: shot, reduce_camera_motion: true,
        members: vec![synthetic_member(b, 2, "mock.vrm", "B")], ..Default::default()
    });
    let initial = Transform::from_xyz(1.0, 2.0, 8.0).looking_at(Vec3::Y, Vec3::Y);
    let camera = world.spawn((AvatarMainCamera, Camera::default(), Projection::default(), initial)).id();
    let output = world.spawn((super::AvatarOutputCamera, Camera::default(), Projection::default(), initial)).id();
    let mut schedule = Schedule::default();
    schedule.add_systems((super::update_avatar_camera, super::sync_avatar_output_camera).chain());
    (world, schedule, camera, output, a, b, initial)
}

#[test]
fn v0372_outline_only_keeps_camera_static_as_speakers_change() {
    let (mut world, mut schedule, camera, _, a, b, initial) = mock_camera_world(CameraShot::OutlineOnly);
    for (speech, who) in [(SpeechOnStage::Lead, Some(a)), (SpeechOnStage::Guest(b), Some(b)),
        (SpeechOnStage::Lead, Some(a)), (SpeechOnStage::Silent, None)] {
        assert_eq!(world.resource::<Stage>().outline_actor(speech, Some(a)), who);
        world.resource_mut::<Time>().advance_by(Duration::from_millis(60));
        schedule.run(&mut world);
        assert_eq!(world.get::<Transform>(camera), Some(&initial));
    }
}

#[test]
fn v0373_silent_preview_switches_a_to_b_restores_and_keeps_output_pose() {
    let (mut world, mut schedule, camera, output, _, _, initial) = mock_camera_world(CameraShot::OutlineOnly);
    world.resource_mut::<Stage>().camera_preview_generation = 1;
    schedule.run(&mut world);
    let a = *world.get::<Transform>(camera).unwrap();
    assert_ne!(a, initial);
    for (step, expected_x) in [(799, 0.0), (1, 2.0), (799, 2.0)] {
        world.resource_mut::<Time>().advance_by(Duration::from_millis(step));
        schedule.run(&mut world);
        assert_eq!(world.get::<Transform>(camera).unwrap().translation.x, expected_x);
        assert_eq!(world.get::<Transform>(output), Some(&initial));
    }
    world.resource_mut::<Time>().advance_by(Duration::from_millis(1));
    schedule.run(&mut world);
    assert_eq!(world.get::<Transform>(camera), Some(&initial));
    assert_eq!(world.get::<Transform>(output), Some(&initial));
    assert_eq!(world.resource::<Stage>().camera_shot, CameraShot::OutlineOnly);
    assert!(!world.resource::<super::SilentCameraPreview>().active);
    assert!(!speech_playback_active(world.resource::<ChatState>()));
}

#[test]
fn v0377_unloaded_cast_selection_reports_wide_without_changing_request() {
    let (mut world, mut schedule, _, _, _, b, _) = mock_camera_world(CameraShot::Selected);
    world.resource_mut::<Stage>().selected_slot = 2;
    world.entity_mut(b).remove::<Initialized>();
    schedule.run(&mut world);
    let stage = world.resource::<Stage>();
    let report = world.resource::<super::SilentCameraPreview>();
    assert_eq!(stage.shot_status(report, UiLanguage::English), ("Selected (2 · B)".into(), "Wide".into()));
    assert_eq!(stage.selected_slot, 2);
    world.entity_mut(b).insert(Initialized);
    schedule.run(&mut world);
    assert_eq!(world.resource::<super::SilentCameraPreview>().actual.unwrap().actor, Some(b));
    assert_eq!(world.resource::<Stage>().selected_slot, 2);
}

#[test]
fn v0379_new_layout_refreshes_cached_selected_anchor_after_five_metre_move() {
    let (mut world, mut schedule, camera, _, a, b, _) = mock_camera_world(CameraShot::Selected);
    let head_b = world.spawn(GlobalTransform::from_translation(Vec3::new(2.0, 1.5, 0.0))).id();
    world.entity_mut(b).insert(HeadBoneEntity(head_b));
    world.resource_mut::<Stage>().selected_slot = 2;
    schedule.run(&mut world);
    let before = *world.get::<Transform>(camera).unwrap();
    world.entity_mut(a).insert(GlobalTransform::from_translation(Vec3::X * 5.0));
    world.entity_mut(b).insert(GlobalTransform::from_translation(Vec3::X * 7.0));
    world.entity_mut(head_b).insert(GlobalTransform::from_translation(Vec3::new(7.3, 1.5, 0.0)));
    world.resource_mut::<Stage>().layout_revision += 1;
    schedule.run(&mut world);
    let after = world.get::<Transform>(camera).unwrap();
    assert!((after.translation.x - before.translation.x - 5.3).abs() < 1.0e-5);
    assert!((after.translation.x - 7.3).abs() < 1.0e-5);
}

#[cfg(test)]
fn mock_guide_shapes(guides: EditorGuides) -> Vec<egui::epaint::ClippedShape> {
    let ctx = egui::Context::default();
    let viewport = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(900.0, 1600.0));
    let guides = std::cell::Cell::new(Some(guides));
    ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::new("mock-guides")));
        let grid = super::stage_framing::floor_segments((-3.0, 3.0))
            .map(|(a, b)| [egui::pos2(30.0 + a.x, 50.0 + a.z), egui::pos2(30.0 + b.x, 50.0 + b.z)]);
        if let Some(guides) = guides.take() { paint_stage_guides(&painter, guides, grid); }
    }).shapes
}

#[test]
fn v0381_floor_grid_lines_exist_only_in_wide_operator_editor() {
    let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
    let count = |editor, wide| mock_guide_shapes(stage_guides(editor, true, wide, true, false, viewport))
        .into_iter().filter(|shape| matches!(shape.shape, egui::Shape::LineSegment { .. })).count();
    assert_eq!(count(true, true), 14);
    assert_eq!(count(true, false), 0);
    assert_eq!(count(false, true), 0);
}

#[test]
fn v0382_safe_frame_matches_viewport_ratio_and_closes_immediately() {
    for size in [egui::vec2(1600.0, 900.0), egui::vec2(900.0, 1600.0), egui::vec2(800.0, 800.0)] {
        let viewport = egui::Rect::from_min_size(egui::pos2(100.0, 120.0), size);
        let safe = stage_guides(true, true, false, false, true, viewport).safe.unwrap();
        assert!((safe.aspect_ratio() - viewport.aspect_ratio()).abs() < 1.0e-6);
        assert_eq!(safe.center(), viewport.center());
        assert!((safe.width() - viewport.width() * 0.90).abs() < 1.0e-4);
        assert!(stage_guides(true, false, true, true, true, viewport).safe.is_none());
        assert!(stage_guides(false, true, true, true, true, viewport).safe.is_none());
    }
}

#[test]
fn v0384_reset_background_color_keeps_selected_cast_and_camera() {
    let (mut world, _, _, _, _, b, _) = mock_camera_world(CameraShot::SelectedRight);
    world.resource_mut::<Stage>().selected_slot = 2;
    let mut settings = AppSettings::default();
    settings.studio_background = super::StudioBackground::BlueStudio;
    settings.background_image_path = Some("backgrounds/background-keep.png".to_owned());
    let mut expected = serde_json::to_value(&settings).unwrap();
    expected["studio_background"] = serde_json::json!("midnight");
    super::reset_studio_background_color(&mut settings);
    assert_eq!(serde_json::to_value(settings).unwrap(), expected);
    assert_eq!(world.resource::<Stage>().selected_camera_actor(), Some(b));
    assert_eq!(world.resource::<Stage>().camera_shot, CameraShot::SelectedRight);
}

#[test]
fn v0385_cast_commit_includes_only_reviewed_modern_models_in_original_order() {
    use super::vrm_metadata::{ImportReview, VrmGeneration};
    let row = |name: &str, generation, info| CastImportReview {
        path: PathBuf::from(name),
        result: Ok(ImportReview { generation, info }),
    };
    let rows = vec![
        row("first.vrm", VrmGeneration::Modern, Some(serde_json::json!({}))),
        row("legacy.vrm", VrmGeneration::Legacy, None),
        row("broken.vrm", VrmGeneration::Modern, None),
        row("last.vrm", VrmGeneration::Modern, Some(serde_json::json!({}))),
    ];
    assert_eq!(approved_import_paths(rows).collect::<Vec<_>>(), [PathBuf::from("first.vrm"), PathBuf::from("last.vrm")]);
}

#[test]
fn v0397_timeout_retry_tracks_only_the_failed_slot_and_keeps_two_ready_guests() {
    use bevy::ecs::system::RunSystemOnce;
    use super::PrimaryVrmReadiness as R;
    let mut world = World::new();
    world.insert_resource(Stage::default());
    let a = world.spawn_empty().id();
    let b = world.spawn_empty().id();
    let late = world.spawn_empty().id();
    world.run_system_once(move |mut commands: Commands, mut stage: ResMut<Stage>| {
        for (slot, entity, signal) in [(2, a, R::Ready), (3, b, R::Ready), (4, late, R::Failed)] {
            stage.loading = Some(Pending {
                member: synthetic_member(entity, slot, "mock.vrm", "Guest"),
                insert_at_front:false, handle:Handle::default(), since:Instant::now(),
            });
            let problem = (signal == R::Failed).then_some(LoadProblem::Timeout);
            stage.settle_guest_observation(&mut commands, entity, signal, problem);
        }
    }).unwrap();
    let mut stage = world.resource_mut::<Stage>();
    assert_eq!(stage.members.iter().map(|m| m.entity).collect::<Vec<_>>(), [a,b]);
    assert_eq!(stage.retry_guests.keys().copied().collect::<Vec<_>>(), [4]);
    assert!(!stage.retry_timed_out_guest(2));
    assert!(stage.retry_timed_out_guest(4));
    assert!(!stage.retry_timed_out_guest(4));
    assert!(matches!(stage.requests.front(), Some(Request::Retry(retry)) if retry.member.slot == 4));
    assert!(world.get_entity(late).is_err());
}

#[test]
fn v0402_reset_display_name_to_model_title_keeps_asset_reference_and_slot() {
    let mut world = World::new();
    let entity = world.spawn_empty().id();
    let mut member = synthetic_member(entity, 4, "mock.vrm", "一時名");
    let asset = serde_json::json!({"name":" 作品名 ", "authors":["Sample"]});
    let original = asset.clone();
    assert!(apply_model_title(&mut member.display_name, super::vrm_metadata::declared_model_title(&asset)));
    assert_eq!(member.display_name, "作品名");
    assert_eq!(member.path, Path::new("mock.vrm"));
    assert_eq!(member.slot, 4);
    assert_eq!(asset, original);
    assert!(!apply_model_title(&mut member.display_name, None));
    assert_eq!(member.display_name, "作品名");
}

#[test]
fn v0408_guest_rest_feet_share_floor_without_reapplying_correction() {
    let mut world = World::new();
    let mut actors = Vec::new();
    for (index, base, offset) in [(0, 0.05, 0.20), (1,-0.04,-0.20)] {
        let left = world.spawn(RestGlobalTransform(GlobalTransform::from_translation(Vec3::Y * (base + offset)))).id();
        let right = world.spawn(RestGlobalTransform(GlobalTransform::from_translation(Vec3::Y * (base + offset)))).id();
        let actor = world.spawn((Partner, Transform::from_xyz(0.0, base, 0.0),
            RestWorldTransform(GlobalTransform::from_translation(Vec3::Y * base)),
            LeftFootBoneEntity(left), RightFootBoneEntity(right))).id();
        actors.push(synthetic_member(actor, index+2, "guest.vrm", "Guest"));
    }
    let entities = actors.iter().map(|a| a.entity).collect::<Vec<_>>();
    world.insert_resource(Stage { members:actors, align_guest_floor:true, ..Default::default() });
    let mut schedule = Schedule::default();
    schedule.add_systems(apply_layout);
    for _ in 0..3 {
        schedule.run(&mut world);
        for (&entity, sign) in entities.iter().zip([1.0_f32, -1.0]) {
            let y = world.get::<Transform>(entity).unwrap().translation.y;
            assert!((y + 0.20 * sign).abs() < 1.0e-6);
        }
        world.resource_mut::<Stage>().layout_revision += 1;
    }
    assert!(floor_correction(&RestWorldTransform(GlobalTransform::IDENTITY),
        [Some(Vec3::Y * 50.0), Some(Vec3::ZERO)]).is_none());
}

#[test]
fn v0409_six_instances_share_one_static_vrm_handle_and_six_pose_roots() {
    use bevy::ecs::system::RunSystemOnce;
    let mut world = World::new();
    world.insert_resource(Stage::default());
    let assets = Assets::<VrmAsset>::default();
    let handle = assets.reserve_handle();
    let id = handle.id();
    let launch = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = launch.clone();
    let staged = world.run_system_once(move |mut commands: Commands, mut stage: ResMut<Stage>| {
        let path = PathBuf::from("same.vrm");
        let mut roots = Vec::new();
        for i in 0..6 {
            let h = stage.guest_asset(&path, || {
                count.fetch_add(1, Ordering::Relaxed);
                handle.clone()
            });
            let entity = spawn_guest_asset(&mut commands, h.clone(), Transform::from_xyz(i as f32, 0.0, 0.0));
            stage.loading = Some(Pending {
                member: synthetic_member(entity, i+2, "same.vrm", "Guest"),
                insert_at_front:false, handle:h, since:Instant::now(),
            });
            stage.finish_guest_candidate(&mut commands, entity, super::PrimaryVrmReadiness::Ready);
            roots.push(entity);
        }
        roots
    }).unwrap();
    assert_eq!(launch.load(Ordering::Relaxed), 1);
    assert_eq!(staged.iter().copied().collect::<HashSet<_>>().len(), 6);
    let handle_ids = staged.iter().map(|&e| world.get::<VrmHandle>(e).unwrap().0.id()).collect::<HashSet<_>>();
    let pose_slots = staged.iter().map(|&e| world.get::<Transform>(e).unwrap().translation.x.to_bits())
        .collect::<HashSet<_>>();
    assert_eq!(handle_ids, [id].into_iter().collect());
    assert_eq!(pose_slots.len(), 6);
}

#[test]
fn v0411_same_light_comparison_changes_only_view_and_returns_to_previous_shot() {
    let (mut world, mut schedule, camera, _, _, _, _) = mock_camera_world(CameraShot::Selected);
    let light = world.spawn(DirectionalLight { illuminance:7250.0, ..Default::default() }).id();
    world.insert_resource(AppSettings { studio_background:super::StudioBackground::BlueStudio, ..Default::default() });
    schedule.run(&mut world);
    let original = *world.get::<Transform>(camera).unwrap();
    world.resource_mut::<Stage>().compare_same_light = true;
    schedule.run(&mut world);
    assert_ne!(world.get::<Transform>(camera), Some(&original));
    assert_eq!(world.resource::<super::SilentCameraPreview>().actual.unwrap().mode, CameraShot::Wide);
    assert_eq!(world.get::<DirectionalLight>(light).unwrap().illuminance, 7250.0);
    assert_eq!(world.resource::<AppSettings>().studio_background, super::StudioBackground::BlueStudio);
    world.resource_mut::<Stage>().compare_same_light = false;
    schedule.run(&mut world);
    assert_eq!(world.get::<Transform>(camera), Some(&original));
    assert_eq!(world.resource::<Stage>().camera_shot, CameraShot::Selected);
}

#[test]
fn v0431_dynamic_floor_guard_lifts_shallow_sink_without_accumulating() {
    let mut world = World::new();
    let root = world.spawn((Initialized,Partner,Transform::IDENTITY,GlobalTransform::IDENTITY)).id();
    let left = world.spawn((Transform::from_xyz(-0.1,-0.05,0.0),GlobalTransform::IDENTITY,ChildOf(root))).id();
    let right = world.spawn((Transform::from_xyz(0.1,0.0,0.0),GlobalTransform::IDENTITY,ChildOf(root))).id();
    world.entity_mut(root).insert((LeftFootBoneEntity(left),RightFootBoneEntity(right)));
    world.insert_resource(Stage { members:vec![synthetic_member(root,2,"fixture.vrm","B")],
        prevent_floor_sink:true,..Default::default() });
    let mut schedule = Schedule::default();
    schedule.add_systems(guard_guest_floor);
    for _ in 0..4 {
        schedule.run(&mut world);
        let root_y = world.get::<Transform>(root).unwrap().translation.y;
        let relative = world.get::<Transform>(left).unwrap().translation.y;
        assert!((root_y + relative).abs() < 1e-5);
        assert!((root_y - 0.05).abs() < 1e-5);
    }
    world.get_mut::<Transform>(left).unwrap().translation.y = 0.0;
    schedule.run(&mut world);
    assert_eq!(world.get::<Transform>(root).unwrap().translation.y,0.0);
}
