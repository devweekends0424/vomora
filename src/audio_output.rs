//! Device-clocked playback for synthesized RIFF/WAVE speech.
//!
//! Audio is queued through CPAL so lip-sync telemetry follows the output
//! device's predicted presentation clock instead of a separate `afplay`
//! subprocess timer. This module intentionally accepts only the same PCM and
//! IEEE-float WAV encodings accepted by the existing envelope validator.

#[cfg(target_os = "macos")]
use crate::tts_failure::SpeechFailure;
#[cfg(target_os = "macos")]
use std::collections::VecDeque;
#[cfg(target_os = "macos")]
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::sync::Mutex;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
#[cfg(target_os = "macos")]
use std::sync::mpsc::{Receiver, TryRecvError};
#[cfg(target_os = "macos")]
use std::thread;
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant};
#[cfg(target_os = "macos")]
use std::{fs::File, io::Read, path::Path};

#[cfg(target_os = "macos")]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(target_os = "macos")]
use cpal::{Device, OutputCallbackInfo, Stream, StreamConfig};
#[cfg(target_os = "macos")]
use cpal::{FromSample, SampleFormat, SizedSample, StreamInstant};

#[cfg(target_os = "macos")]
use crate::voicevox::VowelCue;
#[cfg(target_os = "macos")]
use crate::openai_realtime_tts::PcmPacket;

#[cfg(target_os = "macos")]
mod native_bluetooth;

#[cfg(target_os = "macos")]
const MAX_PLAYBACK_WAV_BYTES: usize = 128 * 1024 * 1024;

#[cfg(target_os = "macos")]
pub(crate) fn read_wav_file(path: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|_| "macOS音声合成WAVを開けません。".to_owned())?;
    let length = file
        .metadata()
        .map_err(|_| "macOS音声合成WAVのサイズを確認できません。".to_owned())?
        .len();
    if length > MAX_PLAYBACK_WAV_BYTES as u64 {
        return Err("TTS音声が128 MiBの再生上限を超えています。".to_owned());
    }

    let mut bytes = Vec::with_capacity(length as usize);
    file.take(MAX_PLAYBACK_WAV_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "macOS音声合成WAVを読み込めません。".to_owned())?;
    if bytes.len() > MAX_PLAYBACK_WAV_BYTES {
        return Err("TTS音声が128 MiBの再生上限を超えています。".to_owned());
    }
    Ok(bytes)
}

#[cfg(target_os = "macos")]
struct WavAudio {
    bytes: Arc<[u8]>,
    data_start: usize,
    frames: usize,
    sample_rate: u32,
    channels: usize,
    bits: usize,
    format: u16,
    bytes_per_sample: usize,
}

#[cfg(target_os = "macos")]
fn read_i16_le(bytes: &[u8]) -> Option<i16> {
    let slice: [u8; 2] = bytes.try_into().ok()?;
    Some(i16::from_le_bytes(slice))
}

#[cfg(target_os = "macos")]
fn read_i32_le(bytes: &[u8]) -> Option<i32> {
    let slice: [u8; 4] = bytes.try_into().ok()?;
    Some(i32::from_le_bytes(slice))
}

#[cfg(target_os = "macos")]
fn read_f32_le(bytes: &[u8]) -> Option<f32> {
    let slice: [u8; 4] = bytes.try_into().ok()?;
    Some(f32::from_le_bytes(slice))
}

#[cfg(target_os = "macos")]
fn read_f64_le(bytes: &[u8]) -> Option<f64> {
    let slice: [u8; 8] = bytes.try_into().ok()?;
    Some(f64::from_le_bytes(slice))
}

#[cfg(target_os = "macos")]
impl WavAudio {
    fn parse(bytes: Vec<u8>, cancel: &AtomicBool) -> Result<Self, SpeechFailure> {
        let layout = crate::wav_audio::parse_wav_layout(&bytes, cancel)?;
        Ok(Self {
            bytes: Arc::from(bytes),
            data_start: layout.start,
            frames: layout.frames,
            sample_rate: layout.sample_rate as u32,
            channels: layout.channels,
            bits: layout.bits,
            format: layout.format,
            bytes_per_sample: layout.bytes_per_sample,
        })
    }

