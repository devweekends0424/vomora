//! Same-length PCM16 seam conditioning: no frame insertion/deletion.
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_LOOP_BYTES: usize = 16 * 1024 * 1024;

fn conditioned_layout(data: &[u8], stop: &AtomicBool) -> Option<crate::wav_audio::WavLayout> {
    if data.len() > MAX_LOOP_BYTES {
        return None;
    }
    let layout = crate::wav_audio::parse_wav_layout(data, stop).ok()?;
    (layout.format == 1 && layout.bits == 16 && layout.frames >= 8 && layout.channels <= 8)
        .then_some(layout)
}

#[cfg(target_os = "macos")]
pub(super) fn read_conditioned_wav(
    path: &std::path::Path,
    enabled: bool,
    stop: &AtomicBool,
) -> Option<Vec<u8>> {
    use std::io::Read;
    if !enabled
        || stop.load(Ordering::Acquire)
        || !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
    {
        return None;
    }
    use std::os::unix::fs::OpenOptionsExt;
    // Selection may have changed since validation. Do not wait for a FIFO writer.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file
        .metadata()
        .ok()
        .is_some_and(|meta| meta.is_file() && meta.len() <= MAX_LOOP_BYTES as u64)
    {
        return None;
    }
    let mut buffer = Vec::new();
    file.take(MAX_LOOP_BYTES as u64 + 1)
        .read_to_end(&mut buffer)
        .ok()?;
    condition(&mut buffer, true, stop).then_some(buffer)
}

/// Retain the same number of interleaved frames and each channel's independent seam.
fn condition(data: &mut [u8], enabled: bool, stop: &AtomicBool) -> bool {
    if !enabled {
        return false;
    }
    let Some(layout) = conditioned_layout(data, stop) else {
        return false;
    };
    // Taper for up to 8 ms and cap both segments. Never overlap the segments.
    let width = (layout.sample_rate.saturating_mul(8) / 1000)
        .clamp(2, 1024)
        .min(layout.frames / 4);
    let at = |frame, channel| layout.start + 2 * (frame * layout.channels + channel);
    let sample = |bytes: &[u8], index| i16::from_le_bytes([bytes[index], bytes[index + 1]]) as i32;
    for channel in 0..layout.channels {
        let first = sample(data, at(0, channel));
        let last = sample(data, at(layout.frames - 1, channel));
        if first == last {
            continue;
        }
        let midpoint = (first + last) / 2;
        for step in 0..width {
            let denominator = (width - 1) as i32;
            let edge_weight = denominator - step as i32;
            for index in [at(step, channel), at(layout.frames - 1 - step, channel)] {
                let old = sample(data, index);
                let new =
                    (midpoint * edge_weight + old * (denominator - edge_weight)) / denominator;
                data[index..index + 2].copy_from_slice(&(new as i16).to_le_bytes());
            }
        }
    }
    !stop.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wav(samples: &[i16]) -> Vec<u8> {
        let payload: Vec<u8> = samples.iter().flat_map(|x| x.to_le_bytes()).collect();
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + payload.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        for n in [16_u32, 0x0001_0001, 48_000, 96_000, 0x0010_0002] {
            wav.extend_from_slice(&n.to_le_bytes());
        }
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        wav.extend_from_slice(&payload);
        wav
    }

    #[test]
    fn reconcile_v0104_opposite_pcm_edges_smooth_only_when_enabled() {
        let mut fixture = vec![8_000i16; 1000];
        fixture[500..].fill(-8_000);
        let original = wav(&fixture);
        let stop = AtomicBool::new(false);
        let mut data = original.clone();
        assert!(!condition(&mut data, false, &stop));
        assert_eq!(data, original);
        assert!(condition(&mut data, true, &stop));
        let get = |d: &[u8], frame: usize| {
            let i = 44 + 2 * frame;
            i16::from_le_bytes([d[i], d[i + 1]]) as i32
        };
        assert_eq!((get(&original, 0) - get(&original, 999)).abs(), 16_000);
        assert_eq!(get(&data, 0), get(&data, 999));
        assert_eq!(&data[..44], &original[..44]);
        assert_eq!(get(&data, 400), get(&original, 400));
    }

    fn detects_grid_drift(boundaries: &[u64], period: u64) -> bool {
        boundaries
            .iter()
            .enumerate()
            .any(|(i, &frame)| frame != i as u64 * period)
    }

    #[test]
    fn reconcile_v0105_never_shortens_wav_period_and_reroutes_loop_off_the_child_restart_path() {
        use crate::bgm_route::{BgmRoute, playback_route};
        let stop = AtomicBool::new(false);
        let mut data = wav(&vec![100; 1001]);
        let frames_before = conditioned_layout(&data, &stop).unwrap().frames;
        assert!(condition(&mut data, true, &stop));
        let period = conditioned_layout(&data, &stop).unwrap().frames as u64;
        assert_eq!(period, frames_before as u64);
        assert_eq!(playback_route(None, false, true), BgmRoute::NativeDefault);
        assert_eq!(playback_route(None, false, false), BgmRoute::LegacyDefault);
        assert_eq!(
            playback_route(Some("fixture"), false, true),
            BgmRoute::NativePinned("fixture")
        );
        let boundaries: Vec<_> = (0..1024).map(|i| i * period).collect();
        let drift_fixture: Vec<_> = (0..1024).map(|i| i * period + i).collect();
        assert!(!detects_grid_drift(&boundaries, period));
        assert!(detects_grid_drift(&drift_fixture, period));
    }
}
