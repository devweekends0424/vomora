//! Local mono pitch-effect prototype for a human voice, separate from TTS.
//! No device, output, file, or network access. Construct one instance per
//! explicitly opened future voice session, and drop/reset it before reusing.
use std::f32::consts::TAU;

#[derive(Clone, Copy)]
pub enum VoicePreset {
    Natural,
    Brighter,
    Lower,
}

impl VoicePreset {
    fn semitones(self) -> f32 {
        match self {
            Self::Natural => 0.0,
            Self::Brighter => 3.0,
            Self::Lower => -3.0,
        }
    }
}

/// Two crossfading variable-delay read heads. Produces one sample per input
/// sample; this is a character effect, not formant preservation or voice cloning.
pub struct VoicePitch {
    history: Vec<f32>,
    write_at: usize,
    phase: f32,
    phase_step: f32,
    min_delay: f32,
    delay_span: f32,
}

impl VoicePitch {
    pub fn new(sample_rate: u32, preset: VoicePreset) -> Option<Self> {
        if !(8_000..=192_000).contains(&sample_rate) {
            return None;
        }
        let rate = sample_rate as f32;
        let min_delay = rate * 0.008;
        let delay_span = rate * 0.036;
        let ratio = 2_f32.powf(preset.semitones() / 12.0);
        Some(Self {
            history: vec![0.0; (min_delay + delay_span).ceil() as usize + 2],
            write_at: 0,
            phase: 0.0,
            phase_step: (1.0 - ratio) / delay_span,
            min_delay,
            delay_span,
        })
    }

    fn delayed_sample(&self, phase: f32) -> f32 {
        let period = self.history.len() as f32;
        let pos =
            (self.write_at as f32 - (self.min_delay + self.delay_span * phase)).rem_euclid(period);
        let left = pos as usize % self.history.len();
        let right = (left + 1) % self.history.len();
        let blend = pos.fract();
        self.history[left] + (self.history[right] - self.history[left]) * blend
    }

    pub fn process_in_place(&mut self, pcm: &mut [f32]) {
        for sample in pcm {
            let input = if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            if self.phase_step == 0.0 {
                *sample = input;
                continue;
            }
            self.history[self.write_at] = input;
            let weight = 0.5 - 0.5 * (TAU * self.phase).cos();
            let other_phase = (self.phase + 0.5).fract();
            *sample = (weight * self.delayed_sample(self.phase)
                + (1.0 - weight) * self.delayed_sample(other_phase))
            .clamp(-1.0, 1.0);
            self.phase = (self.phase + self.phase_step).rem_euclid(1.0);
            self.write_at = (self.write_at + 1) % self.history.len();
        }
    }

    pub fn clear(&mut self) {
        self.history.fill(0.0);
        self.write_at = 0;
        self.phase = 0.0;
    }
}

/// A later UI can construct this once per session. Defaults leave tone and
/// dynamics untouched. No step here opens devices or selects an output.
#[derive(Clone, Copy, Default)]
pub struct VoiceEffectSettings {
    pub tone: Tone,
    pub compression: Option<Compression>,
}

#[derive(Clone, Copy, Default)]
pub struct Tone {
    /// Gain on the lower and upper parts of a one-pole spectral split.
    pub low_db: f32,
    pub high_db: f32,
}

#[derive(Clone, Copy)]
pub struct Compression {
    /// dBFS, in -36..=-3. This stage reduces peaks, never boosts quiet signals.
    pub threshold_db: f32,
    /// Gain above threshold is compressed at a ratio in 1..=6.
    pub ratio: f32,
}

pub struct VoiceEffects {
    pitch: VoicePitch,
    tone: Option<ToneState>,
    compressor: Option<CompressorState>,
}

struct ToneState {
    step: f32,
    low_gain: f32,
    high_gain: f32,
    low: f32,
}

struct CompressorState {
    threshold: f32,
    exponent: f32,
    attack: f32,
    release: f32,
    gain: f32,
}

