//! Content-free statistics for the explicit, short microphone-level check.
//! This module accepts already-normalized samples and retains no audio.
const NEAR_FULL_SCALE: f32 = 0.995;
const SIGNAL_RMS: f32 = 0.001;

use std::time::{Duration, Instant};

pub(super) const PROBE_DURATION: Duration = Duration::from_secs(3);

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ProbePhase {
    Idle,
    Preparing,
    Measuring(u64),
    Finishing,
}

pub(super) fn probe_phase(
    pending: bool, started_at: Option<Instant>, active: bool, cancelled: bool, now: Instant,
) -> ProbePhase {
    if !pending { return ProbePhase::Idle; }
    if cancelled { return ProbePhase::Finishing; }
    let Some(start) = started_at else { return ProbePhase::Preparing };
    let remaining = PROBE_DURATION.saturating_sub(now.saturating_duration_since(start));
    if !active || remaining.is_zero() { return ProbePhase::Finishing; }
    ProbePhase::Measuring(remaining.as_nanos().div_ceil(1_000_000_000) as u64)
}

pub(super) fn probe_phase_label(phase: &ProbePhase, language:crate::UiLanguage)->Option<String>{
    let text=|ja,en| language.text(ja,en).into();
    match phase {
        ProbePhase::Idle => None,
        ProbePhase::Preparing => Some(text("マイク準備中…","Preparing microphone…")),
        ProbePhase::Measuring(seconds) => Some(match language {
            crate::UiLanguage::English => format!("{seconds} s left"),
            _ => format!("残り{seconds}秒"),
        }),
        ProbePhase::Finishing => Some(text("マイク終了処理中…","Releasing microphone…")),
    }
}

/// Apply only to complete mono capture before WAV quantization. Non-finite
/// samples neither change the finite mean nor turn into synthetic signal.
pub(super) fn remove_dc(samples: &mut [f32]) {
    let (sum, count) = samples.iter().copied().filter(|x| x.is_finite())
        .fold((0.0_f64, 0_u64), |(sum, n), x| (sum + f64::from(x), n + 1));
    let mean = if count == 0 { 0.0 } else { sum / count as f64 };
    for sample in samples {
        *sample = if sample.is_finite() { (f64::from(*sample) - mean).clamp(-1.0, 1.0) as f32 } else { 0.0 };
    }
}

#[derive(Default)]
pub(super) struct LevelBlock {
    pub(super) samples: u64,
    pub(super) near_full_scale: u64,
    pub(super) nonzero: u64,
    pub(super) rms: f32,
    pub(super) peak: f32,
    pub(super) regions_started: u32,
    pub(super) longest_region_frames: u32,
    pub(super) region_tail_frames: u32,
}

pub(super) fn level_frames<T: Copy>(
    samples: &[T], channels: usize, previous_tail: u32, normalize: impl Fn(T) -> f32,
) -> LevelBlock {
    let mut block = LevelBlock { region_tail_frames: previous_tail, ..LevelBlock::default() };
    let mut sum = 0.0_f64;
    for frame in samples.chunks_exact(channels.max(1)) {
        let mut near_limit = false;
        for sample in frame.iter().copied().map(&normalize).filter(|sample| sample.is_finite()) {
            let amplitude = sample.abs().min(1.0);
            block.samples += 1;
            block.nonzero += u64::from(amplitude != 0.0);
            block.near_full_scale += u64::from(amplitude >= NEAR_FULL_SCALE);
            near_limit |= amplitude >= NEAR_FULL_SCALE;
            sum += f64::from(amplitude) * f64::from(amplitude);
            block.peak = block.peak.max(amplitude);
        }
        // Duration is expressed in frames, not interleaved channel samples.
        if near_limit {
            if block.region_tail_frames == 0 { block.regions_started += 1; }
            block.region_tail_frames = block.region_tail_frames.saturating_add(1);
            block.longest_region_frames = block.longest_region_frames.max(block.region_tail_frames);
        } else {
            block.region_tail_frames = 0;
        }
    }
    if block.samples > 0 {
        block.rms = (sum / block.samples as f64).sqrt() as f32;
    }
    block
}

