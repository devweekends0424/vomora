//! Keep legacy Speech and Realtime rates independent without changing selected mode.
pub(super) const DEFAULT: f32 = 1.0;
pub(super) const MIN: f32 = 0.25;
pub(super) const SPEECH_MAX: f32 = 4.0;
pub(super) const REALTIME_MAX: f32 = 1.5;

fn valid(rate: f32, max: f32) -> f32 {
    if rate.is_finite() {
        rate.clamp(MIN, max)
    } else {
        DEFAULT
    }
}

pub(super) fn speech(rate: f32) -> f32 {
    valid(rate, SPEECH_MAX)
}

pub(super) fn realtime(legacy_speech: f32, separate: Option<f32>) -> f32 {
    // Legacy Realtime consumed the same field, clamped to its smaller range.
    // Materialize both values at read/apply before the operator can edit either.
    valid(separate.unwrap_or(legacy_speech), REALTIME_MAX)
}

pub(super) fn normalize(speech_rate: &mut f32, realtime_rate: &mut Option<f32>) {
    let separate = realtime(*speech_rate, *realtime_rate);
    *speech_rate = speech(*speech_rate);
    *realtime_rate = Some(separate);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_speed_preserves_speech_and_old_realtime_clamp() {
        let (mut speech, mut realtime) = (2.75, None);
        normalize(&mut speech, &mut realtime);
        assert_eq!((speech, realtime), (2.75, Some(1.5)));
        let (mut speech, mut realtime) = (0.75, None);
        normalize(&mut speech, &mut realtime);
        assert_eq!((speech, realtime), (0.75, Some(0.75)));
    }

    #[test]
    fn separate_rate_stays_independent_and_rejects_invalid_numbers() {
        let (mut speech, mut separate) = (3.0, Some(0.90));
        normalize(&mut speech, &mut separate);
        speech = 3.7;
        assert_eq!(realtime(speech, separate), 0.90);
        separate = Some(0.5);
        normalize(&mut speech, &mut separate);
        assert_eq!((speech, separate), (3.7, Some(0.5)));
        assert_eq!(realtime(2.0, Some(f32::NAN)), DEFAULT);
    }
}
