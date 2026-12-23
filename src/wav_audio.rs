use crate::tts_failure::SpeechFailure;
use std::time::Duration;

pub(crate) const MAX_WAV_BYTES: usize = 128 * 1024 * 1024;
pub(crate) const WAV_SIZE_ERROR: &str = "TTS音声が128 MiBの再生上限を超えています。";


pub(crate) fn wav_amplitude_envelope(
    bytes: &[u8],
    interval: Duration,
) -> Result<(Vec<f32>, Duration), String> {
    wav_amplitude_envelope_cancellable(bytes, interval, &std::sync::atomic::AtomicBool::new(false)).map_err(|error| error.to_string())
}

pub(crate) struct WavLayout {
    pub start: usize,
    pub frames: usize,
    pub channels: usize,
    pub sample_rate: usize,
    pub bits: usize,
    pub format: u16,
    pub bytes_per_sample: usize,
}

fn check_cancel(cancel: &std::sync::atomic::AtomicBool) -> Result<(), SpeechFailure> {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(SpeechFailure::Cancelled(None));
    }
    Ok(())
}

pub(crate) fn parse_wav_layout(bytes: &[u8], cancel: &std::sync::atomic::AtomicBool) -> Result<WavLayout, SpeechFailure> {
    check_cancel(cancel)?;
    if bytes.len() > MAX_WAV_BYTES {
        return Err(SpeechFailure::Failed(WAV_SIZE_ERROR.to_owned()));
    }
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err(SpeechFailure::Failed("TTS音声がWAV形式ではありません。".to_owned()));
    }
    let riff_size = wav_u32_le(&bytes[4..8])? as usize;
    let riff_end = 8_usize
        .checked_add(riff_size)
        .filter(|end| *end >= 12 && *end <= bytes.len())
        .ok_or_else(|| "TTS WAVのRIFFサイズが不正です。".to_owned())?;
    let mut channels = 0_usize;
    let mut sample_rate = 0_usize;
    let mut bits = 0_usize;
    let mut format = 0_u16;
    let mut block_align = 0_usize;
    let mut byte_rate = 0_usize;
    let mut format_chunk_found = false;
    let mut data = None;
    let mut cursor = 12_usize;
    while cursor < riff_end {
        check_cancel(cancel)?;
        if riff_end.saturating_sub(cursor) < 8 {
            return Err(SpeechFailure::Failed("TTS WAVチャンクヘッダーが不完全です。".to_owned()));
        }
        let id = &bytes[cursor..cursor + 4];
        let size = wav_u32_le(&bytes[cursor + 4..cursor + 8])? as usize;
        let start = cursor + 8;
        let Some(end) = start.checked_add(size).filter(|end| *end <= riff_end) else {
            return Err(SpeechFailure::Failed("TTS WAVチャンクの長さが不正です。".to_owned()));
        };
        match id {
            b"fmt " => {
                if format_chunk_found {
                    return Err(SpeechFailure::Failed("TTS WAVにfmtチャンクが複数あります。".to_owned()));
                }
                if size < 16 {
                    return Err(SpeechFailure::Failed("TTS WAVのfmtチャンクが短すぎます。".to_owned()));
                }
                format_chunk_found = true;
                format = wav_u16_le(&bytes[start..start + 2])?;
                channels = wav_u16_le(&bytes[start + 2..start + 4])? as usize;
                sample_rate = wav_u32_le(&bytes[start + 4..start + 8])? as usize;
                byte_rate = wav_u32_le(&bytes[start + 8..start + 12])? as usize;
                block_align = wav_u16_le(&bytes[start + 12..start + 14])? as usize;
                bits = wav_u16_le(&bytes[start + 14..start + 16])? as usize;
            }
            b"data" => {
                if data.replace((start, end)).is_some() {
                    return Err(SpeechFailure::Failed("TTS WAVにdataチャンクが複数あります。".to_owned()));
                }
            }
            _ => {}
        }
        cursor = end
            .checked_add(size & 1)
            .filter(|padded_end| *padded_end <= riff_end)
            .ok_or_else(|| "TTS WAVの奇数長チャンクにパディングがありません。".to_owned())?;
    }
    if !format_chunk_found {
        return Err(SpeechFailure::Failed("TTS WAVにfmtチャンクがありません。".to_owned()));
    }
    let (start, end) = data.ok_or_else(|| "TTS WAVに音声データがありません。".to_owned())?;
    let bytes_per_sample = bits.div_ceil(8);
    let supported = match format {
        1 => matches!(bits, 8 | 16 | 24 | 32),
        3 => matches!(bits, 32 | 64),
        _ => false,
    };
    if !supported || channels == 0 || sample_rate == 0 {
        return Err(SpeechFailure::Failed("TTS WAVのPCM形式、チャンネル数、またはサンプルレートに対応していません。".to_owned()));
    }
    let frame_bytes = channels
        .checked_mul(bytes_per_sample)
        .ok_or_else(|| "TTS WAVの形式が不正です。".to_owned())?;
    let expected_byte_rate = sample_rate
        .checked_mul(frame_bytes)
        .ok_or_else(|| "TTS WAVの形式が不正です。".to_owned())?;
    if block_align != frame_bytes || byte_rate != expected_byte_rate {
        return Err(SpeechFailure::Failed("TTS WAVのブロック長またはバイトレートが不正です。".to_owned()));
    }
    let data_bytes = end - start;
    if data_bytes % frame_bytes != 0 {
        return Err(SpeechFailure::Failed("TTS WAVの音声データが不完全なフレームを含んでいます。".to_owned()));
    }
    let frames = data_bytes / frame_bytes;
    if frames == 0 {
        return Err(SpeechFailure::Failed("TTS WAVに音声フレームがありません。".to_owned()));
    }
    if format == 3 {
        for (index, sample) in bytes[start..end].chunks_exact(bytes_per_sample).enumerate() {
            if index % 4096 == 0 { check_cancel(cancel)?; }
            let finite = if bits == 32 { wav_f32_le(sample)?.is_finite() } else { wav_f64_le(sample)?.is_finite() };
            if !finite { return Err(SpeechFailure::Failed("TTS WAVに有限値ではない音声サンプルが含まれています。".to_owned())); }
        }
    }
    Ok(WavLayout { start, frames, channels, sample_rate, bits, format, bytes_per_sample })
}

