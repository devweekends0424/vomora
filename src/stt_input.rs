//! Offline speech-input preparation and explicitly requested file-only checks.
use std::{io::Read, path::Path, sync::atomic::{AtomicBool, Ordering}};

pub(super) const STT_SAMPLE_RATE: u32 = 16_000;
pub(super) const MISSING_CAPTURE: &str = "マイクから音声データを取得できませんでした。";
pub(super) const OPPOSED_CHANNELS: &str = "各入力に信号がありますが、モノラル化で互いに打ち消されています。入力チャンネルを確認してください。";

#[derive(Debug, PartialEq)]
pub(super) struct MixedCapture {
    pub(super) mono: Vec<f32>,
    pub(super) channels_missing: usize,
    pub(super) near_cancellation: bool,
}

pub(super) fn mix_capture(input: &[f32], channels: usize, cancel: &AtomicBool) -> Result<MixedCapture, String> {
    if channels == 0 || input.len() < channels {
        return Err(MISSING_CAPTURE.to_owned());
    }
    let frames = input.len() / channels;
    let mut mono = Vec::with_capacity(frames);
    let mut present = vec![false; channels];
    let mut active = vec![false; channels];
    let mut input_energy = 0.0_f64;
    let mut mixed_energy = 0.0_f64;
    let mut count = 0_usize;
    for (index, frame) in input.chunks_exact(channels).enumerate() {
        if index % 2048 == 0 && cancel.load(Ordering::Acquire) {
            return Err(super::STT_CANCELLED_ERROR.to_owned());
        }
        let mut sum = 0.0_f64;
        let mut finite = 0_usize;
        for (channel, sample) in frame.iter().copied().enumerate() {
            if !sample.is_finite() { continue; }
            let sample = f64::from(sample.clamp(-1.0, 1.0));
            present[channel] = true;
            active[channel] |= sample.abs() >= 0.001;
            sum += sample;
            finite += 1;
            input_energy += sample * sample;
        }
        count += finite;
        let sample = if finite != 0 { sum / finite as f64 } else { 0.0 };
        mixed_energy += sample * sample;
        mono.push(sample as f32);
    }
    if count == 0 { return Err(MISSING_CAPTURE.to_owned()); }
    let channels_missing = present.iter().filter(|&&observed| !observed).count();
    // A diagnostic, not automatic gain or selection of a different microphone.
    let near_cancellation = active.iter().filter(|&&witness| witness).count() >= 2
        && input_energy / count as f64 >= 0.001_f64.powi(2)
        && mixed_energy / frames as f64 <= 0.02_f64.powi(2) * (input_energy / count as f64);
    Ok(MixedCapture { mono, channels_missing, near_cancellation })
}

