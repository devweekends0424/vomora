//! Anonymous monotonic boundaries for buffered speech; never an acoustic measurement.
use serde::Serialize;
use std::{sync::Mutex, time::Instant};

#[derive(Default)]
struct Marks {
    first_buffer: Option<Instant>,
    prepared: Option<Instant>,
    first_callback: Option<Instant>,
    sealed: bool,
}

pub(crate) struct Stages {
    requested: Instant,
    marks: Mutex<Marks>,
}

impl Stages {
    pub(crate) fn new(requested: Instant) -> Self {
        Self {
            requested,
            marks: Mutex::new(Marks::default()),
        }
    }

    pub(crate) fn buffer_available(&self, now: Instant) {
        if let Ok(mut marks) = self.marks.try_lock()
            && !marks.sealed
            && now >= self.requested
        {
            marks.first_buffer.get_or_insert(now);
        }
    }

    pub(crate) fn ready_for_output(&self, now: Instant) {
        if let Ok(mut marks) = self.marks.try_lock()
            && !marks.sealed
            && marks.first_buffer.is_some_and(|stamp| now >= stamp)
        {
            marks.prepared.get_or_insert(now);
        }
    }

    pub(crate) fn output_callback(&self, now: Instant) {
        // The render callback never blocks. During terminal arbitration it
        // may miss a mark, which remains unknown rather than sampled later.
        if let Ok(mut marks) = self.marks.try_lock()
            && !marks.sealed
            && marks.prepared.is_some_and(|stamp| now >= stamp)
        {
            marks.first_callback.get_or_insert(now);
        }
    }

    pub(crate) fn finish(&self, ended_at: Instant, muted: bool) -> Option<Sample> {
        let mut marks = self.marks.lock().ok()?;
        if marks.sealed {
            return None;
        }
        marks.sealed = true;
        if muted {
            return Some(Sample {
                request_to_pcm_buffer_ms: None,
                pcm_postprocessing_ms: None,
                ready_to_first_app_callback_ms: None,
                output_evidence: OutputEvidence::Muted,
            });
        }
        let ms = |from: Option<Instant>, to: Option<Instant>| {
            let to = to.filter(|t| *t <= ended_at)?;
            Some(to.checked_duration_since(from?)?.as_millis())
        };
        let callback_ms = ms(marks.prepared, marks.first_callback);
        Some(Sample {
            request_to_pcm_buffer_ms: ms(Some(self.requested), marks.first_buffer),
            pcm_postprocessing_ms: ms(marks.first_buffer, marks.prepared),
            ready_to_first_app_callback_ms: callback_ms,
            output_evidence: if callback_ms.is_some() {
                OutputEvidence::AppCallbackOnly
            } else {
                OutputEvidence::Unobserved
            },
        })
    }

