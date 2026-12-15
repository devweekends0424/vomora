//! Worker-level evidence for an emergency stop, never a claim of acoustic silence.
use std::time::{Duration, Instant};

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

    pub(crate) fn label(&self, now: Instant) -> Option<&'static str> {
        match self {
            Self::Idle => None,
            Self::Waiting(start) if now.saturating_duration_since(*start) >= ACK_LIMIT => {
                Some("停止未確認（応答待ち）")
            }
            Self::Waiting(_) => Some("停止要求中"),
            Self::Resolved(WorkerOutcome::ReportedCancellation) => Some("取消応答あり"),
            Self::Resolved(WorkerOutcome::Completed) => Some("処理完了（取消応答なし）"),
            Self::Resolved(WorkerOutcome::Ended) => Some("処理終了応答あり"),
            Self::Resolved(WorkerOutcome::Failed) => Some("停止未確認（失敗または応答なし）"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
