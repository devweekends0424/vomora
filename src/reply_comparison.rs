//! Opaque, process-local comparison cohorts. Configuration text stays in memory.
use std::{
    collections::{VecDeque, hash_map::RandomState},
    hash::BuildHasher,
    sync::OnceLock,
};
pub(super) const SHORT_MAX_CHARS: usize = 80;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Condition {
    route: super::ConversationTarget,
    prompt_fingerprint: u64,
    tempo_seconds: u64,
    account_generation: u64,
    streamed: bool,
    correction_enabled: bool,
    reanswer: bool,
}

impl Condition {
    pub(super) fn capture(
        route: &super::ConversationTarget,
        system_prompt: &str,
        tempo: super::ReplyTempo,
        account_generation: u64,
        streamed: bool,
        correction_enabled: bool,
        reanswer: bool,
    ) -> Self {
        // The process-keyed fingerprint is never logged: only the independent cohort label is exported.
        Self {
            route: route.clone(),
            prompt_fingerprint: process_state().hash_one(system_prompt),
            tempo_seconds: tempo.timeout().as_secs(),
            account_generation,
            streamed,
            correction_enabled,
            reanswer,
        }
    }
}
fn process_state() -> &'static RandomState {
    static STATE: OnceLock<RandomState> = OnceLock::new();
    STATE.get_or_init(RandomState::new)
}

#[derive(Default)]
pub(super) struct Cohorts {
    entries: VecDeque<(Condition, String)>,
    next: u64,
}
impl Cohorts {
    pub(super) fn known_label(&self, condition: &Condition) -> Option<&str> {
        self.entries.iter().find(|(previous, _)| previous == condition).map(|(_, label)| label.as_str())
    }

    pub(super) fn label(&mut self, condition: Condition) -> String {
        if let Some((_, label)) = self
            .entries
            .iter()
            .find(|(previous, _)| *previous == condition)
        {
            return label.clone();
        }
        self.next += 1;
        let nonce = process_state().hash_one("vomora-session-label-v1");
        let label = format!("c{nonce:016x}-{:016x}", self.next);
        if self.entries.len() >= 24 {
            self.entries.pop_front();
        }
        self.entries.push_back((condition, label.clone()));
        label
    }
}

#[derive(Default)]
pub(super) struct RecentWait(VecDeque<(String, VecDeque<Option<u128>>)>);

#[derive(Debug, PartialEq, Eq)]
pub(super) struct WaitSummary {
    pub(super) attempts: usize,
    pub(super) accepted_measured: usize,
    pub(super) median_ms: Option<u128>,
    pub(super) usable_by_target: Option<usize>,
}

impl RecentWait {
    #[cfg(test)]
    pub(super) fn record(&mut self, cohort: &str, model_ms: u128) {
        self.record_outcome(cohort, Some(model_ms));
    }

    pub(super) fn record_outcome(&mut self, cohort: &str, model_ms: Option<u128>) {
        let existing = self.0.iter().position(|(label, _)| label == cohort);
        let mut samples = existing.and_then(|i| self.0.remove(i)).map_or_else(VecDeque::new, |(_, r)| r);
        if samples.len() == 20 { samples.pop_front(); }
        samples.push_back(model_ms);
        if self.0.len() == 24 { self.0.pop_front(); }
        self.0.push_back((cohort.to_owned(), samples));
    }

    pub(super) fn summary(&self, cohort: &str, target_ms: Option<u128>) -> Option<WaitSummary> {
        let results = &self.0.iter().find(|(key, _)| key == cohort)?.1;
        let mut values: Vec<_> = results.iter().flatten().copied().collect();
        values.sort_unstable();
        let n = values.len();
        let median_ms = (n >= 5).then(|| {
            let (a, b) = (values[(n - 1) / 2], values[n / 2]);
            a + (b - a) / 2
        });
        Some(WaitSummary {
            attempts: results.len(),
            accepted_measured: n,
            median_ms,
            usable_by_target: target_ms.map(|target| values.iter().filter(|&&n| n <= target).count()),
        })
    }

    #[cfg(test)]
    pub(super) fn median(&self, cohort: &str) -> Option<(u128, usize)> {
        let summary = self.summary(cohort, None)?;
        Some((summary.median_ms?, summary.accepted_measured))
    }
}

pub(super) fn generic_acknowledgement(body: &str) -> bool {
    let trimmed = body.trim().trim_matches(|ch: char| matches!(ch, '。' | '！' | '？' | '.' | '!' | '?' | '、' | '「' | '」' | '"' | '…') || ch.is_whitespace()).to_lowercase();
    matches!(trimmed.as_str(), "はい" | "うん" | "ええ" | "了解" | "了解です" | "わかりました" | "分かりました" | "承知しました" | "なるほど" | "ok" | "okay" | "sure" | "yes" | "understood" | "got it")
}

pub(super) fn valid_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    bytes.len() == 34
        && bytes[0] == b'c'
        && bytes[17] == b'-'
        && bytes[1..17]
            .iter()
            .chain(&bytes[18..])
            .all(u8::is_ascii_hexdigit)
}

