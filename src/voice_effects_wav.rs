//! Explicit offline audition: local WAV in, a new local WAV out. No Bevy,
//! settings, audio devices, Keychain, network or model backend is needed.
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use crate::voice_changer::{Compression, Tone, VoiceEffectSettings, VoiceEffects, VoicePreset};
use crate::wav_audio::{WavLayout, parse_wav_layout};

const MAX_BYTES: u64 = 12 * 1024 * 1024;
const MAX_SECONDS: usize = 30;

pub(super) const MIN_WAV_RATE: usize = 8_000;
pub(super) const MAX_WAV_RATE: usize = 96_000;
const WAV_RATE_ERROR: &str = "対応するサンプルレートは8,000〜96,000 Hzです。変換せず終了しました。";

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
        Ok(report) => {
            let ConversionReport { rate, channels, frames, .. } = &report;
            println!(
                "VOICE_EFFECTS_WAV_OK sample_rate={rate} channels={channels} frames={frames} playback=false"
            );
            for (channel, stat) in report.channel_stats.iter().enumerate() {
                println!("channel={} input_onset_frame={:?} output_onset_frame={:?} input_rail={} output_rail={} output_only_rail_frames={}",
                    channel + 1, stat.first_input, stat.first_output, stat.input_rail, stat.output_rail, stat.new_rail);
            }
            Ok(())
        }
        Err(error) => Err((1, error)),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum AuditionPreset {
    #[default]
    Natural,
    Bright,
    Deep,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ChannelReport {
    pub(super) first_input: Option<usize>,
    pub(super) last_input: Option<usize>,
    pub(super) first_output: Option<usize>,
    pub(super) last_output: Option<usize>,
    pub(super) input_rail: u64,
    pub(super) output_rail: u64,
    // A rail in the output at a frame where the source did not hit a rail.
    // With pitch processing this is not proof of overload at that time in the input.
    pub(super) new_rail: u64,
    pub(super) quiet_rms_ppm: Option<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ConversionReport {
    pub(super) rate: usize,
    pub(super) channels: usize,
    pub(super) frames: usize,
    pub(super) timing: Timing,
    pub(super) block_budget: BlockBudget,
    pub(super) channel_stats: Vec<ChannelReport>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Timing {
    pub(super) read: Duration,
    pub(super) dsp: Duration,
    pub(super) write: Option<Duration>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct BlockBudget {
    pub(super) blocks: u64,
    pub(super) over_budget: u64,
    pub(super) worst: Duration,
}

impl BlockBudget {
    fn record(&mut self, frames: usize, rate: usize, elapsed: Duration) {
        self.blocks += 1;
        self.worst = self.worst.max(elapsed);
        if elapsed.as_nanos() * rate as u128 > frames as u128 * 1_000_000_000 {
            self.over_budget += 1;
        }
    }
}

fn timed<T>(
    now: &mut impl FnMut() -> Instant, work: impl FnOnce() -> Result<T, String>,
) -> Result<(T, Duration), String> {
    let start = now();
    let result = work()?;
    Ok((result, now().saturating_duration_since(start)))
}

pub(super) const NO_OVERWRITE: &str = "出力先が既にあります。上書きしません。";

pub(super) fn alternate_wav(requested: &Path) -> Option<PathBuf> {
    let stem = requested.file_stem()?;
    for n in 2..=33 {
        let mut name = stem.to_os_string();
        name.push(format!("-{n}.wav"));
        let alternate = requested.with_file_name(name);
        if fs::symlink_metadata(&alternate).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
            return Some(alternate);
        }
    }
    None
}

fn wav_extension(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
}

pub(super) fn convert_preset(input: &Path, output: &Path, mode: AuditionPreset) -> Result<ConversionReport, String> {
    if !wav_extension(output) { return Err("出力に.wavを指定してください。".to_owned()); }
    // Never replace an existing entry, including symlink or hard-link aliases.
    match fs::symlink_metadata(output) {
        Ok(_) => return Err(NO_OVERWRITE.to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("出力先を確認できません。".to_owned()),
    }
    let mut now = Instant::now;
    let ((bytes, audio), read) = timed(&mut now, || load(input))?;
    let ((out, mut report), dsp) = timed(&mut now, || render(&bytes, &audio, mode))?;
    let ((), write) = timed(&mut now, || publish(output, &out))?;
    report.timing = Timing { read, dsp, write: Some(write) };
    Ok(report)
}

pub(super) fn compare_presets(input: &Path) -> Result<Vec<(AuditionPreset, ConversionReport)>, String> {
    let mut now = Instant::now;
    let ((bytes, audio), read) = timed(&mut now, || load(input))?;
    [AuditionPreset::Natural, AuditionPreset::Bright, AuditionPreset::Deep].into_iter()
        .map(|mode| {
            // No output path or publish callback exists in the comparison path.
            let ((_, mut report), dsp) = timed(&mut now, || render(&bytes, &audio, mode))?;
            report.timing = Timing { read, dsp, write: None };
            Ok((mode, report))
        }).collect()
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

fn load(input: &Path) -> Result<(Vec<u8>, WavLayout), String> {
    if !wav_extension(input) { return Err("入力に.wavを指定してください。".to_owned()); }
    let meta = fs::symlink_metadata(input).map_err(|_| "入力WAVを確認できません。")?;
    if !meta.file_type().is_file() || meta.len() > MAX_BYTES {
        return Err("入力は12 MiB以下の通常のWAVファイルにしてください。".to_owned());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(input).map_err(|_| "入力WAVを開けません。")?;
    if !file.metadata().is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_BYTES) {
        return Err("入力は12 MiB以下の通常のWAVファイルにしてください。".to_owned());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "入力WAVを読み取れません。")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("入力WAVが12 MiBを超えています。".to_owned());
    }
    let audio = parse_wav_layout(&bytes, &AtomicBool::new(false))
        .map_err(|_| "PCM WAVの構造を読み取れません。".to_owned())?;
    if !(MIN_WAV_RATE..=MAX_WAV_RATE).contains(&audio.sample_rate) { return Err(WAV_RATE_ERROR.to_owned()); }
    if !(1..=2).contains(&audio.channels) {
        return Err("対応するチャンネル数は1（モノラル）または2（ステレオ）です。変換せず終了しました。".to_owned());
    }
    if audio.format != 1
        || audio.bits != 16
        || audio.bytes_per_sample != 2
        || audio.frames > audio.sample_rate * MAX_SECONDS
    {
        return Err(
            "30秒以下の16bit PCM WAV（モノラルまたはステレオ、8〜96 kHz）に対応します。".to_owned(),
        );
    }
    Ok((bytes, audio))
}

fn render(bytes: &[u8], audio: &WavLayout, mode: AuditionPreset) -> Result<(Vec<u8>, ConversionReport), String> {
    let (pitch, settings) = match mode {
        AuditionPreset::Natural => (VoicePreset::Natural, VoiceEffectSettings::default()),
        AuditionPreset::Bright => preset(VoicePreset::Brighter, -1.0, 2.0),
        AuditionPreset::Deep => preset(VoicePreset::Lower, 2.0, -1.0),
    };
    let neutral = mode == AuditionPreset::Natural;
    let channels = audio.channels;
    let data_len = audio.frames * channels * 2;
    let pcm = &bytes[audio.start..audio.start + data_len];
    let mut effects = if neutral { vec![] } else {
        (0..channels).map(|_| VoiceEffects::new(audio.sample_rate as u32, pitch, settings))
            .collect::<Option<Vec<_>>>().ok_or("ボイスチェンジャーを初期化できません。")?
    };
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
    let (channel_stats, block_budget) = convert_pcm_measured(pcm, channels, rate as usize, &mut effects, &mut converted, Instant::now);
    Ok((converted, ConversionReport { rate: audio.sample_rate, channels, frames: audio.frames, timing: Timing::default(), block_budget, channel_stats }))
}

fn rail(sample: i16) -> bool {
    matches!(sample, i16::MIN | i16::MAX)
}

#[cfg(test)]
fn convert_pcm(pcm: &[u8], channels: usize, rate: usize, effects: &mut [VoiceEffects], output: &mut Vec<u8>) -> Vec<ChannelReport> {
    convert_pcm_measured(pcm, channels, rate, effects, output, Instant::now).0
}

fn convert_pcm_measured(
    pcm: &[u8], channels: usize, rate: usize, effects: &mut [VoiceEffects], output: &mut Vec<u8>,
    mut now: impl FnMut() -> Instant,
) -> (Vec<ChannelReport>, BlockBudget) {
    debug_assert!(effects.is_empty() || effects.len() == channels);
    let frame_bytes = channels * 2;
    let data_start = output.len();
    let mut budget = BlockBudget::default();
    let mut stats: Vec<_> = (0..channels).map(|_| ChannelReport::default()).collect();
    for (index, frame) in pcm.chunks_exact(frame_bytes).enumerate() {
        for (raw, stat) in frame.chunks_exact(2).zip(&mut stats) {
            let sample = i16::from_le_bytes([raw[0], raw[1]]);
            if sample != 0 {
                stat.first_input.get_or_insert(index);
                stat.last_input = Some(index);
            }
            stat.input_rail += u64::from(rail(sample));
        }
    }
    if effects.is_empty() {
        output.extend_from_slice(pcm);
        for (channel, stat) in stats.iter_mut().enumerate() {
            stat.quiet_rms_ppm = quiet_interval_rms(pcm, pcm, channels, channel, rate);
            stat.first_output = stat.first_input;
            stat.last_output = stat.last_input;
            stat.output_rail = stat.input_rail;
        }
        return (stats, budget);
    }

    // Prime the wet path while preserving the first portion dry. Fade back to
    // dry at the end; never flush delay buffers into a longer or repeated tail.
    let warm_frames = (rate * 44).div_ceil(1000);
    let fade_frames = (rate * 8).div_ceil(1000).max(1);
    let block_frames = (rate / 100).max(1); // approximately 10 ms
    for (block_index, block) in pcm.chunks(block_frames * frame_bytes).enumerate() {
        let started = now();
        for (offset, frame) in block.chunks_exact(frame_bytes).enumerate() {
            let index = block_index * block_frames + offset;
            for ((effect, stat), raw) in effects.iter_mut().zip(&mut stats).zip(frame.chunks_exact(2)) {
                let source = i16::from_le_bytes([raw[0], raw[1]]);
                let dry = f32::from(source) / 32768.0;
                let mut wet = [dry];
                effect.process_in_place(&mut wet);
                let rendered = match (stat.first_input, stat.last_input) {
                    (Some(first), Some(last)) if (first..=last).contains(&index) => {
                        let onset = index.saturating_sub(first + warm_frames).min(fade_frames);
                        let ending = last.saturating_sub(index).min(fade_frames);
                        let fraction = onset.min(ending) as f32 / fade_frames as f32;
                        if fraction == 0.0 { source } else {
                            ((dry + (wet[0] - dry) * fraction) * 32768.0).round().clamp(-32768.0, 32767.0) as i16
                        }
                    }
                    _ => 0,
                };
                if rendered != 0 {
                    stat.first_output.get_or_insert(index);
                    stat.last_output = Some(index);
                }
                stat.output_rail += u64::from(rail(rendered));
                stat.new_rail += u64::from(rail(rendered) && !rail(source));
                output.extend_from_slice(&rendered.to_le_bytes());
            }
        }
        budget.record(block.len() / frame_bytes, rate, now().saturating_duration_since(started));
    }
    for (channel, stat) in stats.iter_mut().enumerate() {
        stat.quiet_rms_ppm = quiet_interval_rms(pcm, &output[data_start..], channels, channel, rate);
    }
    (stats, budget)
}

/// Measure only runs at least 20 ms where the corresponding source channel
/// is entirely zero. Excludes isolated zero crossings and is not a noise floor
/// estimate for noisy input. RMS is in parts per million of full scale.
fn quiet_interval_rms(input: &[u8], output: &[u8], channels: usize, channel: usize, rate: usize) -> Option<u32> {
    let stride = channels * 2;
    let min_run = (rate / 50).max(1);
    let at = channel * 2;
    let mut run = (0_usize, 0_f64);
    let mut kept = (0_usize, 0_f64);
    let mut finish_run = |run: &mut (usize, f64)| {
        if run.0 >= min_run {
            kept.0 += run.0;
            kept.1 += run.1;
        }
        *run = (0, 0.0);
    };
    for (source, rendered) in input.chunks_exact(stride).zip(output.chunks_exact(stride)) {
        if i16::from_le_bytes([source[at], source[at + 1]]) == 0 {
            let amplitude = f64::from(i16::from_le_bytes([rendered[at], rendered[at + 1]])) / 32768.0;
            run.0 += 1;
            run.1 += amplitude * amplitude;
        } else {
            finish_run(&mut run);
        }
    }
    finish_run(&mut run);
    (kept.0 > 0).then(|| ((kept.1 / kept.0 as f64).sqrt() * 1_000_000.0).round() as u32)
}

fn publish(output: &Path, bytes: &[u8]) -> Result<(), String> {
    stage_with(output, |file| file.write_all(bytes).and_then(|_| file.sync_all()))?.commit(output)
}

fn stage_with(output: &Path, finalize: impl FnOnce(&mut File) -> std::io::Result<()>) -> Result<PartialFile, String> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "一時ファイル用の時刻を取得できません。")?
        .as_nanos();
    let partial = parent.join(format!(
        ".voice-effects-{}-{stamp}-{}.partial",
        std::process::id(), SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(&partial)
        .map_err(|_| "出力先に一時ファイルを作成できません。")?;
    let cleanup = PartialFile(partial);
    finalize(&mut file).map_err(|_| "変換したWAVを保存できません。".to_owned())?;
    drop(file);
    Ok(cleanup)
}

struct PartialFile(PathBuf);
impl PartialFile {
    fn commit(self, output: &Path) -> Result<(), String> {
        fs::hard_link(&self.0, output).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists { NO_OVERWRITE } else {
                "出力を新規作成できません。保存先の権限やファイルシステムを確認してください。"
            }.to_owned()
        })
    }
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(samples: impl IntoIterator<Item = i16>) -> Vec<u8> {
        samples.into_iter().flat_map(i16::to_le_bytes).collect()
    }

    #[test]
    fn reconcile_v0167_voice_effects_wav_rejects_large_declared_channels_before_processing_and_no_output() {
        let dir = synthetic_dir();
        let src = dir.join("many.wav");
        let dest = dir.join("no-output.wav");
        let sample_count = 32_000;
        super::super::write_pcm16_wav(&src, &vec![0.2; sample_count], Duration::from_secs(2), &AtomicBool::new(false)).unwrap();
        let mut bytes = fs::read(&src).unwrap();
        bytes[22..24].copy_from_slice(&(sample_count as u16).to_le_bytes());
        bytes[28..32].copy_from_slice(&(16_000 * 64_000_u32).to_le_bytes());
        bytes[32..34].copy_from_slice(&64_000_u16.to_le_bytes());
        fs::write(&src, bytes).unwrap();
        let err = convert_preset(&src, &dest, AuditionPreset::Bright).unwrap_err();
        assert!(err.contains("チャンネル数は1"));
        assert!(!dest.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reconcile_v0161_voice_effects_wav_measures_per_block_deadline_including_short_final_block() {
        let zero = Instant::now();
        let ticks = [0, 1_000, 2_000, 16_000, 17_000, 17_200]
            .into_iter().map(|us| zero + Duration::from_micros(us));
        let mut ticks = ticks;
        let input = bytes([1000; 161]); // 80 + 80 + 1 samples at 8kHz
        let mut output = vec![];
        let mut effects = [VoiceEffects::new(8_000, VoicePreset::Lower, VoiceEffectSettings::default()).unwrap()];
        let (_, budget) = convert_pcm_measured(&input, 1, 8_000, &mut effects, &mut output, || ticks.next().unwrap());
        assert_eq!(budget, BlockBudget { blocks: 3, over_budget: 2, worst: Duration::from_millis(14) });
        assert_eq!(output.len(), input.len()); // overload observation is not a file failure
    }

    #[test]
    fn reconcile_v0164_voice_effects_wav_new_jobs_reset_dry_and_wet_history_and_reject_bad_rate() {
        let samples = bytes((0..4096).map(|i| if i % 32 < 16 { 15000 } else { -15000 }));
        let silence = bytes([0; 512]);
        let layout = |sample_rate, frames| WavLayout { start: 0, frames, channels: 1, sample_rate, bits: 16, format: 1, bytes_per_sample: 2 };
        let (wet, _) = render(&samples, &layout(8000, 4096), AuditionPreset::Bright).unwrap();
        assert_ne!(&wet[44..], &samples);
        for mode in [AuditionPreset::Natural, AuditionPreset::Deep] {
            let (next, report) = render(&silence, &layout(8000, 512), mode).unwrap();
            assert_eq!(&next[44..], &silence);
            assert_eq!(report.channel_stats[0].first_output, None);
        }
        let mut invalid = wet;
        invalid[24..28].copy_from_slice(&4000u32.to_le_bytes());
        invalid[28..32].copy_from_slice(&8000u32.to_le_bytes());
        let dir = synthetic_dir();
        let source = dir.join("out-of-range.wav");
        let destination = dir.join("not-written.wav");
        fs::write(&source, invalid).unwrap();
        assert_eq!(convert_preset(&source, &destination, AuditionPreset::Deep).unwrap_err(), WAV_RATE_ERROR);
        assert!(!destination.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    fn synthetic_dir() -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("vomora-wav-{}-{}-{now}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn voice_effects_wav_publication_has_one_winner_and_never_publishes_incomplete_bytes() {
        let dir = synthetic_dir();
        let target = dir.join("take.wav");
        let original = dir.join("untouched.wav");
        fs::write(&original, b"original fixture").unwrap();
        let failed_target = dir.join("not-published.wav");
        let failed = stage_with(&failed_target, |f| {
            f.write_all(b"partial")?;
            Err(std::io::Error::other("injected finalization failure"))
        });
        assert!(failed.is_err() && !failed_target.exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let stage = |data: &[u8]| stage_with(&target, |f| f.write_all(data).and_then(|_| f.sync_all())).unwrap();
        let one = stage(b"finalized candidate A");
        let two = stage(b"finalized candidate B");
        let barrier = std::sync::Barrier::new(2);
        let (a,b) = std::thread::scope(|s| {
            let a = s.spawn(|| { barrier.wait(); one.commit(&target) });
            let b = s.spawn(|| { barrier.wait(); two.commit(&target) });
            (a.join().unwrap(), b.join().unwrap())
        });
        let expected = match (a,b) {
            (Ok(()), Err(err)) if err == NO_OVERWRITE => b"finalized candidate A",
            (Err(err), Ok(())) if err == NO_OVERWRITE => b"finalized candidate B",
            other => panic!("expected one winner: {other:?}"),
        };
        assert_eq!(fs::read(&target).unwrap(), expected);
        assert_eq!(fs::read(&original).unwrap(), b"original fixture");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reconcile_v0155_wav_preset_comparison_is_read_only_and_collision_preserves_both_files() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("vomora-voice-wav-fixture-{}-{stamp}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let source = dir.join("source.wav");
        let occupied = dir.join("voice.wav");
        let occupied_second = dir.join("voice-2.wav");
        // RIFF header + synthetic samples via the recording WAV writer.
        super::super::write_pcm16_wav(&source, &[0.25; 2048], Duration::from_secs(1), &AtomicBool::new(false)).unwrap();
        fs::write(&occupied, b"untouchable target").unwrap();
        fs::write(&occupied_second, b"second target").unwrap();
        let before = fs::read(&source).unwrap();
        let comparative = compare_presets(&source).unwrap();
        assert_eq!(comparative.len(), 3);
        assert!(comparative.iter().all(|(_, report)| report.timing.write.is_none() && report.frames == 2048));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        assert_eq!(convert_preset(&source, &source, AuditionPreset::Bright).unwrap_err(), NO_OVERWRITE);
        assert_eq!(convert_preset(&source, &occupied, AuditionPreset::Bright).unwrap_err(), NO_OVERWRITE);
        #[cfg(unix)]
        {
            let alias = dir.join("link.wav");
            std::os::unix::fs::symlink(&source, &alias).unwrap();
            assert_eq!(convert_preset(&source, &alias, AuditionPreset::Bright).unwrap_err(), NO_OVERWRITE);
        }
        let alternate = alternate_wav(&occupied).unwrap();
        assert_eq!(alternate, dir.join("voice-3.wav"));
        assert!(!alternate.exists()); // suggestion does not write
        assert!(convert_preset(&source, &alternate, AuditionPreset::Bright).unwrap().timing.write.is_some());
        assert_eq!(fs::read(&source).unwrap(), before);
        assert_eq!(fs::read(&occupied).unwrap(), b"untouchable target");
        assert_eq!(fs::read(&occupied_second).unwrap(), b"second target");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reconcile_v0156_input_aliases_cannot_be_overwritten_in_any_preset() {
        let dir = synthetic_dir();
        let source = dir.join("source.wav");
        super::super::write_pcm16_wav(&source, &[0.12; 64], Duration::from_secs(1), &AtomicBool::new(false)).unwrap();
        let before = fs::read(&source).unwrap();
        let hard = dir.join("hard.wav");
        fs::hard_link(&source, &hard).unwrap();
        let direct = dir.join(".").join("source.wav");
        for mode in [AuditionPreset::Natural, AuditionPreset::Bright, AuditionPreset::Deep] {
            for target in [&source, &hard, &direct] {
                assert_eq!(convert_preset(&source, target, mode), Err(NO_OVERWRITE.to_owned()));
            }
        }
        assert_eq!(fs::read(&source).unwrap(), before);
        assert_eq!(fs::read(&hard).unwrap(), before);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reconcile_v0157_late_collision_requires_new_explicit_alternate() {
        let dir = synthetic_dir();
        let source = dir.join("source.wav");
        let occupied = dir.join("voice.wav");
        super::super::write_pcm16_wav(&source, &[0.12; 64], Duration::from_secs(1), &AtomicBool::new(false)).unwrap();
        let source_before = fs::read(&source).unwrap();
        fs::write(&occupied, b"existing fixture").unwrap();
        let proposed = alternate_wav(&occupied).unwrap();
        fs::write(&proposed, b"late collision").unwrap();
        assert_eq!(convert_preset(&source, &proposed, AuditionPreset::Natural), Err(NO_OVERWRITE.to_owned()));
        let next = alternate_wav(&occupied).unwrap();
        assert_ne!(next, proposed);
        assert!(!next.exists());
        convert_preset(&source, &next, AuditionPreset::Natural).unwrap();
        assert_eq!(fs::read(&source).unwrap(), source_before);
        assert_eq!(fs::read(&occupied).unwrap(), b"existing fixture");
        assert_eq!(fs::read(&proposed).unwrap(), b"late collision");
        assert_eq!(fs::read(&next).unwrap(), source_before);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reconcile_v0158_wav_preset_dsp_timing_does_not_absorb_slow_file_write() {
        let clock = std::cell::Cell::new(Instant::now());
        let mut now = || clock.get();
        let advance = |ms| { clock.set(clock.get() + Duration::from_millis(ms)); Ok(()) };
        for write_delay in [8, 800] {
            let (_, read) = timed(&mut now, || advance(4)).unwrap();
            let (_, dsp) = timed(&mut now, || advance(20)).unwrap();
            let (_, write) = timed(&mut now, || advance(write_delay)).unwrap();
            assert_eq!(read, Duration::from_millis(4));
            assert_eq!(dsp, Duration::from_millis(20));
            assert_eq!(write, Duration::from_millis(write_delay));
        }
    }

    #[test]
    fn reconcile_v0163_unsupported_rate_stops_before_render_and_file_write() {
        let dir = synthetic_dir();
        let src = dir.join("out-of-rate.wav");
        let dst = dir.join("must-not-exist.wav");
        super::super::write_pcm16_wav(&src, &[0.12; 64], Duration::from_secs(1), &AtomicBool::new(false)).unwrap();
        let mut original = fs::read(&src).unwrap();
        for rate in [7_999_u32, 96_001_u32] {
            original[24..28].copy_from_slice(&rate.to_le_bytes());
            original[28..32].copy_from_slice(&(rate * 2).to_le_bytes());
            fs::write(&src, &original).unwrap();
            assert_eq!(compare_presets(&src).unwrap_err(), WAV_RATE_ERROR);
            assert_eq!(convert_preset(&src, &dst, AuditionPreset::Bright).unwrap_err(), WAV_RATE_ERROR);
            assert!(!dst.exists());
            assert_eq!(fs::read(&src).unwrap(), original);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reconcile_v0159_wav_preset_silent_interval_metric_does_not_count_tone_sidebands() {
        let hz = 8_000;
        let tone = |n: usize, f: f64| (std::f64::consts::TAU * f * n as f64 / hz as f64).cos();
        let source = bytes((0..8000).map(|n| if n < 3000 { 0 } else { (8000.0 * tone(n, 240.0)).round() as i16 }));
        let with_sideband = bytes((0..8000).map(|n| {
            if n < 3000 { 0 } else { (8000.0 * tone(n, 240.0) + 800.0 * tone(n, 280.0)).round() as i16 }
        }));
        let contaminated = bytes((0..8000).map(|n| {
            if n < 3000 { if n % 2 == 0 { 16 } else { -16 } } else { (8000.0 * tone(n, 240.0)).round() as i16 }
        }));
        let band = |samples: &[u8], f| {
            samples.chunks_exact(2).enumerate().skip(4000).map(|(n, raw)| f64::from(i16::from_le_bytes([raw[0], raw[1]])) * tone(n, f))
                .sum::<f64>().abs() / 2000.0
        };
        assert!(band(&with_sideband, 280.0) > 700.0);
        assert!(band(&contaminated, 280.0) < 1.0);
        assert_eq!(quiet_interval_rms(&source, &with_sideband, 1, 0, hz), Some(0));
        assert_eq!(quiet_interval_rms(&source, &contaminated, 1, 0, hz), Some(488));
    }

    #[test]
    fn reconcile_v0150_voice_effects_wav_neutral_path_copies_pcm_without_requantizing_either_channel() {
        let input = bytes([i16::MIN, i16::MAX, 0, -1, 17, -170]);
        let mut out = Vec::new();
        let stats = convert_pcm(&input, 2, 48_000, &mut [], &mut out);
        assert_eq!(out, input);
        for stat in stats {
            assert_eq!(stat.first_input, stat.first_output);
            assert_eq!(stat.input_rail, stat.output_rail);
            assert_eq!(stat.new_rail, 0);
        }
    }

    #[test]
    fn reconcile_v0151_comparison_records_detected_onset_and_delay() {
        let count = 8_000;
        let input = bytes((0..count).map(|i| if (25..7000).contains(&i) { if i % 2 == 0 { 6000 } else { -6000 } } else { 0 }));
        for pitch in [VoicePreset::Brighter, VoicePreset::Lower] {
            let mut output = Vec::new();
            let mut fx = [VoiceEffects::new(8_000, pitch, VoiceEffectSettings::default()).unwrap()];
            let stats = convert_pcm(&input, 1, 8_000, &mut fx, &mut output);
            assert_eq!(stats[0].first_input, Some(25));
            assert_eq!(stats[0].first_output, Some(25));
        }
    }

    #[test]
    fn reconcile_v0152_voice_effects_wav_preserves_first_last_frames_and_never_fills_post_tail() {
        let count = 8_000;
        let (first, last) = (17, 7100);
        for pitch in [VoicePreset::Brighter, VoicePreset::Lower] {
            let input = bytes((0..count).map(|i| if (first..=last).contains(&i) {
                if i % 2 == 0 { 7000 } else { -7000 }
            } else { 0 }));
            let mut out = Vec::new();
            let mut effects = [VoiceEffects::new(8_000, pitch, VoiceEffectSettings::default()).unwrap()];
            let stats = convert_pcm(&input, 1, 8_000, &mut effects, &mut out);
            let stat = &stats[0];
            assert_eq!((stat.first_input, stat.first_output), (Some(first), Some(first)));
            assert_eq!((stat.last_input, stat.last_output), (Some(last), Some(last)));
            assert_eq!(&input[first * 2..first * 2 + 2], &out[first * 2..first * 2 + 2]);
            assert_eq!(&input[last * 2..last * 2 + 2], &out[last * 2..last * 2 + 2]);
            assert!(out[(last + 1) * 2..].iter().all(|&byte| byte == 0));
            assert_eq!(out.len(), input.len());
            assert_ne!(out, input); // bounded dry edges did not disable the main effect
        }
    }

    #[test]
    fn reconcile_v0154_voice_effects_wav_tracks_rails_by_channel_and_before_after_attribution() {
        let input = bytes((0..1600).flat_map(|i| {
            if i == 0 { [i16::MAX, 100] } else { [24000, 100] }
        }));
        let settings = VoiceEffectSettings {
            tone: Tone { low_db: 6.0, high_db: 6.0 },
            compression: None,
        };
        let mut effects = [VoiceEffects::new(8_000, VoicePreset::Natural, settings).unwrap(),
            VoiceEffects::new(8_000, VoicePreset::Natural, settings).unwrap()];
        let mut out = Vec::new();
        let stats = convert_pcm(&input, 2, 8_000, &mut effects, &mut out);
        assert_eq!(stats[0].input_rail, 1);
        assert!(stats[0].output_rail > 1);
        assert_eq!(stats[0].output_rail, stats[0].new_rail + 1);
        assert_eq!((stats[1].input_rail, stats[1].output_rail, stats[1].new_rail), (0, 0, 0));
        assert_eq!(out.len(), input.len());
    }
}