    fn sample(&self, frame: usize, channel: usize) -> f32 {
        let frame = frame.min(self.frames - 1);
        let channel = channel.min(self.channels - 1);
        let at = self.data_start + (frame * self.channels + channel) * self.bytes_per_sample;
        let sample = &self.bytes[at..at + self.bytes_per_sample];
        let value = match (self.format, self.bits) {
            (1, 8) => (sample[0] as f64 - 128.0) / 128.0,
            (1, 16) => read_i16_le(sample).unwrap_or(0) as f64 / 32_768.0,
            (1, 24) => {
                let raw =
                    (sample[0] as i32) | ((sample[1] as i32) << 8) | ((sample[2] as i32) << 16);
                let signed = (raw << 8) >> 8;
                signed as f64 / 8_388_608.0
            }
            (1, 32) => read_i32_le(sample).unwrap_or(0) as f64 / 2_147_483_648.0,
            (3, 32) => read_f32_le(sample).unwrap_or(0.0) as f64,
            (3, 64) => read_f64_le(sample).unwrap_or(0.0),
            _ => 0.0,
        };
        value.clamp(-1.0, 1.0) as f32
    }

    fn resampled_frames(&self, output_rate: u32) -> usize {
        ((self.frames as u128 * output_rate as u128).div_ceil(self.sample_rate as u128))
            .min(usize::MAX as u128) as usize
    }
}

#[cfg(target_os = "macos")]
const STREAMING_PCM_MAX_CHUNK_SAMPLES: usize = 32 * 1024;
#[cfg(target_os = "macos")]
const STREAMING_PCM_BUFFER_SAMPLES: usize = STREAMING_PCM_MAX_CHUNK_SAMPLES * 4;
#[cfg(target_os = "macos")]
const STREAMING_PCM_PREBUFFER_SAMPLES: usize = 2_400;

/// Bounded, callback-owned source queue for the OpenAI Realtime PCM route.
/// Refill and sample conversion happen in the audio callback without locks;
/// network backpressure is provided by the bounded std channel.
#[cfg(target_os = "macos")]
struct StreamingPcm {
    receiver: Receiver<PcmPacket>,
    samples: VecDeque<f32>,
    source_rate: u32,
    output_rate: u32,
    phase: f64,
    eof: bool,
    started: bool,
    consumed_frames: u64,
    invalid_chunk: bool,
}

#[cfg(target_os = "macos")]
impl StreamingPcm {
    fn new(receiver: Receiver<PcmPacket>, source_rate: u32, output_rate: u32) -> Self {
        Self {
            receiver,
            samples: VecDeque::with_capacity(STREAMING_PCM_BUFFER_SAMPLES),
            source_rate,
            output_rate,
            phase: 0.0,
            eof: false,
            started: false,
            consumed_frames: 0,
            invalid_chunk: false,
        }
    }

