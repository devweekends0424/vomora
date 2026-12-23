//! Device-clocked playback for synthesized RIFF/WAVE speech.
//!
//! Non-Bluetooth audio is queued through CPAL, with lip motion following the
//! device clock. Bluetooth uses a native player bound to the resolved UID.
//! WAV playback accepts only the PCM and IEEE-float encodings supported by
//! the envelope validator.

#[cfg(target_os = "macos")]
use crate::{tts_failure::SpeechFailure, voice_gain::VoiceGain};
#[cfg(target_os = "macos")]
use std::collections::VecDeque;
#[cfg(target_os = "macos")]
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::sync::Mutex;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
#[cfg(target_os = "macos")]
use std::sync::mpsc::{Receiver, TryRecvError};
#[cfg(target_os = "macos")]
use std::time::Duration;
#[cfg(target_os = "macos")]
use std::{fs::File, io::Read, path::Path};

#[cfg(target_os = "macos")]
use cpal::traits::{DeviceTrait, StreamTrait};
#[cfg(target_os = "macos")]
use cpal::{Device, OutputCallbackInfo, Stream, StreamConfig};
#[cfg(target_os = "macos")]
use cpal::{FromSample, SampleFormat, SizedSample, StreamInstant};

#[cfg(target_os = "macos")]
use crate::voicevox::VowelCue;
#[cfg(target_os = "macos")]
use crate::openai_realtime_tts::PcmPacket;

#[cfg(any(target_os = "macos", test))]
mod automatic_route;

#[cfg(any(target_os = "macos", test))]
mod port;

#[cfg(target_os = "macos")]
use self::port::{AudioOutputPort, CoreAudioPort};
#[cfg(target_os = "macos")]
pub(crate) use self::port::{FallbackReason, RouteSource, parse_fixed_output_id};

#[cfg(target_os = "macos")]
mod native_bluetooth;
#[cfg(target_os = "macos")]
pub(crate) use native_bluetooth::{BatteryObservation, BatteryStatus};
#[cfg(any(test, target_os = "macos"))]
mod buffered_pcm;

#[cfg(target_os = "macos")]
pub(crate) fn read_wav_file(path: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|_| "macOS音声合成WAVを開けません。".to_owned())?;
    let length = file
        .metadata()
        .map_err(|_| "macOS音声合成WAVのサイズを確認できません。".to_owned())?
        .len();
    read_wav_limited(file, length, crate::wav_audio::MAX_WAV_BYTES)
}

#[cfg(target_os = "macos")]
fn read_wav_limited(reader: impl Read, advertised_len: u64, limit: usize) -> Result<Vec<u8>, String> {
    use crate::wav_audio::WAV_SIZE_ERROR;
    if advertised_len > limit as u64 {
        return Err(WAV_SIZE_ERROR.to_owned());
    }
    let mut bytes = Vec::with_capacity((advertised_len as usize).min(64 * 1024));
    reader.take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| "macOS音声合成WAVを読み込めません。".to_owned())?;
    if bytes.len() > limit {
        return Err(WAV_SIZE_ERROR.to_owned());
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
    gain: VoiceGain,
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
            gain: VoiceGain::default(),
        })
    }

    fn sample(&self, frame: usize, channel: usize) -> f32 {
        let frame = frame.min(self.frames - 1);
        let channel = channel.min(self.channels - 1);
        let at = self.data_start + (frame * self.channels + channel) * self.bytes_per_sample;
        let sample = &self.bytes[at..at + self.bytes_per_sample];
        let value = crate::wav_audio::decode_sample_le(sample, self.format, self.bits).unwrap_or(0.0);
        self.gain.apply(value as f32)
    }

    fn mapped_sample(&self, first: usize, second: usize, fraction: f32, output_channel: usize, output_channels: usize) -> f32 {
        let sample = |input| {
            let a = self.sample(first, input);
            let b = self.sample(second, input);
            a + (b - a) * fraction
        };
        if output_channels == 1 && self.channels > 1 {
            (0..self.channels).map(sample).sum::<f32>() / self.channels as f32
        } else if self.channels == 1 && output_channel < 2 {
            sample(0)
        } else if output_channel < self.channels {
            sample(output_channel)
        } else {
            0.0 // Never duplicate mono/stereo into surplus surround channels.
        }
    }

    fn frame_position(&self, cursor: usize, output_rate: u32) -> Option<(usize, usize, f32)> {
        if output_rate == 0 {
            return None;
        }
        // Exact phase: interpolation may hold the final source sample only
        // within its expected duration, never wrap to the start.
        let ticks = cursor as u128 * self.sample_rate as u128;
        let rate = output_rate as u128;
        let first = usize::try_from(ticks / rate).ok()?;
        if first >= self.frames {
            return None;
        }
        let second = (first + 1).min(self.frames - 1);
        Some((first, second, ((ticks % rate) as f64 / output_rate as f64) as f32))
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
    phase_ticks: u32,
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
            source_rate: source_rate.max(1),
            output_rate: output_rate.max(1),
            phase_ticks: 0,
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
        let ticks = u64::from(self.phase_ticks) + u64::from(self.source_rate);
        let skip = (ticks / u64::from(self.output_rate)) as usize;
        // Do not fake the second sample at a packet boundary or advance
        // across frames that have not arrived. The final hold is EOF-only.
        if !self.eof && (skip > self.samples.len() || (self.phase_ticks != 0 && self.samples.len() < 2)) {
            return None;
        }
        let second = self.samples.get(1).copied().unwrap_or(first);
        let fraction = (f64::from(self.phase_ticks) / f64::from(self.output_rate)) as f32;
        let sample = first + (second - first) * fraction;
        self.phase_ticks = (ticks % u64::from(self.output_rate)) as u32;
        let consumed = skip.min(self.samples.len());
        self.samples.drain(..consumed);
        self.consumed_frames = self.consumed_frames.saturating_add(consumed as u64);
        Some(sample)
    }

    fn is_finished(&self) -> bool {
        self.eof && self.samples.is_empty()
    }
}