pub(super) fn output_length_class(characters: usize) -> Option<&'static str> {
    match characters {
        0 => None,
        1..=SHORT_MAX_CHARS => Some("short"),
        _ => Some("long"),
    }
}

/// Provider-reported nanoseconds only. No value is inferred from client timing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ReportedLoad {
    #[default]
    Absent,
    Valid(u64),
    Invalid,
}

impl ReportedLoad {
    pub(super) fn ns(self) -> Option<u64> {
        match self { Self::Valid(ns) => Some(ns), _ => None }
    }
    pub(super) fn status(self) -> &'static str {
        match self { Self::Absent => "absent", Self::Valid(_) => "valid", Self::Invalid => "invalid" }
    }
}

impl<'de> serde::Deserialize<'de> for ReportedLoad {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let value = <serde_json::Value as serde::Deserialize>::deserialize(de)?;
        Ok(value.as_u64().map_or(Self::Invalid, Self::Valid))
    }
}

#[test]
fn reconcile_v0230_reply_comparison_changed_route_tempo_or_prompt_has_independent_opaque_label() {
    let mut tags = Cohorts::default();
    let a = super::AppSettings {
        model: "sentinel-model".into(),
        ..Default::default()
    };
    let x = super::conversation_target(&a);
    let b = super::AppSettings {
        ollama_url: "http://127.0.0.1:20202".into(),
        ..a.clone()
    };
    let y = super::conversation_target(&b);
    let tag =
        |route, prompt, tempo| Condition::capture(route, prompt, tempo, 1, false, true, false);
    let baseline = tags.label(tag(&x, "sentinel-prompt", super::ReplyTempo::Quick));
    assert!(valid_label(&baseline));
    assert_eq!(
        tags.label(tag(&x, "sentinel-prompt", super::ReplyTempo::Quick)),
        baseline
    );
    assert_ne!(
        tags.label(tag(&x, "edited", super::ReplyTempo::Quick)),
        baseline
    );
    assert_ne!(
        tags.label(tag(&y, "sentinel-prompt", super::ReplyTempo::Quick)),
        baseline
    );
    assert_ne!(
        tags.label(tag(&x, "sentinel-prompt", super::ReplyTempo::Considered)),
        baseline
    );
    assert!(!baseline.contains("sentinel") && !baseline.contains("127.0.0.1"));
}

#[test]
fn reconcile_v0232_provider_load_absent_invalid_and_valid_zero_are_distinct() {
    use serde_json::json;
    use ReportedLoad::*;
    for (raw, expected) in [(json!(0), Valid(0)), (json!(1800991), Valid(1800991)),
        (json!(-4), Invalid), (json!(1.5), Invalid), (json!("300"), Invalid), (json!(null), Invalid)] {
        let value: super::OllamaResponse = serde_json::from_value(json!({
            "message":{"content":"fixture"},"load_duration":raw
        })).unwrap();
        assert_eq!(value.load_duration, expected);
        assert_eq!(value.load_duration.ns(), expected.ns());
    }
    let absent: super::OllamaResponse = serde_json::from_value(json!({"message":{"content":"fixture"}})).unwrap();
    assert_eq!(absent.load_duration, Absent);
    assert_eq!(absent.load_duration.ns(), None);
    assert_eq!(Valid(0).ns(), Some(0));
    assert_eq!(Invalid.ns(), None);
}

#[test]
fn reply_comparison_wait_needs_five_current_cohort_samples_and_is_bounded() {
    let mut waits = RecentWait::default();
    for sample in [80, 20, 10, 9000] {
        waits.record("cohort-a", sample);
        waits.record("cohort-b", 999);
        assert_eq!(waits.median("cohort-a"), None);
    }
    waits.record("cohort-a", 30);
    assert_eq!(waits.median("cohort-a"), Some((30, 5)));
    assert_eq!(waits.median("cohort-b"), None);
    for i in 0..25 { waits.record(&format!("other-{i}"), i); }
    assert_eq!(waits.median("cohort-a"), None);
    for sample in 0..20 { waits.record("last", sample); }
    assert_eq!(waits.median("last"), Some((9, 20)));
}

#[test]
fn reply_progress_fixture_survivor_median_is_not_the_attempt_denominator() {
    let mut observations = RecentWait::default();
    for n in 0..10 {
        observations.record_outcome("A", (n < 5).then_some(900));
        observations.record_outcome("B", Some(1400));
    }
    assert_eq!(observations.summary("A", Some(2000)), Some(WaitSummary {
        attempts:10, accepted_measured:5, median_ms:Some(900), usable_by_target:Some(5),
    }));
    assert_eq!(observations.summary("B", Some(2000)), Some(WaitSummary {
        attempts:10, accepted_measured:10, median_ms:Some(1400), usable_by_target:Some(10),
    }));
    assert!(!generic_acknowledgement("はい、OBSの入力を確認します。"));
}