fn db_to_gain(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

fn smoothing_step(sample_rate: f32, seconds: f32) -> f32 {
    -(-1.0 / (sample_rate * seconds)).exp_m1()
}

impl VoiceEffects {
    pub fn new(
        sample_rate: u32,
        pitch: VoicePreset,
        settings: VoiceEffectSettings,
    ) -> Option<Self> {
        let pitch = VoicePitch::new(sample_rate, pitch)?;
        let rate = sample_rate as f32;
        let Tone { low_db, high_db } = settings.tone;
        if !(-6.0..=6.0).contains(&low_db) || !(-6.0..=6.0).contains(&high_db) {
            return None;
        }
        let tone = (low_db != 0.0 || high_db != 0.0).then(|| ToneState {
            step: -(-TAU * 950.0 / rate).exp_m1(),
            low_gain: db_to_gain(low_db),
            high_gain: db_to_gain(high_db),
            low: 0.0,
        });
        let compressor = match settings.compression {
            Some(Compression {
                threshold_db,
                ratio,
            }) if (-36.0..=-3.0).contains(&threshold_db) && (1.0..=6.0).contains(&ratio) => {
                (ratio != 1.0).then(|| CompressorState {
                    threshold: db_to_gain(threshold_db),
                    exponent: 1.0 - 1.0 / ratio,
                    attack: smoothing_step(rate, 0.005),
                    release: smoothing_step(rate, 0.120),
                    gain: 1.0,
                })
            }
            Some(_) => return None,
            None => None,
        };
        Some(Self {
            pitch,
            tone,
            compressor,
        })
    }

    /// PCM in -> PCM out, no locks, new buffers, or I/O in the processing path.
    /// Hard clamp is a safety ceiling, not a look-ahead limiter.
    pub fn process_in_place(&mut self, pcm: &mut [f32]) {
        self.pitch.process_in_place(pcm);
        if self.tone.is_none() && self.compressor.is_none() {
            return;
        }
        for sample in pcm {
            let mut x = *sample;
            if let Some(tone) = &mut self.tone {
                tone.low += tone.step * (x - tone.low);
                x = tone.low_gain * tone.low + tone.high_gain * (x - tone.low);
            }
            if let Some(compressor) = &mut self.compressor {
                let magnitude = x.abs();
                let target = if magnitude > compressor.threshold {
                    (compressor.threshold / magnitude).powf(compressor.exponent)
                } else {
                    1.0
                };
                let step = if target < compressor.gain {
                    compressor.attack
                } else {
                    compressor.release
                };
                compressor.gain += step * (target - compressor.gain);
                x *= compressor.gain;
            }
            *sample = x.clamp(-1.0, 1.0);
        }
    }

    /// Discard all retained speech samples and envelope state on stopping.
    pub fn clear(&mut self) {
        self.pitch.clear();
        if let Some(tone) = &mut self.tone {
            tone.low = 0.0;
        }
        if let Some(compressor) = &mut self.compressor {
            compressor.gain = 1.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn sine(hz: f32, amplitude: f32) -> Vec<f32> {
        (0..RATE)
            .map(|i| amplitude * (TAU * hz * i as f32 / RATE as f32).sin())
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    fn spectral_peak(signal: &[f32], min_hz: u32, max_hz: u32) -> u32 {
        (min_hz..=max_hz)
            .map(|hz| {
                let (re, im) =
                    signal
                        .iter()
                        .enumerate()
                        .fold((0.0_f32, 0.0_f32), |(re, im), (i, value)| {
                            let angle = TAU * hz as f32 * i as f32 / RATE as f32;
                            let (sin, cos) = angle.sin_cos();
                            (re + value * cos, im + value * sin)
                        });
                (hz, re * re + im * im)
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap()
            .0
    }

    #[test]
    fn default_is_transparent_and_sanitizes_invalid_input() {
        let mut fx = VoiceEffects::new(RATE, VoicePreset::Natural, Default::default()).unwrap();
        let mut input = [0.0, -0.4, 0.25, 0.99, f32::NAN, f32::INFINITY, -3.0, 2.0];
        fx.process_in_place(&mut input);
        assert_eq!(input, [0.0, -0.4, 0.25, 0.99, 0.0, 0.0, -1.0, 1.0]);
        assert!(VoiceEffects::new(1, VoicePreset::Natural, Default::default()).is_none());
        assert!(
            VoiceEffects::new(
                RATE,
                VoicePreset::Natural,
                VoiceEffectSettings {
                    tone: Tone {
                        low_db: f32::NAN,
                        high_db: 0.0
                    },
                    compression: None
                },
            )
            .is_none()
        );
    }

    #[test]
    fn reconcile_v0160_loud_and_quiet_segments_keep_pitch_direction_without_rails() {
        for (preset, expected) in [(VoicePreset::Brighter, 262_u32), (VoicePreset::Lower, 185_u32)] {
            let mut samples = sine(220.0, 0.025);
            samples.extend(sine(220.0, 0.9));
            let mut effects = VoiceEffects::new(RATE, preset, Default::default()).unwrap();
            effects.process_in_place(&mut samples);
            for section in [&samples[6_000..48_000], &samples[54_000..96_000]] {
                let peak = spectral_peak(section, 150, 300);
                assert!(peak.abs_diff(expected) <= 12);
                assert_eq!(peak > 220, expected > 220);
                assert_eq!(section.iter().filter(|sample| sample.abs() >= 1.0).count(), 0);
            }
        }
    }

    #[test]
    fn reconcile_v0153_pitch_presets_move_the_dominant_tone_and_keep_sample_count() {
        for (preset, expected) in [
            (VoicePreset::Brighter, 262_u32),
            (VoicePreset::Lower, 185_u32),
        ] {
            for amplitude in [0.025, 0.9] {
                let mut fx = VoiceEffects::new(RATE, preset, Default::default()).unwrap();
                let mut signal = sine(220.0, amplitude);
                let input_rails = signal.iter().filter(|sample| sample.abs() >= 1.0).count();
                fx.process_in_place(&mut signal);
                let output_rails = signal.iter().filter(|sample| sample.abs() >= 1.0).count();
                let peak = spectral_peak(&signal[4800..], 150, 300);
                eprintln!("level={amplitude} target={expected} measured={peak} input_rails={input_rails} output_rails={output_rails}");
                assert!(peak.abs_diff(expected) <= 12);
                assert_eq!(peak > 220, expected > 220);
                assert_eq!(signal.len(), RATE as usize);
                assert_eq!((input_rails, output_rails), (0, 0));
            }
        }
    }

    #[test]
    fn tone_boosts_highs_and_reduces_lows() {
        let settings = VoiceEffectSettings {
            tone: Tone {
                low_db: -3.0,
                high_db: 3.0,
            },
            ..Default::default()
        };
        let mut low = sine(100.0, 0.25);
        let mut high = sine(4_000.0, 0.25);
        let original = rms(&low[4800..]);
        let mut fx = VoiceEffects::new(RATE, VoicePreset::Natural, settings).unwrap();
        fx.process_in_place(&mut low);
        fx.clear();
        fx.process_in_place(&mut high);
        let low_db = 20.0 * (rms(&low[4800..]) / original).log10();
        let high_db = 20.0 * (rms(&high[4800..]) / original).log10();
        eprintln!("100 Hz: {low_db:.2} dB; 4 kHz: {high_db:.2} dB");
        assert!(low_db < -2.0 && high_db > 2.0);
    }

    #[test]
    fn compression_attenuates_loud_input_without_boosting_quiet_input() {
        let mut fx = VoiceEffects::new(
            RATE,
            VoicePreset::Natural,
            VoiceEffectSettings {
                compression: Some(Compression {
                    threshold_db: -12.0,
                    ratio: 3.0,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let mut loud = vec![0.8; RATE as usize];
        fx.process_in_place(&mut loud);
        let final_level = loud.last().copied().unwrap();
        eprintln!("steady loud input 0.80 -> {final_level:.3}");
        assert!((0.35..0.40).contains(&final_level));
        fx.clear();
        let mut quiet = vec![0.05; 4096];
        fx.process_in_place(&mut quiet);
        assert!(quiet.iter().all(|x| *x == 0.05));
    }

    #[test]
    fn block_boundaries_do_not_change_output_and_clear_discards_buffered_sound() {
        let make = || {
            VoiceEffects::new(
                RATE,
                VoicePreset::Lower,
                VoiceEffectSettings {
                    tone: Tone {
                        low_db: 2.0,
                        high_db: -2.0,
                    },
                    compression: Some(Compression {
                        threshold_db: -10.0,
                        ratio: 2.0,
                    }),
                },
            )
            .unwrap()
        };
        let mut one = sine(195.0, 0.7);
        let mut chunked = one.clone();
        make().process_in_place(&mut one);
        let mut fx = make();
        for block in chunked.chunks_mut(127) {
            fx.process_in_place(block);
        }
        assert_eq!(one, chunked);
        fx.clear();
        let mut after_stop = [0.0; 4096];
        fx.process_in_place(&mut after_stop);
        assert!(after_stop.iter().all(|x| *x == 0.0));
    }

    #[test]
    fn impulse_delay_is_bounded_in_the_pitch_effect_itself() {
        for preset in [VoicePreset::Brighter, VoicePreset::Lower] {
            let mut fx = VoiceEffects::new(RATE, preset, Default::default()).unwrap();
            let mut impulse = [0.0; 4096];
            impulse[0] = 1.0;
            fx.process_in_place(&mut impulse);
            let first = impulse
                .iter()
                .position(|sample| sample.abs() > 0.001)
                .unwrap();
            let ms = 1000.0 * first as f32 / RATE as f32;
            eprintln!("first impulse response: {ms:.2} ms (effect only)");
            assert!((7.9..=44.1).contains(&ms));
        }
    }
}