#[cfg(target_os = "macos")]
fn resolve_output_device(device_id: Option<&str>) -> Result<Device, String> {
    let port = CoreAudioPort::default();
    let mut device = match device_id {
        Some(id) => port.fixed_output(id)?,
        None => port.default_output()?,
    };
    // Selection is resolved once for the utterance. Opt in on the device
    // instance, leaving other CPAL users (BGM, microphone) unchanged.
    pin_speech_output(&mut device)?;
    Ok(device)
}

#[cfg(target_os = "macos")]
fn pin_speech_output(device: &mut Device) -> Result<(), String> {
    match device.as_inner_mut() {
        cpal::platform::DeviceInner::CoreAudio(native) => { native.pin_output(); Ok(()) }
        #[allow(unreachable_patterns)]
        _ => Err(crate::tts_failure::OUTPUT_UNAVAILABLE.to_owned()),
    }
}

#[cfg(target_os = "macos")]
fn preflight_speech_output(
    device: Device,
    id: cpal::DeviceId,
    transport: [u8; 4],
    battery_report: Option<&std::cell::Cell<Option<BatteryObservation>>>,
) -> Result<(String, Option<String>), String> {
    use crate::tts_failure::OUTPUT_UNAVAILABLE;
    resolve_timing::preflight_stage(transport, false, || {
        if matches!(&transport, b"blue" | b"blea") {
            native_bluetooth::check_user_pinned_bluetooth_route(&id.1, battery_report)
                .map_err(|error| error.to_string())
        } else {
            native_bluetooth::check_pinned_connection(&id.1, OUTPUT_UNAVAILABLE)
        }
    })?;
    resolve_timing::preflight_stage(transport, true, || device.default_output_config()
        .ok()
        .filter(|config| config.channels() > 0 && config.sample_rate() > 0)
        .ok_or_else(|| OUTPUT_UNAVAILABLE.to_owned()))?;
    // Both fields come from the same device. The label is for the local GUI only.
    let label = device.description().ok().map(|description| description.to_string());
    Ok((id.to_string(), label))
}

#[cfg(any(target_os = "macos", test))]
mod resolve_timing;
#[cfg(target_os = "macos")]
pub(crate) use resolve_timing::{local_output_resolution_counts, local_preflight_stages, StageTotal};

#[cfg(target_os = "macos")]
pub(crate) fn resolve_output_route(
    device_id: Option<&str>,
    exclude_builtin: bool,
    preferred_wired: &[String],
) -> Result<((String, Option<String>), RouteSource), String> {
    resolve_timing::measure_speech(|| select_output_route(device_id, exclude_builtin, preferred_wired, None))
}

#[cfg(target_os = "macos")]
fn select_output_route(
    device_id: Option<&str>,
    exclude_builtin: bool,
    preferred_wired: &[String],
    battery_report: Option<&std::cell::Cell<Option<BatteryObservation>>>,
) -> Result<((String, Option<String>), RouteSource), String> {
    use crate::tts_failure::{OUTPUT_BUILTIN_EXCLUDED, OUTPUT_UNAVAILABLE};
    let check = |device: Device, id: cpal::DeviceId| {
        let transport = native_bluetooth::output_transport_code(&id.1)
            .ok_or_else(|| OUTPUT_UNAVAILABLE.to_owned())?;
        preflight_speech_output(device, id, transport, battery_report)
    };
    let port = CoreAudioPort::default();
    let rejected_uid = std::cell::RefCell::new(None);

    // Select only before synthesis. WAV/PCM workers receive an exact ID and
    // do not call this function, even if the device drops out mid-utterance.
    port::resolve_with_port(
        &port,
        device_id,
        |device| {
            let id = device.id().map_err(|_| OUTPUT_UNAVAILABLE.to_owned())?;
            check(device, id)
        },
        |device| {
            let id = device.id().map_err(|_| OUTPUT_UNAVAILABLE.to_owned())?;
            *rejected_uid.borrow_mut() = Some(id.1.clone());
            let transport = native_bluetooth::output_transport_code(&id.1)
                .ok_or_else(|| OUTPUT_UNAVAILABLE.to_owned())?;
            if !automatic_route::allows_automatic_transport(transport, exclude_builtin) {
                return Err(OUTPUT_BUILTIN_EXCLUDED.to_owned());
            }
            preflight_speech_output(device, id, transport, battery_report)
        },
        |devices| {
            let rejected_uid = rejected_uid.borrow();
            let alternatives = devices.into_iter().filter_map(|device| {
                let id = device.id().ok()?;
                if rejected_uid.as_ref() == Some(&id.1) {
                    return None;
                }
                let transport = native_bluetooth::output_transport_code(&id.1)?;
                let priority = automatic_route::implicit_fallback_priority(transport, exclude_builtin)?;
                Some((priority, id.to_string(), (device, id, transport)))
            }).collect::<Vec<_>>();
            automatic_route::first_configurable(alternatives, preferred_wired, |(device, id, transport)| {
                preflight_speech_output(device, id, transport, battery_report).ok()
            })
        },
    )
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputPreviewFailure {
    InvalidFixedId,
    MissingFixedDevice,
    BatteryEmpty,
    FixedUnavailable,
    AutomaticUnavailable,
}

#[cfg(target_os = "macos")]
impl OutputPreviewFailure {
    pub(crate) fn classify(error: &str, fixed: bool) -> Self {
        use crate::tts_failure::{
            OUTPUT_BATTERY_EMPTY, OUTPUT_DISCONNECTED_BEFORE_PLAY, OUTPUT_FIXED_DEVICE_MISSING,
            OUTPUT_SAVED_ID_INVALID,
        };
        match (error, fixed) {
            (_, false) => Self::AutomaticUnavailable,
            (OUTPUT_SAVED_ID_INVALID, true) => Self::InvalidFixedId,
            (OUTPUT_FIXED_DEVICE_MISSING | OUTPUT_DISCONNECTED_BEFORE_PLAY, true) => Self::MissingFixedDevice,
            (OUTPUT_BATTERY_EMPTY, true) => Self::BatteryEmpty,
            (_, true) => Self::FixedUnavailable,
        }
    }
}

/// Metadata-only snapshot: the exact same preflight as a new speech worker,
/// but keep neither a device handle nor its ID, and never start playback.
#[cfg(target_os = "macos")]
pub(crate) fn observe_speech_output(
    device_id: Option<&str>,
    exclude_builtin: bool,
    preferred_wired: &[String],
) -> (Result<(RouteSource, Option<String>), OutputPreviewFailure>, Option<BatteryObservation>) {
    let battery=std::cell::Cell::new(None);
    let route=port::observe_route(|| resolve_timing::measure_preview(||
        select_output_route(device_id, exclude_builtin, preferred_wired, Some(&battery))))
        .map_err(|error| OutputPreviewFailure::classify(&error, device_id.is_some()));
    (route,battery.into_inner())
}

#[cfg(test)]
pub(crate) fn route_for_sync_fixture(bluetooth_healthy: bool) -> &'static str {
    automatic_route::resolve(None, |_| panic!("fixture has no fixed route"), || {
        if bluetooth_healthy { Ok("bluetooth") } else { Err(crate::tts_failure::OUTPUT_DISCONNECTED_BEFORE_PLAY) }
    }, || Some("wired")).unwrap()
}

