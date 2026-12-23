//! Per-role attenuation for this app's local dialogue, never system or BGM gain.
pub(super) const MIN_PERCENT: u8 = 20;
pub(super) const MAX_PERCENT: u8 = 100;

pub(super) fn neutral_percent() -> u8 {
    MAX_PERCENT
}

pub(super) fn is_neutral(percent: &u8) -> bool {
    *percent == neutral_percent()
}

pub(super) fn clamp_percent(percent: u8) -> u8 {
    percent.clamp(MIN_PERCENT, MAX_PERCENT)
}

#[derive(Clone, Copy)]
pub(super) struct VoiceGain(f32);

impl Default for VoiceGain {
    fn default() -> Self {
        Self::from_percent(neutral_percent())
    }
}

impl VoiceGain {
    pub(super) fn from_percent(percent: u8) -> Self {
        Self(f32::from(clamp_percent(percent)) / 100.0)
    }

    #[cfg(any(test, target_os = "macos"))]
    pub(super) fn value(self) -> f32 {
        self.0
    }

    #[cfg(any(test, target_os = "macos"))]
    pub(super) fn apply(self, sample: f32) -> f32 {
        sample * self.value()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_uses_safe_bounds_and_old_profiles_are_neutral() {
        assert_eq!(VoiceGain::default().apply(0.75), 0.75);
        assert_eq!(VoiceGain::from_percent(0).value(), 0.20);
        assert_eq!(VoiceGain::from_percent(u8::MAX).value(), 1.00);
    }

    #[test]
    fn attenuated_signal_has_no_full_scale_hits_or_changed_time_or_pitch() {
        let fixture = (0..128)
            .map(|i| [0.0, 1.0, 0.0, -1.0][i % 4])
            .collect::<Vec<_>>();
        let gain = VoiceGain::from_percent(50);
        let conditioned = fixture
            .iter()
            .map(|&sample| gain.apply(sample))
            .collect::<Vec<_>>();
        assert_eq!(conditioned.len(), fixture.len());
        assert_eq!(
            fixture.iter().filter(|sample| sample.abs() >= 0.99).count(),
            64
        );
        assert_eq!(
            conditioned
                .iter()
                .filter(|sample| sample.abs() >= 0.99)
                .count(),
            0
        );
        assert!(
            fixture
                .iter()
                .zip(conditioned)
                .all(|(&original, adjusted)| {
                    adjusted == original * 0.5
                        && (original > 0.0) == (adjusted > 0.0)
                        && (original < 0.0) == (adjusted < 0.0)
                })
        );
    }
}
