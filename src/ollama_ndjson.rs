//! Bounded Ollama NDJSON accumulation for the explicit loopback experiment.
//! Incremental text is observed here, never sent to TTS or accepted as a reply.
use serde::Deserialize;
use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub(super) const PREVIEW_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Preview {
    text: String,
    updated_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum SentenceDecision {
    Boundary = 1,
    PunctuationWithoutBody = 2,
    UnsupportedPrefix = 3,
    WindowExhausted = 4,
    NoBoundary = 5,
    NoText = 6,
    Interrupted = 7,
}

#[derive(Clone, Copy)]
pub(super) struct BodyProgress {
    first: Instant,
    pub(super) last: Instant,
    count: usize,
    initial_count: usize,
}

impl BodyProgress {
    pub(super) fn chars_per_second(self) -> Option<u64> {
        let span = self.last.checked_duration_since(self.first)?.as_nanos();
        if span == 0 { return None; }
        let chars = self.count.checked_sub(self.initial_count)? as u128;
        let rate = chars.checked_mul(1_000_000_000)?.checked_div(span)?;
        // Integer lexical characters/sec, bounded for display and CSV.
        u64::try_from(rate).ok().filter(|value| *value <= 1_000_000)
    }
}

#[derive(Default)]
struct BodyProbe {
    in_tag: bool,
    tag: String,
    truncated: bool,
    inside: Option<&'static str>,
}

impl BodyProbe {
    fn push(&mut self, delta: &str) -> usize {
        let mut lexical = 0;
        for ch in delta.chars() {
            if ch == '<' {
                self.in_tag = true;
                self.tag.clear();
                self.truncated = false;
            } else if self.in_tag && ch == '>' {
                if !self.truncated {
                    match (self.inside, self.tag.as_str()) {
                        (None, "think") => self.inside = Some("/think"),
                        (None, "expression") => self.inside = Some("/expression"),
                        (Some(close), tag) if close == tag => self.inside = None,
                        _ => {}
                    }
                }
                self.in_tag = false;
            } else if self.in_tag {
                if self.tag.len() + ch.len_utf8() <= 16 { self.tag.push(ch); }
                else { self.truncated = true; }
            } else if self.inside.is_none() && ch.is_alphanumeric() {
                lexical += 1;
            }
        }
        lexical
    }
}

#[derive(Default)]
pub(super) struct Observations {
    pub(super) first_text: OnceLock<Instant>,
    pub(super) first_meaningful_text: OnceLock<Instant>,
    pub(super) first_preview_ready: OnceLock<Instant>,
    pub(super) first_preview_consumed: OnceLock<Instant>,
    pub(super) provider_load: OnceLock<super::reply_comparison::ReportedLoad>,
    pub(super) empty_body_frames: AtomicU64,
    pub(super) blank_lines: AtomicU64,
    provisional: Mutex<Option<Preview>>,
    failure: OnceLock<StreamError>,
    pub(super) first_plain_sentence: OnceLock<Instant>,
    response_headers: OnceLock<Instant>,
    finished: OnceLock<Instant>,
    response_bound: AtomicBool,
    sentence_decision: OnceLock<SentenceDecision>,
    body_progress: Mutex<Option<BodyProgress>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReceivePhase {
    BeforeHeaders,
    WaitingForText,
    ReceivingText,
}

impl ReceivePhase {
    pub(super) fn label(self, timed_out: bool, language: super::UiLanguage) -> &'static str {
        let (ja, en) = match (self, timed_out) {
            (Self::BeforeHeaders, false) => ("ローカルAI: HTTP応答を待っています", "Local AI: waiting for HTTP response"),
            (Self::WaitingForText, false) => ("ローカルAI: 最初の本文を待っています", "Local AI: waiting for the first reply text"),
            (Self::ReceivingText, false) => ("ローカルAI: 回答を受信中です", "Local AI: receiving reply text"),
            (Self::BeforeHeaders, true) => ("ローカルAI: HTTP応答前に時間切れ", "Local AI: timed out before HTTP response"),
            (Self::WaitingForText, true) => ("ローカルAI: 本文が届く前に時間切れ", "Local AI: timed out before reply text"),
            (Self::ReceivingText, true) => ("ローカルAI: 受信完了前に時間切れ", "Local AI: timed out before reception completed"),
        };
        language.text(ja, en)
    }
}

impl Observations {
    pub(super) fn with_provisional(enabled: bool) -> Self {
        Self {
            provisional: Mutex::new(enabled.then(Preview::default)),
            ..Self::default()
        }
    }

    fn update_provisional(&self, text: &str, now: Instant) {
        if let Ok(mut slot) = self.provisional.lock()
            && let Some(visible) = slot.as_mut()
            && visible.updated_at.is_none_or(|last| now.saturating_duration_since(last) >= PREVIEW_INTERVAL)
        {
            visible.text = provisional_body_prefix(text);
            visible.updated_at = Some(now);
            if !visible.text.trim().is_empty() {
                let _ = self.first_preview_ready.set(now);
            }
        }
    }
    pub(super) fn provisional(&self) -> Option<String> {
        self.provisional
            .lock()
            .ok()?
            .as_ref()
            .filter(|preview| !preview.text.is_empty())
            .map(|preview| preview.text.clone())
    }
    pub(super) fn preview_consumed(&self, now: Instant) {
        if self.first_preview_ready.get().is_some_and(|ready| now >= *ready) {
            let _ = self.first_preview_consumed.set(now);
        }
    }

    pub(super) fn clear_provisional(&self) {
        if let Ok(mut slot) = self.provisional.lock() {
            *slot = None;
        }
    }

    pub(super) fn preview_active(&self) -> bool {
        self.provisional.lock().is_ok_and(|slot| slot.is_some())
    }

    pub(super) fn record_failure(&self, error: StreamError) -> StreamError {
        let _ = self.failure.set(error);
        self.clear_provisional();
        error
    }

    pub(super) fn failure(&self) -> Option<StreamError> {
        self.failure.get().copied()
    }

    fn record_body_progress(&self, count: usize, now: Instant) {
        if count == 0 { return; }
        if let Ok(mut slot) = self.body_progress.lock() {
            match slot.as_mut() {
                None => *slot = Some(BodyProgress { first: now, last: now, count, initial_count: count }),
                Some(progress) if now >= progress.last => {
                    progress.last = now;
                    progress.count = progress.count.saturating_add(count);
                    if progress.last == progress.first {
                        progress.initial_count = progress.initial_count.saturating_add(count);
                    }
                }
                Some(_) => {}
            }
        }
    }

    pub(super) fn body_progress(&self) -> Option<BodyProgress> {
        *self.body_progress.lock().ok()?
    }

    pub(super) fn sentence_decision(&self) -> Option<SentenceDecision> {
        if self.failure.get().is_some() { Some(SentenceDecision::Interrupted) }
        else { self.sentence_decision.get().copied() }
    }

    pub(super) fn response_headers_received(&self) {
        self.response_headers.get_or_init(Instant::now);
    }

    fn receive_finished(&self) {
        self.finished.get_or_init(Instant::now);
    }

    pub(super) fn complete_observed(&self) -> bool {
        self.finished.get().is_some()
    }

    pub(super) fn receive_phase(&self) -> Option<ReceivePhase> {
        if self.finished.get().is_some() {
            None
        } else if self.first_meaningful_text.get().is_some() {
            Some(ReceivePhase::ReceivingText)
        } else if self.response_headers.get().is_some() {
            Some(ReceivePhase::WaitingForText)
        } else {
            Some(ReceivePhase::BeforeHeaders)
        }
    }
}

#[derive(Deserialize)]
struct Frame {
    #[serde(default)]
    message: Option<Message>,
    #[serde(default)]
    done: Option<bool>,
    #[serde(default, rename = "choices", deserialize_with = "present_field")]
    choices_seen: bool,
    #[serde(default)]
    load_duration: super::reply_comparison::ReportedLoad,
    #[serde(default)]
    done_reason: Option<serde_json::Value>,
    #[serde(default)]
    error: Option<serde_json::Value>,
}

fn present_field<'de, D: serde::Deserializer<'de>>(de: D) -> Result<bool, D::Error> {
    let _ = serde::de::IgnoredAny::deserialize(de)?;
    Ok(true)
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    content: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StreamError {
    Cancelled,
    TooLarge,
    LineTooLarge,
    TrailingData,
    InvalidFrame,
    NonStreamingFrame,
    ResponseAlreadyBound,
    ChoicesFrame,
    EmptyReply,
    ServerError,
    Transport,
    OutputLimit,
    Incomplete,
}

impl StreamError {
    pub(super) fn terminal_label(self) -> Option<&'static str> {
        match self {
            Self::Cancelled => Some("ローカルAI: 端末側で中止"),
            Self::Transport | Self::Incomplete => Some("ローカルAI: 通信・受信が中断"),
            Self::ServerError => Some("ローカルAI: サーバーが生成を中断"),
            Self::OutputLimit => Some("ローカルAI: 出力上限で終了"),
            _ => None,
        }
    }

    pub(super) fn message(&self) -> &'static str {
        match self {
            Self::Cancelled => "回答を中止しました。",
            Self::TooLarge => "Ollama逐次応答の総受信量が上限を超えました。",
            Self::LineTooLarge => "Ollama逐次応答の1行が上限を超えました。",
            Self::TrailingData => {
                "Ollama逐次応答の完了後に余分なデータが届きました。取り込みません。"
            }
            Self::InvalidFrame => "Ollama逐次応答の形式が不正です。",
            Self::ResponseAlreadyBound => "以前の逐次応答に別の通信結果を連結できません。",
            Self::NonStreamingFrame => {
                "逐次受信中に完了フラグのない一括応答形式が届きました。自動で送り直しません。"
            }
            Self::ChoicesFrame => {
                "Ollama逐次受信中に互換APIの候補形式が届きました。採用せず、自動で送り直しません。"
            }
            Self::EmptyReply => "Ollama逐次応答は本文なしで終了しました。",
            Self::ServerError => "Ollamaが逐次応答中にエラーを返しました。",
            Self::Transport => "Ollamaとの通信が途中で切れました。",
            Self::OutputLimit => "Ollamaの出力上限で文章が途切れたため、採用しませんでした。",
            Self::Incomplete => "Ollama逐次応答が完了通知なしで終了しました。",
        }
    }
}