#[cfg(target_os = "macos")]
pub(crate) fn is_wired_fallback_uid(uid: &str) -> bool {
    native_bluetooth::output_transport_code(uid).and_then(automatic_route::fallback_priority) == Some(1)
}

#[cfg(target_os = "macos")]
pub(super) fn native_output_uid(device_id: &str) -> Result<String, String> {
    if device_id.is_empty() {
        return Err("指定した出力機器IDが空です。".to_owned());
    }
    resolve_output_device(Some(device_id))?.id().map(|id| id.1)
        .map_err(|_| "指定した出力機器IDで開けません。".to_owned())
}

#[cfg(target_os = "macos")]
pub(super) fn native_output_is_alive(uid: &str) -> bool {
    native_bluetooth::device_is_alive(uid)
}

#[cfg(target_os = "macos")]
pub(super) fn native_capture_is_alive(uid: &str) -> bool {
    // This CoreAudio property belongs to the device, not to one direction.
    native_bluetooth::device_is_alive(uid)
}

#[cfg(target_os = "macos")]
fn silence_output<T: SizedSample + FromSample<f32>>(
    output: &mut [T], amplitude: &AtomicU32, vowel: &AtomicU32,
) {
    for value in output { *value = T::from_sample(0.0); }
    amplitude.store(0.0_f32.to_bits(), Ordering::Relaxed);
    vowel.store(5, Ordering::Relaxed);
    // The monitor clears the per-utterance clock after consuming the worker
    // result. Muting the callback must not erase evidence of earlier output.
}

#[cfg(target_os = "macos")]
pub(crate) fn observed_clock_ms(elapsed: Duration) -> u32 {
    // Zero means no evidence, even for clips shorter than one millisecond.
    if elapsed.is_zero() { 0 } else { elapsed.as_millis().clamp(1, u128::from(u32::MAX)) as u32 }
}