const HOLD_MS: u32 = 650;
const FALL_MS: u32 = 350;

pub(super) fn timestamped_peak(peak: f32, now_ms: u32) -> u64 {
    (u64::from(now_ms) << 32) | u64::from(peak.to_bits())
}

pub(super) fn held_peak(record: u64, now_ms: u32) -> f32 {
    let at_ms = (record >> 32) as u32;
    let peak = f32::from_bits(record as u32);
    // A UI timestamp can have been captured just before a newer callback.
    let elapsed = now_ms.wrapping_sub(at_ms) as i32;
    let expired_ms = (elapsed.max(0) as u32).saturating_sub(HOLD_MS);
    peak * (1.0 - (expired_ms as f32 / FALL_MS as f32).min(1.0))
}

pub(super) fn clip_pattern(regions: u64, longest_frames: u32) -> &'static str {
    match (regions, longest_frames) {
        (0, _) => "none",
        (_, 2..) => "consecutive_frames",
        (1, _) => "isolated_frame",
        _ => "separated_frames",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InputLevel {
    NoSamples,
    ZeroSignal,
    Quiet,
    Signal,
    NearFullScale,
}

impl InputLevel {
    pub(super) fn assess(samples: u64, nonzero: u64, near_full_scale: u64, peak_rms: f32) -> Self {
        if samples == 0 {
            Self::NoSamples
        } else if nonzero == 0 {
            Self::ZeroSignal
        } else if near_full_scale >= 3 {
            // Repeated near-limit samples are a warning, not proof of clipping.
            Self::NearFullScale
        } else if peak_rms > SIGNAL_RMS {
            Self::Signal
        } else {
            Self::Quiet
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::NoSamples => "no_samples",
            Self::ZeroSignal => "zero_signal",
            Self::Quiet => "quiet",
            Self::Signal => "signal",
            Self::NearFullScale => "near_full_scale",
        }
    }

    pub(super) fn signal_detected(self) -> bool {
        matches!(self, Self::Signal | Self::NearFullScale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evaluate(samples: impl IntoIterator<Item = f32>) -> InputLevel {
        let samples: Vec<_> = samples.into_iter().collect();
        let block = level_frames(&samples, 1, 0, |x| x);
        InputLevel::assess(block.samples, block.nonzero, block.near_full_scale, block.rms)
    }

    #[test]
    fn reconcile_v0126_probe_countdown_is_based_on_worker_start_and_waits_for_terminal_release() {
        use ProbePhase::*;
        let click = Instant::now();
        let start = click + Duration::from_millis(1_800);
        assert_eq!(probe_phase(true, None, false, false, start), Preparing);
        assert_eq!(probe_phase(true, Some(start), true, false, start), Measuring(3));
        assert_eq!(probe_phase(true, Some(start), true, false, start + Duration::from_millis(2_999)), Measuring(1));
        assert_eq!(probe_phase(true, Some(start), true, false, start + PROBE_DURATION), Finishing);
        assert_eq!(probe_phase(true, None, false, true, click), Finishing);
        assert_eq!(probe_phase(true, Some(start), false, false, start), Finishing);
        assert_eq!(probe_phase(false, Some(start), true, false, start), Idle);
        let label=|phase|probe_phase_label(&phase,crate::UiLanguage::Japanese);
        assert_eq!(label(Preparing).as_deref(),Some("マイク準備中…"));
        assert_eq!(label(Measuring(3)).as_deref(),Some("残り3秒"));
        assert_eq!(label(Finishing).as_deref(),Some("マイク終了処理中…"));
        assert_eq!(label(probe_phase(false,Some(start),true,false,start+Duration::from_secs(4))),None);
    }

    #[test]
    fn mono_dc_removal_preserves_weak_tone_and_keeps_invalid_values_silent() {
        let mut dc = [0.27_f32; 4096];
        dc[0] = f32::NAN;
        remove_dc(&mut dc);
        assert!(dc.iter().all(|&x| x == 0.0));
        let pure: Vec<_> = (0..1600).map(|n| (n as f32 * std::f32::consts::TAU / 16.0).sin() * 0.0005).collect();
        let mut biased: Vec<_> = pure.iter().map(|sample| sample + 0.3).collect();
        remove_dc(&mut biased);
        assert!(pure.iter().zip(biased).all(|(&a,b)| (a-b).abs() < 0.000_001));
    }

    #[test]
    fn microphone_level_keeps_exact_zero_weak_signal_and_threshold_crossings_apart() {
        assert_eq!(evaluate([0.0]), InputLevel::ZeroSignal);
        assert_eq!(evaluate([SIGNAL_RMS * 0.99, -SIGNAL_RMS * 0.99]), InputLevel::Quiet);
        assert_eq!(evaluate([SIGNAL_RMS, -SIGNAL_RMS]), InputLevel::Quiet);
        assert_eq!(evaluate([SIGNAL_RMS * 1.01, -SIGNAL_RMS * 1.01]), InputLevel::Signal);
    }

    #[test]
    fn peak_marker_holds_then_decays_without_changing_live_rms() {
        let block = level_frames(&[1.0, 0.0, 0.0, 0.0], 1, 0, |x| x);
        let mark = timestamped_peak(block.peak, 100);
        assert_eq!(block.rms, 0.5);
        assert_eq!(held_peak(mark, 99), 1.0);
        assert_eq!(held_peak(mark, 750), 1.0);
        assert_eq!(held_peak(mark, 925), 0.5);
        assert_eq!(held_peak(mark, 1100), 0.0);
        assert_eq!(held_peak(timestamped_peak(1.0, u32::MAX - 10), 20), 1.0);
    }

    #[test]
    fn clips_count_frames_and_continue_across_callbacks() {
        let a = level_frames(&[0.0, 0.0, 1.0, -1.0], 2, 0, |x| x);
        assert_eq!((a.regions_started, a.longest_region_frames), (1, 1));
        assert_eq!(clip_pattern(1, 1), "isolated_frame");
        let b = level_frames(&[1.0, 0.0, f32::INFINITY, f32::NAN, 0.0, 1.0], 2, a.region_tail_frames, |x| x);
        assert_eq!((b.regions_started, b.longest_region_frames, b.region_tail_frames), (1, 2, 1));
        assert_eq!(clip_pattern(2, 2), "consecutive_frames");
        assert_eq!(clip_pattern(2, 1), "separated_frames");
        assert_eq!(b.samples, 4);
        assert!(b.rms.is_finite() && b.peak.is_finite());
    }

    #[test]
    fn handles_no_callback_invalid_input_and_quiet_distinctly() {
        assert_eq!(evaluate([]), InputLevel::NoSamples);
        assert_eq!(evaluate([f32::NAN, f32::INFINITY]), InputLevel::NoSamples);
        assert_eq!(evaluate([0.0, -0.0, f32::NAN]), InputLevel::ZeroSignal);
        assert_eq!(evaluate([0.0, 0.0001, -0.0001]), InputLevel::Quiet);
    }

    #[test]
    fn detects_repeated_full_scale_even_if_block_rms_is_low() {
        let mut samples = vec![0.0; 16_000];
        samples[..3].copy_from_slice(&[-1.0, 0.999, 0.995]);
        let block = level_frames(&samples, 1, 0, |x| x);
        assert_eq!(block.near_full_scale, 3);
        assert!(block.rms < 0.02);
        assert_eq!(
            InputLevel::assess(block.samples, block.nonzero, block.near_full_scale, block.rms),
            InputLevel::NearFullScale
        );
    }

    #[test]
    fn ordinary_signal_below_full_scale_warn_limit_is_not_clipping() {
        assert_eq!(evaluate([0.02, 0.25, -0.1]), InputLevel::Signal);
        assert_eq!(evaluate([0.1, -1.0, 0.999]), InputLevel::Signal);
    }
}
