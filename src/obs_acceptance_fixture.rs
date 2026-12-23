//! Read-only OBS acceptance controls. Values below are fixtures, not OBS state.
use crate::window_capture_guard::WindowCaptureGuard;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Preflight {
    Unknown,
    Blocked,
    ObservedIdle,
}

// Each tuple denotes (streaming, recording) before/after. Empty unrelated
// inventories are allowed only if explicitly supplied on both sides.
fn preflight(
    before: [Option<bool>; 2],
    after: [Option<bool>; 2],
    unrelated: Option<(&[u64], &[u64])>,
    action_count: Option<u32>,
) -> Preflight {
    if before
        .into_iter()
        .chain(after)
        .any(|state| state == Some(true))
        || unrelated.is_some_and(|(old, new)| old != new)
        || action_count.is_some_and(|n| n != 0)
    {
        return Preflight::Blocked;
    }
    if before
        .into_iter()
        .chain(after)
        .all(|state| state == Some(false))
        && unrelated.is_some()
        && action_count == Some(0)
    {
        return Preflight::ObservedIdle;
    }
    Preflight::Unknown
}

#[test]
fn v0687_first_preview_observes_without_recording_streaming_or_virtual_camera_actions() {
    let classify = |preview_marker, virtual_before, virtual_after, action_count| {
        let idle = [Some(false); 2];
        let observed_idle = preflight(idle, idle, Some((&[71], &[71])), action_count)
            == Preflight::ObservedIdle;
        observed_idle && preview_marker == Some(2)
            && virtual_before == Some(false) && virtual_after == Some(false)
    };
    assert!(classify(Some(2), Some(false), Some(false), Some(0)));
    assert!(!classify(Some(1), Some(false), Some(false), Some(0)));
    assert!(!classify(Some(2), None, Some(false), Some(0)));
    assert!(!classify(Some(2), Some(false), Some(false), Some(1)));
}

