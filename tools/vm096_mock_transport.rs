//! Harness glue only; Python inserts the unmodified production dispatch.
use std::{
    cell::RefCell,
    future::Future,
    path::Path,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
enum LlmProvider { Ollama, OpenAiCompatible, MlxLmServer, Candle }

#[derive(Clone, Copy)]
enum FixtureError { Offline, MissingModel }

#[derive(Debug)]
struct GuardFailure { message: String, status: Option<()> }

thread_local! {
    static CALLS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    #[cfg(has_reply_tempo)]
    static WAIT_BUDGETS: RefCell<Vec<Duration>> = const { RefCell::new(Vec::new()) };
    static FAILURE: RefCell<FixtureError> = const { RefCell::new(FixtureError::Offline) };
}

struct MockRuntime;
impl MockRuntime {
    fn block_on<T>(&self, future: impl Future<Output = T>) -> T {
        let mut pinned = std::pin::pin!(future);
        let mut context = Context::from_waker(Waker::noop());
        match pinned.as_mut().poll(&mut context) {
            Poll::Ready(result) => result,
            Poll::Pending => panic!("offline mock futures are ready immediately"),
        }
    }
}

mod tokio {
    pub(super) mod time {
        pub(crate) async fn timeout<T>(_budget: std::time::Duration, future: impl std::future::Future<Output = T>) -> Result<T, ()> {
            #[cfg(has_reply_tempo)]
            crate::WAIT_BUDGETS.with_borrow_mut(|budgets| budgets.push(_budget));
            Ok(future.await)
        }
    }
}

/* PRODUCTION_TEMPO_POLICY */

#[cfg(not(has_reply_tempo))]
#[derive(Clone, Copy)]
enum ReplyTempo { Considered }

#[cfg(not(has_reply_tempo))]
const TOTAL_LLM_TIMEOUT: Duration = Duration::from_secs(120);
#[cfg(not(has_reply_tempo))]
const LLM_TIMEOUT_MESSAGE: &str = "timeout";
#[cfg(not(has_reply_tempo))]
fn claim_llm_attempt(attempts: &AtomicU32, _: Instant) -> Result<(u32, Duration), String> {
    Ok((attempts.fetch_add(1, Ordering::SeqCst) + 1, TOTAL_LLM_TIMEOUT))
}
fn non_empty_llm_reply(reply: String) -> Result<String, String> {
    if reply.is_empty() { Err("empty response".into()) } else { Ok(reply) }
}

async fn request_ollama_cancellable(
    base_url: &str, model: &str, _: &str, _: &[(String, String)], _: &AtomicBool,
    #[cfg(has_stream_marks)] _: Option<()>,
) -> Result<String, String> {
    CALLS.with_borrow_mut(|calls| calls.push(format!("ollama {base_url} {model}")));
    let error = FAILURE.with_borrow(|failure| match failure {
        FixtureError::Offline => "selected local transport unavailable",
        FixtureError::MissingModel => "model not present on selected local server",
    });
    Err(error.to_owned())
}

async fn request_openai_compatible_cancellable(base_url: &str, model: &str, _: Option<&str>, _: &str, _: &[(String, String)], _: &AtomicBool) -> Result<String, String> {
    CALLS.with_borrow_mut(|calls| calls.push(format!("compatible {base_url} {model}")));
    Ok("selected compatible route".into())
}

fn execute(
    provider: LlmProvider, tempo: ReplyTempo, attempts: &AtomicU32,
    cancel: &AtomicBool, started: Instant,
) -> Result<String, GuardFailure> {
    #[cfg(has_reply_tempo)]
    let reply_tempo = tempo;
    #[cfg(not(has_reply_tempo))]
    let _ = tempo;
    let base_url = "http://127.0.0.1:11434";
    let model = "fixture-local-model";
    let system_prompt = "fixture";
    let history = &[];
    let api_key = None;
    let candle_model_path = Path::new("unused");
    let candle_tokenizer_path = Path::new("unused");
    let http_runtime = Some(MockRuntime);
    #[cfg(has_stream_marks)]
    let stream_marks = Some(());
    /* PRODUCTION_DISPATCH */
    Ok(first_reply)
}

fn verify_failure(fixture: FixtureError, expected: &str) {
    FAILURE.set(fixture);
    CALLS.with_borrow_mut(Vec::clear);
    let attempts = AtomicU32::new(0);
    let result = execute(LlmProvider::Ollama, ReplyTempo::Considered, &attempts, &AtomicBool::new(false), Instant::now()).unwrap_err();
    assert_eq!(result.message, expected);
    assert_eq!(result.status, None);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    CALLS.with_borrow(|calls| assert_eq!(calls, &["ollama http://127.0.0.1:11434 fixture-local-model"]));
}

#[test]
fn selected_local_server_offline_does_not_try_another_provider() {
    verify_failure(FixtureError::Offline, "selected local transport unavailable");
}

#[test]
fn selected_local_model_absent_does_not_try_another_provider() {
    verify_failure(FixtureError::MissingModel, "model not present on selected local server");
}

#[test]
fn control_explicitly_selected_compatible_provider_remains_reachable() {
    for provider in [LlmProvider::OpenAiCompatible, LlmProvider::MlxLmServer] {
        CALLS.with_borrow_mut(Vec::clear);
        assert_eq!(execute(provider, ReplyTempo::Considered, &AtomicU32::new(0), &AtomicBool::new(false), Instant::now()).unwrap(), "selected compatible route");
        CALLS.with_borrow(|calls| assert_eq!(calls, &["compatible http://127.0.0.1:11434 fixture-local-model"]));
    }
    let _ = LlmProvider::Candle;
}

#[cfg(has_reply_tempo)]
#[test]
fn quick_and_standard_use_exact_local_budgets_without_fallback() {
    assert_eq!(ReplyTempo::Quick.for_local_http(false), ReplyTempo::Considered);
    assert_eq!(ReplyTempo::Quick.for_local_http(true), ReplyTempo::Quick);
    FAILURE.set(FixtureError::Offline);
    for (tempo, budget, max_attempts) in [
        (ReplyTempo::Quick, Duration::from_secs(20), 1),
        (ReplyTempo::Considered, Duration::from_secs(120), 3),
    ] {
        assert_eq!(tempo.timeout(), budget);
        assert_eq!(tempo.max_attempts(), max_attempts);
        CALLS.with_borrow_mut(Vec::clear);
        WAIT_BUDGETS.with_borrow_mut(Vec::clear);
        let attempts = AtomicU32::new(0);
        let result = execute(LlmProvider::Ollama, tempo, &attempts, &AtomicBool::new(false), Instant::now()).unwrap_err();
        assert_eq!(result.message, "selected local transport unavailable");
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        CALLS.with_borrow(|calls| assert_eq!(calls, &["ollama http://127.0.0.1:11434 fixture-local-model"]));
        WAIT_BUDGETS.with_borrow(|observed| {
            assert_eq!(observed.len(), 1);
            assert!(observed[0] <= budget);
            assert!(observed[0] > budget - Duration::from_secs(5));
        });
        let exhausted = AtomicU32::new(max_attempts);
        let rejected = execute(LlmProvider::Ollama, tempo, &exhausted, &AtomicBool::new(false), Instant::now()).unwrap_err();
        assert_ne!(rejected.message, "selected local transport unavailable");
        assert_eq!(exhausted.load(Ordering::SeqCst), max_attempts);
        CALLS.with_borrow(|calls| assert_eq!(calls.len(), 1));
        let expired = AtomicU32::new(0);
        let rejected = execute(LlmProvider::Ollama, tempo, &expired, &AtomicBool::new(false), Instant::now() - budget).unwrap_err();
        assert_eq!(rejected.message, tempo.timeout_message());
        assert_eq!(expired.load(Ordering::SeqCst), 0);
        CALLS.with_borrow(|calls| assert_eq!(calls.len(), 1));
    }
}