    fn refill(&mut self) {
        while !self.eof
            && self.samples.len() <= STREAMING_PCM_BUFFER_SAMPLES - STREAMING_PCM_MAX_CHUNK_SAMPLES
        {
            match self.receiver.try_recv() {
                Ok(PcmPacket::Data(bytes))
                    if !bytes.is_empty()
                        && bytes.len() % 2 == 0
                        && bytes.len() / 2 <= STREAMING_PCM_MAX_CHUNK_SAMPLES =>
                {
                    self.samples.extend(bytes.chunks_exact(2).map(|sample| {
                        i16::from_le_bytes([sample[0], sample[1]]) as f32 / 32_768.0
                    }));
                }
                Ok(PcmPacket::Complete) => self.eof = true,
                Ok(PcmPacket::Data(_)) | Err(TryRecvError::Disconnected) => {
                    self.samples.clear();
                    self.invalid_chunk = true;
                    self.eof = true;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
    }

    fn next_sample(&mut self) -> Option<f32> {
        self.refill();
        if !self.started {
            if self.samples.len() < STREAMING_PCM_PREBUFFER_SAMPLES && !self.eof {
                return None;
            }
            self.started = !self.samples.is_empty();
        }
        let first = *self.samples.front()?;
        let second = self.samples.get(1).copied().unwrap_or(first);
        let fraction = self.phase.clamp(0.0, 1.0) as f32;
        let sample = first + (second - first) * fraction;
        self.phase += f64::from(self.source_rate) / f64::from(self.output_rate);
        while self.phase >= 1.0 {
            if self.samples.pop_front().is_some() {
                self.consumed_frames = self.consumed_frames.saturating_add(1);
            }
            self.phase -= 1.0;
        }
        Some(sample)
    }

    fn is_finished(&self) -> bool {
        self.eof && self.samples.is_empty()
    }
}

#[cfg(target_os = "macos")]
fn resolve_output_device(device_id: Option<&str>) -> Result<Device, String> {
    let host = cpal::default_host();
    if let Some(device_id) = device_id {
        let device_id = device_id.parse::<cpal::DeviceId>().map_err(|_| {
            "音声出力: 保存済みの機器IDを読み取れません。設定から機器を再選択してください。"
                .to_owned()
        })?;
        return host
            .device_by_id(&device_id)
            .filter(DeviceTrait::supports_output)
            .ok_or_else(|| {
                "音声出力: 選択した機器が接続されていません。再接続後、その機器のまま新しい発話を試してください。別の機器は設定で選べます。"
                    .to_owned()
            });
    }
    host.default_output_device().ok_or_else(|| {
        "既定の音声出力デバイスがありません。macOSの「システム設定 > サウンド > 出力」で出力先を接続・選択してください。".to_owned()
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn resolve_output_id(device_id: Option<&str>) -> Result<String, String> {
    resolve_output_device(device_id)?.id()
        .map(|id| id.to_string())
        .map_err(|_| "音声出力機器を特定できません。機器を再選択してください。".to_owned())
}

#[cfg(target_os = "macos")]
fn silence_after_cancel<T: SizedSample + FromSample<f32>>(
    output: &mut [T], amplitude: &AtomicU32, vowel: &AtomicU32, elapsed_ms: &AtomicU32,
) {
    for value in output { *value = T::from_sample(0.0); }
    amplitude.store(0.0_f32.to_bits(), Ordering::Relaxed);
    vowel.store(5, Ordering::Relaxed);
    elapsed_ms.store(0, Ordering::Relaxed);
}

#[cfg(target_os = "macos")]
pub(crate) fn play_wav(
    bytes: Vec<u8>,
    device_id: Option<&str>,
    envelope: Vec<f32>,
    cues: Option<Vec<VowelCue>>,
    cancel: Arc<AtomicBool>,
    amplitude: Arc<AtomicU32>,
    vowel: Arc<AtomicU32>,
    elapsed_ms: Arc<AtomicU32>,
) -> Result<(), SpeechFailure> {
    if cancel.load(Ordering::Relaxed) {
        return Err(SpeechFailure::Cancelled(None));
    }
    let audio = WavAudio::parse(bytes, &cancel)?;
    let media_duration = Duration::from_secs_f64(audio.frames as f64 / audio.sample_rate as f64);
    let device = resolve_output_device(device_id)?;
    if let Ok(id) = device.id()
        && native_bluetooth::is_bluetooth(&id.1)
    {
        let mut cue_index = 0;
        return native_bluetooth::play(
            &audio.bytes,
            &id.1,
            || cancel.load(Ordering::Relaxed),
            |elapsed| {
                if cancel.load(Ordering::Acquire) {
                    silence_after_cancel::<f32>(&mut [], &amplitude, &vowel, &elapsed_ms);
                    return;
                }
                elapsed_ms.store(
                    elapsed.as_millis().min(u128::from(u32::MAX)) as u32,
                    Ordering::Relaxed,
                );
                let frame = (elapsed.as_secs_f64() / 0.02) as usize;
                amplitude.store(
                    envelope.get(frame).copied().unwrap_or(0.0).to_bits(),
                    Ordering::Relaxed,
                );
                if let Some(cues) = &cues {
                    let seconds = elapsed.as_secs_f64();
                    while cues
                        .get(cue_index)
                        .is_some_and(|cue| seconds >= cue.end_seconds)
                    {
                        cue_index += 1;
                    }
                    vowel.store(
                        cues.get(cue_index)
                            .and_then(|cue| cue.vowel)
                            .map_or(6, |v| v as u32),
                        Ordering::Relaxed,
                    );
                }
            },
        );
    }
    let supported = device
        .default_output_config()
        .map_err(|error| format!("音声出力の設定を取得できません: {error}"))?;
    let output_rate = supported.sample_rate();
    let output_channels = usize::from(supported.channels());
    if output_channels == 0 {
        return Err(SpeechFailure::Failed("音声出力デバイスのチャンネル数が不正です。".to_owned()));
    }
    let config = supported.config();
    let callback_error = Arc::new(Mutex::new(None::<String>));
    let completed = Arc::new(AtomicBool::new(false));
    let envelope: Arc<[f32]> = Arc::from(envelope);
    let cues: Option<Arc<[VowelCue]>> = cues.map(Arc::from);
    let stream = build_output_stream(
        &device,
        &config,
        supported.sample_format(),
        audio,
        output_rate,
        output_channels,
        envelope,
        cues,
        cancel.clone(),
        amplitude.clone(),
        vowel.clone(),
        elapsed_ms.clone(),
        callback_error.clone(),
        completed.clone(),
    )?;
    stream
        .play()
        .map_err(|error| format!("音声出力を開始できません: {error}"))?;

    // The callback sets the terminal flag only after the device clock reaches
    // the final media frame. This is a guard against a stalled device callback.
    let timeout = media_duration
        .saturating_add(Duration::from_secs(60))
        .min(Duration::from_secs(30 * 60));
    let started = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(stream);
            return Err(SpeechFailure::Cancelled(None));
        }
        if let Ok(mut slot) = callback_error.lock()
            && let Some(error) = slot.take()
        {
            drop(stream);
            return Err(SpeechFailure::Failed(format!("音声出力デバイスでエラーが発生しました: {error}")));
        }
        if completed.load(Ordering::Relaxed) {
            drop(stream);
            return Ok(());
        }
        if started.elapsed() >= timeout {
            drop(stream);
            return Err(SpeechFailure::Failed("音声出力が規定時間内に完了しませんでした。".to_owned()));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn play_pcm_chunks(
    chunks: Receiver<PcmPacket>,
    source_rate: u32,
    device_id: Option<&str>,
    cancel: Arc<AtomicBool>,
    amplitude: Arc<AtomicU32>,
    vowel: Arc<AtomicU32>,
    elapsed_ms: Arc<AtomicU32>,
) -> Result<(), SpeechFailure> {
    if cancel.load(Ordering::Relaxed) {
        return Err(SpeechFailure::Cancelled(None));
    }
    if source_rate == 0 {
        return Err(SpeechFailure::Failed("ストリーミング音声のサンプルレートが不正です。".to_owned()));
    }
    let device = resolve_output_device(device_id)?;
    let supported = device
        .default_output_config()
        .map_err(|error| format!("音声出力の設定を取得できません: {error}"))?;
    let output_rate = supported.sample_rate();
    let output_channels = usize::from(supported.channels());
    if output_channels == 0 {
        return Err(SpeechFailure::Failed("音声出力デバイスのチャンネル数が不正です。".to_owned()));
    }
    let callback_error = Arc::new(Mutex::new(None::<String>));
    let completed = Arc::new(AtomicBool::new(false));
    let stream = build_pcm_stream(
        &device,
        &supported.config(),
        supported.sample_format(),
        chunks,
        source_rate,
        output_rate,
        output_channels,
        cancel.clone(),
        amplitude.clone(),
        vowel.clone(),
        elapsed_ms.clone(),
        callback_error.clone(),
        completed.clone(),
    )?;
    stream
        .play()
        .map_err(|error| format!("音声出力を開始できません: {error}"))?;

    let started = Instant::now();
    let timeout = Duration::from_secs(30 * 60);
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(stream);
            return Err(SpeechFailure::Cancelled(None));
        }
        if let Ok(mut slot) = callback_error.lock()
            && let Some(error) = slot.take()
        {
            drop(stream);
            return Err(SpeechFailure::Failed(format!("音声出力デバイスでエラーが発生しました: {error}")));
        }
        if completed.load(Ordering::Relaxed) {
            drop(stream);
            return Ok(());
        }
        if started.elapsed() >= timeout {
            drop(stream);
            return Err(SpeechFailure::Failed("ストリーミング音声が規定時間内に完了しませんでした。".to_owned()));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn build_output_stream(
    device: &Device,
    config: &StreamConfig,
    sample_format: SampleFormat,
    audio: WavAudio,
    output_rate: u32,
    output_channels: usize,
    envelope: Arc<[f32]>,
    cues: Option<Arc<[VowelCue]>>,
    cancel: Arc<AtomicBool>,
    amplitude: Arc<AtomicU32>,
    vowel: Arc<AtomicU32>,
    elapsed_ms: Arc<AtomicU32>,
    callback_error: Arc<Mutex<Option<String>>>,
    completed: Arc<AtomicBool>,
) -> Result<Stream, String> {
    macro_rules! build {
        ($sample:ty) => {
            build_typed_stream::<$sample>(
                device,
                config,
                audio,
                output_rate,
                output_channels,
                envelope,
                cues,
                cancel,
                amplitude,
                vowel,
                elapsed_ms,
                callback_error,
                completed,
            )
        };
    }
    match sample_format {
        SampleFormat::I8 => build!(i8),
        SampleFormat::I16 => build!(i16),
        SampleFormat::I24 => build!(cpal::I24),
        SampleFormat::I32 => build!(i32),
        SampleFormat::I64 => build!(i64),
        SampleFormat::U8 => build!(u8),
        SampleFormat::U16 => build!(u16),
        SampleFormat::U24 => build!(cpal::U24),
        SampleFormat::U32 => build!(u32),
        SampleFormat::U64 => build!(u64),
        SampleFormat::F32 => build!(f32),
        SampleFormat::F64 => build!(f64),
        _ => Err(format!(
            "音声出力形式 {sample_format} には対応していません。"
        )),
    }
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn build_pcm_stream(
    device: &Device,
    config: &StreamConfig,
    sample_format: SampleFormat,
    chunks: Receiver<PcmPacket>,
    source_rate: u32,
    output_rate: u32,
    output_channels: usize,
    cancel: Arc<AtomicBool>,
    amplitude: Arc<AtomicU32>,
    vowel: Arc<AtomicU32>,
    elapsed_ms: Arc<AtomicU32>,
    callback_error: Arc<Mutex<Option<String>>>,
    completed: Arc<AtomicBool>,
) -> Result<Stream, String> {
    macro_rules! build {
        ($sample:ty) => {
            build_typed_pcm_stream::<$sample>(
                device,
                config,
                chunks,
                source_rate,
                output_rate,
                output_channels,
                cancel,
                amplitude,
                vowel,
                elapsed_ms,
                callback_error,
                completed,
            )
        };
    }
    match sample_format {
        SampleFormat::I8 => build!(i8),
        SampleFormat::I16 => build!(i16),
        SampleFormat::I24 => build!(cpal::I24),
        SampleFormat::I32 => build!(i32),
        SampleFormat::I64 => build!(i64),
        SampleFormat::U8 => build!(u8),
        SampleFormat::U16 => build!(u16),
        SampleFormat::U24 => build!(cpal::U24),
        SampleFormat::U32 => build!(u32),
        SampleFormat::U64 => build!(u64),
        SampleFormat::F32 => build!(f32),
        SampleFormat::F64 => build!(f64),
        _ => Err(format!(
            "音声出力形式 {sample_format} には対応していません。"
        )),
    }
}

#[cfg(target_os = "macos")]
fn final_frame_time(playback: StreamInstant, frames: usize, sample_rate: u32) -> Option<StreamInstant> {
    if frames == 0 || sample_rate == 0 {
        return None;
    }
    playback.add(Duration::from_secs_f64(frames as f64 / f64::from(sample_rate)))
}

#[cfg(target_os = "macos")]
fn presentation_finished(drained: bool, end: Option<StreamInstant>, callback: StreamInstant) -> bool {
    drained && end.is_some_and(|end| callback.duration_since(&end).is_some())
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn build_typed_pcm_stream<T>(
    device: &Device,
    config: &StreamConfig,
    chunks: Receiver<PcmPacket>,
    source_rate: u32,
    output_rate: u32,
    output_channels: usize,
    cancel: Arc<AtomicBool>,
    amplitude: Arc<AtomicU32>,
    vowel: Arc<AtomicU32>,
    elapsed_ms: Arc<AtomicU32>,
    callback_error: Arc<Mutex<Option<String>>>,
    completed: Arc<AtomicBool>,
) -> Result<Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let callback_error_copy = callback_error.clone();
    let mut source = StreamingPcm::new(chunks, source_rate, output_rate);
    let mut pending_playback_end = None;
    let stream = device
        .build_output_stream::<T, _, _>(
            config,
            move |output, info: &OutputCallbackInfo| {
                let channels = output_channels.max(1);
                let mut sum_squared = 0.0_f64;
                let mut emitted_frames = 0_u32;
                let mut last_frame = 0_usize;
                for (index, frame) in output.chunks_mut(channels).enumerate() {
                    let sample = if cancel.load(Ordering::Relaxed) {
                        None
                    } else {
                        source.next_sample()
                    };
                    if let Some(value) = sample {
                        sum_squared += f64::from(value) * f64::from(value);
                        emitted_frames = emitted_frames.saturating_add(1);
                        last_frame = index + 1;
                        for output_sample in frame {
                            *output_sample = T::from_sample(value);
                        }
                    } else {
                        for output_sample in frame {
                            *output_sample = T::from_sample(0.0);
                        }
                    }
                }

                if cancel.load(Ordering::Acquire) {
                    silence_after_cancel(output, &amplitude, &vowel, &elapsed_ms);
                    return;
                }
                let timestamp = info.timestamp();
                if source.invalid_chunk {
                    silence_after_cancel(output, &amplitude, &vowel, &elapsed_ms);
                    if let Ok(mut slot) = callback_error_copy.lock() {
                        *slot =
                            Some("Realtime音声が途中で終了したか、PCM形式が不正です。".to_owned());
                    }
                    return;
                }
                if emitted_frames > 0 {
                    pending_playback_end = final_frame_time(timestamp.playback, last_frame, output_rate);
                    if pending_playback_end.is_none() {
                        if let Ok(mut slot) = callback_error_copy.lock() {
                            *slot = Some("出力クロックの終了時刻を取得できません。".to_owned());
                        }
                        return;
                    }
                    let rms = (sum_squared / f64::from(emitted_frames)).sqrt() as f32;
                    amplitude.store((rms * 2.5).clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                    let elapsed =
                        source.consumed_frames.saturating_mul(1_000) / u64::from(source_rate);
                    elapsed_ms.store(elapsed.min(u64::from(u32::MAX)) as u32, Ordering::Relaxed);
                    vowel.store(5, Ordering::Relaxed);
                } else {
                    amplitude.store(0.0_f32.to_bits(), Ordering::Relaxed);
                }
                if presentation_finished(source.is_finished(), pending_playback_end, timestamp.callback) {
                    completed.store(true, Ordering::Release);
                }
            },
            move |error| {
                if let Ok(mut slot) = callback_error.lock() {
                    *slot = Some(error.to_string());
                }
            },
            None,
        )
        .map_err(|error| format!("音声出力ストリームを作成できません: {error}"))?;
    Ok(stream)
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn build_typed_stream<T>(
    device: &Device,
    config: &StreamConfig,
    audio: WavAudio,
    output_rate: u32,
    output_channels: usize,
    envelope: Arc<[f32]>,
    cues: Option<Arc<[VowelCue]>>,
    cancel: Arc<AtomicBool>,
    amplitude: Arc<AtomicU32>,
    vowel: Arc<AtomicU32>,
    elapsed_ms: Arc<AtomicU32>,
    callback_error: Arc<Mutex<Option<String>>>,
    completed: Arc<AtomicBool>,
) -> Result<Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let output_frames = audio.resampled_frames(output_rate);
    let media_duration = Duration::from_secs_f64(audio.frames as f64 / audio.sample_rate as f64);
    let callback_error_copy = callback_error.clone();
    let mut output_cursor = 0_usize;
    let mut playback_start: Option<StreamInstant> = None;
    let mut cue_index = 0_usize;
    let stream = device
        .build_output_stream::<T, _, _>(
            config,
            move |output, info: &OutputCallbackInfo| {
                let channels = output_channels.max(1);
                for frame in output.chunks_mut(channels) {
                    if output_cursor >= output_frames || cancel.load(Ordering::Relaxed) {
                        for sample in frame {
                            *sample = T::from_sample(0.0);
                        }
                        continue;
                    }
                    let source_position =
                        output_cursor as f64 * audio.sample_rate as f64 / output_rate as f64;
                    let first_frame = (source_position.floor() as usize).min(audio.frames - 1);
                    let second_frame = (first_frame + 1).min(audio.frames - 1);
                    let fraction = (source_position - first_frame as f64).clamp(0.0, 1.0) as f32;
                    for (output_channel, sample) in frame.iter_mut().enumerate() {
                        let value = if audio.channels == 1 {
                            let first = audio.sample(first_frame, 0);
                            let second = audio.sample(second_frame, 0);
                            first + (second - first) * fraction
                        } else if output_channels == 1 {
                            let mut mixed = 0.0_f32;
                            for source_channel in 0..audio.channels {
                                let first = audio.sample(first_frame, source_channel);
                                let second = audio.sample(second_frame, source_channel);
                                mixed += first + (second - first) * fraction;
                            }
                            mixed / audio.channels as f32
                        } else {
                            let source_channel = output_channel.min(audio.channels - 1);
                            let first = audio.sample(first_frame, source_channel);
                            let second = audio.sample(second_frame, source_channel);
                            first + (second - first) * fraction
                        };
                        *sample = T::from_sample(value);
                    }
                    output_cursor += 1;
                }

                if cancel.load(Ordering::Acquire) {
                    silence_after_cancel(output, &amplitude, &vowel, &elapsed_ms);
                    return;
                }
                let timestamp = info.timestamp();
                let start = *playback_start.get_or_insert(timestamp.playback);
                // `playback` is when the buffer being written now will be
                // delivered to the device. Compare the current callback time
                // with the first buffer's playback instant so the avatar
                // follows audio already reaching the output, not future audio
                // queued behind the device's latency.
                let audible_elapsed = timestamp
                    .callback
                    .duration_since(&start)
                    .unwrap_or_default()
                    .min(media_duration);
                elapsed_ms.store(
                    audible_elapsed.as_millis().min(u128::from(u32::MAX)) as u32,
                    Ordering::Relaxed,
                );
                if !envelope.is_empty() {
                    let frame = (audible_elapsed.as_secs_f64() / 0.02) as usize;
                    amplitude.store(
                        envelope.get(frame).copied().unwrap_or(0.0).to_bits(),
                        Ordering::Relaxed,
                    );
                }
                if let Some(cues) = &cues {
                    let seconds = audible_elapsed.as_secs_f64();
                    while cues
                        .get(cue_index)
                        .is_some_and(|cue| seconds >= cue.end_seconds)
                    {
                        cue_index += 1;
                    }
                    let active = cues
                        .get(cue_index)
                        .and_then(|cue| cue.vowel)
                        .map_or(6, |index| index as u32);
                    vowel.store(active, Ordering::Relaxed);
                }
                if output_cursor >= output_frames && audible_elapsed >= media_duration {
                    completed.store(true, Ordering::Relaxed);
                }
            },
            move |error| {
                if let Ok(mut slot) = callback_error_copy.lock() {
                    *slot = Some(error.to_string());
                }
            },
            None,
        )
        .map_err(|error| format!("音声出力ストリームを作成できません: {error}"))?;
    Ok(stream)
}

#[cfg(all(test, target_os = "macos"))]
mod streaming_pcm_tests {
    use super::*;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn pcm_completion_requires_drain_and_the_last_presentation_time() {
        let start = StreamInstant::new(6, 995_000_000);
        let end = final_frame_time(start, 480, 48_000);
        let last = StreamInstant::new(7, 5_000_000);
        assert!(!presentation_finished(true, None, last));
        assert!(!presentation_finished(false, end, last));
        assert!(!presentation_finished(true, end, StreamInstant::new(7, 4_999_999)));
        assert!(presentation_finished(true, end, last));
        assert!(final_frame_time(start, 1, 0).is_none());
    }

    #[test]
    fn synthetic_wav_envelope_and_playback_share_pcm_and_float_layouts_and_stop() {
        let cancelled = AtomicBool::new(false);
        let rate = 8_000_u32;
        for (format, sample) in [(1_u16, 16_384_i16.to_le_bytes().to_vec()),
                                  (3_u16, 0.5_f32.to_le_bytes().to_vec())] {
            let align = sample.len() as u16;
            let data = sample.repeat(160);
            let mut bytes = b"RIFF".to_vec();
            bytes.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
            bytes.extend_from_slice(b"WAVEfmt ");
            bytes.extend_from_slice(&16_u32.to_le_bytes());
            bytes.extend_from_slice(&format.to_le_bytes());
            bytes.extend_from_slice(&1_u16.to_le_bytes());
            bytes.extend_from_slice(&rate.to_le_bytes());
            bytes.extend_from_slice(&(rate * u32::from(align)).to_le_bytes());
            bytes.extend_from_slice(&align.to_le_bytes());
            bytes.extend_from_slice(&(align * 8).to_le_bytes());
            bytes.extend_from_slice(b"data");
            bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&data);
            let envelope = |flag: &AtomicBool| {
                crate::wav_audio::wav_amplitude_envelope_cancellable(&bytes, Duration::from_millis(10), flag)
            };
            let (levels, duration) = envelope(&cancelled).unwrap();
            let playback = WavAudio::parse(bytes.clone(), &cancelled).unwrap();
            assert_eq!(duration, Duration::from_millis(20));
            assert_eq!(playback.frames, 160);
            assert_eq!(playback.sample(159, 0), 0.5);
            assert_eq!(levels.len(), 2);
            assert!(levels.iter().all(|value| *value > 0.99));
            let stop = AtomicBool::new(true);
            assert!(matches!(envelope(&stop), Err(SpeechFailure::Cancelled(None))));
            assert!(matches!(WavAudio::parse(bytes, &stop), Err(SpeechFailure::Cancelled(None))));
        }
    }

    fn pcm16(samples: &[i16]) -> Vec<u8> {
        samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect()
    }

    #[test]
    fn streamed_pcm_waits_for_source_data_and_tracks_consumed_frames() {
        let (sender, receiver) = sync_channel(2);
        let mut source = StreamingPcm::new(receiver, 24_000, 24_000);
        assert_eq!(source.next_sample(), None);
        assert_eq!(source.consumed_frames, 0);

        sender.send(PcmPacket::Data(pcm16(&[0, 16_384, -16_384]))).unwrap();
        sender.send(PcmPacket::Complete).unwrap();
        drop(sender);
        assert_eq!(source.next_sample(), Some(0.0));
        assert_eq!(source.next_sample(), Some(0.5));
        assert_eq!(source.next_sample(), Some(-0.5));
        assert_eq!(source.next_sample(), None);
        assert_eq!(source.consumed_frames, 3);
        assert!(source.is_finished());
    }

    #[test]
    fn streamed_pcm_linearly_resamples_between_device_rates() {
        let (sender, receiver) = sync_channel(2);
        sender.send(PcmPacket::Data(pcm16(&[0, i16::MAX, 0]))).unwrap();
        sender.send(PcmPacket::Complete).unwrap();
        drop(sender);
        let mut source = StreamingPcm::new(receiver, 24_000, 48_000);
        let output = (0..6)
            .map(|_| source.next_sample().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(output[0], 0.0);
        assert!((output[1] - 0.5).abs() < 0.001);
        assert!((output[2] - 1.0).abs() < 0.001);
        assert!((output[3] - 0.5).abs() < 0.001);
        assert_eq!(output[4], 0.0);
        assert_eq!(output[5], 0.0);
        assert!(source.is_finished());
    }

    #[test]
    fn unexpected_disconnect_discards_buffered_pcm_and_cancel_resets_telemetry() {
        let (sender, receiver) = sync_channel(1);
        sender.send(PcmPacket::Data(pcm16(&[300, 400]))).unwrap();
        drop(sender);
        let mut source = StreamingPcm::new(receiver, 24_000, 24_000);
        assert_eq!(source.next_sample(), None);
        assert!(source.invalid_chunk && source.samples.is_empty());
        let (a,v,t) = (AtomicU32::new(1), AtomicU32::new(1), AtomicU32::new(500));
        let mut output = [0.5_f32, -0.3];
        silence_after_cancel(&mut output, &a, &v, &t);
        assert_eq!(output, [0.0, 0.0]);
        assert_eq!((a.load(Ordering::Relaxed), v.load(Ordering::Relaxed), t.load(Ordering::Relaxed)), (0,5,0));
    }

    #[test]
    fn malformed_or_oversized_chunks_fail_closed() {
        let (sender, receiver) = sync_channel(1);
        sender.send(PcmPacket::Data(vec![1, 2, 3])).unwrap();
        drop(sender);
        let mut source = StreamingPcm::new(receiver, 24_000, 24_000);
        assert_eq!(source.next_sample(), None);
        assert!(source.invalid_chunk);
        assert!(source.is_finished());

        let (sender, receiver) = sync_channel(1);
        sender
            .send(PcmPacket::Data(vec![0; (STREAMING_PCM_MAX_CHUNK_SAMPLES + 1) * 2]))
            .unwrap();
        drop(sender);
        let mut source = StreamingPcm::new(receiver, 24_000, 24_000);
        assert_eq!(source.next_sample(), None);
        assert!(source.invalid_chunk);
        assert!(source.is_finished());
    }
}