pub(crate) fn wav_amplitude_envelope_cancellable(
    bytes: &[u8],
    interval: Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(Vec<f32>, Duration), SpeechFailure> {
    let WavLayout { start, frames, channels, sample_rate, bits, format, bytes_per_sample } = parse_wav_layout(bytes, cancel)?;
    let frame_bytes = channels * bytes_per_sample;
    let frames_per_bucket = ((sample_rate as f64 * interval.as_secs_f64()).round() as usize).max(1);
    let mut envelope = Vec::with_capacity(frames.div_ceil(frames_per_bucket));
    let mut peak = 0.0_f32;
    let mut has_nonzero_sample = false;
    for bucket_start in (0..frames).step_by(frames_per_bucket) {
        let bucket_end = (bucket_start + frames_per_bucket).min(frames);
        let mut energy = 0.0_f64;
        let mut samples = 0_usize;
        for frame in bucket_start..bucket_end {
            if frame % 1024 == 0 { check_cancel(cancel)?; }
            let base = start + frame * frame_bytes;
            for channel in 0..channels {
                let at = base + channel * bytes_per_sample;
                let sample = decode_sample_le(&bytes[at..at + bytes_per_sample], format, bits)
                    .ok_or_else(|| "TTS WAVの音声サンプル形式が不正です。".to_owned())?;
                has_nonzero_sample |= sample != 0.0;
                energy += sample * sample;
                samples += 1;
            }
        }
        let level = (energy / samples as f64).sqrt() as f32;
        peak = peak.max(level);
        envelope.push(level);
    }
    check_cancel(cancel)?;
    if !has_nonzero_sample {
        return Err(SpeechFailure::Failed(crate::tts_failure::WAV_EXACT_SILENCE.to_owned()));
    }
    // Very quiet WAVs must still play. Do not magnify negligible audio or
    // divide by zero if its squared amplitude underflowed.
    if peak > f32::EPSILON {
        for (index,level) in envelope.iter_mut().enumerate() {
            if index % 4096 == 0 { check_cancel(cancel)?; }
            *level = ((*level / peak - 0.06) / 0.94).clamp(0.0, 1.0);
        }
    }
    let duration = Duration::from_secs_f64(frames as f64 / sample_rate as f64);
    Ok((envelope, duration))
}

fn wav_u16_le(bytes: &[u8]) -> Result<u16, String> {
    let raw: [u8; 2] = bytes
        .try_into()
        .map_err(|_| "TTS WAVの数値フィールドが不完全です。".to_owned())?;
    Ok(u16::from_le_bytes(raw))
}

fn wav_u32_le(bytes: &[u8]) -> Result<u32, String> {
    let raw: [u8; 4] = bytes
        .try_into()
        .map_err(|_| "TTS WAVの数値フィールドが不完全です。".to_owned())?;
    Ok(u32::from_le_bytes(raw))
}

fn wav_f32_le(bytes: &[u8]) -> Result<f32, String> {
    let raw: [u8; 4] = bytes
        .try_into()
        .map_err(|_| "TTS WAVの音声サンプルが不完全です。".to_owned())?;
    Ok(f32::from_le_bytes(raw))
}

fn wav_f64_le(bytes: &[u8]) -> Result<f64, String> {
    let raw: [u8; 8] = bytes
        .try_into()
        .map_err(|_| "TTS WAVの音声サンプルが不完全です。".to_owned())?;
    Ok(f64::from_le_bytes(raw))
}

/// Shared by the envelope and the actual output callback. The RIFF parser
/// rejects non-finite float files before either consumer opens a stream.
pub(crate) fn decode_sample_le(bytes: &[u8], format: u16, bits: usize) -> Option<f64> {
    let value = match (format, bits, bytes) {
        (1, 8, [value]) => (f64::from(*value) - 128.0) / 128.0,
        (1, 16, [a, b]) => f64::from(i16::from_le_bytes([*a, *b])) / 32_768.0,
        (1, 24, [a, b, c]) => {
            let sign = if c & 0x80 != 0 { 0xff } else { 0 };
            f64::from(i32::from_le_bytes([*a, *b, *c, sign])) / 8_388_608.0
        }
        (1, 32, [a, b, c, d]) => f64::from(i32::from_le_bytes([*a, *b, *c, *d])) / 2_147_483_648.0,
        (3, 32, _) => f64::from(wav_f32_le(bytes).ok()?),
        (3, 64, _) => wav_f64_le(bytes).ok()?,
        _ => return None,
    };
    value.is_finite().then(|| value.clamp(-1.0, 1.0))
}