/// The full buffered Ollama JSON object can overlap a valid one-frame
/// NDJSON body. When present, explicit HTTP Content-Type disambiguates it.
pub(super) fn require_stream_content_type(content_type: Option<&str>) -> Result<(), StreamError> {
    let Some(kind) = content_type
        .and_then(|header| header.split(';').next())
        .map(str::trim)
    else {
        return Ok(());
    };
    if kind.eq_ignore_ascii_case("application/json") {
        return Err(StreamError::NonStreamingFrame);
    }
    if kind.eq_ignore_ascii_case("text/event-stream") {
        return Err(StreamError::InvalidFrame);
    }
    // Some intermediaries omit the type or label it generically; apply the
    // strict record-shape parser rather than silently falling back.
    Ok(())
}

#[test]
fn classifies_explicit_buffered_type_even_when_single_object_shape_overlaps() {
    assert_eq!(
        require_stream_content_type(Some("Application/JSON; charset=utf-8")),
        Err(StreamError::NonStreamingFrame)
    );
    assert_eq!(
        require_stream_content_type(Some("text/event-stream")),
        Err(StreamError::InvalidFrame)
    );
    assert_eq!(
        require_stream_content_type(Some("application/x-ndjson")),
        Ok(())
    );
    assert_eq!(require_stream_content_type(None), Ok(()));
}

const MAX_LINE_BYTES: usize = 64 * 1024;

/// The HTTP response owns a single reader. Dropping it does not release the
/// observation slot for a replacement response, and immediately scrubs preview.
pub(super) struct BoundResponse<'a> {
    parser: Option<Ndjson>,
    cancel: &'a AtomicBool,
    marks: &'a Observations,
}

