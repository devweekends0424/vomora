//! Fresh meter/clock signals per speech worker. A draining callback must not
//! update the next utterance's lip sync or its latency observation.
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering},
};

pub(super) struct SpeechSignals {
    pub(super) amplitude: Arc<AtomicU32>,
    pub(super) vowel: Arc<AtomicU32>,
    pub(super) playback_elapsed_ms: Arc<AtomicU32>,
}

impl SpeechSignals {
    pub(super) fn fresh() -> Self {
        Self {
            amplitude: Arc::new(AtomicU32::new(0.0_f32.to_bits())),
            vowel: Arc::new(AtomicU32::new(5)),
            playback_elapsed_ms: Arc::new(AtomicU32::new(0)),
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct VisibleSpeech {
    pub(super) worker_active: bool,
    pub(super) amplitude: f32,
    pub(super) vowel: u32,
    pub(super) elapsed_ms: u32,
}

impl VisibleSpeech {
    const SILENT: Self = Self {
        worker_active: false,
        amplitude: 0.0,
        vowel: 5,
        elapsed_ms: 0,
    };

    pub(super) fn read(
        worker_pending: bool,
        muted: bool,
        cancel: Option<&AtomicBool>,
        amplitude: &AtomicU32,
        vowel: &AtomicU32,
        elapsed_ms: &AtomicU32,
    ) -> Self {
        let cancelled = || cancel.is_some_and(|flag| flag.load(Ordering::Acquire));
        if !worker_pending || muted || cancelled() {
            return Self::SILENT;
        }
        let snapshot = Self {
            worker_active: true,
            amplitude: f32::from_bits(amplitude.load(Ordering::Relaxed)),
            vowel: vowel.load(Ordering::Relaxed),
            elapsed_ms: elapsed_ms.load(Ordering::Relaxed),
        };
        // The old callback is allowed to finish writing to its own atomics.
        // Consumers must ignore them after Stop, before the worker has exited.
        if cancelled() { Self::SILENT } else { snapshot }
    }

    pub(super) fn playback_active(&self) -> bool {
        self.worker_active && self.elapsed_ms > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::atomic::Ordering::Relaxed, thread};

    #[test]
    fn visible_speech_masks_a_late_callback_but_keeps_worker_telemetry() {
        let old = SpeechSignals::fresh();
        let cancel = AtomicBool::new(false);
        let read = |worker_pending, muted| {
            VisibleSpeech::read(
                worker_pending,
                muted,
                Some(&cancel),
                &old.amplitude,
                &old.vowel,
                &old.playback_elapsed_ms,
            )
        };
        assert!(read(true, false).worker_active); // synthesis is not playback
        assert!(!read(true, false).playback_active());
        old.playback_elapsed_ms.store(120, Relaxed);
        assert!(read(true, false).playback_active());
        assert_eq!(read(true, true), VisibleSpeech::SILENT);
        assert_eq!(read(false, false), VisibleSpeech::SILENT);

        // Emulate a callback which had already passed its own stop check.
        cancel.store(true, Ordering::Release);
        old.amplitude.store(0.9_f32.to_bits(), Relaxed);
        old.vowel.store(1, Relaxed);
        old.playback_elapsed_ms.store(180, Relaxed);
        assert_eq!(read(true, false), VisibleSpeech::SILENT);
        assert_eq!(old.playback_elapsed_ms.load(Relaxed), 180);
        assert_eq!(old.vowel.load(Relaxed), 1);
    }

    #[test]
    fn late_callback_cannot_update_following_utterance() {
        let old = SpeechSignals::fresh();
        let next = SpeechSignals::fresh();
        thread::spawn(move || {
            old.amplitude.store(0.9_f32.to_bits(), Relaxed);
            old.vowel.store(1, Relaxed);
            old.playback_elapsed_ms.store(180, Relaxed);
        })
        .join()
        .unwrap();
        assert_eq!(next.amplitude.load(Relaxed), 0.0_f32.to_bits());
        assert_eq!(next.vowel.load(Relaxed), 5);
        assert_eq!(next.playback_elapsed_ms.load(Relaxed), 0);
    }
}
