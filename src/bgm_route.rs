//! Select playback with no implicit fallback for a deliberately fixed device.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BgmRoute<'a> {
    LegacyDefault,
    NativeDefault,
    NativePinned(&'a str),
}

pub(super) fn selected_route(fixed: Option<&str>, ducking: bool) -> BgmRoute<'_> {
    match (fixed, ducking) {
        (Some(id), _) => BgmRoute::NativePinned(id),
        (None, true) => BgmRoute::NativeDefault,
        (None, false) => BgmRoute::LegacyDefault,
    }
}

/// Looping shares one native player; no process restart/polling gap at each seam.
pub(super) fn playback_route(fixed:Option<&str>, ducking:bool, looping:bool)->BgmRoute<'_>{
    selected_route(fixed,ducking||looping)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct OutputSnapshot(Option<String>);

impl OutputSnapshot {
    pub(super) fn capture(fixed: Option<&str>) -> Self { Self(fixed.map(str::to_owned)) }
    pub(super) fn fixed(&self) -> Option<&str> { self.0.as_deref() }
}

pub(super) fn pinned_route_is_ready(
    expected: &str,
    observed: Option<&str>,
    device_is_alive: bool,
) -> bool {
    device_is_alive && !expected.is_empty() && observed == Some(expected)
}

/// Position reported by the player, not a measurement at the speakers.
#[derive(Default)]
pub(super) struct MediaClock(std::sync::atomic::AtomicU64);

impl MediaClock {
    #[cfg(any(target_os = "macos", test))]
    pub(super) fn observe_seconds(&self, seconds: f64) {
        if seconds.is_finite() && seconds >= 0.0 {
            let millis = (seconds * 1_000.0) as u64;
            self.0.store(millis.saturating_add(1), std::sync::atomic::Ordering::Release);
        }
    }

    pub(super) fn last_ms(&self) -> Option<u64> {
        self.0.load(std::sync::atomic::Ordering::Acquire).checked_sub(1)
    }
}

/// A stop request is not a terminal result; only the owning player reports
/// whether it completed naturally, skipped spawn, or released after Stop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum End {
    Completed,
    StoppedBeforePlay,
    ReleasedAfterStop,
}

pub(super) enum WorkerResult {
    Ended(End),
    Failed(String),
    ReleaseUnconfirmed(Box<dyn FnMut() -> bool + Send>),
}

pub(super) const STOP_UNCONFIRMED: &str = "BGMの終了を確認できません。前の再生が終了するまで、新しいBGMは開始しません。";
pub(super) const FIXED_OUTPUT_UNAVAILABLE: &str = "指定したBGM出力を開けません。既定の出力には切り替えません。";

pub(super) fn fixed_output<T>(id: Option<&str>, resolve: impl FnOnce(&str) -> Result<T, String>) -> Result<Option<T>, String> {
    id.map(|id| resolve(id).map_err(|_| FIXED_OUTPUT_UNAVAILABLE.to_owned())).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgm_clock_keeps_unknown_distinct_from_zero_and_accepts_loop_wrap() {
        let clock = MediaClock::default();
        assert_eq!(clock.last_ms(), None);
        clock.observe_seconds(f64::NAN);
        assert_eq!(clock.last_ms(), None);
        clock.observe_seconds(0.0);
        assert_eq!(clock.last_ms(), Some(0));
        clock.observe_seconds(1.75);
        clock.observe_seconds(-1.0);
        assert_eq!(clock.last_ms(), Some(1750));
        clock.observe_seconds(0.01);
        assert_eq!(clock.last_ms(), Some(10));
    }

    #[test]
    fn bgm_output_edit_is_used_by_next_manual_play_not_by_the_active_snapshot() {
        let mut configured = Some("route-A".to_owned());
        let active = OutputSnapshot::capture(configured.as_deref());
        configured = Some("route-B".to_owned());
        let later = OutputSnapshot::capture(configured.as_deref());
        assert_eq!(active.fixed(), Some("route-A"));
        assert_eq!(later.fixed(), Some("route-B"));
        assert_eq!(selected_route(active.fixed(), true), BgmRoute::NativePinned("route-A"));
    }

    #[test]
    fn default_keeps_existing_player_but_explicit_device_always_pins() {
        assert_eq!(selected_route(None, false), BgmRoute::LegacyDefault);
        assert_eq!(selected_route(None, true), BgmRoute::NativeDefault);
        for ducking in [false, true] {
            assert_eq!(
                selected_route(Some("fixture"), ducking),
                BgmRoute::NativePinned("fixture")
            );
            // Even invalid stored explicit choices are errors, not system default.
            assert_eq!(
                selected_route(Some(""), ducking),
                BgmRoute::NativePinned("")
            );
        }
    }

    #[test]
    fn bgm_pinned_failure_never_reaches_the_default_output() {
        let checks = std::cell::Cell::new(0);
        let resolve = |id: &str| {
            checks.set(checks.get() + 1);
            assert_eq!(id, "selected-BGM");
            Err::<(), _>("different device not found".to_owned())
        };
        assert_eq!(fixed_output(Some("selected-BGM"), resolve), Err(FIXED_OUTPUT_UNAVAILABLE.to_owned()));
        assert_eq!(checks.get(), 1);
        assert_eq!(fixed_output(None, |_| -> Result<(), String> { panic!("default is not a fixed lookup") }), Ok(None));
    }

    #[test]
    fn ignores_lookalike_and_failed_or_disconnected_route() {
        assert!(pinned_route_is_ready("fixture", Some("fixture"), true));
        assert!(!pinned_route_is_ready(
            "fixture",
            Some("same name other uid"),
            true
        ));
        assert!(!pinned_route_is_ready("fixture", Some("fixture"), false));
        assert!(!pinned_route_is_ready("fixture", None, true));
        assert!(!pinned_route_is_ready("", Some(""), true));
    }
}