impl<'a> BoundResponse<'a> {
    pub(super) fn begin(limit: usize, cancel: &'a AtomicBool, marks: &'a Observations) -> Result<Self, StreamError> {
        marks.response_bound.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| StreamError::ResponseAlreadyBound)?;
        marks.response_headers_received();
        Ok(Self { parser: Some(Ndjson::new(limit)), cancel, marks })
    }
    pub(super) fn push(&mut self, bytes: &[u8]) -> Result<(), StreamError> {
        self.parser.as_mut().ok_or(StreamError::ResponseAlreadyBound)?.push(bytes, self.cancel, self.marks)
    }
    pub(super) fn done(&self) -> bool {
        self.parser.as_ref().is_some_and(Ndjson::done)
    }
    pub(super) fn finish(mut self) -> Result<String, StreamError> {
        self.parser.take().ok_or(StreamError::ResponseAlreadyBound)?.finish(self.cancel, self.marks)
    }
}

impl Drop for BoundResponse<'_> {
    fn drop(&mut self) {
        self.marks.clear_provisional();
    }
}

pub(super) struct Ndjson {
    limit: usize,
    line_limit: usize,
    received: usize,
    current_line: Vec<u8>,
    text: String,
    sentence: SentenceProbe,
    body_probe: BodyProbe,
    terminal_error: Option<StreamError>,
    done: bool,
}

impl Ndjson {
    pub(super) fn new(limit: usize) -> Self {
        Self::with_limits(limit, MAX_LINE_BYTES)
    }

    fn with_limits(limit: usize, line_limit: usize) -> Self {
        Self {
            limit,
            line_limit,
            received: 0,
            current_line: Vec::new(),
            text: String::new(),
            sentence: SentenceProbe::default(),
            body_probe: BodyProbe::default(),
            terminal_error: None,
            done: false,
        }
    }

    pub(super) fn push(
        &mut self,
        bytes: &[u8],
        cancel: &AtomicBool,
        marks: &Observations,
    ) -> Result<(), StreamError> {
        self.push_at(bytes, cancel, marks, Instant::now())
    }

    pub(super) fn push_at(
        &mut self,
        bytes: &[u8],
        cancel: &AtomicBool,
        marks: &Observations,
        now: Instant,
    ) -> Result<(), StreamError> {
        if let Some(error) = self.terminal_error {
            return Err(error);
        }
        let accepted = self.ingest(bytes, cancel, marks, now);
        if let Err(error) = accepted {
            self.terminal_error = Some(error);
            marks.record_failure(error);
        }
        accepted
    }

    fn ingest(
        &mut self,
        bytes: &[u8],
        cancel: &AtomicBool,
        marks: &Observations,
        now: Instant,
    ) -> Result<(), StreamError> {
        if cancel.load(Ordering::Acquire) {
            return Err(StreamError::Cancelled);
        }
        self.received = self.received.saturating_add(bytes.len());
        if self.received > self.limit {
            return Err(StreamError::TooLarge);
        }
        for part in bytes.split_inclusive(|&byte| byte == b'\n') {
            if self.done && part.iter().any(|byte| !byte.is_ascii_whitespace()) {
                return Err(StreamError::TrailingData);
            }
            let end = part.last() == Some(&b'\n');
            let payload = &part[..part.len().saturating_sub(usize::from(end))];
            if self.current_line.len().saturating_add(payload.len()) > self.line_limit {
                return Err(StreamError::LineTooLarge);
            }
            self.current_line.extend_from_slice(payload);
            if end {
                self.finish_line(cancel, marks, now)?;
            }
        }
        Ok(())
    }

    pub(super) fn done(&self) -> bool {
        self.done
    }

