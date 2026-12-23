//! Content-free, monotonic latency marks. The mixer clock is not a microphone.
use serde::Serialize;
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

static NEXT_TURN: AtomicU64 = AtomicU64::new(1);
static LIFECYCLE_INTERRUPTION: AtomicU64 = AtomicU64::new(0);

pub(super) fn lifecycle_observed(
    mut lifecycle: bevy::ecs::message::MessageReader<bevy::window::AppLifecycle>,
    mut state: bevy::prelude::ResMut<super::ChatState>,
) {
    if lifecycle.read().fold(false, |seen, event| {
        seen || matches!(
            event,
            bevy::window::AppLifecycle::WillSuspend
                | bevy::window::AppLifecycle::Suspended
                | bevy::window::AppLifecycle::WillResume
        )
    }) {
        LIFECYCLE_INTERRUPTION.fetch_add(1, Ordering::Relaxed);
        state.local_reply_evidence = Default::default();
        state.recent_local_model_wait = Default::default();
        state.last_compatible_usage = None;
        state.last_stream_rate = None;
        if let Some(trace) = &state.pending_reply_latency { trace.clear_provisional_stream(); }
        state.reply_ab.invalidate();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ModelOutcome {
    Accepted,
    LocalFallback,
    Cancelled,
    CancelledDuringRepair,
    TimedOut,
    SafetyStopped,
    ValidationFailed,
    RequestFailed,
    WorkerDisconnected,
    Empty,
    NotApplicable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ClockScope {
    NoInterruptionObserved,
    Interrupted,
    Discontinuous,
}

fn clock_scope(
    start: Instant,
    now: Instant,
    wall_start: SystemTime,
    wall_now: SystemTime,
    epoch: u64,
    latest_epoch: u64,
) -> ClockScope {
    if epoch != latest_epoch {
        return ClockScope::Interrupted;
    }
    let Some(mono) = now.checked_duration_since(start) else {
        return ClockScope::Discontinuous;
    };
    let Ok(wall) = wall_now.duration_since(wall_start) else {
        return ClockScope::Discontinuous;
    };
    if mono.abs_diff(wall) > Duration::from_secs(2) {
        ClockScope::Discontinuous
    } else {
        ClockScope::NoInterruptionObserved
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Source {
    ChatSubmit,
    DialogueQueue,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Outcome {
    ReplyCancelled,
    ReplyFailed,
    EmptyReply,
    SpeechMuted,
    SpeechSuppressed,
    OutputObserved,
    OutputNotObserved,
    SpeechCancelled,
    SpeechFailed,
}

pub(super) enum SpeechTerminal {
    Completed,
    Cancelled,
    Failed,
}

impl SpeechTerminal {
    pub(super) fn outcome(self, cancelled: bool, output_observed: bool) -> Outcome {
        match self {
            // An internal worker may set the same flag to stop its sibling.
            // An explicit failure still takes precedence over the flag.
            Self::Failed => Outcome::SpeechFailed,
            Self::Cancelled => Outcome::SpeechCancelled,
            Self::Completed if cancelled => Outcome::SpeechCancelled,
            Self::Completed if output_observed => Outcome::OutputObserved,
            Self::Completed => Outcome::OutputNotObserved,
        }
    }
}

/// Stored with the in-memory draft, never serialized on its own.
#[derive(Clone, Copy)]
pub(super) struct TranscriptionMark {
    started: Option<Instant>,
    observed: Instant,
    recognition_process_ms: Option<u64>,
    adopted: Option<Instant>,
}

impl TranscriptionMark {
    pub(super) fn new(started: Option<Instant>, observed: Instant) -> Self {
        Self { started, observed, recognition_process_ms: None, adopted: None }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(super) struct SttAdoptionTiming {
    recognition_process_ms: Option<u64>,
    candidate_observed_to_adopted_ms: u128,
}

#[derive(Default)]
pub(super) struct DraftMarks {
    draft: Option<TranscriptionMark>,
    candidate: Option<TranscriptionMark>,
    adoption_receipt: Option<SttAdoptionTiming>,
    confirmed_input: Option<Instant>,
}

impl DraftMarks {
    #[cfg(test)]
    pub(super) fn transcribed(&mut self, start: Option<Instant>, end: Instant, as_candidate: bool) {
        self.transcribed_with_recognition(start, end, as_candidate, None);
    }

    pub(super) fn transcribed_with_recognition(
        &mut self, start: Option<Instant>, end: Instant, as_candidate: bool, recognition_process_ms: Option<u64>,
    ) {
        self.adoption_receipt = None;
        let mut value = TranscriptionMark::new(start, end);
        value.recognition_process_ms = recognition_process_ms;
        let mark = Some(value);
        if as_candidate {
            self.candidate = mark;
        } else {
            self.draft = mark;
            self.confirmed_input = Some(end);
            self.candidate = None;
        }
    }

    #[cfg(test)]
    pub(super) fn replace_with_candidate(&mut self) {
        self.replace_with_candidate_at(Instant::now());
    }

    pub(super) fn replace_with_candidate_at(&mut self, now: Instant) {
        self.note_candidate_adopted_at(now);
        self.draft = self.candidate.take();
        self.confirmed_input = Some(now);
    }

    pub(super) fn note_candidate_adopted_at(&mut self, now: Instant) {
        if let Some(mark) = &mut self.candidate
            && mark.adopted.is_none()
            && let Some(wait) = now.checked_duration_since(mark.observed)
        {
            mark.adopted = Some(now);
            self.adoption_receipt = Some(SttAdoptionTiming {
                recognition_process_ms: mark.recognition_process_ms,
                candidate_observed_to_adopted_ms: wait.as_millis(),
            });
        }
    }

    pub(super) fn take_adoption_receipt(&mut self) -> Option<SttAdoptionTiming> {
        self.adoption_receipt.take()
    }

    pub(super) fn discard_candidate(&mut self) {
        self.candidate = None;
        self.adoption_receipt = None;
    }

    pub(super) fn edited(&mut self) {
        self.draft = None;
        self.confirmed_input = None;
    }

    pub(super) fn confirmed_edit(&mut self, now: Instant) {
        self.edited();
        self.confirmed_input = Some(now);
    }

    pub(super) fn take_confirmed_input(&mut self) -> Option<Instant> {
        self.confirmed_input.take()
    }

    pub(super) fn take_draft(&mut self) -> Option<TranscriptionMark> {
        self.draft.take()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum StreamRoute {
    OllamaNdjson,
    #[cfg(test)]
    CompatibleSseFixture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum StreamTermination {
    FailedBeforeContent,
    InterruptedAfterContent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(super) struct FirstContentTiming {
    pub(super) route: StreamRoute,
    pub(super) dispatch_to_first_body_ms: Option<u128>,
    pub(super) receipt_to_preview_available_ms: Option<u128>,
    pub(super) preview_available_to_ui_consume_ms: Option<u128>,
    pub(super) failure_phase: Option<StreamTermination>,
}

impl FirstContentTiming {
    pub(super) fn from_marks(
        route: StreamRoute, dispatch: Option<Instant>, body: Option<Instant>,
        ready: Option<Instant>, ui_consume: Option<Instant>, failed: bool,
    ) -> Self {
        Self {
            route,
            dispatch_to_first_body_ms: elapsed_ms(dispatch, body),
            receipt_to_preview_available_ms: elapsed_ms(body, ready),
            preview_available_to_ui_consume_ms: elapsed_ms(ready, ui_consume),
            failure_phase: failed.then_some(if body.is_some() {
                StreamTermination::InterruptedAfterContent
            } else { StreamTermination::FailedBeforeContent }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CompatibleUsage {
    Missing,
    Invalid,
    Reported { prompt: u64, completion: u64, total: u64 },
}

impl CompatibleUsage {
    pub(super) fn decode(raw: Option<&serde_json::Value>) -> Self {
        let Some(raw) = raw else { return Self::Missing; };
        let count = |key| raw.get(key).and_then(serde_json::Value::as_u64).filter(|&n| n <= 1_000_000_000);
        match (count("prompt_tokens"), count("completion_tokens"), count("total_tokens")) {
            (Some(prompt), Some(completion), Some(total)) if prompt + completion == total =>
                Self::Reported { prompt, completion, total },
            _ => Self::Invalid,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RetryLimit {
    QuickNoRepair,
    AttemptCap,
}

/// Content-free first-attempt marks from the actual worker and HTTP future.
#[derive(Default)]
struct Attempt {
    started: OnceLock<Instant>,
    received: OnceLock<Instant>,
    usage: OnceLock<CompatibleUsage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LanguageRepairResult {
    InitialAccepted,
    OtherLanguageAccepted,
    CorrectionAccepted,
    RejectedWithoutRetry,
    LocalFallback,
    CorrectionRequestFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(super) struct LanguageRepair {
    pub(super) requests_started: u32,
    pub(super) result: LanguageRepairResult,
}

#[derive(Default)]
pub(super) struct RequestMarks {
    worker: OnceLock<Instant>,
    dispatch: OnceLock<Instant>,
    headers: OnceLock<Instant>,
    http_body_parsed: OnceLock<Instant>,
    worker_result_ready: OnceLock<Instant>,
    attempts: [Attempt; 3],
    validation_finished: OnceLock<Instant>,
    language_repair: OnceLock<LanguageRepair>,
    ollama_reported_load: OnceLock<super::reply_comparison::ReportedLoad>,
    accepted_attempt: OnceLock<u32>,
    retry_limit: OnceLock<RetryLimit>,
    candle_loading: AtomicBool,
}

impl RequestMarks {
    fn attempt(&self, sequence: u32) -> Option<&Attempt> {
        self.attempts.get(sequence.checked_sub(1)? as usize)
    }
    pub(super) fn attempt_started(&self, sequence: u32, time: Instant) {
        if let Some(attempt) = self.attempt(sequence) {
            let _ = attempt.started.set(time);
        }
    }
    pub(super) fn candidate_received(&self, sequence: u32, time: Instant) {
        if let Some(attempt) = self.attempt(sequence) {
            let _ = attempt.received.set(time);
        }
    }
    pub(super) fn body_parsed(&self, time: Instant) {
        let _ = self.http_body_parsed.set(time);
    }
    pub(super) fn worker_result_ready(&self, time: Instant) {
        let _ = self.worker_result_ready.set(time);
    }
    pub(super) fn reported_usage(&self, sequence: u32, usage: CompatibleUsage) {
        if let Some(attempt) = self.attempt(sequence) { let _ = attempt.usage.set(usage); }
    }

    pub(super) fn ollama_reported_load(&self, value: super::reply_comparison::ReportedLoad) {
        let _ = self.ollama_reported_load.set(value);
    }
    pub(super) fn language_repair_finished(&self, summary: LanguageRepair) {
        let _ = self.language_repair.set(summary);
    }
    pub(super) fn validated(&self, time: Instant, accepted: Option<u32>) {
        let _ = self.validation_finished.set(time);
        if let Some(attempt) = accepted {
            let _ = self.accepted_attempt.set(attempt);
        }
    }
    pub(super) fn retry_blocked(&self, limit: RetryLimit) {
        let _ = self.retry_limit.set(limit);
    }
    #[cfg(feature = "candle")]
    pub(super) fn set_candle_loading(&self, loading: bool) {
        self.candle_loading.store(loading, Ordering::Release);
    }
    pub(super) fn worker_started(&self, now: Instant) {
        let _ = self.worker.set(now);
    }
    pub(super) fn dispatched(&self, now: Instant) {
        let _ = self.dispatch.set(now);
    }
    pub(super) fn headers_received(&self, now: Instant) {
        let _ = self.headers.set(now);
    }
}

pub(super) struct Trace {
    id: u64,
    model_stream: Option<Arc<super::ollama_ndjson::Observations>>,
    request_marks: Option<Arc<RequestMarks>>,
    confirmed_input: Option<Instant>,
    source: Source,
    model_outcome: Option<ModelOutcome>,
    model_terminal: Option<Instant>,
    comparison_cohort: Option<String>,
    account_generation: Option<u64>,
    local_comparison: bool,
    stream_mode_generation: Option<u64>,
    reply_length_class: Option<&'static str>,
    reply_characters: Option<usize>,
    reply_sentences: Option<usize>,
    generic_acknowledgement: bool,
    accepted: Instant,
    wall_clock: SystemTime,
    interrupt_epoch: u64,
    transcription: Option<TranscriptionMark>,
    llm_started: Option<Instant>,
    reply_ready: Option<Instant>,
    ui_result_polled: Option<Instant>,
    speech_started: Option<Instant>,
    tts_route: Option<&'static str>,
    first_output_observed: Option<Instant>,
}

#[derive(Debug, Serialize)]
pub(super) struct Sample {
    turn_id: u64,
    source: Source,
    outcome: Outcome,
    model_outcome: ModelOutcome,
    comparison_cohort: Option<String>,
    reply_length_class: Option<&'static str>,
    reply_characters: Option<usize>,
    reply_sentences: Option<usize>,
    generic_acknowledgement: bool,
    ollama_reported_load_ns: Option<u64>,
    ollama_reported_load_status: Option<&'static str>,
    ndjson_empty_body_frames: Option<u64>,
    ndjson_blank_lines: Option<u64>,
    ndjson_sentence_decision: Option<u8>,
    llm_start_to_last_meaningful_progress_ms: Option<u128>,
    stream_lexical_chars_per_second: Option<u64>,
    submit_to_model_terminal_ms: Option<u128>,
    clock_scope: ClockScope,
    tts_route: Option<&'static str>,
    llm_start_to_first_meaningful_candidate_ms: Option<u128>,
    first_candidate_received_to_validation_finished_ms: Option<u128>,
    repair_wait_ms: Option<u128>,
    language_repair: Option<LanguageRepair>,
    validation_excluding_repair_ms: Option<u128>,
    accepted_model_attempt: Option<u32>,
    accepted_model_attempt_to_candidate_ms: Option<u128>,

    confirmed_input_to_submit_ms: Option<u128>,
    submit_to_llm_worker_start_ms: Option<u128>,
    llm_worker_start_to_http_dispatch_ms: Option<u128>,
    http_dispatch_to_response_headers_ms: Option<u128>,
    http_response_headers_to_body_parsed_ms: Option<u128>,
    worker_result_ready_to_ui_poll_ms: Option<u128>,
    first_content_timing: Option<FirstContentTiming>,
    stt_recognition_process_ms: Option<u64>,
    stt_candidate_observed_to_adopted_ms: Option<u128>,
    stt_start_to_completion_observed_ms: Option<u128>,
    stt_completion_observed_to_submit_ms: Option<u128>,
    submit_to_llm_start_ms: Option<u128>,
    llm_start_to_reply_ready_ms: Option<u128>,
    llm_start_to_first_model_text_ms: Option<u128>,
    llm_start_to_first_plain_sentence_candidate_ms: Option<u128>,
    reply_ready_to_tts_start_ms: Option<u128>,
    tts_start_to_output_observed_ms: Option<u128>,
    start_to_output_observed_ms: Option<u128>,
    start_to_terminal_ms: Option<u128>,
}

fn reversed(events: impl IntoIterator<Item = Option<Instant>>) -> bool {
    let mut previous = None;
    events.into_iter().flatten().any(|event| {
        let bad = previous.is_some_and(|previous| event < previous);
        previous = Some(event);
        bad
    })
}

pub(super) fn elapsed_ms(from: Option<Instant>, to: Option<Instant>) -> Option<u128> {
    Some(to?.checked_duration_since(from?)?.as_millis())
}

impl Trace {
    pub(super) fn new(source: Source, now: Instant) -> Self {
        Self {
            id: NEXT_TURN.fetch_add(1, Ordering::Relaxed),
            source,
            model_stream: None,
            request_marks: None,
            confirmed_input: None,
            accepted: now,
            model_outcome: None,
            model_terminal: None,
            comparison_cohort: None,
            account_generation: None,
            local_comparison: false,
            stream_mode_generation: None,
            reply_length_class: None,
            reply_characters: None,
            reply_sentences: None,
            generic_acknowledgement: false,
            wall_clock: SystemTime::now(),
            interrupt_epoch: LIFECYCLE_INTERRUPTION.load(Ordering::Relaxed),
            transcription: None,
            llm_started: None,
            reply_ready: None,
            ui_result_polled: None,
            speech_started: None,
            tts_route: None,
            first_output_observed: None,
        }
    }

    pub(super) fn with_comparison_cohort(mut self, cohort: String) -> Self {
        self.comparison_cohort = Some(cohort);
        self
    }

    pub(super) fn with_account_generation(mut self, generation: u64) -> Self {
        self.account_generation = Some(generation);
        self
    }

    pub(super) fn account_generation(&self) -> Option<u64> {
        self.account_generation
    }

    pub(super) fn reply_length(&mut self, body: &str) {
        let characters = body.chars().count();
        self.reply_characters = Some(characters);
        self.reply_sentences = Some(super::reply_sentences::count(body));
        self.generic_acknowledgement = super::reply_comparison::generic_acknowledgement(body);
        self.reply_length_class = super::reply_comparison::output_length_class(characters);
    }

    pub(super) fn accepted_usage(&self) -> Option<CompatibleUsage> {
        if self.model_outcome != Some(ModelOutcome::Accepted) { return None; }
        let marks = self.request_marks.as_ref()?;
        let sequence = *marks.accepted_attempt.get()?;
        marks.attempt(sequence)?.usage.get().copied()
    }

    pub(super) fn ui_result_polled(&mut self, time: Instant) {
        self.ui_result_polled.get_or_insert(time);
    }

    pub(super) fn with_transcription(mut self, mark: Option<TranscriptionMark>) -> Self {
        self.transcription = mark;
        self
    }

    pub(super) fn with_request_marks(
        mut self,
        confirmed_input: Option<Instant>,
        marks: Arc<RequestMarks>,
    ) -> Self {
        self.confirmed_input = confirmed_input;
        self.request_marks = Some(marks);
        self
    }

    pub(super) fn with_model_stream(
        mut self,
        marks: Option<std::sync::Arc<super::ollama_ndjson::Observations>>,
    ) -> Self {
        self.model_stream = marks;
        self
    }

    pub(super) fn provisional_stream(&self) -> Option<String> {
        self.model_stream.as_ref()?.provisional()
    }

    pub(super) fn stream_preview_consumed(&self, now: Instant) {
        if let Some(marks) = &self.model_stream {
            marks.preview_consumed(now);
        }
    }

    pub(super) fn clear_provisional_stream(&self) {
        if let Some(marks) = &self.model_stream {
            marks.clear_provisional();
        }
    }

    pub(super) fn stream_preview_active(&self) -> bool {
        self.model_stream.as_ref().is_some_and(|marks| marks.preview_active())
    }

    pub(super) fn stream_failure(&self) -> Option<super::ollama_ndjson::StreamError> {
        self.model_stream.as_ref()?.failure()
    }

    pub(super) fn candle_loading(&self) -> bool {
        self.request_marks.as_ref().is_some_and(|m| m.candle_loading.load(Ordering::Acquire))
    }

    pub(super) fn retry_limit(&self) -> Option<RetryLimit> {
        self.request_marks.as_ref()?.retry_limit.get().copied()
    }

    pub(super) fn cancelled_model_outcome(&self) -> ModelOutcome {
        let repair_in_flight = self.request_marks.as_ref().and_then(|m| {
            m.attempts.iter().enumerate().rev().find(|(_, a)| a.started.get().is_some())
        }).is_some_and(|(i, a)| i > 0 && a.received.get().is_none());
        if repair_in_flight { ModelOutcome::CancelledDuringRepair } else { ModelOutcome::Cancelled }
    }

    pub(super) fn http_dispatch_issued(&self) -> Option<bool> {
        Some(self.request_marks.as_ref()?.dispatch.get().is_some())
    }

    pub(super) fn observed_complete_ndjson(&self) -> bool {
        self.model_stream
            .as_ref()
            .is_some_and(|marks| marks.complete_observed())
    }

    pub(super) fn stream_progress(&self) -> Option<super::ollama_ndjson::BodyProgress> {
        self.model_stream.as_ref()?.body_progress()
    }

    fn stream_rate(&self) -> Option<u64> {
        if self.model_outcome != Some(ModelOutcome::Accepted)
            || !self.lifecycle_is_current() || !self.observed_complete_ndjson()
            || self.request_marks.as_ref()?.accepted_attempt.get() != Some(&1)
        { return None; }
        self.stream_progress()?.chars_per_second()
    }

    pub(super) fn stream_rate_for_display(&self) -> Option<u64> {
        let now = Instant::now();
        if !self.marks_are_ordered(now) || clock_scope(self.accepted, now, self.wall_clock, SystemTime::now(),
            self.interrupt_epoch, LIFECYCLE_INTERRUPTION.load(Ordering::Relaxed)) != ClockScope::NoInterruptionObserved
        { return None; }
        self.stream_rate()
    }

    pub(super) fn with_stream_mode_generation(mut self, generation: u64) -> Self {
        if self.model_stream.is_some() { self.stream_mode_generation = Some(generation); }
        self
    }

    pub(super) fn stream_mode_is_current(&self, generation: u64) -> bool {
        self.stream_mode_generation.is_none_or(|seen| seen == generation)
    }

    pub(super) fn on_local_route(mut self, local: bool) -> Self {
        self.local_comparison = local;
        self
    }

    pub(super) fn comparison_attempt(&self, now: Instant) -> Option<(&str, Option<u128>)> {
        if !self.local_comparison || !self.lifecycle_is_current() { return None; }
        Some((self.comparison_cohort.as_deref()?,
            self.comparable_model_wait(now).map(|(_, ms)| ms)))
    }

    pub(super) fn model_stream_phase(&self) -> Option<super::ollama_ndjson::ReceivePhase> {
        self.model_stream.as_ref()?.receive_phase()
    }

    pub(super) fn llm_started(&mut self, now: Instant) {
        self.llm_started.get_or_insert(now);
    }

    pub(super) fn model_outcome(&mut self, outcome: ModelOutcome) {
        self.model_outcome = Some(outcome);
        self.model_terminal.get_or_insert_with(Instant::now);
    }

    pub(super) fn lifecycle_is_current(&self) -> bool {
        self.interrupt_epoch == LIFECYCLE_INTERRUPTION.load(Ordering::Relaxed)
    }

    fn marks_are_ordered(&self, now: Instant) -> bool {
        if reversed([Some(self.accepted), self.llm_started, self.reply_ready, self.speech_started, self.first_output_observed, Some(now)]) {
            return false;
        }
        self.request_marks.as_ref().is_none_or(|m| {
            let stamp = |lock: &OnceLock<Instant>| lock.get().copied();
            !reversed([Some(self.accepted), self.llm_started, stamp(&m.worker), stamp(&m.dispatch),
                stamp(&m.headers), stamp(&m.http_body_parsed), stamp(&m.worker_result_ready), self.ui_result_polled, Some(now)])
                && m.attempts.iter().all(|a| !reversed([stamp(&a.started), stamp(&a.received)]))
        })
    }

    pub(super) fn comparable_model_wait(&self, now: Instant) -> Option<(&str, u128)> {
        self.comparable_model_wait_at(now, SystemTime::now(), LIFECYCLE_INTERRUPTION.load(Ordering::Relaxed))
    }

    fn comparable_model_wait_at(&self, now: Instant, wall: SystemTime, epoch: u64) -> Option<(&str, u128)> {
        if self.model_outcome != Some(ModelOutcome::Accepted)
            || self.generic_acknowledgement
            || !self.marks_are_ordered(now)
            || clock_scope(self.accepted, now, self.wall_clock, wall, self.interrupt_epoch, epoch)
                != ClockScope::NoInterruptionObserved
        {
            return None;
        }
        // Endpoint processing, validation and UI adoption included; TTS is downstream.
        Some((self.comparison_cohort.as_deref()?, elapsed_ms(self.llm_started, self.model_terminal)?))
    }

    pub(super) fn reply_ready(&mut self, now: Instant) {
        self.reply_ready.get_or_insert(now);
    }

    pub(super) fn speech_started(&mut self, now: Instant, route: &'static str) {
        self.speech_started.get_or_insert(now);
        self.tts_route.get_or_insert(route);
    }

    pub(super) fn output_observed(&mut self, now: Instant) {
        if self.speech_started.is_some() {
            self.first_output_observed.get_or_insert(now);
        }
    }

    pub(super) fn finish(self, outcome: Outcome, now: Instant) -> Sample {
        self.finish_at(outcome, now, SystemTime::now(), LIFECYCLE_INTERRUPTION.load(Ordering::Relaxed))
    }

    fn finish_at(self, outcome: Outcome, now: Instant, wall: SystemTime, epoch: u64) -> Sample {
        let worker = self
            .request_marks
            .as_ref()
            .and_then(|m| m.worker.get().copied());
        let dispatch = self
            .request_marks
            .as_ref()
            .and_then(|m| m.dispatch.get().copied());
        let headers = self
            .request_marks
            .as_ref()
            .and_then(|m| m.headers.get().copied());
        let model_outcome = self.model_outcome.unwrap_or(ModelOutcome::NotApplicable);
        let mut scope = clock_scope(
            self.accepted,
            now,
            self.wall_clock,
            wall,
            self.interrupt_epoch,
            epoch,
        );
        if scope == ClockScope::NoInterruptionObserved && !self.marks_are_ordered(now) {
            scope = ClockScope::Discontinuous;
        }
        let (
            validation_ms,
            repair_wait_ms,
            accepted_model_attempt,
            accepted_model_attempt_to_candidate_ms,
        ) = self
            .request_marks
            .as_ref()
            .map_or((None, None, None, None), |m| {
                let validation_ms = elapsed_ms(
                    m.attempts[0].received.get().copied(),
                    m.validation_finished.get().copied(),
                );
                let repair = m.attempts[1..]
                    .iter()
                    .filter_map(|a| elapsed_ms(a.started.get().copied(), a.received.get().copied()))
                    .reduce(u128::saturating_add);
                let accepted = (model_outcome == ModelOutcome::Accepted)
                    .then(|| m.accepted_attempt.get().copied())
                    .flatten();
                let accepted_ms = accepted
                    .and_then(|sequence| m.attempt(sequence))
                    .and_then(|a| elapsed_ms(a.started.get().copied(), a.received.get().copied()));
                (validation_ms, repair, accepted, accepted_ms)
            });
        let last_meaningful_progress = self.stream_progress().map(|p| p.last);
        let lexical_rate = if scope == ClockScope::NoInterruptionObserved { self.stream_rate() } else { None };
        let first_content_timing = self.model_stream.as_ref().map(|marks| {
            let failed = marks.failure().is_some() || matches!(
                model_outcome,
                ModelOutcome::Cancelled | ModelOutcome::CancelledDuringRepair
                    | ModelOutcome::TimedOut | ModelOutcome::WorkerDisconnected
                    | ModelOutcome::RequestFailed | ModelOutcome::Empty
            );
            let body = marks.first_meaningful_text.get().copied();
            let valid = scope == ClockScope::NoInterruptionObserved;
            let stamp = |value: Option<Instant>| value.filter(|t| valid && *t <= now && *t >= self.accepted);
            let mut stats = FirstContentTiming::from_marks(
                StreamRoute::OllamaNdjson, stamp(dispatch), stamp(body),
                stamp(marks.first_preview_ready.get().copied()),
                stamp(marks.first_preview_consumed.get().copied()), failed && valid,
            );
            // Terminal phase uses observed parser state, even if a clock
            // discontinuity prevents comparing the time stamps.
            if failed && !valid {
                stats.failure_phase = Some(if body.is_some() { StreamTermination::InterruptedAfterContent }
                    else { StreamTermination::FailedBeforeContent });
            }
            stats
        });
        Sample {
            turn_id: self.id,
            source: self.source,
            outcome,
            model_outcome,
            comparison_cohort: self.comparison_cohort,
            reply_length_class: self.reply_length_class,
            reply_characters: self.reply_characters,
            reply_sentences: self.reply_sentences,
            generic_acknowledgement: self.generic_acknowledgement,
            ollama_reported_load_ns: self
                .request_marks
                .as_ref()
                .and_then(|m| m.ollama_reported_load.get().copied())
                .and_then(|load| load.ns()),
            ollama_reported_load_status: self.request_marks.as_ref()
                .and_then(|m| m.ollama_reported_load.get().copied())
                .map(|load| load.status()),
            ndjson_empty_body_frames: self
                .model_stream
                .as_ref()
                .map(|m| m.empty_body_frames.load(Ordering::Relaxed)),
            ndjson_blank_lines: self
                .model_stream
                .as_ref()
                .map(|m| m.blank_lines.load(Ordering::Relaxed)),
            ndjson_sentence_decision: self.model_stream.as_ref().and_then(|m| m.sentence_decision()).map(|reason| reason as u8)
                .or_else(|| self.model_stream.as_ref().map(|_| super::ollama_ndjson::SentenceDecision::Interrupted as u8)),
            llm_start_to_last_meaningful_progress_ms: elapsed_ms(self.llm_started, last_meaningful_progress),
            stream_lexical_chars_per_second: lexical_rate,
            submit_to_model_terminal_ms: elapsed_ms(Some(self.accepted), self.model_terminal),
            clock_scope: scope,
            tts_route: self.tts_route,
            llm_start_to_first_meaningful_candidate_ms: elapsed_ms(
                self.llm_started,
                self.model_stream
                    .as_ref()
                    .and_then(|m| m.first_meaningful_text.get().copied()),
            ),
            first_candidate_received_to_validation_finished_ms: validation_ms,
            repair_wait_ms,
            language_repair: self.request_marks.as_ref().and_then(|m| m.language_repair.get().copied()),
            validation_excluding_repair_ms: self
                .request_marks
                .as_ref()
                .filter(|m| {
                    m.attempts[1..]
                        .iter()
                        .all(|a| a.started.get().is_none() || a.received.get().is_some())
                })
                .and_then(|_| validation_ms)
                .and_then(|total| total.checked_sub(repair_wait_ms.unwrap_or(0))),
            accepted_model_attempt,
            accepted_model_attempt_to_candidate_ms,
            confirmed_input_to_submit_ms: elapsed_ms(self.confirmed_input, Some(self.accepted)),
            submit_to_llm_worker_start_ms: elapsed_ms(Some(self.accepted), worker),
            llm_worker_start_to_http_dispatch_ms: elapsed_ms(worker, dispatch),
            http_dispatch_to_response_headers_ms: elapsed_ms(dispatch, headers),
            http_response_headers_to_body_parsed_ms: elapsed_ms(headers, self.request_marks.as_ref().and_then(|m| m.http_body_parsed.get().copied())),
            worker_result_ready_to_ui_poll_ms: elapsed_ms(self.request_marks.as_ref().and_then(|m| m.worker_result_ready.get().copied()), self.ui_result_polled),
            first_content_timing,
            stt_recognition_process_ms: self.transcription.and_then(|stt| stt.recognition_process_ms),
            stt_candidate_observed_to_adopted_ms: self.transcription
                .and_then(|stt| elapsed_ms(Some(stt.observed), stt.adopted)),
            stt_start_to_completion_observed_ms: self
                .transcription
                .and_then(|stt| elapsed_ms(stt.started, Some(stt.observed))),
            stt_completion_observed_to_submit_ms: self
                .transcription
                .and_then(|stt| elapsed_ms(Some(stt.observed), Some(self.accepted))),
            submit_to_llm_start_ms: elapsed_ms(Some(self.accepted), self.llm_started),
            llm_start_to_reply_ready_ms: elapsed_ms(self.llm_started, self.reply_ready),
            llm_start_to_first_model_text_ms: elapsed_ms(
                self.llm_started,
                self.model_stream
                    .as_ref()
                    .and_then(|marks| marks.first_text.get().copied()),
            ),
            llm_start_to_first_plain_sentence_candidate_ms: elapsed_ms(
                self.llm_started,
                self.model_stream
                    .as_ref()
                    .and_then(|marks| marks.first_plain_sentence.get().copied()),
            ),
            reply_ready_to_tts_start_ms: elapsed_ms(self.reply_ready, self.speech_started),
            tts_start_to_output_observed_ms: elapsed_ms(
                self.speech_started,
                self.first_output_observed,
            ),
            start_to_output_observed_ms: elapsed_ms(
                Some(self.accepted),
                self.first_output_observed,
            ),
            start_to_terminal_ms: elapsed_ms(Some(self.accepted), Some(now)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn reply_progress_fixture_token_free_rate_requires_accepted_first_stream() {
        let t = Instant::now();
        let stop = AtomicBool::new(false);
        let marks = Arc::new(super::super::ollama_ndjson::Observations::default());
        let mut parser = super::super::ollama_ndjson::Ndjson::new(4096);
        parser.push_at("{\"done\":false,\"message\":{\"content\":\"最初\"}}\n".as_bytes(), &stop, &marks, t).unwrap();
        parser.push_at("{\"done\":true,\"message\":{\"content\":\"最後。\"}}\n".as_bytes(), &stop, &marks, t + Duration::from_millis(200)).unwrap();
        assert!(parser.finish(&stop, &marks).is_ok());
        let make = |attempt, outcome| {
            let request = Arc::new(RequestMarks::default());
            request.validated(t, Some(attempt));
            let mut trace = Trace::new(Source::ChatSubmit, t).with_request_marks(None, request).with_model_stream(Some(marks.clone()));
            trace.model_outcome(outcome);
            trace
        };
        let accepted = make(1, ModelOutcome::Accepted);
        assert_eq!(accepted.accepted_usage(), None);
        assert_eq!(accepted.stream_rate(), Some(10));
        assert_eq!(make(2, ModelOutcome::Accepted).stream_rate(), None);
        assert_eq!(make(1, ModelOutcome::Cancelled).stream_rate(), None);
    }

    #[test]
    fn chat_diagnostics_fixture_bad_worker_ui_order_is_anomaly_not_zero() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let trace = |ui_ms| {
            let marks = Arc::new(RequestMarks::default());
            marks.worker_started(at(2)); marks.dispatched(at(3)); marks.headers_received(at(5));
            marks.body_parsed(at(6)); marks.worker_result_ready(at(10));
            let mut trace = Trace::new(Source::ChatSubmit, start).with_request_marks(None, marks);
            trace.ui_result_polled(at(ui_ms));
            serde_json::to_value(trace.finish(Outcome::SpeechMuted, at(18))).unwrap()
        };
        let bad = trace(9);
        assert_eq!(bad["clock_scope"], "discontinuous");
        assert!(bad["worker_result_ready_to_ui_poll_ms"].is_null());
        let equal = trace(10);
        assert_eq!(equal["clock_scope"], "no_interruption_observed");
        assert_eq!(equal["worker_result_ready_to_ui_poll_ms"], 0);
    }

    #[test]
    fn chat_observation_fixture_body_counts_exclude_expression_and_no_text_is_serialized() {
        let now = Instant::now();
        let raw = "PRIVATE 3.14。はい！？ Yes. Next<expression>happy</expression>";
        let (body, _) = super::super::parse_reply_expression(raw);
        let mut trace = Trace::new(Source::ChatSubmit, now);
        trace.reply_length(&body);
        let value = serde_json::to_value(trace.finish(Outcome::SpeechMuted, now)).unwrap();
        assert_eq!(value["reply_characters"].as_u64(), Some(body.chars().count() as u64));
        assert_eq!(value["reply_sentences"], 4);
        assert!(!value.to_string().contains("PRIVATE"));
        assert!(!value.to_string().contains("happy"));
    }

    #[test]
    fn chat_observation_fixture_delayed_ui_poll_does_not_change_transport_or_worker_times() {
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let marks = Arc::new(RequestMarks::default());
        marks.worker_started(at(1));
        marks.dispatched(at(2));
        marks.headers_received(at(9));
        marks.body_parsed(at(20));
        marks.worker_result_ready(at(31));
        let trace = |ui| {
            let mut t = Trace::new(Source::ChatSubmit, now).with_request_marks(None, marks.clone());
            t.ui_result_polled(at(ui));
            serde_json::to_value(t.finish(Outcome::SpeechMuted, at(ui))).unwrap()
        };
        for (ui, gap) in [(32, 1), (78, 47)] {
            let values = trace(ui);
            assert_eq!(values["http_dispatch_to_response_headers_ms"], 7);
            assert_eq!(values["http_response_headers_to_body_parsed_ms"], 11);
            assert_eq!(values["worker_result_ready_to_ui_poll_ms"], gap);
        }
        assert!(trace(30)["worker_result_ready_to_ui_poll_ms"].is_null());
    }

    #[test]
    fn comparable_model_wait_ignores_failure_interruption_and_audio() {
        let now = Instant::now();
        let mut t = Trace::new(Source::ChatSubmit, now).with_comparison_cohort("opaque".into());
        t.llm_started(now + Duration::from_millis(10));
        t.model_terminal = Some(now + Duration::from_millis(29));
        let epoch = t.interrupt_epoch;
        let wall = t.wall_clock + Duration::from_millis(300);
        let observed = now + Duration::from_millis(300);
        t.model_outcome = Some(ModelOutcome::Cancelled);
        assert_eq!(t.comparable_model_wait_at(observed, wall, epoch), None);
        t.model_outcome = Some(ModelOutcome::Accepted);
        t.speech_started(now + Duration::from_millis(50), "fake");
        t.output_observed(now + Duration::from_millis(285));
        assert_eq!(t.comparable_model_wait_at(observed, wall, epoch), Some(("opaque", 19)));
        assert_eq!(t.comparable_model_wait_at(observed, wall, epoch.wrapping_add(1)), None);
        assert_eq!(t.comparable_model_wait_at(observed, wall + Duration::from_secs(3), epoch), None);
    }

    #[test]
    fn reconcile_v0225_control_tags_do_not_backdate_meaningful_text() {
        use super::super::ollama_ndjson::{Ndjson, Observations};
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let obs = Arc::new(Observations::default());
        let mut parser = Ndjson::new(2048);
        let stop = AtomicBool::new(false);
        for (ms, text) in [(8, "<exp"), (12, "ression>happy</expression>"), (16, "　"), (35, "答え")] {
            let line = serde_json::json!({"message":{"content":text},"done":false}).to_string() + "\n";
            parser.push_at(line.as_bytes(), &stop, &obs, at(ms)).unwrap();
            if ms < 35 { assert!(obs.first_meaningful_text.get().is_none()); }
        }
        let mut trace = Trace::new(Source::ChatSubmit, t).with_model_stream(Some(obs));
        trace.llm_started(at(5));
        let sample = trace.finish(Outcome::SpeechMuted, at(40));
        assert_eq!(sample.llm_start_to_first_model_text_ms, Some(3));
        assert_eq!(sample.llm_start_to_first_meaningful_candidate_ms, Some(30));
    }

    fn fixed_repair_sample(repair_ms: u64, first_ms: u64) -> Sample {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let marks = Arc::new(RequestMarks::default());
        marks.worker_started(at(1));
        marks.dispatched(at(2));
        marks.headers_received(at(5));
        marks.body_parsed(at(2 + first_ms));
        marks.attempt_started(1, at(2));
        marks.candidate_received(1, at(2 + first_ms));
        let retry = 2 + first_ms + 5;
        marks.attempt_started(2, at(retry));
        marks.candidate_received(2, at(retry + repair_ms));
        marks.validated(at(retry + repair_ms + 6), Some(2));
        let mut trace = Trace::new(Source::ChatSubmit, t).with_request_marks(None, marks);
        trace.model_outcome = Some(ModelOutcome::Accepted);
        let end = retry + repair_ms + 10;
        let wall = trace.wall_clock + Duration::from_millis(end);
        let epoch = trace.interrupt_epoch;
        trace.finish_at(Outcome::SpeechMuted, at(end), wall, epoch)
    }

    #[test]
    fn reconcile_v0226_repair_wait_separate_from_transport_and_validation() {
        let base = fixed_repair_sample(20, 16);
        let slow = fixed_repair_sample(120, 16);
        assert_eq!(base.first_candidate_received_to_validation_finished_ms, Some(31));
        assert_eq!(slow.first_candidate_received_to_validation_finished_ms, Some(131));
        assert_eq!(base.repair_wait_ms, Some(20));
        assert_eq!(slow.repair_wait_ms, Some(120));
        assert_eq!(base.validation_excluding_repair_ms, Some(11));
        assert_eq!(slow.validation_excluding_repair_ms, Some(11));
        assert_eq!(base.http_dispatch_to_response_headers_ms, slow.http_dispatch_to_response_headers_ms);
        assert_eq!(base.http_response_headers_to_body_parsed_ms, slow.http_response_headers_to_body_parsed_ms);
    }

    #[test]
    fn reconcile_v0227_discarded_attempt_cannot_relabel_accepted_candidate() {
        for first_ms in [16, 160] {
            let s = fixed_repair_sample(32, first_ms);
            assert_eq!(s.accepted_model_attempt, Some(2));
            assert_eq!(s.accepted_model_attempt_to_candidate_ms, Some(32));
            assert_eq!(s.http_response_headers_to_body_parsed_ms, Some((first_ms - 3).into()));
        }
    }

    #[test]
    fn reconcile_v0228_resume_epoch_inside_turn_is_interrupted() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        for (epoch_offset, expected) in [(0, ClockScope::NoInterruptionObserved), (1, ClockScope::Interrupted)] {
            let mut trace = Trace::new(Source::ChatSubmit, t).with_comparison_cohort("fixture".into());
            trace.llm_started(at(10));
            trace.model_outcome = Some(ModelOutcome::Accepted);
            trace.model_terminal = Some(at(35));
            let wall = trace.wall_clock + Duration::from_millis(40);
            let epoch = trace.interrupt_epoch.wrapping_add(epoch_offset);
            assert_eq!(trace.comparable_model_wait_at(at(40), wall, epoch).map(|(_, ms)| ms),
                if epoch_offset == 0 { Some(25) } else { None });
            let sample = trace.finish_at(Outcome::SpeechMuted, at(40), wall, epoch);
            assert_eq!(sample.clock_scope, expected);
            assert_eq!(sample.submit_to_model_terminal_ms, Some(35));
        }
    }

    #[test]
    fn validation_and_accepted_attempt_do_not_relabel_first_attempt() {
        let t = Instant::now();
        let at = |n| t + Duration::from_millis(n);
        let marks = Arc::new(RequestMarks::default());
        marks.worker_started(at(1));
        marks.dispatched(at(2));
        marks.headers_received(at(5));
        marks.attempt_started(1, at(2));
        marks.candidate_received(1, at(18));
        marks.attempt_started(2, at(23));
        marks.candidate_received(2, at(55));
        marks.validated(at(61), Some(2));
        let mut trace = Trace::new(Source::ChatSubmit, t).with_request_marks(None, marks.clone());
        trace.model_outcome(ModelOutcome::Accepted);
        let s = trace.finish(Outcome::SpeechMuted, at(65));
        assert_eq!(s.http_dispatch_to_response_headers_ms, Some(3));
        assert_eq!(
            s.first_candidate_received_to_validation_finished_ms,
            Some(43)
        );
        assert_eq!(s.repair_wait_ms, Some(32));
        assert_eq!(s.validation_excluding_repair_ms, Some(11));
        assert_eq!(s.accepted_model_attempt, Some(2));
        assert_eq!(s.accepted_model_attempt_to_candidate_ms, Some(32));
        let mut cancelled = Trace::new(Source::ChatSubmit, t).with_request_marks(None, marks);
        cancelled.model_outcome(ModelOutcome::Cancelled);
        assert!(
            cancelled
                .finish(Outcome::ReplyCancelled, at(65))
                .accepted_model_attempt
                .is_none()
        );
    }

    #[test]
    fn lifecycle_or_clock_discontinuity_is_distinct_from_slow_execution() {
        let t = Instant::now();
        let wall = SystemTime::now();
        assert_eq!(
            clock_scope(
                t,
                t + Duration::from_secs(90),
                wall,
                wall + Duration::from_secs(90),
                4,
                4
            ),
            ClockScope::NoInterruptionObserved
        );
        assert_eq!(
            clock_scope(
                t,
                t + Duration::from_secs(90),
                wall,
                wall + Duration::from_secs(90),
                4,
                5
            ),
            ClockScope::Interrupted
        );
        assert_eq!(
            clock_scope(
                t,
                t + Duration::from_secs(4),
                wall,
                wall + Duration::from_secs(90),
                4,
                4
            ),
            ClockScope::Discontinuous
        );
    }

    #[test]
    fn splits_a_chat_turn_and_keeps_the_first_observation() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut x = Trace::new(Source::ChatSubmit, t);
        x.llm_started(at(10));
        x.reply_ready(at(500));
        x.speech_started(at(510), "macos_say");
        x.output_observed(at(910));
        x.output_observed(at(1000));
        let sample = x.finish(Outcome::OutputObserved, at(1300));
        assert_eq!(sample.tts_route, Some("macos_say"));
        assert_eq!(sample.submit_to_llm_start_ms, Some(10));
        assert_eq!(sample.llm_start_to_reply_ready_ms, Some(490));
        assert_eq!(sample.reply_ready_to_tts_start_ms, Some(10));
        assert_eq!(sample.tts_start_to_output_observed_ms, Some(400));
        assert_eq!(sample.start_to_output_observed_ms, Some(910));
    }

    #[test]
    fn muted_reply_does_not_claim_audio() {
        let t = Instant::now();
        let mut x = Trace::new(Source::ChatSubmit, t);
        x.llm_started(t);
        x.reply_ready(t);
        let sample = x.finish(Outcome::SpeechMuted, t);
        assert_eq!(sample.llm_start_to_reply_ready_ms, Some(0));
        assert_eq!(sample.start_to_output_observed_ms, None);
        assert_eq!(sample.tts_start_to_output_observed_ms, None);
    }

    #[test]
    fn script_path_has_no_llm_and_no_output_is_not_zero_latency() {
        let t = Instant::now();
        let mut x = Trace::new(Source::DialogueQueue, t);
        x.output_observed(t);
        x.speech_started(t, "fixture");
        let sample = x.finish(Outcome::OutputNotObserved, t);
        assert_eq!(sample.llm_start_to_reply_ready_ms, None);
        assert_eq!(sample.start_to_output_observed_ms, None);
    }

    #[test]
    fn internal_stop_flag_never_turns_failure_into_user_cancellation() {
        assert!(matches!(
            SpeechTerminal::Failed.outcome(true, true),
            Outcome::SpeechFailed
        ));
        assert!(matches!(
            SpeechTerminal::Cancelled.outcome(false, false),
            Outcome::SpeechCancelled
        ));
        assert!(matches!(
            SpeechTerminal::Completed.outcome(true, true),
            Outcome::SpeechCancelled
        ));
        assert!(matches!(
            SpeechTerminal::Completed.outcome(false, true),
            Outcome::OutputObserved
        ));
        assert!(matches!(
            SpeechTerminal::Completed.outcome(false, false),
            Outcome::OutputNotObserved
        ));
    }

    #[test]
    fn accepted_unedited_transcript_contributes_stt_and_human_wait_separately() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut draft = DraftMarks::default();
        draft.transcribed(Some(t), at(150), false);
        let mark = draft.take_draft();
        assert!(draft.take_draft().is_none());
        let mut trace = Trace::new(Source::ChatSubmit, at(1150)).with_transcription(mark);
        trace.speech_started(at(1300), "fixture");
        trace.output_observed(at(1410));
        let sample = trace.finish(Outcome::OutputObserved, at(1610));
        assert_eq!(sample.stt_start_to_completion_observed_ms, Some(150));
        assert_eq!(sample.stt_completion_observed_to_submit_ms, Some(1000));
        assert_eq!(sample.start_to_output_observed_ms, Some(260));
    }

    #[test]
    fn edited_drafts_and_discarded_candidates_do_not_inherit_stt() {
        let t = Instant::now();
        let mut draft = DraftMarks::default();
        draft.transcribed(Some(t), t, false);
        draft.edited();
        assert!(draft.take_draft().is_none());
        draft.transcribed(Some(t), t, true);
        assert!(draft.take_draft().is_none());
        draft.discard_candidate();
        draft.replace_with_candidate();
        assert!(draft.take_draft().is_none());
        draft.transcribed(None, t, true);
        draft.replace_with_candidate();
        let sample = Trace::new(Source::ChatSubmit, t)
            .with_transcription(draft.take_draft())
            .finish(Outcome::SpeechMuted, t);
        assert_eq!(sample.stt_start_to_completion_observed_ms, None);
        assert_eq!(sample.stt_completion_observed_to_submit_ms, Some(0));
    }

    #[test]
    fn reconcile_v0223_confirmed_input_submit_worker_dispatch_are_separate() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let marks = Arc::new(RequestMarks::default());
        marks.worker_started(at(30));
        marks.dispatched(at(55));
        let sample = Trace::new(Source::ChatSubmit, at(10))
            .with_request_marks(Some(t), marks).finish(Outcome::SpeechMuted, at(70));
        assert_eq!(sample.confirmed_input_to_submit_ms, Some(10));
        assert_eq!(sample.submit_to_llm_worker_start_ms, Some(20));
        assert_eq!(sample.llm_worker_start_to_http_dispatch_ms, Some(25));
        assert_eq!(sample.http_dispatch_to_response_headers_ms, None);
        let missing = Trace::new(Source::ChatSubmit, t)
            .with_request_marks(None, Arc::new(RequestMarks::default()))
            .finish(Outcome::SpeechMuted, at(5));
        assert_eq!(missing.confirmed_input_to_submit_ms, None);
        assert_eq!(missing.submit_to_llm_worker_start_ms, None);
        assert_eq!(missing.llm_worker_start_to_http_dispatch_ms, None);
    }

    #[test]
    fn regressing_observation_time_does_not_create_false_zeroes() {
        let t = Instant::now();
        let mut x = Trace::new(Source::DialogueQueue, t + Duration::from_millis(100));
        x.speech_started(t + Duration::from_millis(100), "fixture");
        x.output_observed(t);
        let sample = x.finish(Outcome::SpeechFailed, t);
        assert_eq!(sample.start_to_output_observed_ms, None);
        assert_eq!(sample.tts_start_to_output_observed_ms, None);
        assert_eq!(sample.start_to_terminal_ms, None);
    }
}

#[cfg(test)]
mod stream_stage_acceptance {
    use super::*;
    use super::super::ollama_ndjson::{Ndjson, Observations, StreamError};

    #[test]
    fn v0636_delaying_ui_does_not_inflate_transport_and_delaying_model_does_not_inflate_ui() {
        let start = Instant::now();
        let staged = |model: u64, ui: u64| {
            let at = |ms| start + Duration::from_millis(ms);
            let observations = Observations::with_provisional(true);
            let mut parser = Ndjson::new(2048);
            let cancel = AtomicBool::new(false);
            parser.push_at(b"{\"message\":{\"content\":\"fixture\"},\"done\":false}\n", &cancel, &observations, at(20 + model)).unwrap();
            assert!(observations.provisional().is_some());
            observations.preview_consumed(at(20 + model + ui));
            FirstContentTiming::from_marks(StreamRoute::OllamaNdjson, Some(at(20)),
                observations.first_meaningful_text.get().copied(),
                observations.first_preview_ready.get().copied(),
                observations.first_preview_consumed.get().copied(),
                false)
        };
        assert_eq!(staged(30, 15).dispatch_to_first_body_ms, Some(30));
        assert_eq!(staged(30, 90).dispatch_to_first_body_ms, Some(30));
        assert_eq!(staged(30, 90).preview_available_to_ui_consume_ms, Some(90));
        assert_eq!(staged(200, 15).preview_available_to_ui_consume_ms, Some(15));
        assert_eq!(staged(200, 15).dispatch_to_first_body_ms, Some(200));
        assert_eq!(staged(200, 15).receipt_to_preview_available_ms, Some(0));
    }

    #[test]
    fn v0637_empty_and_whitespace_frames_do_not_start_first_content_clock() {
        let origin = Instant::now();
        let at = |ms| origin + Duration::from_millis(ms);
        let obs = Observations::default();
        let mut reader = Ndjson::new(2048);
        let never_cancel = AtomicBool::new(false);
        for (i, fixture) in [
            b"{\"message\":{\"content\":\"\"},\"done\":false}\n".as_slice(),
            b"{\"message\":{\"content\":\" \\t\"},\"done\":false}\n".as_slice(),
            b"{\"message\":{\"content\":\"word\"},\"done\":false}\n".as_slice(),
        ].into_iter().enumerate() {
            reader.push_at(fixture, &never_cancel, &obs, at(i as u64 * 10)).unwrap();
            if i < 2 { assert!(obs.first_meaningful_text.get().is_none()); }
        }
        assert_eq!(obs.first_text.get(), Some(&at(20)));
        assert_eq!(obs.first_meaningful_text.get(), Some(&at(20)));
        assert_eq!(obs.empty_body_frames.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn v0638_failures_before_and_after_meaningful_content_are_distinct_and_content_free() {
        let origin = Instant::now();
        for with_content in [false, true] {
            let obs = Arc::new(Observations::default());
            let request = Arc::new(RequestMarks::default());
            request.dispatched(origin);
            if with_content {
                Ndjson::new(2048).push_at(b"{\"message\":{\"content\":\"generated marker\"},\"done\":false}\n",
                    &AtomicBool::new(false), &obs, origin + Duration::from_millis(10)).unwrap();
            }
            obs.record_failure(StreamError::Transport);
            let mut trace = Trace::new(Source::ChatSubmit, origin)
                .with_request_marks(None, request).with_model_stream(Some(obs));
            trace.model_outcome(ModelOutcome::RequestFailed);
            let report = trace.finish(Outcome::ReplyFailed, origin + Duration::from_millis(30));
            let obs = report.first_content_timing.unwrap();
            assert_eq!(obs.failure_phase, Some(if with_content {
                StreamTermination::InterruptedAfterContent
            } else { StreamTermination::FailedBeforeContent }));
            assert_eq!(obs.dispatch_to_first_body_ms, with_content.then_some(10));
            assert!(!serde_json::to_string(&report).unwrap().contains("generated marker"));
        }
    }

    #[test]
    fn v0639_delayed_adoption_grows_only_wait_not_worker_recognition() {
        let origin = Instant::now();
        let at = |ms| origin + Duration::from_millis(ms);
        let adopt = |delay: u64| {
            let mut draft = DraftMarks::default();
            draft.transcribed_with_recognition(Some(origin), at(500), true, Some(180));
            draft.replace_with_candidate_at(at(500 + delay));
            let receipt = draft.take_adoption_receipt().unwrap();
            assert!(draft.take_adoption_receipt().is_none());
            let report = Trace::new(Source::ChatSubmit, at(1700))
                .with_transcription(draft.take_draft()).finish(Outcome::SpeechMuted, at(1800));
            assert_eq!(report.stt_recognition_process_ms, Some(180));
            assert_eq!(report.stt_start_to_completion_observed_ms, Some(500));
            assert_eq!(report.stt_candidate_observed_to_adopted_ms, Some(u128::from(delay)));
            (receipt.recognition_process_ms, receipt.candidate_observed_to_adopted_ms)
        };
        assert_eq!(adopt(20), (Some(180), 20));
        assert_eq!(adopt(1020), (Some(180), 1020));
    }
}

#[cfg(test)]
#[test]
fn v0640_only_direct_unedited_transcript_marks_join_reply_latency() {
    let t = Instant::now();
    let mut direct = DraftMarks::default();
    direct.transcribed_with_recognition(Some(t), t, true, Some(10));
    direct.replace_with_candidate_at(t);
    assert!(direct.take_draft().is_some());
    let mut edited = DraftMarks::default();
    edited.transcribed_with_recognition(Some(t), t, true, Some(10));
    edited.replace_with_candidate_at(t);
    assert!(edited.take_adoption_receipt().is_some());
    edited.edited();
    assert!(edited.take_draft().is_none());
    let mut selection = DraftMarks::default();
    selection.transcribed_with_recognition(Some(t), t, true, Some(10));
    selection.note_candidate_adopted_at(t);
    selection.edited();
    assert!(selection.take_adoption_receipt().is_some());
    assert!(selection.take_draft().is_none());
    selection.discard_candidate();
    assert!(selection.take_adoption_receipt().is_none());
}