    pub(crate) fn stop_observation(
        &self,
        stop: Option<Instant>,
        app_ack: Instant,
    ) -> Option<AppStopObservation> {
        let stop = stop?;
        Some(AppStopObservation {
            request_to_stop_ms: stop
                .checked_duration_since(self.requested)
                .map(|d| d.as_millis()),
            stop_to_app_ack_ms: app_ack.checked_duration_since(stop).map(|d| d.as_millis()),
            stop_to_acoustic_tail_end_ms: None,
            acoustic_evidence: "not_measured",
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum OutputEvidence {
    Muted,
    Unobserved,
    AppCallbackOnly,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct Sample {
    request_to_pcm_buffer_ms: Option<u128>,
    pcm_postprocessing_ms: Option<u128>,
    ready_to_first_app_callback_ms: Option<u128>,
    output_evidence: OutputEvidence,
}

#[derive(Serialize)]
pub(crate) struct AppStopObservation {
    request_to_stop_ms: Option<u128>,
    stop_to_app_ack_ms: Option<u128>,
    stop_to_acoustic_tail_end_ms: Option<u128>,
    acoustic_evidence: &'static str,
}

#[derive(Default)]
pub(super) struct Handoff(Option<Instant>);

impl Handoff {
    pub(super) fn prior_worker_completed(&mut self, at: Instant) {
        self.0.get_or_insert(at);
    }
    pub(super) fn next_worker_requested(&mut self, at: Instant) -> Option<u128> {
        Some(at.checked_duration_since(self.0.take()?)?.as_millis())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn fixture(synthesis_ms: u64, processing_ms: u64, wait_ms: u64) -> Sample {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let stages = Stages::new(t);
        let pcm = [0_i16, 80, 60];
        assert_eq!(pcm.len(), 3);
        stages.buffer_available(at(synthesis_ms));
        // Pure arithmetic dummy postprocessing on our fixture samples.
        assert_eq!(pcm.map(|value| value / 2), [0, 40, 30]);
        stages.ready_for_output(at(synthesis_ms + processing_ms));
        stages.output_callback(at(synthesis_ms + processing_ms + wait_ms));
        stages
            .finish(at(synthesis_ms + processing_ms + wait_ms), false)
            .unwrap()
    }

    #[test]
    fn v0641_synthesis_plus_fifty_is_not_output_wait() {
        let sample = fixture(70, 14, 8);
        let delayed = fixture(120, 14, 8);
        assert_eq!(sample.request_to_pcm_buffer_ms, Some(70));
        assert_eq!(
            delayed,
            Sample {
                request_to_pcm_buffer_ms: Some(120),
                ..sample
            }
        );
    }

    #[test]
    fn v0642_buffer_queue_plus_hundred_only_changes_ready_to_callback() {
        let sample = fixture(70, 14, 8);
        let delayed = fixture(70, 14, 108);
        assert_eq!(sample.ready_to_first_app_callback_ms, Some(8));
        assert_eq!(
            delayed,
            Sample {
                ready_to_first_app_callback_ms: Some(108),
                ..sample
            }
        );
    }

    #[test]
    fn v0643_processor_delay_is_separate_from_synthesis_and_output() {
        let sample = fixture(70, 14, 8);
        let delayed = fixture(70, 34, 8);
        assert_eq!(sample.pcm_postprocessing_ms, Some(14));
        assert_eq!(
            delayed,
            Sample {
                pcm_postprocessing_ms: Some(34),
                ..sample
            }
        );
    }

    #[test]
    fn v0644_three_roles_only_have_two_handoffs_not_generation_time() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut handoff = Handoff::default();
        let request_gaps = [(1, 10, 90), (2, 110, 260), (3, 290, 400)].map(|(_, start, end)| {
            let wait = handoff.next_worker_requested(at(start));
            assert!(handoff.next_worker_requested(at(start)).is_none());
            handoff.prior_worker_completed(at(end));
            handoff.prior_worker_completed(at(end + 1));
            wait
        });
        assert_eq!(request_gaps, [None, Some(20), Some(30)]);
    }
}

#[cfg(test)]
mod observation_boundaries {
    use super::*;
    use std::time::Duration;

    #[test]
    fn v0646_stop_ack_does_not_substitute_for_acoustic_tail() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let milestones = Stages::new(t);
        let receipt =
            serde_json::to_value(milestones.stop_observation(Some(at(50)), at(72))).unwrap();
        assert_eq!(receipt["request_to_stop_ms"], 50);
        assert_eq!(receipt["stop_to_app_ack_ms"], 22);
        assert!(receipt["stop_to_acoustic_tail_end_ms"].is_null());
        assert_eq!(receipt["acoustic_evidence"], "not_measured");
        assert!(milestones.stop_observation(None, at(72)).is_none());
        assert!(
            milestones
                .stop_observation(Some(at(72)), at(50))
                .unwrap()
                .stop_to_app_ack_ms
                .is_none()
        );
    }

    #[test]
    fn v0647_early_reordered_and_late_callbacks_cannot_rewrite_terminal_receipt() {
        let origin = Instant::now();
        let at = |ms| origin + Duration::from_millis(ms);
        let stages = Stages::new(origin);
        stages.output_callback(at(5)); // No prepared sample yet.
        stages.ready_for_output(at(4)); // No PCM yet.
        stages.buffer_available(at(10));
        stages.ready_for_output(at(20));
        stages.output_callback(at(19)); // Earlier than ready.
        stages.output_callback(at(25));
        stages.output_callback(at(24)); // Reordered later notification, cannot replace.
        let sealed = stages.finish(at(33), false).unwrap();
        stages.output_callback(at(36));
        assert!(stages.finish(at(40), false).is_none());
        assert_eq!(sealed.ready_to_first_app_callback_ms, Some(5));

        let no_callback = Stages::new(origin);
        no_callback.buffer_available(at(10));
        no_callback.ready_for_output(at(20));
        let ended = no_callback.finish(at(22), false).unwrap();
        no_callback.output_callback(at(23));
        assert!(ended.ready_to_first_app_callback_ms.is_none());
        assert!(no_callback.marks.lock().unwrap().first_callback.is_none());
    }

    #[test]
    fn v0650_one_terminal_receipt_for_three_out_of_order_notifications() {
        let start = Instant::now();
        let stamp = |ms| start + Duration::from_millis(ms);
        let turn = Stages::new(start);
        turn.buffer_available(stamp(10));
        turn.ready_for_output(stamp(15));
        turn.output_callback(stamp(18));
        let receipts: Vec<_> = [(40, false), (25, true), (60, true)]
            .into_iter()
            .filter_map(|(ms, muted)| turn.finish(stamp(ms), muted))
            .collect();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].ready_to_first_app_callback_ms, Some(3));
        assert!(matches!(receipts[0].output_evidence, OutputEvidence::AppCallbackOnly));
        assert!(Stages::new(start).finish(stamp(25), true).is_some()); // Different turn.
    }

    #[test]
    fn v0648_all_muted_samples_have_no_audio_latency_successes_or_false_zero() {
        let t = Instant::now();
        let muted_samples = [0, 1, 2].map(|ms| {
            let stages = Stages::new(t);
            let stamp = t + Duration::from_millis(ms);
            stages.buffer_available(stamp);
            stages.ready_for_output(stamp);
            stages.output_callback(stamp); // Even a queued old observation is masked.
            stages.finish(stamp, true).unwrap()
        });
        let measurements: Vec<u128> = muted_samples
            .iter()
            .filter_map(|sample| sample.ready_to_first_app_callback_ms)
            .collect();
        assert!(measurements.is_empty());
        for sample in muted_samples {
            let json = serde_json::to_value(sample).unwrap();
            assert_eq!(json["output_evidence"], "muted");
            assert!(json["ready_to_first_app_callback_ms"].is_null());
        }
    }
}
