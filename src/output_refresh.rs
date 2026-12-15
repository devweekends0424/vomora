//! Rate limit for passive enumeration of a specifically selected output.
use std::time::{Duration, Instant};

const REFRESH_INTERVAL: Duration = Duration::from_secs(8);

#[derive(Default)]
pub(crate) struct OutputRefresh {
    last_started: Option<Instant>,
}

impl OutputRefresh {
    pub(crate) fn mark_started(&mut self, now: Instant) {
        self.last_started = Some(now);
    }

    pub(crate) fn invalidate(&mut self) {
        self.last_started = None;
    }

    pub(crate) fn should_start(
        &mut self,
        now: Instant,
        has_explicit_output: bool,
        idle_and_visible: bool,
        enumeration_pending: bool,
    ) -> bool {
        if !has_explicit_output || !idle_and_visible || enumeration_pending {
            return false;
        }
        if self
            .last_started
            .is_some_and(|last| now.saturating_duration_since(last) < REFRESH_INTERVAL)
        {
            return false;
        }
        self.mark_started(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_refresh_default_hidden_busy_or_in_flight() {
        let mut timer = OutputRefresh::default();
        let now = Instant::now();
        assert!(!timer.should_start(now, false, true, false));
        assert!(!timer.should_start(now, true, false, false));
        assert!(!timer.should_start(now, true, true, true));
        assert!(timer.should_start(now, true, true, false));
    }

    #[test]
    fn waits_between_refreshes_even_if_last_run_fails() {
        let mut timer = OutputRefresh::default();
        let now = Instant::now();
        assert!(timer.should_start(now, true, true, false));
        assert!(!timer.should_start(now + Duration::from_secs(7), true, true, false));
        assert!(!timer.should_start(now + REFRESH_INTERVAL, true, true, true));
        assert!(timer.should_start(now + REFRESH_INTERVAL, true, true, false));
    }

    #[test]
    fn manual_refresh_shares_the_interval_and_resume_invalidates_it() {
        let mut timer = OutputRefresh::default();
        let now = Instant::now();
        timer.mark_started(now);
        assert!(!timer.should_start(now, true, true, false));
        timer.invalidate();
        assert!(timer.should_start(now, true, true, false));
    }
}
