//! Completed one-second buckets, using real time instead of the simulation clock.
use std::{sync::OnceLock, time::Instant};

pub(super) fn monotonic_ms() -> u64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

#[derive(Default)]
pub(super) struct SecondRate {
    origin: Option<u64>,
    bucket: u64,
    events: u32,
    last_complete: u32,
    last_tick: u64,
}

impl SecondRate {
    pub(super) fn note(&mut self, tick: u64) {
        let origin = *self.origin.get_or_insert(tick);
        if tick < self.last_tick {
            return;
        }
        let bucket = (tick - origin) / 1000;
        if bucket != self.bucket {
            self.last_complete = if bucket == self.bucket + 1 {
                self.events
            } else {
                0
            };
            self.events = 0;
            self.bucket = bucket;
        }
        self.last_tick = tick;
        self.events = self.events.saturating_add(1);
    }

    pub(super) fn completed_rate(&self, now: u64) -> Option<u32> {
        if now < self.last_tick {
            return None;
        }
        let current = now.checked_sub(self.origin?)? / 1000;
        if current == 0 {
            return None;
        }
        Some(match current.cmp(&self.bucket) {
            std::cmp::Ordering::Less => return None,
            std::cmp::Ordering::Equal => self.last_complete,
            std::cmp::Ordering::Greater if current == self.bucket + 1 => self.events,
            std::cmp::Ordering::Greater => 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v0525_update_sixty_sender_fifteen_and_idle_zero_are_distinct() {
        let mut update = SecondRate::default();
        let mut sender = SecondRate::default();
        for n in 0..60 {
            update.note(n * 1000 / 60);
        }
        for n in 0..15 {
            sender.note(n * 1000 / 15);
        }
        assert_eq!(update.completed_rate(999), None);
        assert_eq!(update.completed_rate(1000), Some(60));
        assert_eq!(sender.completed_rate(1000), Some(15));
        sender.note(1100);
        sender.note(1001);
        assert_eq!(sender.completed_rate(1150), Some(15));
        assert_eq!(sender.completed_rate(2000), Some(1));
        assert_eq!(sender.completed_rate(3000), Some(0));
    }
}
