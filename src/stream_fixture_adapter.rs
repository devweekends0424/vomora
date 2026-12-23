//! Test-only common outcome over tiny NDJSON and SSE fixtures. No production SSE
//! selection, request, retry, rendering, persistence, or provider claims.
use std::sync::atomic::AtomicBool;

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Complete(String),
    Cancelled,
    Incomplete,
    Malformed,
    LimitExceeded,
}

fn ndjson(chunks: &[&[u8]], cancelled: bool) -> Outcome {
    use super::ollama_ndjson::{Ndjson, Observations, StreamError};
    fn convert(value: Result<String, StreamError>) -> Outcome {
        match value {
            Ok(body) => Outcome::Complete(body),
            Err(StreamError::Cancelled) => Outcome::Cancelled,
            Err(StreamError::Incomplete) => Outcome::Incomplete,
            Err(StreamError::TooLarge | StreamError::LineTooLarge) => Outcome::LimitExceeded,
            Err(_) => Outcome::Malformed,
        }
    }
    let mut reader = Ndjson::new(4096);
    let cancel = AtomicBool::new(cancelled);
    let observations = Observations::default();
    for chunk in chunks {
        if let Err(err) = reader.push(chunk, &cancel, &observations) {
            return convert(Err(err));
        }
    }
    convert(reader.finish(&cancel, &observations))
}

fn sse(chunks: &[&[u8]], cancelled: bool) -> Outcome {
    sse_with_fragments(chunks, cancelled, |_, _| {})
}

fn sse_with_fragments(
    chunks: &[&[u8]], cancelled: bool, mut seen: impl FnMut(usize, &str),
) -> Outcome {
    if cancelled {
        return Outcome::Cancelled;
    }
    let size = chunks
        .iter()
        .fold(0usize, |n, part| n.saturating_add(part.len()));
    if size > 4096 {
        return Outcome::LimitExceeded;
    }
    let body = chunks.concat();
    let Ok(text) = std::str::from_utf8(&body) else {
        return Outcome::Malformed;
    };
    let text = text.replace("\r\n", "\n");
    if !text.ends_with("\n\n") {
        return Outcome::Incomplete;
    }
    let mut observed = String::new();
    let mut done = false;
    for (index, event) in text.split("\n\n").filter(|value| !value.trim().is_empty()).enumerate() {
        let mut lines = event.lines().filter(|line| !line.starts_with(':'));
        let Some(line) = lines.next() else { continue };
        if lines.next().is_some() || done {
            return Outcome::Malformed;
        }
        let Some(data) = line.strip_prefix("data:") else {
            return Outcome::Malformed;
        };
        let data = data.trim();
        if data == "[DONE]" {
            done = true;
            continue;
        }
        let Ok(frame) = serde_json::from_str::<serde_json::Value>(data) else {
            return Outcome::Malformed;
        };
        let Some(choices) = frame["choices"]
            .as_array()
            .filter(|choices| choices.len() == 1)
        else {
            return Outcome::Malformed;
        };
        let delta = &choices[0]["delta"];
        if delta.get("tool_calls").is_some() {
            return Outcome::Malformed;
        }
        match delta.get("content") {
            Some(serde_json::Value::String(text)) => {
                seen(index, text);
                observed.push_str(text);
            }
            None | Some(serde_json::Value::Null) => {}
            Some(_) => return Outcome::Malformed,
        }
    }
    if !done {
        Outcome::Incomplete
    } else if observed.trim().is_empty() {
        Outcome::Malformed
    } else {
        Outcome::Complete(observed)
    }
}

#[test]
fn reconcile_v0243_chat_stream_fixture_adapter_agrees_across_protocols_without_runtime_selection() {
    let nd = "{\"message\":{\"content\":\"雪\"},\"done\":false}\n{\"done\":true}";
    let ss = "data: {\"choices\":[{\"delta\":{\"content\":\"雪\"}}]}\n\ndata: [DONE]\n\n";
    for (read, source) in [(ndjson as fn(&[&[u8]], bool) -> Outcome, nd), (sse, ss)] {
        let full = source.as_bytes();
        assert_eq!(
            read(&[&full[..5], &full[5..]], false),
            Outcome::Complete("雪".into())
        );
        assert_eq!(read(&[full], true), Outcome::Cancelled);
    }
    assert_eq!(
        ndjson(
            &[b"{\"message\":{\"content\":\"x\"},\"done\":false}\n"],
            false
        ),
        Outcome::Incomplete
    );
    assert_eq!(
        sse(
            &[b"data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n"],
            false
        ),
        Outcome::Incomplete
    );
    assert_eq!(
        sse(&[b"data: [DONE]\n\ndata: unexpected\n\n"], false),
        Outcome::Malformed
    );
}

#[test]
fn v0635_two_cpu_stream_routes_use_the_same_dispatch_clock() {
    use super::{ollama_ndjson::{Ndjson, Observations}, reply_latency::{FirstContentTiming, StreamRoute}};
    use std::time::{Instant, Duration};
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let stop = AtomicBool::new(false);
    let mut ndjson = Ndjson::new(4096);
    let observed = Observations::default();
    ndjson.push_at(b"{\"message\":{\"content\":\" \"},\"done\":false}\n", &stop, &observed, at(30)).unwrap();
    ndjson.push_at(b"{\"message\":{\"content\":\"b\"},\"done\":false}\n", &stop, &observed, at(90)).unwrap();
    let left = FirstContentTiming::from_marks(StreamRoute::OllamaNdjson, Some(at(20)),
        observed.first_meaningful_text.get().copied(), None, None, false);
    let mut first = None;
    let frames = b"data: {\"choices\":[{\"delta\":{\"content\":\" \"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"b\"}}]}\n\ndata: [DONE]\n\n";
    assert_eq!(sse_with_fragments(&[frames], false, |i, delta| {
        if !delta.trim().is_empty() { first.get_or_insert(at([30, 90][i])); }
    }), Outcome::Complete(" b".into()));
    let right = FirstContentTiming::from_marks(StreamRoute::CompatibleSseFixture, Some(at(20)), first, None, None, false);
    assert_eq!(left.dispatch_to_first_body_ms, Some(70));
    assert_eq!(left.dispatch_to_first_body_ms, right.dispatch_to_first_body_ms);
    assert_ne!(left.route, right.route);
}