#[cfg(target_os = "macos")]
fn record_callback_clock(
    previous: &mut Option<StreamInstant>, current: StreamInstant, ticks: &AtomicU64,
) {
    if previous.as_ref().is_none_or(|p| {
        current.duration_since(p).is_some_and(|elapsed| !elapsed.is_zero())
    }) {
        *previous = Some(current);
        ticks.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn play_pinned_native_wav(
    wav: &[u8],
    uid: &str,
    gain: VoiceGain,
    envelope: &[f32],
    cues: Option<&[VowelCue]>,
    cancel: &AtomicBool,
    amplitude: &AtomicU32,
    vowel: &AtomicU32,
    elapsed_ms: &AtomicU32,
    stages: Option<&crate::speech_stage_timing::Stages>,
) -> Result<(), SpeechFailure> {
    let mut cue_index = 0;
    native_bluetooth::play(
        wav,
        uid,
        gain,
        || cancel.load(Ordering::Relaxed),
        |elapsed| {
            if cancel.load(Ordering::Acquire) {
                silence_output::<f32>(&mut [], amplitude, vowel);
                return;
            }
            if let Some(stages) = stages { stages.output_callback(std::time::Instant::now()); }
            elapsed_ms.store(
                observed_clock_ms(elapsed),
                Ordering::Relaxed,
            );
            let frame = (elapsed.as_secs_f64() / 0.02) as usize;
            amplitude.store(
                envelope.get(frame).copied().unwrap_or(0.0).to_bits(),
                Ordering::Relaxed,
            );
            if let Some(cues) = cues {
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
    )
}

#[cfg(target_os = "macos")]
fn output_transport(device: &Device) -> Result<(String, bool), SpeechFailure> {
    // CPAL in this lockfile chooses the default-following CoreAudio output
    // unit when the selected device is currently the system default. If the
    // transport cannot be identified, we cannot rule out that unsafe route
    // for a Bluetooth device, so fail rather than open a CPAL stream.
    let id = device.id().map_err(|_| crate::tts_failure::OUTPUT_UNAVAILABLE.to_owned())?;
    let bluetooth = native_bluetooth::bluetooth_transport(&id.1)
        .ok_or_else(|| crate::tts_failure::OUTPUT_UNAVAILABLE.to_owned())?;
    Ok((id.1, bluetooth))
}

#[cfg(target_os = "macos")]
fn valid_wav_before_output<T>(
    bytes: Vec<u8>,
    cancel: &AtomicBool,
    resolve: impl FnOnce() -> Result<T, String>,
) -> Result<(WavAudio, T), SpeechFailure> {
    let audio = WavAudio::parse(bytes, cancel)?;
    if cancel.load(Ordering::Acquire) {
        return Err(SpeechFailure::Cancelled(None));
    }
    Ok((audio, resolve()?))
}

#[cfg(target_os = "macos")]
pub(crate) fn play_wav(
    bytes: Vec<u8>,
    device_id: Option<&str>,
    gain: VoiceGain,
    envelope: Vec<f32>,
    cues: Option<Vec<VowelCue>>,
    cancel: Arc<AtomicBool>,
    amplitude: Arc<AtomicU32>,
    vowel: Arc<AtomicU32>,
    elapsed_ms: Arc<AtomicU32>,
    stages: Arc<crate::speech_stage_timing::Stages>,
) -> Result<(), SpeechFailure> {
    if cancel.load(Ordering::Relaxed) {
        return Err(SpeechFailure::Cancelled(None));
    }
    let (mut audio, device) = valid_wav_before_output(bytes, &cancel, || resolve_output_device(device_id))?;
    audio.gain = gain;
    let media_duration = Duration::from_secs_f64(audio.frames as f64 / audio.sample_rate as f64);
    let (uid, bluetooth) = output_transport(&device)?;
    if bluetooth {
        return play_pinned_native_wav(
            &audio.bytes, &uid, gain, &envelope, cues.as_deref(),
            &cancel, &amplitude, &vowel, &elapsed_ms, Some(&stages),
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
    let clock_ticks = Arc::new(AtomicU64::new(0));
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
        clock_ticks.clone(),
        stages,
    )?;
    let port = CoreAudioPort::default();
    if let Err(error) = port.start(|| stream.play().map_err(|error| format!("音声出力を開始できません: {error}"))) {
        port.stop(|| drop(stream));
        return Err(error.into());
    }

    // The callback sets the terminal flag only after the device clock reaches
    // the final media frame. This is a guard against a stalled device callback.
    let timeout = media_duration
        .saturating_add(Duration::from_secs(60))
        .min(Duration::from_secs(30 * 60));
    let mut watchdog = port::ClockWatchdog::new(port.now());
    port::wait_for_output(
        &port,
        timeout,
        || {
            if cancel.load(Ordering::Relaxed) {
                return Some(Err(SpeechFailure::Cancelled(None)));
            }
            if let Ok(mut slot) = callback_error.lock()
                && let Some(error) = slot.take()
            {
                return Some(Err(SpeechFailure::Failed(format!("音声出力デバイスでエラーが発生しました: {error}"))));
            }
            // Publish the callback clock before returning terminal success.
            if completed.load(Ordering::Acquire) {
                return Some(Ok(()));
            }
            watchdog.stalled(port.now(), clock_ticks.load(Ordering::Relaxed)).then(|| {
                Err(SpeechFailure::Failed(crate::tts_failure::OUTPUT_CLOCK_STALLED.to_owned()))
            })
        },
        || SpeechFailure::Failed("音声出力が規定時間内に完了しませんでした。".to_owned()),
        || drop(stream),
    )
}

#[cfg(target_os = "macos")]
fn resolve_realtime_pcm_output<T>(
    source_rate: u32, resolve: impl FnOnce() -> Result<T, String>,
) -> Result<T, SpeechFailure> {
    // The Realtime session requests one protocol rate, distinct from the
    // device's independently negotiated and resampled output rate.
    if source_rate != crate::openai_realtime_tts::OUTPUT_SAMPLE_RATE {
        return Err(SpeechFailure::Failed("音声出力: Realtime PCMは24 kHz入力が必要です。".to_owned()));
    }
    Ok(resolve()?)
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RealtimeSink {
    BluetoothBuffered,
    Streaming { configured_rate_hz: u32 },
}

#[cfg(target_os = "macos")]
impl RealtimeSink {
    pub(crate) fn for_transport(bluetooth: bool, configured_rate_hz: Option<u32>) -> Option<Self> {
        if bluetooth {
            Some(Self::BluetoothBuffered)
        } else {
            configured_rate_hz.filter(|hz| *hz != 0).map(|configured_rate_hz| Self::Streaming { configured_rate_hz })
        }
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
    on_sink_selected: impl FnOnce(RealtimeSink),
) -> Result<(), SpeechFailure> {
    if cancel.load(Ordering::Relaxed) {
        return Err(SpeechFailure::Cancelled(None));
    }
    let device = resolve_realtime_pcm_output(source_rate, || resolve_output_device(device_id))?;
    let (uid, bluetooth) = output_transport(&device)?;
    if let Some(sink) = RealtimeSink::for_transport(bluetooth, None) {
        on_sink_selected(sink);
        // An AVAudioPlayer can bind the exact UID, unlike CPAL's default unit.
        // It needs a complete waveform before it can begin, so Bluetooth
        // Realtime trades incremental sound for a native route explicitly selected by UID.
        return buffered_pcm::collect_then_play(
            chunks, source_rate, &cancel, buffered_pcm::MAX_PCM_BYTES, buffered_pcm::MAX_WAIT,
            || native_bluetooth::check_pinned_connection(
                &uid, crate::tts_failure::OUTPUT_DISCONNECTED_BEFORE_PLAY,
            ).map_err(SpeechFailure::from),
            |wav| {
                let (envelope, _) = crate::wav_audio::wav_amplitude_envelope_cancellable(
                    &wav, Duration::from_millis(20), &cancel,
                )?;
                play_pinned_native_wav(
                    &wav, &uid, VoiceGain::default(), &envelope, None,
                    &cancel, &amplitude, &vowel, &elapsed_ms, None,
                )
            },
        );
    }
    let supported = device
        .default_output_config()
        .map_err(|error| format!("音声出力の設定を取得できません: {error}"))?;
    let output_rate = supported.sample_rate();
    let sink = RealtimeSink::for_transport(false, Some(output_rate))
        .ok_or_else(|| "音声出力: 出力デバイスのサンプルレートが不正です。".to_owned())?;
    let output_channels = usize::from(supported.channels());
    if output_channels == 0 {
        return Err(SpeechFailure::Failed("音声出力デバイスのチャンネル数が不正です。".to_owned()));
    }
    on_sink_selected(sink);
    let callback_error = Arc::new(Mutex::new(None::<String>));
    let completed = Arc::new(AtomicBool::new(false));
    let clock_ticks = Arc::new(AtomicU64::new(0));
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
        clock_ticks.clone(),
    )?;
    let port = CoreAudioPort::default();
    if let Err(error) = port.start(|| stream.play().map_err(|error| format!("音声出力を開始できません: {error}"))) {
        port.stop(|| drop(stream));
        return Err(error.into());
    }

    let timeout = Duration::from_secs(30 * 60);
    let mut watchdog = port::ClockWatchdog::new(port.now());
    port::wait_for_output(
        &port,
        timeout,
        || {
            if cancel.load(Ordering::Relaxed) {
                return Some(Err(SpeechFailure::Cancelled(None)));
            }
            if let Ok(mut slot) = callback_error.lock()
                && let Some(error) = slot.take()
            {
                return Some(Err(SpeechFailure::Failed(format!("音声出力デバイスでエラーが発生しました: {error}"))));
            }
            // Publish the callback clock before returning terminal success.
            if completed.load(Ordering::Acquire) {
                return Some(Ok(()));
            }
            watchdog.stalled(port.now(), clock_ticks.load(Ordering::Relaxed)).then(|| {
                Err(SpeechFailure::Failed(crate::tts_failure::OUTPUT_CLOCK_STALLED.to_owned()))
            })
        },
        || SpeechFailure::Failed("ストリーミング音声が規定時間内に完了しませんでした。".to_owned()),
        || drop(stream),
    )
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
    clock_ticks: Arc<AtomicU64>,
    stages: Arc<crate::speech_stage_timing::Stages>,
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
                clock_ticks,
                stages,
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
    clock_ticks: Arc<AtomicU64>,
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
                clock_ticks,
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
fn stream_pcm_frame<T: SizedSample + FromSample<f32>>(
    frame: &mut [T], source: &mut StreamingPcm, cancelled: bool,
) -> Option<f32> {
    let sample = if cancelled { None } else { source.next_sample() };
    for (channel, output) in frame.iter_mut().enumerate() {
        *output = T::from_sample(if channel < 2 { sample.unwrap_or(0.0) } else { 0.0 });
    }
    sample
}

#[cfg(target_os = "macos")]
fn presented_stream_clock(
    first_output_time: Option<StreamInstant>, callback: StreamInstant, consumed_frames: u64, source_rate: u32,
) -> Option<u32> {
    let elapsed = callback.duration_since(&first_output_time?)?;
    if elapsed.is_zero() { return None; }
    let consumed_ms = consumed_frames.saturating_mul(1_000) / u64::from(source_rate);
    Some(consumed_ms.clamp(1, u64::from(u32::MAX)) as u32)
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
    clock_ticks: Arc<AtomicU64>,
) -> Result<Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let callback_error_copy = callback_error.clone();
    let mut source = StreamingPcm::new(chunks, source_rate, output_rate);
    let mut pending_playback_end = None;
    let mut first_output_time = None;
    let mut previous_callback = None;
    let stream = device
        .build_output_stream::<T, _, _>(
            config,
            move |output, info: &OutputCallbackInfo| {
                let channels = output_channels.max(1);
                let mut sum_squared = 0.0_f64;
                let mut emitted_frames = 0_u32;
                let mut last_frame = 0_usize;
                for (index, frame) in output.chunks_mut(channels).enumerate() {
                    if let Some(value) = stream_pcm_frame(frame, &mut source, cancel.load(Ordering::Relaxed)) {
                        sum_squared += f64::from(value) * f64::from(value);
                        emitted_frames = emitted_frames.saturating_add(1);
                        last_frame = index + 1;
                    }
                }

                if cancel.load(Ordering::Acquire) {
                    silence_output(output, &amplitude, &vowel);
                    return;
                }
                let timestamp = info.timestamp();
                record_callback_clock(&mut previous_callback, timestamp.callback, &clock_ticks);
                if source.invalid_chunk {
                    silence_output(output, &amplitude, &vowel);
                    if let Ok(mut slot) = callback_error_copy.lock() {
                        *slot =
                            Some("Realtime音声が途中で終了したか、PCM形式が不正です。".to_owned());
                    }
                    return;
                }
                if emitted_frames > 0 {
                    first_output_time.get_or_insert(timestamp.playback);
                    pending_playback_end = final_frame_time(timestamp.playback, last_frame, output_rate);
                    if pending_playback_end.is_none() {
                        if let Ok(mut slot) = callback_error_copy.lock() {
                            *slot = Some("出力クロックの終了時刻を取得できません。".to_owned());
                        }
                        return;
                    }
                    let rms = (sum_squared / f64::from(emitted_frames)).sqrt() as f32;
                    amplitude.store((rms * 2.5).clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                    vowel.store(5, Ordering::Relaxed);
                } else {
                    amplitude.store(0.0_f32.to_bits(), Ordering::Relaxed);
                }
                if let Some(observed) = presented_stream_clock(
                    first_output_time, timestamp.callback, source.consumed_frames, source_rate,
                ) {
                    elapsed_ms.fetch_max(observed, Ordering::Relaxed);
                }
                if presentation_finished(source.is_finished(), pending_playback_end, timestamp.callback) {
                    elapsed_ms.fetch_max(1, Ordering::Relaxed);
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
    clock_ticks: Arc<AtomicU64>,
    stages: Arc<crate::speech_stage_timing::Stages>,
) -> Result<Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let output_frames = audio.resampled_frames(output_rate);
    let media_duration = Duration::from_secs_f64(audio.frames as f64 / audio.sample_rate as f64);
    let callback_error_copy = callback_error.clone();
    let mut output_cursor = 0_usize;
    let mut playback_start: Option<StreamInstant> = None;
    let mut pending_playback_end = None;
    let mut previous_callback = None;
    let mut cue_index = 0_usize;
    let stream = device
        .build_output_stream::<T, _, _>(
            config,
            move |output, info: &OutputCallbackInfo| {
                let channels = output_channels.max(1);
                let mut last_frame = 0;
                for (index, frame) in output.chunks_mut(channels).enumerate() {
                    let position = (!cancel.load(Ordering::Relaxed))
                        .then(|| audio.frame_position(output_cursor, output_rate))
                        .flatten();
                    let Some((first_frame, second_frame, fraction)) = position else {
                        for sample in frame {
                            *sample = T::from_sample(0.0);
                        }
                        continue;
                    };
                    for (output_channel, sample) in frame.iter_mut().enumerate() {
                        let value = audio.mapped_sample(first_frame, second_frame, fraction, output_channel, output_channels);
                        *sample = T::from_sample(value);
                    }
                    output_cursor += 1;
                    last_frame = index + 1;
                }

                if cancel.load(Ordering::Acquire) {
                    silence_output(output, &amplitude, &vowel);
                    return;
                }
                let timestamp = info.timestamp();
                record_callback_clock(&mut previous_callback, timestamp.callback, &clock_ticks);
                if last_frame > 0 {
                    stages.output_callback(std::time::Instant::now());
                    pending_playback_end = final_frame_time(timestamp.playback, last_frame, output_rate);
                    if pending_playback_end.is_none() {
                        if let Ok(mut slot) = callback_error_copy.lock() {
                            *slot = Some("音声出力: 最後のフレームの出力時刻を取得できません。".to_owned());
                        }
                        return;
                    }
                }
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
                    observed_clock_ms(audible_elapsed),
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
                if presentation_finished(output_cursor >= output_frames, pending_playback_end, timestamp.callback) {
                    elapsed_ms.fetch_max(1, Ordering::Relaxed);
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

#[cfg(all(test, target_os = "macos"))]
mod streaming_pcm_tests {
    use super::*;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn callback_clock_generation_never_advances_on_a_frozen_or_regressing_timestamp() {
        let ticks = AtomicU64::new(0);
        let mut previous = None;
        for (timestamp_ns, expected) in [(1, 1), (1, 1), (0, 1), (4, 2), (3, 2), (9, 3)] {
            record_callback_clock(&mut previous, StreamInstant::new(0, timestamp_ns), &ticks);
            assert_eq!(ticks.load(Ordering::Relaxed), expected);
        }
    }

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

    fn wav_fixture(format: u16, bits: u16, rate: u32, data: &[u8], pad: Option<u8>) -> Vec<u8> {
        let align = bits / 8;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&(36 + data.len() as u32 + u32::from(pad.is_some())).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&format.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * u32::from(align)).to_le_bytes());
        bytes.extend_from_slice(&align.to_le_bytes());
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(data);
        if let Some(pad) = pad {
            bytes.push(pad);
        }
        bytes
    }

    #[test]
    fn odd_wav_pad_is_not_a_frame_and_last_sample_is_preserved() {
        let cancel = AtomicBool::new(false);
        let three = [128, 96, 192];
        let padded = wav_fixture(1, 8, 8_000, &three, Some(255));
        let audio = WavAudio::parse(padded.clone(), &cancel).unwrap();
        assert_eq!(audio.frames, 3);
        assert_eq!(audio.sample(2, 0), 0.5);
        let (env, duration) = crate::wav_audio::wav_amplitude_envelope_cancellable(
            &padded, Duration::from_micros(125), &cancel,
        ).unwrap();
        assert_eq!(env.len(), 3);
        assert_eq!(duration, Duration::from_micros(375));
        let missing_pad = wav_fixture(1, 8, 8_000, &three, None);
        assert!(WavAudio::parse(missing_pad, &cancel).is_err());
    }

    #[test]
    fn wav_read_limit_checks_metadata_and_bounded_actual_read() {
        struct NoRead;
        impl Read for NoRead {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                panic!("reject oversized length without reading");
            }
        }
        let limit = crate::wav_audio::MAX_WAV_BYTES;
        assert_eq!(read_wav_limited(NoRead, limit as u64 + 1, limit), Err(crate::wav_audio::WAV_SIZE_ERROR.to_owned()));
        let mut data = std::io::Cursor::new([1_u8; 20]);
        assert_eq!(read_wav_limited(&mut data, 4, 8), Err(crate::wav_audio::WAV_SIZE_ERROR.to_owned()));
        assert_eq!(data.position(), 9);
        assert_eq!(read_wav_limited([1_u8; 8].as_slice(), 8, 8).unwrap().len(), 8);
    }

    #[test]
    fn non_finite_pcm_fails_before_resolving_output_or_exposing_telemetry() {
        let cancel = AtomicBool::new(false);
        for (bits, invalid) in [
            (32, f32::NAN.to_le_bytes().to_vec()),
            (32, f32::INFINITY.to_le_bytes().to_vec()),
            (64, f64::NEG_INFINITY.to_le_bytes().to_vec()),
        ] {
            let mut data = if bits == 32 { 0.5_f32.to_le_bytes().to_vec() } else { 0.5_f64.to_le_bytes().to_vec() };
            data.extend_from_slice(&invalid);
            let bytes = wav_fixture(3, bits, 8_000, &data, None);
            let envelope = crate::wav_audio::wav_amplitude_envelope_cancellable(&bytes, Duration::from_millis(1), &cancel);
            assert!(envelope.is_err());
            let blocked = valid_wav_before_output(bytes, &cancel, || -> Result<(), String> {
                panic!("invalid WAV must not resolve or open output")
            });
            assert!(matches!(blocked, Err(SpeechFailure::Failed(ref message)) if message.contains("有限値ではない")));
        }
    }

    #[test]
    fn pcm_bit_depths_preserve_signed_samples_and_quantization() {
        let cancel = AtomicBool::new(false);
        for bits in [8_u16, 16, 24, 32] {
            let full = 1_i64 << (bits - 1);
            let mut bytes = Vec::new();
            let targets = [-0.63_f64, -0.5, 0.0, 0.42, 0.5];
            for target in targets {
                let raw = (target * full as f64).round() as i32;
                if bits == 8 {
                    bytes.push((raw + 128) as u8);
                } else {
                    bytes.extend_from_slice(&raw.to_le_bytes()[..usize::from(bits / 8)]);
                }
            }
            let wav = wav_fixture(1, bits, 8_000, &bytes, (bytes.len() % 2 == 1).then_some(0));
            let audio = WavAudio::parse(wav, &cancel).unwrap();
            let allowed = 0.5 / full as f64 + f64::from(f32::EPSILON);
            for (index, target) in targets.into_iter().enumerate() {
                let value = f64::from(audio.sample(index, 0));
                assert!((target - value).abs() <= allowed);
                if target < 0.0 { assert!(value < 0.0); }
            }
        }
    }

    #[test]
    fn reconcile_v0038_mono_stereo_surround_mapping_has_no_surplus_duplication() {
        let mono = WavAudio::parse(wav_fixture(1,16,24_000,&pcm16(&[8192]),None), &AtomicBool::new(false)).unwrap();
        let mut stereo_wav = wav_fixture(1,16,24_000,&pcm16(&[8192,-16384]),None);
        stereo_wav[22..24].copy_from_slice(&2u16.to_le_bytes()); // channels
        stereo_wav[28..32].copy_from_slice(&96_000u32.to_le_bytes()); // byte rate
        stereo_wav[32..34].copy_from_slice(&4u16.to_le_bytes()); // block align
        let stereo = WavAudio::parse(stereo_wav, &AtomicBool::new(false)).unwrap();
        let frame = |a: &WavAudio, channels| (0..channels).map(|i| a.mapped_sample(0,0,0.0,i,channels)).collect::<Vec<_>>();
        assert_eq!(frame(&mono,2), [0.25,0.25]);
        assert_eq!(frame(&mono,6), [0.25,0.25,0.,0.,0.,0.]);
        assert_eq!(frame(&stereo,2), [0.25,-0.5]);
        assert_eq!(frame(&stereo,6), [0.25,-0.5,0.,0.,0.,0.]);
        assert_eq!(frame(&stereo,1), [-0.125]);
        let (tx,rx) = sync_channel(2);
        tx.send(PcmPacket::Data(pcm16(&[8192]))).unwrap();
        tx.send(PcmPacket::Complete).unwrap();
        let mut source = StreamingPcm::new(rx,24_000,24_000);
        let mut output=[99.0_f32;6];
        source.started=true;
        assert_eq!(stream_pcm_frame(&mut output,&mut source,false),Some(0.25));
        assert_eq!(output,[0.25,0.25,0.,0.,0.,0.]);
    }

    #[test]
    fn reconcile_v0041_pinned_device_never_uses_default_following_unit() {
        type Native = <cpal::platform::CoreAudioHost as cpal::traits::HostTrait>::Device;
        let mut wrapped = cpal::Device::from(cpal::platform::DeviceInner::CoreAudio(Native::new(123)));
        let cpal::platform::DeviceInner::CoreAudio(ordinary) = wrapped.as_inner() else { panic!("fixture host"); };
        assert!(ordinary.follows_default_output(true));
        pin_speech_output(&mut wrapped).unwrap();
        let cpal::platform::DeviceInner::CoreAudio(pinned) = wrapped.as_inner() else { panic!("fixture host"); };
        assert!(!pinned.follows_default_output(true));
        assert!(!pinned.follows_default_output(false));
    }

    #[test]
    fn wav_and_streamed_pcm_resampling_stop_at_the_exact_final_frame() {
        let input = (0..147).map(|i| -12_000 + 200 * i).collect::<Vec<i16>>();
        let data = pcm16(&input);
        let audio = WavAudio::parse(wav_fixture(1, 16, 44_100, &data, None), &AtomicBool::new(false)).unwrap();
        let (sender, receiver) = sync_channel(2);
        sender.send(PcmPacket::Data(data)).unwrap();
        sender.send(PcmPacket::Complete).unwrap();
        let mut stream = StreamingPcm::new(receiver, 44_100, 48_000);
        assert_eq!(audio.resampled_frames(48_000), 160);
        for frame in 0..160 {
            let (a, b, t) = audio.frame_position(frame, 48_000).unwrap();
            let expected = audio.sample(a, 0) + (audio.sample(b, 0) - audio.sample(a, 0)) * t;
            assert!((stream.next_sample().unwrap() - expected).abs() < f32::EPSILON);
        }
        assert_eq!(audio.frame_position(159, 48_000).map(|(a,b,_)| (a,b)), Some((146,146)));
        assert!(audio.frame_position(160, 48_000).is_none());
        assert_eq!(stream.next_sample(), None);
        assert_eq!(stream.consumed_frames, 147);
        assert!(stream.is_finished());
        assert_eq!(audio.resampled_frames(32_000), 107);
        assert!(audio.frame_position(107, 32_000).is_none());
    }

    #[test]
    fn realtime_waits_for_the_first_media_timestamp_not_a_silent_callback() {
        let first = StreamInstant::new(2, 10_000_000);
        let before = StreamInstant::new(2, 9_999_999);
        let after = StreamInstant::new(2, 10_000_001);
        assert_eq!(presented_stream_clock(None, after, 480, 24_000), None);
        assert_eq!(presented_stream_clock(Some(first), before, 480, 24_000), None);
        assert_eq!(presented_stream_clock(Some(first), first, 480, 24_000), None);
        assert_eq!(presented_stream_clock(Some(first), after, 480, 24_000), Some(20));
        assert_eq!(presented_stream_clock(Some(first), after, 1, 24_000), Some(1));
    }

    #[test]
    fn realtime_pcm_starvation_renders_silence_without_replaying_consumed_audio() {
        let (tx, rx) = sync_channel(2);
        let mut stream = StreamingPcm::new(rx, 24_000, 24_000);
        let mut channels = [0.75_f32; 2];
        assert_eq!(stream_pcm_frame(&mut channels, &mut stream, false), None);
        assert_eq!(channels, [0.0, 0.0]);
        stream.started = true;
        tx.send(PcmPacket::Data(pcm16(&[8192, 16384]))).unwrap();
        for expected in [0.25, 0.5] {
            assert_eq!(stream_pcm_frame(&mut channels, &mut stream, false), Some(expected));
            assert_eq!(channels, [expected; 2]);
        }
        for _ in 0..8 {
            assert_eq!(stream_pcm_frame(&mut channels, &mut stream, false), None);
            assert_eq!(channels, [0.0; 2]);
        }
        assert_eq!(stream.consumed_frames, 2);
        tx.send(PcmPacket::Data(pcm16(&[-8192]))).unwrap();
        tx.send(PcmPacket::Complete).unwrap();
        assert_eq!(stream_pcm_frame(&mut channels, &mut stream, false), Some(-0.25));
        assert_eq!(channels, [-0.25; 2]);
        assert_eq!(stream_pcm_frame(&mut channels, &mut stream, false), None);
        assert_eq!(channels, [0.0; 2]);
        assert!(stream.is_finished());
    }

    #[test]
    fn realtime_rejects_out_of_protocol_rate_before_device_lookup() {
        for rate in [0, 8_000, 23_999, 24_001, 48_000, u32::MAX] {
            let error = resolve_realtime_pcm_output(rate, || -> Result<(), String> {
                panic!("an invalid protocol rate must not query devices")
            }).unwrap_err();
            assert!(error.to_string().contains("24 kHz"));
        }
        assert_eq!(resolve_realtime_pcm_output(24_000, || Ok(48_000)), Ok(48_000));
    }

    #[test]
    fn streamed_pcm_packet_boundary_waits_for_interpolation_sample() {
        let (sender, receiver) = sync_channel(2);
        let mut stream = StreamingPcm::new(receiver, 24_000, 48_000);
        stream.started = true;
        sender.send(PcmPacket::Data(pcm16(&[0]))).unwrap();
        assert_eq!(stream.next_sample(), Some(0.0));
        assert_eq!(stream.next_sample(), None);
        assert_eq!(stream.consumed_frames, 0);
        sender.send(PcmPacket::Data(pcm16(&[-16_384]))).unwrap();
        sender.send(PcmPacket::Complete).unwrap();
        assert_eq!(stream.next_sample(), Some(-0.25));
        assert_eq!(stream.next_sample(), Some(-0.5));
        assert_eq!(stream.next_sample(), Some(-0.5));
        assert_eq!(stream.next_sample(), None);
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
        silence_output(&mut output, &a, &v);
        assert_eq!(output, [0.0, 0.0]);
        assert_eq!((a.load(Ordering::Relaxed), v.load(Ordering::Relaxed), t.load(Ordering::Relaxed)), (0,5,500));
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
