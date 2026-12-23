//! Worker-level evidence for an emergency stop, never a claim of acoustic silence.
use std::time::{Duration, Instant};

/// This app's dedicated chord, independent of the draft's keyboard focus.
pub(crate) fn dedicated_chord(
    app_focused: bool, control: bool, option: bool, shift: bool, m_just_pressed: bool,
    extra_key: bool,
) -> bool {
    app_focused && control && option && shift && m_just_pressed && !extra_key
}

const ACK_LIMIT: Duration = Duration::from_secs(3);

pub(crate) enum WorkerOutcome {
    ReportedCancellation,
    Completed,
    Ended,
    Failed,
}

#[derive(Default)]
pub(crate) enum WorkerStop {
    #[default]
    Idle,
    Waiting(Instant),
    Resolved(WorkerOutcome),
}

impl WorkerStop {
    // Repeated clicks must not extend the acknowledgement deadline.
    pub(crate) fn observe_request(&mut self, now: Instant) {
        if !matches!(self, Self::Waiting(_)) {
            *self = Self::Waiting(now);
        }
    }

    pub(crate) fn observe_result(&mut self, outcome: WorkerOutcome) {
        if matches!(self, Self::Waiting(_)) {
            *self = Self::Resolved(outcome);
        }
    }

    pub(crate) fn localized_label(&self, now: Instant, language: super::UiLanguage) -> Option<&'static str> {
        let tr = |ja, en| language.text(ja, en);
        Some(match self {
            Self::Idle => return None,
            Self::Waiting(start) if now.saturating_duration_since(*start) >= ACK_LIMIT =>
                tr("停止未確認（応答待ち）", "Stop unconfirmed (awaiting response)"),
            Self::Waiting(_) => tr("停止要求中", "Stop requested"),
            Self::Resolved(WorkerOutcome::ReportedCancellation) => tr("取消応答あり", "Cancellation acknowledged"),
            Self::Resolved(WorkerOutcome::Completed) => tr("処理完了（取消応答なし）", "Completed (no cancellation acknowledgement)"),
            Self::Resolved(WorkerOutcome::Ended) => tr("処理終了応答あり", "End acknowledged"),
            Self::Resolved(WorkerOutcome::Failed) => tr("停止未確認（失敗または応答なし）", "Stop unconfirmed (failure or no response)"),
        })
    }

    pub(crate) fn label(&self, now: Instant) -> Option<&'static str> {
        self.localized_label(now, super::UiLanguage::Japanese)
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exact_focused_stop_chord_ignores_draft_focus() {
        // Check every combination of the six independent inputs.
        for bits in 0_u8..64 {
            let has = |bit: u32| bits & (1_u8 << bit) != 0;
            assert_eq!(dedicated_chord(has(0), has(1), has(2), has(3), has(4), has(5)), bits == 31);
        }
    }

    #[test]
    fn idle_and_unrelated_results_remain_idle() {
        let mut lane = WorkerStop::default();
        lane.observe_result(WorkerOutcome::Ended);
        assert_eq!(lane.label(Instant::now()), None);
    }

    #[test]
    fn only_the_current_waiting_lane_accepts_result() {
        let now = Instant::now();
        let mut tts = WorkerStop::default();
        let mut bgm = WorkerStop::default();
        tts.observe_request(now);
        bgm.observe_request(now);
        tts.observe_result(WorkerOutcome::Ended);
        assert_eq!(tts.label(now), Some("処理終了応答あり"));
        assert_eq!(bgm.label(now), Some("停止要求中"));
        bgm.observe_result(WorkerOutcome::Failed);
        assert_eq!(bgm.label(now), Some("停止未確認（失敗または応答なし）"));
    }

    #[test]
    fn repeated_request_cannot_mask_timeout() {
        let now = Instant::now();
        let mut lane = WorkerStop::default();
        lane.observe_request(now);
        lane.observe_request(now + Duration::from_secs(2));
        assert_eq!(lane.label(now + ACK_LIMIT), Some("停止未確認（応答待ち）"));
        lane.observe_result(WorkerOutcome::Ended);
        assert_eq!(lane.label(now + ACK_LIMIT), Some("処理終了応答あり"));
    }

    #[test]
    fn normal_completion_after_stop_request_is_not_cancellation() {
        let now = Instant::now();
        let mut lane = WorkerStop::default();
        lane.observe_request(now);
        lane.observe_result(WorkerOutcome::Completed);
        assert_eq!(lane.label(now), Some("処理完了（取消応答なし）"));
        lane.observe_request(now);
        lane.observe_result(WorkerOutcome::ReportedCancellation);
        assert_eq!(lane.label(now), Some("取消応答あり"));
    }

    #[test]
    fn new_request_does_not_reuse_previous_acknowledgement() {
        let now = Instant::now();
        let mut lane = WorkerStop::default();
        lane.observe_request(now);
        lane.observe_result(WorkerOutcome::Ended);
        lane.observe_request(now + Duration::from_secs(1));
        assert_eq!(lane.label(now + Duration::from_secs(1)), Some("停止要求中"));
    }
}
