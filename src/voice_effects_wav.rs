//! Explicit offline audition: local WAV in, a new local WAV out. No Bevy,
//! settings, audio devices, Keychain, network or model backend is needed.
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use crate::voice_changer::{Compression, Tone, VoiceEffectSettings, VoiceEffects, VoicePreset};
use crate::wav_audio::parse_wav_layout;

const MAX_BYTES: u64 = 12 * 1024 * 1024;
const MAX_SECONDS: usize = 30;

pub(super) const USAGE: &str =
    "--voice-effects-wav <natural|bright|deep> <input.wav> <new-output.wav>";

/// Expected arguments exclude the option name.
pub(super) fn run(args: &[OsString]) -> Result<(), (i32, String)> {
    let [mode, input, output] = args else {
        return Err((2, format!("使い方: {USAGE}")));
    };
    let mode = match mode.to_str() {
        Some("natural") => AuditionPreset::Natural,
        Some("bright") => AuditionPreset::Bright,
        Some("deep") => AuditionPreset::Deep,
        _ => return Err((2, format!("使い方: {USAGE}"))),
    };
    let res = convert_preset(Path::new(input), Path::new(output), mode);
    match res {
        Ok((rate, channels, frames)) => {
            println!(
                "VOICE_EFFECTS_WAV_OK sample_rate={rate} channels={channels} frames={frames} playback=false"
            );
            Ok(())
        }
        Err(error) => Err((1, error)),
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum AuditionPreset {
    #[default]
    Natural,
    Bright,
    Deep,
}

pub(super) fn convert_preset(
    input: &Path,
    output: &Path,
    mode: AuditionPreset,
) -> Result<(usize, usize, usize), String> {
    let (pitch, settings) = match mode {
        AuditionPreset::Natural => (VoicePreset::Natural, VoiceEffectSettings::default()),
        AuditionPreset::Bright => preset(VoicePreset::Brighter, -1.0, 2.0),
        AuditionPreset::Deep => preset(VoicePreset::Lower, 2.0, -1.0),
    };
    convert(input, output, pitch, settings)
}

fn preset(pitch: VoicePreset, low_db: f32, high_db: f32) -> (VoicePreset, VoiceEffectSettings) {
    (
        pitch,
        VoiceEffectSettings {
            tone: Tone { low_db, high_db },
            compression: Some(Compression {
                threshold_db: -10.0,
                ratio: 2.0,
            }),
        },
    )
}

fn convert(
    input: &Path,
    output: &Path,
    pitch: VoicePreset,
    settings: VoiceEffectSettings,
) -> Result<(usize, usize, usize), String> {
    if ![input, output].iter().all(|p| {
        p.extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
    }) {
        return Err("入力・出力とも.wavを指定してください。".to_owned());
    }
    // Keep the source unchanged even for an alias, existing file, or dangling symlink.
    match fs::symlink_metadata(output) {
        Ok(_) => return Err("出力先が既にあります。上書きしません。".to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("出力先を確認できません。".to_owned()),
    }
    let meta = fs::symlink_metadata(input).map_err(|_| "入力WAVを確認できません。")?;
    if !meta.file_type().is_file() || meta.len() > MAX_BYTES {
        return Err("入力は12 MiB以下の通常のWAVファイルにしてください。".to_owned());
    }
    let file = File::open(input).map_err(|_| "入力WAVを開けません。")?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "入力WAVを読み取れません。")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("入力WAVが12 MiBを超えています。".to_owned());
    }
    let audio = parse_wav_layout(&bytes, &AtomicBool::new(false))
        .map_err(|_| "PCM WAVの構造を読み取れません。".to_owned())?;
    if audio.format != 1
        || audio.bits != 16
        || audio.bytes_per_sample != 2
        || !(1..=2).contains(&audio.channels)
        || !(8_000..=96_000).contains(&audio.sample_rate)
        || audio.frames > audio.sample_rate * MAX_SECONDS
    {
        return Err(
            "30秒以下の16bit PCM WAV（モノラルまたはステレオ、8〜96 kHz）に対応します。".to_owned(),
        );
    }
    let channels = audio.channels;
    let data_len = audio.frames * channels * 2;
    let pcm = &bytes[audio.start..audio.start + data_len];
    let mut effects: Vec<_> = (0..channels)
        .map(|_| VoiceEffects::new(audio.sample_rate as u32, pitch, settings))
        .collect::<Option<_>>()
        .ok_or("ボイスチェンジャーを初期化できません。")?;
    let mut converted = Vec::with_capacity(44 + data_len);
    let rate = audio.sample_rate as u32;
    let align = (channels * 2) as u16;
    converted.extend_from_slice(b"RIFF");
    converted.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
    converted.extend_from_slice(b"WAVEfmt ");
    converted.extend_from_slice(&16_u32.to_le_bytes());
    converted.extend_from_slice(&1_u16.to_le_bytes());
    converted.extend_from_slice(&(channels as u16).to_le_bytes());
    converted.extend_from_slice(&rate.to_le_bytes());
    converted.extend_from_slice(&(rate * u32::from(align)).to_le_bytes());
    converted.extend_from_slice(&align.to_le_bytes());
    converted.extend_from_slice(&16_u16.to_le_bytes());
    converted.extend_from_slice(b"data");
    converted.extend_from_slice(&(data_len as u32).to_le_bytes());
    for frame in pcm.chunks_exact(align as usize) {
        for (effect, raw) in effects.iter_mut().zip(frame.chunks_exact(2)) {
            let mut sample = [f32::from(i16::from_le_bytes([raw[0], raw[1]])) / 32768.0];
            effect.process_in_place(&mut sample);
            let pcm = (sample[0] * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
            converted.extend_from_slice(&pcm.to_le_bytes());
        }
    }
    publish(output, &converted)?;
    Ok((audio.sample_rate, channels, audio.frames))
}

fn publish(output: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "一時ファイル用の時刻を取得できません。")?
        .as_nanos();
    let partial = parent.join(format!(
        ".voice-effects-{}-{stamp}.partial",
        std::process::id()
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(&partial)
        .map_err(|_| "出力先に一時ファイルを作成できません。")?;
    let cleanup = PartialFile(partial);
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| "変換したWAVを保存できません。")?;
    drop(file);
    fs::hard_link(&cleanup.0, output)
        .map_err(|_| "出力を新規作成できません。既存ファイルは上書きしません。".to_owned())
}

struct PartialFile(PathBuf);

impl Drop for PartialFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
