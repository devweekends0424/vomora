//! Sender-side freshness projection; success never implies OBS displayed the frame.
use std::{collections::VecDeque, time::Duration};

pub(super) const STALE_AFTER: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Freshness {
    Disconnected,
    AwaitingFrame,
    Fresh,
    Stale,
}

pub(super) fn freshness(
    connected: bool,
    contact_age: Duration,
    current_frame_age: Option<Duration>,
) -> Freshness {
    if !connected {
        return Freshness::Disconnected;
    }
    match current_frame_age {
        Some(age) if age < STALE_AFTER => Freshness::Fresh,
        Some(_) => Freshness::Stale,
        None if contact_age >= STALE_AFTER => Freshness::Stale,
        None => Freshness::AwaitingFrame,
    }
}

/// A stale completion can arrive after disconnect/reconnect. Its tick is
/// useful for diagnostics but must not be credited to the new connection.
pub(super) fn current_frame_age(
    now: u64,
    connected_at: Option<u64>,
    connection_epoch: u64,
    frame_tick: u64,
    frame_epoch: u64,
) -> Option<Duration> {
    let connected_at = connected_at?;
    (frame_tick != 0
        && frame_epoch == connection_epoch
        && connected_at <= frame_tick
        && frame_tick <= now)
        .then(|| Duration::from_millis(now - frame_tick))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_accepts_only_a_current_epoch_completion_after_contact() {
        let contact = Some(80);
        assert_eq!(current_frame_age(100, contact, 2, 90, 1), None);
        assert_eq!(current_frame_age(100, contact, 2, 79, 2), None);
        assert_eq!(current_frame_age(100, contact, 2, 101, 2), None);
        assert_eq!(current_frame_age(100, None, 2, 90, 2), None);
        assert_eq!(current_frame_age(100, contact, 2, 0, 2), None);
        assert_eq!(
            current_frame_age(100, contact, 2, 90, 2),
            Some(Duration::from_millis(10))
        );
        assert_eq!(
            current_frame_age(100, contact, 2, 80, 2),
            Some(Duration::from_millis(20))
        );
    }

    #[test]
    fn new_connection_does_not_credit_an_old_frame() {
        let recent = Duration::from_millis(20);
        assert_eq!(
            freshness(false, recent, Some(recent)),
            Freshness::Disconnected
        );
        assert_eq!(freshness(true, recent, None), Freshness::AwaitingFrame);
        assert_eq!(freshness(true, recent, Some(recent)), Freshness::Fresh);
        assert_eq!(freshness(true, STALE_AFTER, None), Freshness::Stale);
        assert_eq!(
            freshness(true, STALE_AFTER, Some(STALE_AFTER)),
            Freshness::Stale
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PublishAction {
    Continue,
    Drain { resume: bool },
    Stop,
    Restart,
}

/// Once the renderer sees a stop, retain it until the callback retires.
/// Re-enabling during a drain queues a fresh server, never reuses the
/// connection that was being stopped or takes down a live GPU resource.
pub(super) fn publish_action(enabled: bool, in_flight: bool, draining: &mut bool) -> PublishAction {
    if !enabled || *draining {
        if in_flight {
            *draining = true;
            return PublishAction::Drain { resume: enabled };
        }
        *draining = false;
        if enabled {
            PublishAction::Restart
        } else {
            PublishAction::Stop
        }
    } else {
        PublishAction::Continue
    }
}

#[cfg(test)]
mod drain_tests {
    use super::{PublishAction::*, publish_action};

    #[test]
    fn slow_gpu_completion_is_not_force_dropped_and_stop_resumes_idle() {
        let mut draining = false;
        for _ in 0..20 {
            assert_eq!(
                publish_action(false, true, &mut draining),
                Drain { resume: false }
            );
        }
        assert_eq!(publish_action(false, false, &mut draining), Stop);
        assert_eq!(publish_action(true, false, &mut draining), Continue);
    }

    #[test]
    fn resume_waits_then_requests_a_fresh_connection_exactly_once() {
        let mut draining = false;
        assert_eq!(publish_action(true, true, &mut draining), Continue);
        assert_eq!(
            publish_action(false, true, &mut draining),
            Drain { resume: false }
        );
        assert_eq!(
            publish_action(true, true, &mut draining),
            Drain { resume: true }
        );
        assert_eq!(publish_action(true, false, &mut draining), Restart);
        assert_eq!(publish_action(true, false, &mut draining), Continue);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FrameTicket { generation: u64, receiver_epoch: u64 }

#[derive(Default)]
pub(super) struct PublicationFence {
    enabled: bool,
    generation: u64,
    pub(super) framing_revision: u64,
    receiver_epoch: u64,
    contact_tick: Option<u64>,
    pub(super) first_gpu_ms: Option<u64>,
    pub(super) last_gpu_tick: Option<u64>,
    pub(super) current_gpu_successes: u64,
    pub(super) diagnostics: Diagnostics,
}

impl PublicationFence {
    pub(super) fn set_enabled(&mut self, enabled: bool, now: u64) -> u64 {
        if enabled != self.enabled {
            self.enabled = enabled;
            self.generation = self.generation.wrapping_add(1);
            self.disconnect(now);
            if !enabled {
                self.diagnostics.request_stop(now);
            }
        }
        self.generation
    }

    fn disconnect(&mut self, now: u64) {
        if self.contact_tick.take().is_some() {
            self.diagnostics.transition(now, false);
        }
        self.diagnostics.frame = FrameStages::default();
        self.diagnostics.sender_rate = crate::output_rate::SecondRate::default();
        self.first_gpu_ms = None;
        self.last_gpu_tick = None;
        self.current_gpu_successes = 0;
    }

    pub(super) fn matches_intent(&self, generation: u64, enabled: bool) -> bool {
        self.generation == generation && self.enabled == enabled
    }

    pub(super) fn observe_receiver(&mut self, generation: u64, connected: bool, now: u64) -> Option<FrameTicket> {
        if !self.matches_intent(generation,true) { return None; }
        if !connected {
            self.disconnect(now);
            return None;
        }
        if self.contact_tick.is_none() {
            self.receiver_epoch = self.receiver_epoch.wrapping_add(1);
            self.contact_tick = Some(now);
            self.diagnostics.transition(now, true);
        }
        Some(FrameTicket {generation,receiver_epoch:self.receiver_epoch})
    }

    pub(super) fn contact(&self) -> Option<(u64,u64)> {
        self.contact_tick.map(|tick| (tick,self.receiver_epoch))
    }

    pub(super) fn may_publish(&self, ticket: FrameTicket) -> bool {
        self.matches_intent(ticket.generation,true) && self.receiver_epoch == ticket.receiver_epoch
            && self.contact_tick.is_some()
    }

    pub(super) fn completed(&mut self, ticket: FrameTicket, success: bool, now: u64) -> bool {
        if !success || !self.may_publish(ticket) { return false; }
        let Some(delay) = self.contact_tick.and_then(|tick| now.checked_sub(tick)) else { return false; };
        self.first_gpu_ms.get_or_insert(delay);
        self.last_gpu_tick = Some(now);
        self.current_gpu_successes = self.current_gpu_successes.saturating_add(1);
        true
    }
}

const HISTORY_LIMIT: usize = 16;
const SKIP_INTERVAL_MS: u64 = 1_000;
const STOP_TIMEOUT_MS: u64 = 3_000;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Submission {
    #[default]
    NotAttempted,
    Unavailable,
    NativeReturned,
}

#[derive(Default)]
pub(super) struct FrameStages {
    pub(super) render_target_ready: bool,
    pub(super) submission: Submission,
    pub(super) enqueue: Option<Duration>,
    pub(super) gpu: Option<(bool, Duration)>,
}

impl FrameStages {
    pub(super) fn submit(&mut self, result: Submission, enqueue: Option<Duration>) {
        self.submission = result;
        self.enqueue = enqueue;
    }

    pub(super) fn complete_gpu(&mut self, success: bool, since_enqueue: Duration) {
        self.gpu = Some((success, since_enqueue));
    }
}

#[derive(Default)]
pub(super) struct Diagnostics {
    pub(super) sender_rate: crate::output_rate::SecondRate,
    pub(super) receiver_events: VecDeque<(u64, bool)>,
    pub(super) frame: FrameStages,
    pub(super) skips: VecDeque<SkipWindow>,
    pub(super) stop: Option<(u64, bool)>,
    pub(super) stop_completions: u64,
    pub(super) stop_timeouts: u64,
    pub(super) last_stop_ms: Option<u64>,
}

pub(super) struct SkipWindow {
    bucket: u64,
    pub(super) frames: u64,
    pub(super) reason: &'static str,
}

impl SkipWindow {
    pub(super) fn recent(&self, now: u64) -> bool {
        (now / SKIP_INTERVAL_MS).saturating_sub(self.bucket) <= 1
    }
}

fn push_bounded<T>(entries: &mut VecDeque<T>, value: T) {
    if entries.len() == HISTORY_LIMIT {
        entries.pop_front();
    }
    entries.push_back(value);
}

impl Diagnostics {
    fn transition(&mut self, now: u64, connected: bool) {
        push_bounded(&mut self.receiver_events, (now, connected));
    }

    pub(super) fn skip(&mut self, now: u64, reason: &'static str) {
        let bucket = now / SKIP_INTERVAL_MS;
        if let Some(window) = self.skips.back_mut().filter(|w| w.bucket == bucket) {
            window.frames = window.frames.saturating_add(1);
        } else {
            push_bounded(&mut self.skips, SkipWindow { bucket, frames: 1, reason });
        }
    }

    fn request_stop(&mut self, now: u64) {
        self.stop.get_or_insert((now, false));
    }

    pub(super) fn observe_stop(&mut self, now: u64) {
        if let Some((start, timed_out)) = self.stop.as_mut() {
            if !*timed_out && now.saturating_sub(*start) >= STOP_TIMEOUT_MS {
                *timed_out = true;
                self.stop_timeouts = self.stop_timeouts.saturating_add(1);
            }
        }
    }

    pub(super) fn finish_stop(&mut self, now: u64) {
        self.observe_stop(now);
        if let Some((start, _)) = self.stop.take() {
            self.last_stop_ms = Some(now.saturating_sub(start));
            self.stop_completions = self.stop_completions.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn v0505_keeps_one_event_per_transition_and_no_receiver_identity() {
        let mut fence = PublicationFence::default();
        let generation = fence.set_enabled(true, 0);
        for n in 0..100 {
            fence.observe_receiver(generation, n < 50, n);
        }
        assert_eq!(fence.diagnostics.receiver_events, [(0, true), (50, false)]);
        for n in 100..200 {
            fence.observe_receiver(generation, n % 2 == 0, n);
        }
        assert_eq!(fence.diagnostics.receiver_events.len(), HISTORY_LIMIT);
        assert_eq!(fence.diagnostics.receiver_events.back(), Some(&(199, false)));
    }

    #[test]
    fn v0506_artificial_enqueue_delay_does_not_change_gpu_metric() {
        let mut frame = FrameStages::default();
        frame.submit(Submission::NativeReturned, Some(Duration::from_millis(30)));
        frame.complete_gpu(true, Duration::from_millis(5));
        assert_eq!(frame.enqueue, Some(Duration::from_millis(30)));
        assert_eq!(frame.gpu, Some((true, Duration::from_millis(5))));
    }

    #[test]
    fn v0507_ready_target_and_healthy_gpu_do_not_prove_sender_submission() {
        let mut frame = FrameStages { render_target_ready: true, ..FrameStages::default() };
        frame.complete_gpu(true, Duration::from_millis(5));
        frame.submit(Submission::Unavailable, None);
        assert!(frame.render_target_ready);
        assert_eq!(frame.gpu, Some((true, Duration::from_millis(5))));
        assert_eq!(frame.submission, Submission::Unavailable);
    }

    #[test]
    fn v0508_sixty_skips_per_second_share_one_bounded_interval_entry() {
        let mut diagnostics = Diagnostics::default();
        for frame in 0..6_000 {
            diagnostics.skip(frame * 1000 / 60, if frame % 2 == 0 { "busy" } else { "missing" });
        }
        assert_eq!(diagnostics.skips.len(), HISTORY_LIMIT);
        assert_eq!(diagnostics.skips.front().unwrap().bucket, 84);
        assert!(diagnostics.skips.iter().all(|window| window.frames == 60));
    }

    #[test]
    fn v0509_stop_times_out_once_without_preventing_late_safe_completion() {
        let mut fence = PublicationFence::default();
        fence.set_enabled(true, 1);
        fence.set_enabled(false, 100);
        fence.diagnostics.finish_stop(130);
        assert_eq!(fence.diagnostics.last_stop_ms, Some(30));
        fence.set_enabled(true, 150);
        fence.set_enabled(false, 200);
        fence.set_enabled(true, 201);
        fence.set_enabled(false, 202);
        fence.diagnostics.observe_stop(3_199);
        assert_eq!(fence.diagnostics.stop_timeouts, 0);
        fence.diagnostics.observe_stop(3_200);
        fence.diagnostics.observe_stop(3_400);
        assert_eq!(fence.diagnostics.stop_timeouts, 1);
        assert_eq!(fence.diagnostics.stop_completions, 1);
        fence.diagnostics.finish_stop(3_500);
        fence.diagnostics.finish_stop(3_600);
        assert_eq!(fence.diagnostics.stop_completions, 2);
        assert_eq!(fence.diagnostics.last_stop_ms, Some(3_300));
        assert_eq!(fence.diagnostics.stop, None);
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;

    #[test]
    fn v0502_first_gpu_completion_is_recorded_once_on_each_receiver_transition() {
        let mut fence = PublicationFence::default();
        let generation = fence.set_enabled(true, 1);
        assert!(fence.observe_receiver(generation,false,10).is_none());
        let first = fence.observe_receiver(generation,true,20).unwrap();
        assert_eq!(fence.observe_receiver(generation,true,25),Some(first));
        assert!(!fence.completed(first,false,27));
        assert!(fence.completed(first,true,31));
        assert!(fence.completed(first,true,45));
        assert_eq!(fence.first_gpu_ms,Some(11));
        fence.observe_receiver(generation,false,60);
        let next = fence.observe_receiver(generation,true,65).unwrap();
        assert_ne!(first,next);
        assert!(fence.completed(next,true,80));
        assert_eq!(fence.first_gpu_ms,Some(15));
    }

    #[test]
    fn v0503_stop_boundary_blocks_new_publication_from_retained_gpu_cache() {
        let mut fence = PublicationFence::default();
        let generation = fence.set_enabled(true, 1);
        let queued = fence.observe_receiver(generation,true,10).unwrap();
        let mut submissions = 0;
        if fence.may_publish(queued) { submissions += 1; }
        fence.set_enabled(false, 15);
        for _ in 0..10 { if fence.may_publish(queued) { submissions += 1; } }
        assert_eq!(submissions,1);
        assert!(!fence.matches_intent(generation,true));
        assert!(!fence.completed(queued,true,90));
    }

    #[test]
    fn v0504_late_gpu_completion_is_not_success_for_immediately_restarted_generation() {
        let mut fence = PublicationFence::default();
        let generation = fence.set_enabled(true, 1);
        let old = fence.observe_receiver(generation,true,10).unwrap();
        fence.set_enabled(false, 15);
        let resumed = fence.set_enabled(true, 1);
        let new = fence.observe_receiver(resumed,true,20).unwrap();
        assert!(!fence.may_publish(old));
        assert!(!fence.completed(old,true,21));
        assert_eq!(fence.current_gpu_successes,0);
        assert_eq!(fence.last_gpu_tick,None);
        assert!(fence.completed(new,true,25));
        assert!(!fence.completed(old,true,30));
        assert_eq!(fence.current_gpu_successes,1);
        assert_eq!(fence.first_gpu_ms,Some(5));
    }
}
