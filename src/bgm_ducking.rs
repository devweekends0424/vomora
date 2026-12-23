//! Only the opt-in native BGM worker applies this policy. No system mixer.
#[cfg(target_os = "macos")]
pub(super) mod native;

#[cfg(any(target_os = "macos", test))]
use std::time::Duration;

#[cfg(any(target_os = "macos", test))]
const SPEECH_MULTIPLIER: f32 = 0.35;
#[cfg(any(target_os = "macos", test))]
const ATTACK: Duration = Duration::from_millis(100);
#[cfg(any(target_os = "macos", test))]
const RELEASE: Duration = Duration::from_millis(220);
#[cfg(any(target_os = "macos", test))]
const INTERLINE_HOLD: Duration = Duration::from_millis(320);

#[cfg(any(target_os = "macos", test))]
struct Ramp {
    from: f32,
    target: f32,
    started: Duration,
    duration: Duration,
}

#[cfg(any(target_os = "macos", test))]
pub(super) struct Ducking {
    base: f32,
    last_speech_at: Option<Duration>,
    ducked: bool,
    stopped: bool,
    ramp: Ramp,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, PartialEq)]
pub(super) enum Change {
    Hold,
    Fade { level: f32, seconds: f64 },
    Stop,
}

#[cfg(any(target_os = "macos", test))]
impl Ducking {
    pub(super) fn start(base: f32, speaking: bool) -> (Self, f32) {
        let base = if base.is_finite() { base.clamp(0.0, 1.0) } else { 0.0 };
        let initial = if speaking { base * SPEECH_MULTIPLIER } else { base };
        (
            Self {
                base,
                last_speech_at: speaking.then_some(Duration::ZERO),
                ducked: speaking,
                stopped: false,
                ramp: Ramp { from: initial, target: initial, started: Duration::ZERO, duration: Duration::ZERO },
            },
            initial,
        )
    }

    /// Commanded level, not a sensor reading of a speaker or the system mixer.
    pub(super) fn nominal_gain(&self, now: Duration) -> f32 {
        if self.stopped { return 0.0; }
        let ramp = &self.ramp;
        let elapsed = now.saturating_sub(ramp.started);
        if elapsed >= ramp.duration { return ramp.target; }
        let ratio = (elapsed.as_secs_f32() / ramp.duration.as_secs_f32()).clamp(0.0, 1.0);
        ramp.from + (ramp.target - ramp.from) * ratio
    }

