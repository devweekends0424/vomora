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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Choice {
    pub(super) id: String,
    pub(super) label: String,
    #[cfg(target_os = "macos")]
    pub(super) wired_fallback: bool,
}

impl Choice {
    // Stable for this app run, not written to settings or linkable across restarts.
    fn short_tag(&self) -> u32 {
        use std::{collections::hash_map::RandomState, hash::BuildHasher, sync::OnceLock};
        static TAG_SEED: OnceLock<RandomState> = OnceLock::new();
        TAG_SEED.get_or_init(RandomState::new).hash_one(&self.id) as u32
    }
}

pub(super) fn output_choices(mut choices: Vec<Choice>) -> Vec<Choice> {
    use std::collections::{HashMap, HashSet};

    choices.sort_unstable_by(|left, right| {
        left.label
            .cmp(&right.label)
            .then_with(|| left.id.cmp(&right.id))
    });
    let mut ids = HashSet::new();
    choices.retain(|choice| ids.insert(choice.id.clone()));
    let mut counts = HashMap::<String, usize>::new();
    for choice in &choices {
        *counts.entry(choice.label.clone()).or_default() += 1;
    }
    let mut repeated_tags = HashMap::<(String, u32), usize>::new();
    for choice in &mut choices {
        if counts.get(&choice.label).copied().unwrap_or(0) > 1 {
            let tag = choice.short_tag();
            let collision = repeated_tags
                .entry((choice.label.clone(), tag))
                .or_default();
            *collision += 1;
            // Keep the distinguishing tag visible in the compact selected-device label.
            choice.label = if *collision == 1 {
                format!("[{tag:08X}] {}", choice.label)
            } else {
                format!("[{tag:08X}-{}] {}", *collision, choice.label)
            };
        }
    }
    choices
}

pub(super) fn saved_output<'a>(choices: &'a [Choice], id: &str) -> Option<&'a Choice> {
    // A label and its same-name tag are display hints only. Never restore by either.
    choices.iter().find(|choice| choice.id == id)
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

    fn output(id: &str, label: &str) -> Choice {
        Choice {
            id: id.to_owned(),
            label: label.to_owned(),
            #[cfg(target_os = "macos")]
            wired_fallback: false,
        }
    }

    #[test]
    fn same_name_outputs_get_distinct_visible_tags_without_leaking_raw_ids() {
        let name = "The same USB speaker ".repeat(4);
        let a = output("opaque fixture key alpha", &name);
        let b = output("opaque fixture key beta", &name);
        let initial = output_choices(vec![a.clone(), b.clone()]);
        let reversed = output_choices(vec![b, a]);
        assert_eq!(initial, reversed);
        assert_ne!(initial[0].label, initial[1].label);
        for choice in initial {
            assert!(choice.label.starts_with('['));
            assert!(!choice.label.contains(&choice.id));
        }
    }

    #[test]
    fn disconnected_saved_device_never_restores_a_same_name_peer() {
        let choices = output_choices(vec![
            output("same-id-remaining", "Speaker"),
            output("different-device", "Speaker"),
            output("same-id-remaining", "Speaker via USB"),
        ]);
        assert_eq!(choices.len(), 2);
        assert!(saved_output(&choices, "missing-saved-id").is_none());
        assert_eq!(
            saved_output(&choices, "same-id-remaining").unwrap().id,
            "same-id-remaining"
        );
    }
}
