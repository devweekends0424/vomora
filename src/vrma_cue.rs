//! Local, explicit, session-only animation cue. No hotkey interception.

use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    unix_identity: (u64, u64, i64, i64),
    #[cfg(not(unix))]
    created: Option<SystemTime>,
}

impl FileStamp {
    fn from_meta(metadata: &std::fs::Metadata) -> Option<Self> {
        if !metadata.is_file() { return None; }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            size: metadata.len(), modified: metadata.modified().ok()?,
            #[cfg(unix)]
            unix_identity: (metadata.dev(), metadata.ino(), metadata.ctime(), metadata.ctime_nsec()),
            #[cfg(not(unix))]
            created: metadata.created().ok(),
        })
    }
}

#[derive(Clone)]
pub(super) struct VerifiedClip {
    path: PathBuf,
    stamp: FileStamp,
}

impl VerifiedClip {
    /// Call only for a clip whose ordinary local playback was confirmed.
    pub(super) fn arm(path: &Path) -> Option<Self> {
        let path = path.canonicalize().ok()?;
        if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vrma")) {
            return None;
        }
        let stamp = FileStamp::from_meta(&path.metadata().ok()?)?;
        Some(Self { path, stamp })
    }

    pub(super) fn verified_path(&self) -> Option<PathBuf> {
        let current = Self::arm(&self.path)?;
        (current.path == self.path && current.stamp == self.stamp).then(|| self.path.clone())
    }

    pub(super) fn file_name(&self) -> &str {
        self.path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("VRMA")
    }
}

#[derive(Default)]
pub(super) struct CueEdge(bool);

impl CueEdge {
    pub(super) fn request(
        &mut self,
        audible_lead: bool,
        on_speech: bool,
        manual: bool,
        available: bool,
    ) -> bool {
        let rising = audible_lead && !self.0;
        self.0 = audible_lead;
        // Do not queue blocked triggers: a later idle frame is not consent
        // to start some earlier speech motion.
        available && (manual || on_speech && rising)
    }
}

#[derive(Clone, Copy)]
pub(super) struct ClipTiming {
    pub(super) rate: f32,
    pub(super) blend_ms: u16,
    pub(super) range_enabled: bool,
    pub(super) start: f32,
    pub(super) end: f32,
    pub(super) intensity: Intensity,
}

impl Default for ClipTiming {
    fn default() -> Self { Self { rate:1.0, blend_ms:300, range_enabled:false, start:0.0, end:1.0, intensity:Intensity::Unrated } }
}

impl ClipTiming {
    pub(super) fn rate(self) -> f32 {
        if self.rate.is_finite() { self.rate.clamp(0.25, 3.0) } else { 1.0 }
    }