    pub(super) fn update(&mut self, speaking: bool, stop: bool, now: Duration) -> Change {
        if self.stopped { return Change::Hold; }
        if stop {
            self.stopped = true;
            return Change::Stop;
        }
        if speaking {
            self.last_speech_at = Some(now);
        }
        let ducked = speaking || self.last_speech_at.is_some_and(|last| now.saturating_sub(last) < INTERLINE_HOLD);
        if ducked == self.ducked { return Change::Hold; }
        self.ducked = ducked;
        let duration = if ducked { ATTACK } else { RELEASE };
        let level = if ducked { self.base * SPEECH_MULTIPLIER } else { self.base };
        self.ramp = Ramp { from: self.nominal_gain(now), target: level, started: now, duration };
        Change::Fade { level, seconds: duration.as_secs_f64() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ms(ms: u64) -> Duration { Duration::from_millis(ms) }

    #[test]
    fn reconcile_v0108_recovery_gain_ramp_is_continuous_on_fixed_signal() {
        let (mut duck,initial)=Ducking::start(0.8,true);
        assert_eq!(duck.update(false,false,ms(320)),Change::Fade{level:0.8,seconds:0.22});
        let mut last=initial*0.5;
        for t in 320..=540 {
            let sample=duck.nominal_gain(ms(t))*0.5;
            assert!(sample>=last-0.000001);
            assert!((sample-last).abs()<=0.002);
            last=sample;
        }
        assert!((last-0.4).abs()<0.000001);
    }

    #[test]
    fn reconcile_v0109_three_turns_release_only_after_final_hold() {
        let (mut duck,_)=Ducking::start(0.8,true);
        for t in [0,200,400] {
            assert_eq!(duck.update(true,false,ms(t)),Change::Hold);
            assert_eq!(duck.update(false,false,ms(t+199)),Change::Hold);
            assert!((duck.nominal_gain(ms(t+199))-0.28).abs()<0.00001);
        }
        assert_eq!(duck.update(false,false,ms(719)),Change::Hold);
        assert_eq!(duck.update(false,false,ms(720)),Change::Fade{level:0.8,seconds:0.22});
        assert_eq!(duck.nominal_gain(ms(940)),0.8);
    }

    #[test]
    fn bgm_ducking_holds_across_interline_gaps_and_recovers_smoothly() {
        let (mut duck, initial) = Ducking::start(0.8, false);
        assert_eq!(initial, 0.8);
        assert_eq!(duck.update(false, false, ms(60)), Change::Hold);
        assert_eq!(duck.update(true, false, ms(100)), Change::Fade { level: 0.8 * 0.35, seconds: 0.1 });
        assert_eq!(duck.nominal_gain(ms(100)), 0.8);
        assert!((duck.nominal_gain(ms(150)) - 0.54).abs() < 0.0001);
        assert_eq!(duck.update(true, false, ms(300)), Change::Hold);
        assert_eq!(duck.update(false, false, ms(560)), Change::Hold);
        assert_eq!(duck.update(true, false, ms(580)), Change::Hold);
        assert_eq!(duck.update(false, false, ms(899)), Change::Hold);
        assert_eq!(duck.update(false, false, ms(900)), Change::Fade { level: 0.8, seconds: 0.22 });
        assert!((duck.nominal_gain(ms(900)) - 0.28).abs() < 0.0001);
        assert!((duck.nominal_gain(ms(1010)) - 0.54).abs() < 0.0001);
        assert!((duck.nominal_gain(ms(1120)) - 0.8).abs() < 0.0001);
        assert_eq!(duck.update(false, false, ms(1500)), Change::Hold);
    }

    #[test]
    fn bgm_ducking_retargets_from_the_current_gain_if_speech_resumes_during_release() {
        let (mut duck, _) = Ducking::start(0.8, true);
        assert!(matches!(duck.update(false, false, ms(320)), Change::Fade { .. }));
        let before = duck.nominal_gain(ms(420));
        assert!(matches!(duck.update(true, false, ms(420)), Change::Fade { .. }));
        assert_eq!(duck.nominal_gain(ms(420)), before);
        assert!(duck.nominal_gain(ms(470)) < before);
        assert_eq!(duck.update(true, true, ms(480)), Change::Stop);
        assert_eq!(duck.nominal_gain(ms(500)), 0.0);
        assert_eq!(duck.update(true, false, ms(600)), Change::Hold);
    }

    #[test]
    fn bgm_emergency_stop_interrupts_an_in_progress_release_and_does_not_resume() {
        let (mut duck, _) = Ducking::start(0.8, true);
        assert_eq!(duck.update(false, false, ms(320)), Change::Fade { level: 0.8, seconds: 0.22 });
        assert!(duck.nominal_gain(ms(340)) > 0.28);
        assert_eq!(duck.update(false, true, ms(340)), Change::Stop);
        assert_eq!(duck.nominal_gain(ms(340)), 0.0);
        assert_eq!(duck.update(false, false, ms(341)), Change::Hold);
        assert_eq!(duck.nominal_gain(ms(800)), 0.0);
        assert_eq!(duck.update(true, false, ms(800)), Change::Hold);
    }

    #[test]
    fn zero_manual_bgm_volume_is_never_raised() {
        let (mut duck, _) = Ducking::start(0.0, false);
        assert_eq!(duck.update(true, false, ms(10)), Change::Fade { level: 0.0, seconds: 0.1 });
        assert_eq!(duck.update(false, false, ms(330)), Change::Fade { level: 0.0, seconds: 0.22 });
        assert_eq!(duck.nominal_gain(ms(500)), 0.0);
    }
}