pub(super) fn resample_capture(input: &[f32], hz: u32, limit: usize, cancel: &AtomicBool) -> Result<Vec<f32>, String> {
    if hz == 0 || input.is_empty() { return Err(MISSING_CAPTURE.to_owned()); }
    let exact = input.len() as u128 * u128::from(STT_SAMPLE_RATE) / u128::from(hz);
    let count = usize::try_from(exact).ok().filter(|&n| n <= limit)
        .ok_or_else(|| "マイク音声の変換長が指定時間の上限を超えます。".to_owned())?;
    if count == 0 { return Err("マイク音声が短すぎます".to_owned()); }
    let mut output = Vec::with_capacity(count);
    let out_hz = u128::from(STT_SAMPLE_RATE);
    for i in 0..count {
        if i % 2048 == 0 && cancel.load(Ordering::Acquire) { return Err(super::STT_CANCELLED_ERROR.to_owned()); }
        let pos = i as u128 * u128::from(hz);
        let left = (pos / out_hz) as usize;
        let right = left.saturating_add(1).min(input.len() - 1);
        let f = (pos % out_hz) as f32 / STT_SAMPLE_RATE as f32;
        output.push(input[left] * (1.0 - f) + input[right] * f);
    }
    Ok(output)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ModelFile { Unset, Missing, Unreadable, InvalidHeader, HeaderOnly }

pub(super) fn model_file(path: &str) -> ModelFile {
    let path = path.trim();
    if path.is_empty() { return ModelFile::Unset; }
    let path = Path::new(path);
    let Ok(meta) = std::fs::metadata(path) else { return ModelFile::Missing };
    if !meta.is_file() { return ModelFile::Missing; }
    if meta.len() <= 4 { return ModelFile::InvalidHeader; }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let Ok(mut file) = options.open(path) else { return ModelFile::Unreadable };
    let mut header = [0; 4];
    if file.read_exact(&mut header).is_err() { return ModelFile::Unreadable; }
    if matches!(&header, b"lmgg" | b"GGUF") { ModelFile::HeaderOnly } else { ModelFile::InvalidHeader }
}

pub(super) fn cli_file_seen(cli: &std::ffi::OsStr, path_env: Option<&std::ffi::OsStr>) -> bool {
    let cli = Path::new(cli);
    let executable = |candidate: &Path| {
        let Ok(meta) = std::fs::metadata(candidate) else { return false };
        if !meta.is_file() { return false; }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        { true }
    };
    if cli.is_absolute() || cli.components().count() > 1 { return executable(cli); }
    path_env.is_some_and(|paths| std::env::split_paths(paths).take(64).any(|dir| executable(&dir.join(cli))))
}

/// File checks never stand in for a microphone or recognition test.
pub(super) fn setup_status_lines(model: ModelFile, cli_seen: bool, japanese: bool) -> [String; 3] {
    use ModelFile::*;
    let choose = |ja: &'static str, en: &'static str| if japanese { ja } else { en };
    let model_status = match model {
        Unset => choose("未指定", "Not selected"),
        Missing => choose("ファイルなし、または参照不可", "Not found or inaccessible"),
        Unreadable => choose("読み取り不可", "Unreadable"),
        InvalidHeader => choose("ヘッダー形式を認識できません", "Unrecognized file header"),
        HeaderOnly => choose("ヘッダーのみ確認、認識は未検証", "Header found; recognition unverified"),
    };
    let cli_status = if cli_seen {
        choose("実行ファイルあり、未起動", "Executable found; not launched")
    } else { choose("実行ファイルを確認できません", "Executable not found") };
    [
        format!("1. {}: {model_status}", choose("モデル", "Model")),
        format!("2. whisper-cli: {cli_status}"),
        choose("3. マイク: 未確認（接続・許可・入力レベルは別のテストで確認）",
            "3. Microphone: not checked (test connection, permission, and input level separately)").to_owned(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn reconcile_v0148_each_setup_stage_has_independent_unverified_state() {
        let cli_only = setup_status_lines(ModelFile::Missing, true, true);
        assert!(cli_only[0].contains("ファイルなし"));
        assert!(cli_only[1].contains("未起動"));
        assert!(cli_only[2].contains("未確認"));
        let model_only = setup_status_lines(ModelFile::HeaderOnly, false, false);
        assert!(model_only[0].contains("recognition unverified"));
        assert!(model_only[1].contains("not found"));
        assert!(model_only[2].contains("not checked"));
        let both_files = setup_status_lines(ModelFile::HeaderOnly, true, true);
        assert!(both_files[0].contains("認識は未検証"));
        assert!(both_files[2].contains("未確認"));
    }

    #[test]
    fn reconcile_v0146_stt_input_distinguishes_opposed_channels_missing_and_real_zero() {
        let cancel = AtomicBool::new(false);
        let missing = mix_capture(&[f32::NAN, f32::INFINITY], 2, &cancel);
        assert_eq!(missing, Err(MISSING_CAPTURE.to_owned()));
        let partial = mix_capture(&[f32::NAN, 0.25, f32::NAN, -0.25], 2, &cancel).unwrap();
        assert_eq!(partial.mono, [0.25, -0.25]);
        assert_eq!(partial.channels_missing, 1);
        assert!(!partial.near_cancellation);
        let opposed = mix_capture(&[0.25, -0.25, -0.25, 0.25], 2, &cancel).unwrap();
        assert_eq!(opposed.mono, [0.0,0.0]);
        assert!(opposed.near_cancellation);
        assert_eq!(opposed.channels_missing, 0);
        assert!(!mix_capture(&[0.0; 8], 2, &cancel).unwrap().near_cancellation);
        assert!(!mix_capture(&[0.25; 8], 2, &cancel).unwrap().near_cancellation);
    }

    #[test]
    fn reconcile_v0147_stt_input_resample_preserves_duration_at_44_1_and_48_khz_with_subframe_rounding() {
        let cancel = AtomicBool::new(false);
        for hz in [44_100, 48_000] {
            for len in [hz as usize, hz as usize + 1, hz as usize / 7] {
                let result = resample_capture(&vec![0.25; len], hz, 17_000, &cancel).unwrap();
                assert!((len as f64 / hz as f64 - result.len() as f64 / 16_000.0).abs() <= 1.0 / 16_000.0 + 1e-12);
                assert!(result.iter().all(|&sample| (sample - 0.25).abs() < 1e-6));
            }
        }
        assert!(resample_capture(&[0.25; 100], 48_000, 30, &cancel).is_err());
        cancel.store(true, Ordering::Release);
        assert_eq!(resample_capture(&[0.25; 100], 48_000, 40, &cancel), Err(super::super::STT_CANCELLED_ERROR.to_owned()));
    }
}