    pub(super) fn bounds(self, duration: f32) -> Option<(f32, f32)> {
        (self.range_enabled && self.start.is_finite() && self.end.is_finite()
            && self.start >= 0.0 && self.end <= duration && self.end - self.start >= 0.05)
            .then_some((self.start, self.end))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Intensity { #[default] Unrated, Gentle, Medium, Strong }

impl Intensity {
    pub(super) const ALL: [Self; 4] = [Self::Unrated, Self::Gentle, Self::Medium, Self::Strong];
    pub(super) fn label(self, language: super::UiLanguage) -> &'static str {
        match self {
            Self::Unrated => language.text("強さ：未分類", "Intensity: untagged"),
            Self::Gentle => language.text("控えめ", "Gentle"),
            Self::Medium => language.text("ふつう", "Medium"),
            Self::Strong => language.text("大きめ", "Strong"),
        }
    }
}

pub(super) fn clips_by_intensity(
    clips: &std::collections::HashMap<PathBuf, ClipTiming>, filter: Option<Intensity>,
) -> Vec<(&Path, Intensity)> {
    let mut result = clips.iter().filter(|(_, timing)| filter.is_none_or(|tag| timing.intensity == tag))
        .map(|(path, timing)| (path.as_path(), timing.intensity)).collect::<Vec<_>>();
    result.sort_by(|a, b| a.0.file_name().cmp(&b.0.file_name()).then_with(|| a.0.cmp(b.0)));
    result
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Remaining { Loop, Seconds(f32) }

pub(super) fn remaining(duration: f32, seek: f32, rate: f32, looping: bool) -> Option<Remaining> {
    if !duration.is_finite() || duration <= 0.0 || !seek.is_finite() || !rate.is_finite() || rate <= 0.0 {
        return None;
    }
    if looping { return Some(Remaining::Loop); }
    Some(Remaining::Seconds(((duration - seek.max(0.0)).max(0.0) / rate * 10.0).ceil() / 10.0))
}

pub(super) fn range_sample(start: f32, end: f32, seek: f32) -> f32 {
    if !seek.is_finite() || seek < start { return start; }
    if seek < end { return seek; }
    let value = start + (seek - start).rem_euclid(end - start);
    if value >= end { start } else { value }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RegistrationStatus { #[default] Unregistered, PendingMissing, NeedsReview }

pub(super) fn registration_status(path: Option<&Path>, exists: impl FnOnce(&Path) -> bool) -> RegistrationStatus {
    match path {
        None => RegistrationStatus::Unregistered,
        Some(path) if path.is_absolute() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("vrma")) && exists(path) =>
            RegistrationStatus::NeedsReview,
        Some(_) => RegistrationStatus::PendingMissing,
    }
}

#[derive(Default)]
pub(super) struct ManualPress {
    held: bool,
}

impl ManualPress {
    pub(super) fn request(&mut self, down: bool, focused: bool, click: bool, available: bool) -> bool {
        let rising = down && !self.held;
        self.held = down;
        available && if down { focused && rising } else { click }
    }

    pub(super) fn waiting_for_release(&self) -> bool { self.held }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cue_is_opt_in_and_only_runs_once_per_rising_edge() {
        let mut e = CueEdge::default();
        assert!(!e.request(true, false, false, true));
        assert!(!e.request(true, true, false, true));
        assert!(!e.request(false, true, false, true));
        assert!(e.request(true, true, false, true));
        assert!(!e.request(true, true, false, true));
        assert!(e.request(true, false, true, true));
    }

    #[test]
    fn rejected_request_never_runs_later() {
        let mut e = CueEdge::default();
        assert!(!e.request(true, true, true, false));
        assert!(!e.request(true, true, false, true));
        assert!(!e.request(false, true, false, true));
        assert!(e.request(true, true, false, true));
    }

    #[test]
    fn changed_missing_and_nonfiles_fail_closed() {
        let root = std::env::temp_dir().join(format!(
            "vrma-cue-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir(&root).unwrap();
        let clip = root.join("local.vrma");
        assert!(VerifiedClip::arm(&clip).is_none());
        std::fs::write(&clip, b"fixture").unwrap();
        let verified = VerifiedClip::arm(&clip).unwrap();
        assert!(verified.verified_path().is_some());
        std::fs::write(&clip, b"changed fixture").unwrap();
        assert!(verified.verified_path().is_none());
        std::fs::remove_file(&clip).unwrap();
        assert!(verified.verified_path().is_none());
        assert!(VerifiedClip::arm(&root).is_none());
        std::fs::remove_dir(&root).unwrap();
    }
}

#[test]
fn v0414_holding_enter_only_admits_first_edge_and_release_allows_second() {
    let mut trigger = ManualPress::default();
    assert!(trigger.request(true,true,true,true));
    assert!(trigger.waiting_for_release());
    for _ in 0..32 { assert!(!trigger.request(true,true,true,true)); }
    assert!(!trigger.request(false,true,false,true));
    assert!(!trigger.waiting_for_release());
    assert!(trigger.request(true,true,true,true));
}

#[cfg(all(test,unix))]
#[test]
fn v0416_same_name_same_size_same_mtime_replacement_requires_reverification() {
    let observed = FileStamp {
        size: 16, modified:SystemTime::UNIX_EPOCH,
        unix_identity:(2,100,420,0),
    };
    let valid = |next: &FileStamp| next == &observed;
    assert!(valid(&observed));
    assert!(!valid(&FileStamp { unix_identity:(2,101,420,0), ..observed.clone() }));
    assert!(!valid(&FileStamp { unix_identity:(2,100,421,0), ..observed.clone() }));
}

#[test]
fn v0433_motion_intensity_filter_returns_only_matching_session_tag() {
    let files = [("a.vrma",Intensity::Gentle),("b.vrma",Intensity::Medium),("c.vrma",Intensity::Strong)]
        .into_iter().map(|(path,intensity)| (PathBuf::from(path),ClipTiming { intensity,..Default::default() }))
        .collect();
    assert_eq!(clips_by_intensity(&files,None).len(),3);
    assert_eq!(clips_by_intensity(&files,Some(Intensity::Medium)),[(Path::new("b.vrma"),Intensity::Medium)]);
}