    fn finish_line(
        &mut self,
        cancel: &AtomicBool,
        marks: &Observations,
        now: Instant,
    ) -> Result<(), StreamError> {
        if cancel.load(Ordering::Acquire) {
            return Err(StreamError::Cancelled);
        }
        let line = std::mem::take(&mut self.current_line);
        if line.iter().all(u8::is_ascii_whitespace) {
            marks.blank_lines.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        if self.done {
            return Err(StreamError::TrailingData);
        }
        let frame: Frame = serde_json::from_slice(&line).map_err(|_| StreamError::InvalidFrame)?;
        if frame.error.is_some() {
            return Err(StreamError::ServerError);
        }
        if frame.choices_seen {
            return Err(StreamError::ChoicesFrame);
        }
        let done = frame.done.ok_or(StreamError::NonStreamingFrame)?;
        if frame.message.is_none() && !done {
            return Err(StreamError::InvalidFrame);
        }
        if frame
            .message
            .as_ref()
            .is_none_or(|message| message.content.trim().is_empty())
        {
            marks.empty_body_frames.fetch_add(1, Ordering::Relaxed);
        }
        if done && frame.done_reason.as_ref().and_then(serde_json::Value::as_str) == Some("length") {
            return Err(StreamError::OutputLimit);
        }
        if let Some(message) = frame.message {
            if !message.content.trim().is_empty() {
                let _ = marks.first_text.set(now);
            }
            self.text.push_str(&message.content);
            marks.record_body_progress(self.body_probe.push(&message.content), now);
            if marks.first_meaningful_text.get().is_none() && meaningful_text_prefix(&self.text) {
                let _ = marks.first_meaningful_text.set(now);
            }
            if !done && !message.content.is_empty() {
                marks.update_provisional(&self.text, now);
            }
            if self.sentence.push(&message.content) {
                let _ = marks.first_plain_sentence.set(now);
            }
            if let Some(reason) = self.sentence.decision {
                let _ = marks.sentence_decision.set(reason);
            }
        }
        if done {
            let _ = marks.provider_load.set(frame.load_duration);
        }
        self.done = done;
        if done {
            marks.clear_provisional();
        }
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        cancel: &AtomicBool,
        marks: &Observations,
    ) -> Result<String, StreamError> {
        marks.clear_provisional();
        if let Some(error) = self.terminal_error {
            return Err(error);
        }
        if cancel.load(Ordering::Acquire) {
            return Err(StreamError::Cancelled);
        }
        if !self.current_line.is_empty() {
            self.finish_line(cancel, marks, Instant::now()).map_err(|error| marks.record_failure(error))?;
        }
        if !self.done {
            return Err(marks.record_failure(StreamError::Incomplete));
        }
        let _ = marks.sentence_decision.set(if self.sentence.started {
            SentenceDecision::NoBoundary
        } else {
            SentenceDecision::NoText
        });
        let body = super::reply_markup::without_think(&self.text);
        if body.trim().is_empty() {
            return Err(StreamError::EmptyReply);
        }
        marks.receive_finished();
        Ok(body)
    }
}

fn provisional_body_prefix(text: &str) -> String {
    // Show at most 160 characters from at most 4 KiB of received source.
    // Remove known control spans, never show contents of incomplete spans,
    // and omit unknown tag tokens instead of turning markup into UI actions.
    let mut cap = text.len().min(4096);
    while !text.is_char_boundary(cap) {
        cap -= 1;
    }
    let visible = super::reply_markup::without_think(&text[..cap]);
    let mut remaining = visible.as_str();
    let mut body = String::new();
    while !remaining.is_empty() && body.chars().count() < 160 {
        if let Some(tail) = remaining.strip_prefix("<think>") {
            let Some((_, rest)) = tail.split_once("</think>") else {
                break;
            };
            remaining = rest;
        } else if let Some(tail) = remaining.strip_prefix("<expression>") {
            let Some((_, rest)) = tail.split_once("</expression>") else {
                break;
            };
            remaining = rest;
        } else if remaining.starts_with('<') {
            let Some((_, rest)) = remaining.split_once('>') else {
                break;
            };
            remaining = rest;
        } else {
            let Some(ch) = remaining.chars().next() else {
                break;
            };
            if !ch.is_control() || ch == '\n' {
                body.push(ch);
            }
            remaining = &remaining[ch.len_utf8()..];
        }
    }
    body.trim().to_owned()
}

const MAX_CANDIDATE_BYTES: usize = 360;

fn meaningful_text_prefix(text: &str) -> bool {
    // Analyze a bounded prefix only; incomplete controls do not become body text.
    // This is an observed alphabetic/numeric candidate, not a validated or spoken reply.
    let mut cutoff = text.len().min(2048);
    while !text.is_char_boundary(cutoff) {
        cutoff -= 1;
    }
    let mut text = &text[..cutoff];
    loop {
        text = text
            .trim_start_matches(|c: char| c.is_whitespace() || (!c.is_alphanumeric() && c != '<'));
        if let Some(tail) = text.strip_prefix("<expression>") {
            let Some((_, rest)) = tail.split_once("</expression>") else {
                return false;
            };
            text = rest;
        } else if let Some(tail) = text.strip_prefix("<think>") {
            let Some((_, rest)) = tail.split_once("</think>") else {
                return false;
            };
            text = rest;
        } else if let Some(tail) = text.strip_prefix('<') {
            let Some((tag, rest)) = tail.split_once('>') else {
                return false;
            };
            if !tag.is_empty() && tag.bytes().all(|c| c.is_ascii_alphabetic() || c == b'/') {
                text = rest;
            } else {
                return false;
            }
        } else {
            return text.chars().next().is_some_and(char::is_alphanumeric);
        }
    }
}

#[derive(Default)]
struct SentenceProbe {
    started: bool,
    examined_bytes: usize,
    decision: Option<SentenceDecision>,
    #[cfg(test)]
    inspected_chars: usize,
}
impl SentenceProbe {
    fn push(&mut self, delta: &str) -> bool {
        if self.decision.is_some() {
            return false;
        }
        for ch in delta.chars() {
            #[cfg(test)]
            {
                self.inspected_chars += 1;
            }
            if !self.started && ch.is_whitespace() {
                continue;
            }
            self.started = true;
            if self.examined_bytes >= MAX_CANDIDATE_BYTES {
                self.decision = Some(SentenceDecision::WindowExhausted);
                return false;
            }
            if matches!(ch, '。' | '！' | '？') {
                let accepted = self.examined_bytes > 0;
                self.decision = Some(if accepted { SentenceDecision::Boundary } else { SentenceDecision::PunctuationWithoutBody });
                return accepted;
            }
            if !matches!(ch, '、' | '・' | 'ー' | ' ' | '　')
                && !matches!(ch as u32, 0x3041..=0x3096 | 0x30A1..=0x30FA | 0x3400..=0x9FFF)
            {
                self.decision = Some(SentenceDecision::UnsupportedPrefix);
                return false;
            }
            self.examined_bytes += ch.len_utf8();
        }
        false
    }
}

// Reference algorithm kept for stepwise equivalence tests.
#[cfg(test)]
fn plain_sentence_prefix(text: &str) -> Option<&str> {
    // Experimental *candidate mark*, not an authorization to speak. Exclude
    // markup/quotes/numbered lists/URLs/emoji rather than guessing a boundary;
    // the complete reply is still validated by the normal guard.
    let text = text.trim_start();
    for (offset, c) in text.char_indices() {
        if offset >= MAX_CANDIDATE_BYTES {
            return None;
        }
        if matches!(c, '。' | '！' | '？') {
            return (offset > 0).then(|| &text[..offset + c.len_utf8()]);
        }
        if !matches!(c, '、' | '・' | 'ー' | ' ' | '　')
            && !matches!(c as u32, 0x3041..=0x3096 | 0x30A1..=0x30FA | 0x3400..=0x9FFF)
        {
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_progress_fixture_guarded_sentence_codes_are_finite_without_text() {
        let stop = AtomicBool::new(false);
        let run = |body: &str| {
            let obs = Observations::default();
            let mut parser = Ndjson::new(4096);
            let terminal = serde_json::json!({"done":true,"message":{"content":body}}).to_string() + "\n";
            parser.push(terminal.as_bytes(), &stop, &obs).unwrap();
            let _ = parser.finish(&stop, &obs);
            obs.sentence_decision()
        };
        for (body, reason) in [("はい。", SentenceDecision::Boundary), ("。", SentenceDecision::PunctuationWithoutBody),
            ("<think>PRIVATE</think>後です。", SentenceDecision::UnsupportedPrefix), ("次の", SentenceDecision::NoBoundary),
            ("", SentenceDecision::NoText)] {
            assert_eq!(run(body), Some(reason));
        }
        assert_eq!(run(&"文".repeat(140)), Some(SentenceDecision::WindowExhausted));
        let obs = Observations::default();
        let mut parser = Ndjson::new(4096);
        assert!(parser.push(b"{INVALID}\n", &stop, &obs).is_err());
        assert_eq!(obs.sentence_decision(), Some(SentenceDecision::Interrupted));
    }

    #[test]
    fn reply_progress_fixture_empty_frames_and_split_controls_do_not_move_clock_or_rate() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let stop = AtomicBool::new(false);
        let obs = Observations::default();
        let mut parser = Ndjson::new(4096);
        for (ms, content) in [(0, "初"), (100, "<th"), (110, "ink>PRIVATE"), (120, "</thi"),
            (130, "nk>"), (140, " "), (150, "<expression>happy</expression>"), (160, "。")] {
            let line = serde_json::json!({"done":false,"message":{"content":content}}).to_string() + "\n";
            parser.push_at(line.as_bytes(), &stop, &obs, at(ms)).unwrap();
            let progress = obs.body_progress().unwrap();
            assert_eq!(progress.last, at(0));
            assert_eq!(progress.chars_per_second(), None);
        }
        parser.push_at("{\"done\":false,\"message\":{\"content\":\"二三\"}}\n".as_bytes(), &stop, &obs, at(500)).unwrap();
        assert_eq!(obs.body_progress().unwrap().last, at(500));
        assert_eq!(obs.body_progress().unwrap().chars_per_second(), Some(4));
        parser.push_at(b"{\"done\":true}\n", &stop, &obs, at(1000)).unwrap();
        assert!(parser.finish(&stop, &obs).is_ok());
        assert_eq!(obs.body_progress().unwrap().last, at(500));
    }

    #[test]
    fn first_meaningful_candidate_follows_split_control_without_backdating() {
        let t = Instant::now();
        let at = |ms| t + std::time::Duration::from_millis(ms);
        let stop = AtomicBool::new(false);
        let marks = Observations::default();
        let mut parser = Ndjson::new(4096);
        for (timestamp, token) in [
            (2, "<exp"),
            (4, "ression>happy</expression>"),
            (7, "　"),
            (10, "答"),
            (17, "えです。"),
        ] {
            let line =
                serde_json::json!({"message":{"content":token},"done":false}).to_string() + "\n";
            parser
                .push_at(line.as_bytes(), &stop, &marks, at(timestamp))
                .unwrap();
            if timestamp < 10 {
                assert!(marks.first_meaningful_text.get().is_none());
            }
        }
        assert_eq!(marks.first_text.get(), Some(&at(2)));
        assert_eq!(marks.first_meaningful_text.get(), Some(&at(10)));
        assert!(!meaningful_text_prefix("<think>unfinished"));
        assert!(meaningful_text_prefix("<think>concealed</think>正文"));
    }

    #[test]
    fn reconcile_v0234_sentence_probe_cost_does_not_rescan_fixed_chunks() {
        for n in [8, 32, 160, 640] {
            let text = "文".repeat(n) + "。";
            let expected = plain_sentence_prefix(&text).is_some();
            let chars: Vec<char> = text.chars().collect();
            for stride in [1, 3, 17, 64] {
                let mut probe = SentenceProbe::default();
                let mut fired = false;
                let mut prefix = String::new();
                for fragment in chars.chunks(stride) {
                    let delta: String = fragment.iter().collect();
                    prefix.push_str(&delta);
                    fired |= probe.push(&delta);
                    assert_eq!(fired, plain_sentence_prefix(&prefix).is_some());
                }
                assert_eq!(fired, expected);
                assert!(probe.inspected_chars <= chars.len().min(MAX_CANDIDATE_BYTES / 3 + 1));
            }
        }
    }

    #[test]
    fn reply_comparison_sentence_probe_matches_prefix_reference_with_linear_work() {
        for text in [
            "　  一文です。後続です。",
            "1. こんにちは。",
            "「こんにちは。」",
            "<expression>neutral</expression>本文です。",
            "　　？！",
            &("あ".repeat(180) + "。"),
            &(" ".repeat(500) + "返事です。"),
        ] {
            let mut probe = SentenceProbe::default();
            let mut prefix = String::new();
            let mut fired = false;
            for ch in text.chars() {
                prefix.push(ch);
                let mut bytes = [0; 4];
                fired |= probe.push(ch.encode_utf8(&mut bytes));
                assert_eq!(
                    fired,
                    plain_sentence_prefix(&prefix).is_some(),
                    "{prefix:?}"
                );
            }
            assert!(probe.inspected_chars <= text.chars().count());
        }
    }

    #[test]
    fn reply_comparison_ollama_only_takes_typed_final_reported_load() {
        let cancel = AtomicBool::new(false);
        let marks = Observations::default();
        let mut parser = Ndjson::new(4096);
        parser
            .push(
                (serde_json::json!({"message":{"content":"本文"},"done":false,"load_duration":999})
                    .to_string() + "\n")
                    .as_bytes(),
                &cancel,
                &marks,
            )
            .unwrap();
        assert!(marks.provider_load.get().is_none());
        parser
            .push(
                (serde_json::json!({"done":true,"load_duration":0}).to_string() + "\n").as_bytes(),
                &cancel,
                &marks,
            )
            .unwrap();
        assert_eq!(marks.provider_load.get(), Some(&super::super::reply_comparison::ReportedLoad::Valid(0)));
    }

    #[test]
    fn v0304_stream_fragments_and_provider_reasoning_are_excluded() {
        let cancel = AtomicBool::new(false);
        let marks = Observations::default();
        let mut parser = Ndjson::new(8192);
        for content in ["<thi", "nk>hidden<think>nested</think>hidden", "</think>回答。", "<thi"] {
            let line = serde_json::json!({
                "message":{"content":content,"thinking":"secret","reasoning_content":"also secret"},
                "done":false
            }).to_string() + "\n";
            for chunk in line.as_bytes().chunks(7) {
                parser.push(chunk, &cancel, &marks).unwrap();
            }
        }
        parser.push(b"{\"done\":true}\n", &cancel, &marks).unwrap();
        assert_eq!(parser.finish(&cancel, &marks).unwrap(), "回答。");
        assert_eq!(provisional_body_prefix("<think>h<think>n</think>leak"), "");
    }

    #[test]
    fn reconcile_v0236_waiting_phase_ignores_blank_and_control_only_frames() {
        let cancel = AtomicBool::new(false);
        let marks = Observations::default();
        let mut parser = Ndjson::new(8192);
        marks.response_headers_received();
        for payload in ["   ", "　　", "<expression>happy</expression>", "\n", "   "] {
            let framed =
                serde_json::json!({"message":{"content":payload},"done":false}).to_string() + "\n";
            parser.push(framed.as_bytes(), &cancel, &marks).unwrap();
            assert_eq!(marks.receive_phase(), Some(ReceivePhase::WaitingForText));
            assert!(!marks.complete_observed());
        }
        assert!(marks.first_text.get().is_some());
        assert!(marks.first_meaningful_text.get().is_none());
        let terminal = serde_json::json!({"message":{"content":"正文"},"done":true}).to_string();
        parser.push(terminal.as_bytes(), &cancel, &marks).unwrap();
        assert_eq!(marks.receive_phase(), Some(ReceivePhase::WaitingForText)); // no LF yet
        let reply = parser.finish(&cancel, &marks).unwrap();
        assert!(reply.ends_with("正文"));
        assert_eq!(reply.matches("正文").count(), 1);
        assert!(marks.complete_observed());
    }

    #[test]
    fn reconcile_v0238_eof_without_lf_accepts_done_once_and_rejects_partial() {
        let stop = AtomicBool::new(false);
        let complete = "{\"done\":true,\"message\":{\"content\":\"雪\"}}";
        let unfinished = "{\"done\":false,\"message\":{\"content\":\"雪\"}}";
        let broken = complete.as_bytes();
        let snow = broken.iter().position(|&b| b == 0xe9).unwrap();
        for (bytes, expected) in [
            (complete.as_bytes(), Ok("雪".into())),
            (unfinished.as_bytes(), Err(StreamError::Incomplete)),
            (&broken[..snow+1], Err(StreamError::InvalidFrame)),
        ] {
            let marks = Observations::with_provisional(true);
            let mut bound = BoundResponse::begin(4096, &stop, &marks).unwrap();
            let split = bytes.len()/2;
            bound.push(&bytes[..split]).unwrap();
            bound.push(&bytes[split..]).unwrap();
            assert_eq!(bound.finish(), expected);
            assert_eq!(marks.complete_observed(), expected.is_ok());
            assert!(marks.provisional().is_none());
            assert!(matches!(BoundResponse::begin(4096, &stop, &marks), Err(StreamError::ResponseAlreadyBound)));
        }
    }

    #[test]
    fn reconcile_v0239_rejects_invalid_eof_and_wrong_protocol_without_partial_acceptance() {
        let cancel = AtomicBool::new(false);
        for (sample, expected) in [
            (br#"{"message":{"content":"buffered response without done"}}"#.as_slice(), StreamError::NonStreamingFrame),
            (br#"{"choices":[{"message":{"content":"first"}},{"message":{"content":"second"}}],"message":{"content":"mixed"},"done":true}"#.as_slice(), StreamError::ChoicesFrame),
            (br#"{"message":{"content":"incomplete record","#.as_slice(), StreamError::InvalidFrame),
            (&[b'{', 0xe3, 0x81][..], StreamError::InvalidFrame),
        ] {
            let marks = Observations::default();
            let mut parser = Ndjson::new(4096);
            parser.push(sample, &cancel, &marks).unwrap();
            assert_eq!(parser.finish(&cancel, &marks), Err(expected));
            assert!(!marks.complete_observed());
        }
        let marks = Observations::default();
        let mut parser = Ndjson::new(4096);
        parser
            .push(
                (serde_json::json!({"message":{"content":"　"},"done":false}).to_string() + "\n")
                    .as_bytes(),
                &cancel,
                &marks,
            )
            .unwrap();
        parser.push(br#"{"done":true}"#, &cancel, &marks).unwrap();
        assert_eq!(parser.finish(&cancel, &marks), Err(StreamError::EmptyReply));
        assert!(!marks.complete_observed());
    }

    #[test]
    fn reconcile_v0240_independently_bounds_line_and_aggregate_and_disallows_consumption_after_error() {
        let cancel = AtomicBool::new(false);
        let frame = serde_json::json!({"message":{"content":"字"},"done":false}).to_string() + "\n";
        let done = serde_json::json!({"done":true}).to_string();
        let marks = Observations::default();
        let mut good = Ndjson::with_limits(20 * frame.len() + done.len(), frame.len() - 1);
        for _ in 0..20 {
            good.push(frame.as_bytes(), &cancel, &marks).unwrap();
        }
        good.push(done.as_bytes(), &cancel, &marks).unwrap();
        assert_eq!(good.finish(&cancel, &marks).unwrap().chars().count(), 20);
        let mut line = Ndjson::with_limits(1024, 10);
        line.push(b"123456", &cancel, &marks).unwrap();
        assert_eq!(
            line.push(b"789ab", &cancel, &marks),
            Err(StreamError::LineTooLarge)
        );
        assert_eq!(line.finish(&cancel, &marks), Err(StreamError::LineTooLarge));
        let mut aggregate = Ndjson::with_limits(2 * frame.len(), frame.len());
        aggregate.push(frame.as_bytes(), &cancel, &marks).unwrap();
        aggregate.push(frame.as_bytes(), &cancel, &marks).unwrap();
        assert_eq!(
            aggregate.push(frame.as_bytes(), &cancel, &marks),
            Err(StreamError::TooLarge)
        );
    }

    #[test]
    fn dense_preview_ticks_are_bounded_without_dropping_final_text() {
        let stop = AtomicBool::new(false);
        let obs = Observations::with_provisional(true);
        let mut parser = Ndjson::new(65536);
        let start = Instant::now();
        let mut previous = None;
        let mut changes = 0;
        for n in 0..150 {
            parser.push_at(
                b"{\"done\":false,\"message\":{\"content\":\"x\"}}\n",
                &stop, &obs, start + Duration::from_millis(n),
            ).unwrap();
            let visible = obs.provisional();
            if visible != previous {
                changes += 1;
                previous = visible;
            }
        }
        assert_eq!(changes, 2);
        assert_eq!(obs.provisional().unwrap().len(), 101);
        parser.push(b"{\"done\":true}\n", &stop, &obs).unwrap();
        assert!(!obs.preview_active());
        assert_eq!(parser.finish(&stop, &obs).unwrap(), "x".repeat(150));
    }

    #[test]
    fn exact_terminal_length_is_rejected_with_or_without_final_newline() {
        let stop = AtomicBool::new(false);
        for (reason, rejected) in [(serde_json::json!("length"), true),
                                    (serde_json::json!("stop"), false),
                                    (serde_json::json!("future"), false),
                                    (serde_json::Value::Null, false)] {
            for lf in ["", "\n"] {
                let obs = Observations::with_provisional(true);
                let mut parser = Ndjson::new(4096);
                let first = serde_json::json!({"done":false,"message":{"content":"未確定"},"done_reason":"length"}).to_string() + "\n";
                parser.push(first.as_bytes(), &stop, &obs).unwrap();
                let terminal = serde_json::json!({"done":true,"done_reason":reason,"message":{"content":"です"}}).to_string() + lf;
                let result = parser.push(terminal.as_bytes(), &stop, &obs)
                    .and_then(|()| parser.finish(&stop, &obs));
                if rejected {
                    assert_eq!(result, Err(StreamError::OutputLimit));
                    assert_eq!(obs.failure(), Some(StreamError::OutputLimit));
                    assert!(!obs.complete_observed());
                } else {
                    assert_eq!(result.unwrap(), "未確定です");
                    assert_eq!(obs.failure(), None);
                }
                assert!(obs.provisional().is_none());
            }
        }
    }

    #[test]
    fn reconcile_v0241_nonbody_and_blank_frames_are_counted_without_advancing_body() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let stop = AtomicBool::new(false);
        let marks = Observations::default();
        let mut reader = Ndjson::new(4096);
        for (ms, line) in [(1, "\n"), (2, "{\"done\":false,\"message\":{\"thinking\":\"hidden\"}}\n"),
            (3, "{\"done\":false,\"message\":{\"content\":\"　\"}}\n")] {
            reader.push_at(line.as_bytes(), &stop, &marks, at(ms)).unwrap();
            assert!(marks.first_meaningful_text.get().is_none());
            assert!(marks.body_progress().is_none());
        }
        let body = "{\"done\":false,\"message\":{\"content\":\"雪です\"}}\n";
        reader.push_at(body.as_bytes(), &stop, &marks, at(12)).unwrap();
        reader.push_at(b"{\"done\":false,\"message\":{\"content\":\"\"}}\n", &stop, &marks, at(20)).unwrap();
        reader.push_at(b"\n", &stop, &marks, at(30)).unwrap();
        reader.push_at(b"{\"done\":true}\n", &stop, &marks, at(40)).unwrap();
        assert_eq!(marks.first_meaningful_text.get(), Some(&at(12)));
        assert_eq!(marks.blank_lines.load(Ordering::Relaxed), 2);
        assert_eq!(marks.empty_body_frames.load(Ordering::Relaxed), 4);
        let progress = marks.body_progress().unwrap();
        assert_eq!(progress.count, 3);
        assert_eq!(progress.last, at(12));
        assert_eq!(reader.finish(&stop, &marks).unwrap().trim(), "雪です");
    }

    #[test]
    fn all_byte_splits_keep_japanese_emoji_and_terminal_delta_without_reasoning() {
        let cancel = AtomicBool::new(false);
        let build = |value: serde_json::Value| value.to_string() + "\n";
        let wire = build(serde_json::json!({"done":false,"message":{"thinking":"INTERNAL"}}))
            + &build(serde_json::json!({"done":false,"message":{"content":"日本語🙂"}}))
            + &serde_json::json!({"done":true,"message":{"content":"終"}}).to_string();
        for cut in 0..=wire.len() {
            let observations = Observations::with_provisional(true);
            let mut parser = Ndjson::new(4096);
            parser
                .push(&wire.as_bytes()[..cut], &cancel, &observations)
                .unwrap();
            parser
                .push(&wire.as_bytes()[cut..], &cancel, &observations)
                .unwrap();
            assert_eq!(observations.empty_body_frames.load(Ordering::Relaxed), 1);
            if let Some(preview) = observations.provisional() {
                assert!(!preview.contains("INTERNAL"));
            }
            assert_eq!(parser.finish(&cancel, &observations).unwrap(), "日本語🙂終");
            assert!(observations.provisional().is_none());
        }
    }

    #[test]
    fn reconcile_v0242_trailer_after_done_never_becomes_reply_even_when_split_or_missing_lf() {
        let cancel = AtomicBool::new(false);
        let terminal =
            serde_json::json!({"done":true,"message":{"content":"正規"}}).to_string() + "\n";
        let appended = serde_json::json!({"done":false,"message":{"content":"余分"}}).to_string();
        for cut in 0..terminal.len() {
            let marks = Observations::with_provisional(true);
            let mut parser = Ndjson::new(4096);
            parser
                .push(&terminal.as_bytes()[..cut], &cancel, &marks)
                .unwrap();
            let rest = &terminal.as_bytes()[cut..];
            let mixed = [rest, appended.as_bytes()].concat();
            assert_eq!(
                parser.push(&mixed, &cancel, &marks),
                Err(StreamError::TrailingData)
            );
            assert_eq!(
                parser.finish(&cancel, &marks),
                Err(StreamError::TrailingData)
            );
            assert!(marks.provisional().is_none() && !marks.complete_observed());
        }
    }

    #[test]
    fn observes_only_current_unfinished_request_phase() {
        let cancel = AtomicBool::new(false);
        let request = Observations::default();
        assert_eq!(request.receive_phase(), Some(ReceivePhase::BeforeHeaders));
        request.response_headers_received();
        assert_eq!(request.receive_phase(), Some(ReceivePhase::WaitingForText));
        let mut parser = Ndjson::new(4096);
        parser
            .push(
                b"{\"message\":{\"content\":\" hi \"},\"done\":false}\n",
                &cancel,
                &request,
            )
            .unwrap();
        let phase = request.receive_phase().unwrap();
        assert_eq!(phase, ReceivePhase::ReceivingText);
        assert_ne!(phase.label(true, super::super::UiLanguage::Japanese), phase.label(false, super::super::UiLanguage::Japanese));
        request.receive_finished();
        assert_eq!(request.receive_phase(), None);
        assert_eq!(
            Observations::default().receive_phase(),
            Some(ReceivePhase::BeforeHeaders)
        );
    }

    #[test]
    fn sees_first_text_then_complete_sentence_before_final_frame() {
        let cancel = AtomicBool::new(false);
        let marks = Observations::default();
        let mut parser = Ndjson::new(4096);
        let first = "{\"message\":{\"content\":\"こんにちは\"},\"done\":false}\n".as_bytes();
        let mid_utf8 = first.iter().position(|&b| b == 0xe3).unwrap() + 1;
        parser.push(&first[..mid_utf8], &cancel, &marks).unwrap();
        assert!(marks.first_text.get().is_none());
        parser.push(&first[mid_utf8..], &cancel, &marks).unwrap();
        let first_seen = *marks.first_text.get().unwrap();
        assert!(marks.first_plain_sentence.get().is_none());
        parser
            .push(
                "{\"message\":{\"content\":\"。次の\"},\"done\":false}\n".as_bytes(),
                &cancel,
                &marks,
            )
            .unwrap();
        assert!(marks.first_plain_sentence.get().is_some());
        assert!(!parser.done());
        parser
            .push(
                "{\"message\":{\"content\":\"文です。\"},\"done\":true}".as_bytes(),
                &cancel,
                &marks,
            )
            .unwrap();
        assert_eq!(
            parser.finish(&cancel, &marks).unwrap(),
            "こんにちは。次の文です。"
        );
        assert_eq!(marks.first_text.get(), Some(&first_seen));
    }

    #[test]
    fn cancellation_refuses_late_frames_and_partial_reply() {
        let cancel = AtomicBool::new(false);
        let marks = Observations::default();
        let mut parser = Ndjson::new(4096);
        parser
            .push(
                b"{\"message\":{\"content\":\"\"},\"done\":false}\n",
                &cancel,
                &marks,
            )
            .unwrap();
        assert!(marks.first_text.get().is_none());
        cancel.store(true, Ordering::Release);
        assert_eq!(
            parser.push(
                b"{\"message\":{\"content\":\"late\"},\"done\":true}\n",
                &cancel,
                &marks
            ),
            Err(StreamError::Cancelled)
        );
        assert_eq!(parser.finish(&cancel, &marks), Err(StreamError::Cancelled));
        assert!(marks.first_text.get().is_none());
        let next = Observations::default();
        assert!(next.first_text.get().is_none() && next.first_plain_sentence.get().is_none());
    }

    #[test]
    fn size_errors_terminal_rules_and_ambiguous_sentences() {
        let cancel = AtomicBool::new(false);
        let marks = Observations::default();
        assert_eq!(
            Ndjson::new(0).push(b"z", &cancel, &marks),
            Err(StreamError::TooLarge)
        );
        assert_eq!(
            Ndjson::new(200).finish(&cancel, &marks),
            Err(StreamError::Incomplete)
        );
        assert_eq!(
            Ndjson::new(200).push(b"{\"error\":\"don't copy this\"}\n", &cancel, &marks),
            Err(StreamError::ServerError)
        );
        assert_eq!(
            Ndjson::new(200).push(b"{\"done\":true}\n{\"done\":true}\n", &cancel, &marks),
            Err(StreamError::TrailingData)
        );
        assert!(plain_sentence_prefix("「一文です。」").is_none());
        assert!(plain_sentence_prefix("1. こんにちは。").is_none());
        assert!(plain_sentence_prefix("<happy>一文です。").is_none());
        assert!(plain_sentence_prefix("http://localhost/?q=話題。").is_none());
    }
}

#[test]
fn chat_stream_lifetime_fixture_no_reconnect_can_reuse_an_aborted_slot_or_mingle_text() {
    let stop = AtomicBool::new(false);
    let old = Observations::with_provisional(true);
    let mut first = BoundResponse::begin(4096, &stop, &old).unwrap();
    first.push("{\"done\":false,\"message\":{\"content\":\"以前の下書き\"}}\n".as_bytes()).unwrap();
    assert!(old.provisional().is_some());
    assert!(matches!(BoundResponse::begin(4096, &stop, &old), Err(StreamError::ResponseAlreadyBound)));
    drop(first);
    assert!(old.provisional().is_none() && !old.complete_observed());
    assert!(matches!(BoundResponse::begin(4096, &stop, &old), Err(StreamError::ResponseAlreadyBound)));
    let fresh = Observations::default();
    let mut second = BoundResponse::begin(4096, &stop, &fresh).unwrap();
    second.push("{\"done\":true,\"message\":{\"content\":\"新規です。\"}}\n".as_bytes()).unwrap();
    assert!(second.done());
    assert_eq!(second.finish().unwrap(), "新規です。");
    assert!(fresh.complete_observed() && !old.complete_observed());
    assert!(matches!(BoundResponse::begin(4096, &stop, &fresh), Err(StreamError::ResponseAlreadyBound)));
}

#[test]
fn chat_stream_lifetime_fixture_all_utf8_cuts_match_answer_and_first_nonempty_frame() {
    let start = Instant::now();
    let late = start + Duration::from_millis(13);
    let stop = AtomicBool::new(false);
    for (a, b, c) in [("A\u{0301}雪🙂","🌏です","終"), ("かな﨑","𠮷野家","完"), ("中文１","カナ🚉","。")] {
        let row = |value: serde_json::Value| value.to_string() + "\n";
        let head = row(serde_json::json!({"done":false,"message":{"thinking":"PRIVATE_思考🔥"}})) + "\r\n";
        let first = row(serde_json::json!({"done":false,"message":{"content":a}}));
        let last = serde_json::json!({"done":true,"message":{"content":c}}).to_string();
        let wire = head.clone() + &first + &row(serde_json::json!({"done":false,"message":{"content":b}})) + &last;
        let first_end = head.len() + first.len();
        for cut in 0..=wire.len() {
            let marks = Observations::with_provisional(true);
            let mut reader = Ndjson::new(8192);
            reader.push_at(&wire.as_bytes()[..cut], &stop, &marks, start).unwrap();
            if cut < first_end { assert!(marks.first_meaningful_text.get().is_none()); }
            reader.push_at(&wire.as_bytes()[cut..], &stop, &marks, late).unwrap();
            assert_eq!(marks.first_meaningful_text.get().copied(), Some(if cut < first_end { late } else { start }));
            assert_eq!(reader.finish(&stop, &marks).unwrap(), format!("{a}{b}{c}"));
        }
    }
}