#[test]
fn v0526_preflight_requires_both_idle_states_zero_actions_and_unrelated_sources() {
    let idle = [Some(false); 2];
    assert_eq!(
        preflight(idle, idle, Some((&[11, 22], &[11, 22])), Some(0)),
        Preflight::ObservedIdle
    );
    assert_eq!(
        preflight(idle, idle, Some((&[11, 22], &[11, 29])), Some(0)),
        Preflight::Blocked
    );
    assert_eq!(
        preflight(idle, [None, Some(false)], None, Some(0)),
        Preflight::Unknown
    );
    assert_eq!(
        preflight(idle, [Some(false), Some(true)], None, None),
        Preflight::Blocked
    );
    assert_eq!(
        preflight(idle, idle, Some((&[], &[])), Some(1)),
        Preflight::Blocked
    );
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OcclusionFixture {
    Fresh,
    Frozen,
    Black,
    Resumed(u64),
    Unknown,
}

fn occlusion_observation(
    before_marker: u64,
    expected_new: u64,
    received: Option<u64>,
    black: bool,
    requested_visible_at: Option<u64>,
    sample_at: u64,
) -> OcclusionFixture {
    if black {
        return OcclusionFixture::Black;
    }
    match received {
        Some(marker) if marker == expected_new && marker != before_marker => {
            match requested_visible_at {
                Some(start) => sample_at
                    .checked_sub(start)
                    .map_or(OcclusionFixture::Unknown, OcclusionFixture::Resumed),
                None => OcclusionFixture::Fresh,
            }
        }
        Some(marker) if marker == before_marker => OcclusionFixture::Frozen,
        _ => OcclusionFixture::Unknown,
    }
}

#[test]
fn v0527_black_frozen_and_fresh_recovery_keep_separate_labels_and_times() {
    use OcclusionFixture::*;
    assert_eq!(
        occlusion_observation(3, 4, Some(4), false, None, 100),
        Fresh
    );
    assert_eq!(
        occlusion_observation(3, 4, Some(3), false, None, 120),
        Frozen
    );
    assert_eq!(occlusion_observation(3, 4, None, true, None, 140), Black);
    assert_eq!(
        occlusion_observation(3, 4, None, false, Some(200), 280),
        Unknown
    );
    assert_eq!(
        occlusion_observation(3, 4, Some(3), false, Some(200), 290),
        Frozen
    );
    assert_eq!(
        occlusion_observation(3, 4, Some(4), false, Some(200), 320),
        Resumed(120)
    );
    assert_eq!(
        occlusion_observation(3, 4, Some(4), false, Some(200), 199),
        Unknown
    );
}

#[test]
fn v0528_local_lock_is_not_an_os_compositor_filter() {
    struct FixturePixels {
        primary_operator: bool,
        detached_notice: bool,
        desktop_notice: bool,
    }
    let mut guard = WindowCaptureGuard::default();
    guard.request_toggle();
    guard.request_toggle(); // Confirmation must not leak onto the capture surface.
    let pixels = FixturePixels {
        primary_operator: !guard.hides_controls(),
        detached_notice: guard.confirmation_pending(),
        desktop_notice: true, // A synthetic OS overlay outside the app's authority.
    };
    assert!(!pixels.primary_operator);
    assert!(pixels.detached_notice);
    assert!(pixels.desktop_notice);
}

#[derive(Default, Debug, PartialEq)]
struct DelaySummary {
    matched: usize,
    playback_missing: usize,
    receiver_missing: usize,
    invalid_clock: usize,
    median_ms: Option<f64>,
    max_ms: Option<i128>,
}

// Compare only independently correlated observations on a common timeline.
// Negative deltas are meaningful (receiver preceded playback), not missing.
fn delay_summary(trials: &[(Option<u64>, Option<u64>, bool)]) -> DelaySummary {
    let mut summary = DelaySummary::default();
    let mut delays = Vec::new();
    for &(playback, receiver, common_clock) in trials {
        summary.playback_missing += usize::from(playback.is_none());
        summary.receiver_missing += usize::from(receiver.is_none());
        if let (Some(a), Some(b)) = (playback, receiver) {
            if common_clock {
                delays.push(i128::from(b) - i128::from(a));
            } else {
                summary.invalid_clock += 1;
            }
        }
    }
    delays.sort_unstable();
    let n = delays.len();
    summary.matched = n;
    if n > 0 {
        summary.median_ms = Some((delays[(n - 1) / 2] + delays[n / 2]) as f64 / 2.0);
        summary.max_ms = delays.last().copied();
    }
    summary
}

#[test]
fn v0540_five_synthetic_time_pairs_exclude_missing_receipts_without_hiding_counts() {
    let rows = include_str!("../docs/fixtures/obs-caption-timing-synthetic.tsv");
    let pairs: Vec<_> = rows
        .lines()
        .skip(1)
        .map(|row| {
            let columns: Vec<_> = row.split('\t').collect();
            assert_eq!(columns[4], "synthetic");
            let parse = |text: &str| {
                if text == "unknown" {
                    None
                } else {
                    Some(text.parse::<u64>().unwrap())
                }
            };
            (parse(columns[1]), parse(columns[2]), columns[3] == "same")
        })
        .collect();
    assert_eq!(pairs.len(), 5);
    assert_eq!(
        delay_summary(&pairs),
        DelaySummary {
            matched: 3,
            playback_missing: 1,
            receiver_missing: 1,
            invalid_clock: 0,
            median_ms: Some(28.0),
            max_ms: Some(45),
        }
    );
    let controls = delay_summary(&[(Some(100), Some(110), false), (Some(100), Some(92), true)]);
    assert_eq!(controls.invalid_clock, 1);
    assert_eq!(controls.median_ms, Some(-8.0));
    assert_eq!(delay_summary(&[(None, None, true)]).median_ms, None);
}

#[derive(Debug, serde::Serialize)]
struct ReceiverStages {
    app_submitted_ms: Option<u64>,
    app_preview_observed_ms: Option<u64>,
    obs_receiver_observed_ms: Option<u64>,
    evidence: &'static str,
}

impl ReceiverStages {
    fn synthetic(
        app_submitted_ms: u64,
        app_preview_observed_ms: Option<u64>,
        obs_simulation_ms: Option<u64>,
    ) -> Self {
        Self {
            app_submitted_ms: Some(app_submitted_ms),
            app_preview_observed_ms: app_preview_observed_ms.filter(|&p| p >= app_submitted_ms),
            obs_receiver_observed_ms: obs_simulation_ms.filter(|&r| r >= app_submitted_ms),
            evidence: "synthetic_not_receiver_acceptance",
        }
    }
}

#[test]
fn v0649_app_visible_and_submit_never_fill_missing_obs_receipt() {
    let no_obs = serde_json::to_value(ReceiverStages::synthetic(10, Some(35), None)).unwrap();
    assert_eq!(no_obs["app_submitted_ms"], 10);
    assert_eq!(no_obs["app_preview_observed_ms"], 35);
    assert!(no_obs["obs_receiver_observed_ms"].is_null());
    assert_eq!(no_obs["evidence"], "synthetic_not_receiver_acceptance");
    let synthetic_receiver =
        serde_json::to_value(ReceiverStages::synthetic(10, Some(35), Some(80))).unwrap();
    assert_eq!(synthetic_receiver["obs_receiver_observed_ms"], 80);
    assert_eq!(
        synthetic_receiver["evidence"],
        "synthetic_not_receiver_acceptance"
    );
}

#[test]
fn v0689_compatibility_dispositions_are_single_and_scoped_per_row() {
    let source = include_str!("../docs/COMPATIBILITY-EVIDENCE.md");
    let section = source.split("## 移行判定 / Migration disposition").nth(1).unwrap();
    let dispositions = ["変更なし / Unchanged", "移行必須 / Migration required", "未確認 / Unverified"];
    let rows: Vec<Vec<_>> = section.lines().filter_map(|line| {
        let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
        (cells.len() == 3 && dispositions.contains(&cells[0])).then_some(cells)
    }).collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows.iter().map(|r| r[0]).collect::<Vec<_>>(), dispositions);
    assert!(rows[0][1].contains("CSV v1"));
    assert!(rows[1][2].contains("Relink"));
    assert!(rows[2][1].contains("OBS receiver"));
}
