//! Explicit local-only paired comparison. Never touches chat history or speech.
use super::{AppSettings, ChatState, ConversationTarget, LlmProvider, ResourceSafetySnapshot};
use std::{
    path::Path,
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}, mpsc::{self, Receiver, TryRecvError}},
    time::{Duration, Instant},
};

const CASE_BUDGET: Duration = Duration::from_secs(20);
const CASE_TIMEOUT: &str = "ab_case_timeout";
const FACT_CHECK_QUESTION: &str = "配信準備メモです。マイク確認は90秒、予備枠は120秒です。音量は25％、監視遅延は0.5秒です。最初に要点を一文で述べたうえで、4つの数値を変えずに説明してください。";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FactCheck {
    omitted: usize,
    unexpected_numbers: usize,
}

fn score_fixed_input(input: &str, body: &str) -> Option<FactCheck> {
    use super::counting_lines::quantities;
    if input != FACT_CHECK_QUESTION { return None; }
    let expected: Vec<_> = quantities("90秒・120秒・25％・0.5秒").flatten().collect();
    let observed: Vec<_> = quantities(body).take(64).collect();
    Some(FactCheck {
        omitted: expected.iter().filter(|fact| !observed.iter().flatten().any(|n| n.same_value(**fact))).count(),
        unexpected_numbers: observed.iter().filter(|n| n.is_none_or(|n| !expected.iter().any(|fact| n.same_value(*fact)))).count(),
    })
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Variant { Baseline, AnswerFirst }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaseResult { Complete { ms: u128, characters: usize, facts: Option<FactCheck> }, Failed, Timeout }

#[derive(Default)]
pub(super) struct Panel {
    input: String,
    pending: Option<Pending>,
    result: Option<(ConversationTarget, [CaseResult; 2])>,
    stopped: bool,
}

struct Pending {
    target: ConversationTarget,
    cancel: Arc<AtomicBool>,
    result: Mutex<Receiver<Option<[CaseResult; 2]>>>,
}

impl Panel {
    pub(super) fn busy(&self) -> bool { self.pending.is_some() }

    pub(super) fn invalidate(&mut self) {
        self.result = None;
        if let Some(pending) = &self.pending {
            pending.cancel.store(true, Ordering::Release);
            self.stopped = true;
        }
    }
}

fn paired(
    input: &str,
    cancel: &AtomicBool,
    mut generate: impl FnMut(Variant, &str) -> CaseResult,
) -> Option<[CaseResult; 2]> {
    if cancel.load(Ordering::Acquire) { return None; }
    let a = generate(Variant::Baseline, input);
    if cancel.load(Ordering::Acquire) { return None; }
    let b = generate(Variant::AnswerFirst, input);
    if cancel.load(Ordering::Acquire) { return None; }
    Some([a, b])
}

fn selected_local_ollama(settings: &AppSettings) -> Option<(String, String)> {
    if settings.llm_provider != LlmProvider::Ollama { return None; }
    let endpoint = super::validate_ollama_base_url(super::configured_llm_endpoint(settings)).ok()?;
    if !super::numeric_loopback_http(&endpoint)
        || !reqwest::Url::parse(&endpoint).is_ok_and(|url| url.path() == "/")
    { return None; }
    let model = super::chat_route_settings::model_id(&settings.model);
    if model.is_empty() { return None; }
    Some((endpoint, model.to_owned()))
}

fn run_local(
    input: &str,
    persona: &str,
    endpoint: &str,
    model: &str,
    cancel: &AtomicBool,
) -> Option<[CaseResult; 2]> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
    paired(input, cancel, |variant, input| {
        let start = Instant::now();
        let deadline = start + CASE_BUDGET;
        let prompt = super::chat_expression_system_prompt(persona, variant == Variant::AnswerFirst);
        let history = [("user".to_owned(), input.to_owned())];
        let result = runtime.block_on(async {
            tokio::time::timeout_at(deadline.into(), super::request_ollama_cancellable(
                endpoint, model, &prompt, &history, cancel, None, None, Some((deadline, CASE_TIMEOUT)),
            )).await
        });
        match result {
            Ok(Ok(body)) if Instant::now() < deadline => {
                let (body, _) = super::parse_reply_expression(&body);
                if body.trim().is_empty() { CaseResult::Failed }
                else { CaseResult::Complete { ms: start.elapsed().as_millis(), characters: body.chars().count(), facts: score_fixed_input(input, &body) } }
            }
            Ok(Ok(_)) | Err(_) => CaseResult::Timeout,
            Ok(Err(error)) if error == CASE_TIMEOUT => CaseResult::Timeout,
            Ok(Err(_)) => CaseResult::Failed,
        }
    })
}

pub(super) fn poll(
    mut state: bevy::prelude::ResMut<ChatState>,
    settings: bevy::prelude::Res<AppSettings>,
) {
    let target = super::conversation_target(&settings);
    if state.reply_ab.result.as_ref().is_some_and(|(origin, _)| origin != &target)
        || state.reply_ab.pending.as_ref().is_some_and(|pending| pending.target != target)
    {
        state.reply_ab.invalidate();
    }
    let Some(pending) = &state.reply_ab.pending else { return; };
    let completion = pending.result.lock().map(|r| r.try_recv()).unwrap_or(Err(TryRecvError::Disconnected));
    if matches!(completion, Err(TryRecvError::Empty)) { return; }
    let cancelled = pending.cancel.load(Ordering::Acquire);
    state.reply_ab.pending = None;
    if !cancelled && let Ok(Some(rows)) = completion {
        state.reply_ab.result = Some((target, rows));
    }
    state.reply_ab.stopped = cancelled || !matches!(completion, Ok(Some(_)));
}

pub(super) fn show(
    ui: &mut super::egui::Ui,
    state: &mut ChatState,
    settings: &AppSettings,
    memory: &ResourceSafetySnapshot,
    blocked: bool,
) {
    let tr = |ja, en| settings.ui_language.text(ja, en);
    super::egui::CollapsingHeader::new(tr("同じ入力でA/B比較（ローカル）", "Compare the same input (local A/B)"))
        .show(ui, |ui| {
            ui.small(tr("Aは標準、Bは先に一文。明示実行で各1回、同じローカルOllamaへ送ります。履歴・読み上げには使いません。",
                         "A: baseline; B: answer first. Explicitly sends once per variant to the same local Ollama. No history or speech."));
            let editable = !state.reply_ab.busy();
            ui.add_enabled(editable, super::egui::TextEdit::singleline(&mut state.reply_ab.input)
                .hint_text(tr("比較専用の入力（400字以内）", "Separate test input (up to 400 characters)"))
                .char_limit(400).desired_width(f32::INFINITY));
            if ui.add_enabled(editable, super::egui::Button::new(tr("数値の確認用質問を入れる（送信しない）",
                "Load the fact-check question (does not send)"))).clicked()
            {
                state.reply_ab.input = FACT_CHECK_QUESTION.into();
            }
            let route = selected_local_ollama(settings);
            let admission = route.as_ref().is_some_and(|(url, _)| super::local_inference_memory_admission(
                LlmProvider::Ollama, url, memory, Path::new(""), super::unix_time_millis(),
            ).is_ok());
            let input = state.reply_ab.input.trim();
            let enabled = super::chat_turn_available(state, blocked) && admission && !input.is_empty() && input.chars().count() <= 400;
            if ui.add_enabled(enabled, super::egui::Button::new(tr("A/Bを1組だけ実行", "Run one A/B pair"))).clicked()
                && let Some((endpoint, model)) = route
                && let Ok(persona) = settings.active_persona_prompt()
            {
                let input = input.to_owned();
                let target = super::conversation_target(settings);
                let cancel = Arc::new(AtomicBool::new(false));
                let worker_cancel = cancel.clone();
                let (tx, rx) = mpsc::channel();
                state.reply_ab.result = None;
                state.reply_ab.stopped = false;
                if std::thread::Builder::new().name("vomora-local-ab".into()).spawn(move || {
                    let _ = tx.send(run_local(&input, &persona, &endpoint, &model, &worker_cancel));
                }).is_ok() {
                    state.reply_ab.pending = Some(Pending { target, cancel, result: Mutex::new(rx) });
                } else {
                    state.reply_ab.stopped = true;
                }
            }
            if state.reply_ab.busy() {
                if ui.button(tr("A/Bを中止", "Cancel A/B")).clicked() { state.reply_ab.invalidate(); }
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
            if state.reply_ab.stopped {
                ui.small(tr("A/Bの結果は採用されていません。", "No A/B result was retained."));
            }
            let target = super::conversation_target(settings);
            if let Some((origin, rows)) = state.reply_ab.result.as_ref()
                && origin == &target
            {
                for (label, row) in ["A", "B"].into_iter().zip(rows) {
                    let description = match row {
                        CaseResult::Complete {ms, characters, facts} => {
                            let mut line = format!("{ms} ms, {characters} {}", tr("文字", "characters"));
                            if let Some(facts) = facts {
                                line.push_str(&format!(" · {} {}/4 · {} {}", tr("欠落", "Missing facts"),
                                    facts.omitted, tr("想定外の数値", "Unexpected numbers"), facts.unexpected_numbers));
                            }
                            line
                        }
                        CaseResult::Failed => tr("応答なし・不正応答", "No valid reply").to_owned(),
                        CaseResult::Timeout => tr("制限時間に到達", "Time limit reached").to_owned(),
                    };
                    ui.small(format!("{label}: {description}"));
                }
                ui.small(tr("単発比較です。品質や速度の優劣は保証しません。", "One pair only. Not a quality or speed benchmark."));
            }
        });
}

#[test]
fn chat_diagnostics_fixture_pair_variants_use_same_input_and_one_attempt_each() {
    let mut calls = Vec::new();
    let mut state = ChatState::default();
    state.draft = "keep chat draft".into();
    let cancel = AtomicBool::new(false);
    let input = "今回は短く教えて";
    let result = paired(input, &cancel, |variant, text| {
        calls.push(variant);
        assert_eq!(text, input);
        if variant == Variant::Baseline { CaseResult::Timeout } else { CaseResult::Complete { ms: 15, characters: 4, facts: None } }
    }).unwrap();
    assert_eq!(calls, [Variant::Baseline, Variant::AnswerFirst]);
    assert_eq!(result[0], CaseResult::Timeout);
    assert!(state.messages.is_empty() && state.speech_pending.is_none());
    assert_eq!(state.draft, "keep chat draft");
    calls.clear();
    assert!(paired(input, &cancel, |variant, _| {
        calls.push(variant);
        cancel.store(true, Ordering::Release);
        CaseResult::Failed
    }).is_none());
    assert_eq!(calls, [Variant::Baseline]);
}

#[test]
fn chat_diagnostics_fixture_pair_never_selects_a_remote_or_other_provider() {
    let local = AppSettings { llm_provider: LlmProvider::Ollama, ollama_url: "http://127.0.0.1:11434".into(), model: "fixture".into(), ..Default::default() };
    assert!(selected_local_ollama(&local).is_some());
    for (provider, url) in [(LlmProvider::Ollama, "http://localhost:11434"),
                            (LlmProvider::Ollama, "http://example.invalid:11434"),
                            (LlmProvider::Ollama, "http://127.0.0.1:11434/api/chat"),
                            (LlmProvider::OpenAiCompatible, "http://127.0.0.1:11434")] {
        assert!(selected_local_ollama(&AppSettings { llm_provider: provider, ollama_url: url.into(), ..local.clone() }).is_none());
    }
}

#[test]
fn numeric_reply_fixture_same_question_and_model_report_facts_errors_and_wait_separately() {
    let settings = AppSettings {
        llm_provider:LlmProvider::Ollama, ollama_url:"http://127.0.0.1:11434".into(), model:"mock-fixed".into(), ..Default::default()
    };
    let (_, model) = selected_local_ollama(&settings).unwrap();
    let cancel = AtomicBool::new(false);
    let answers = paired(FACT_CHECK_QUESTION, &cancel, |variant, prompt| {
        assert_eq!(prompt, FACT_CHECK_QUESTION);
        assert_eq!(model, "mock-fixed");
        let processed = super::chat_expression_system_prompt("案内係",variant == Variant::AnswerFirst);
        assert_eq!(processed.contains("まず結論を短い一文"),variant == Variant::AnswerFirst);
        let (text, elapsed) = match variant {
            Variant::Baseline => ("マイクは90秒、予備120秒、音量25％、遅延0.5秒です。",1300),
            Variant::AnswerFirst => ("先に確認です。マイクは90秒、音量20％、遅延0.5秒です。",900),
        };
        CaseResult::Complete {ms:elapsed,characters:text.chars().count(),facts:score_fixed_input(prompt,text)}
    }).unwrap();
    let read = |item| match item {
        CaseResult::Complete {ms,facts:Some(facts),..} => (ms,facts.omitted,facts.unexpected_numbers),
        _ => panic!("mock must give measured independent outcomes"),
    };
    assert_eq!(read(answers[0]),(1300,0,0));
    assert_eq!(read(answers[1]),(900,2,1));
    assert!(score_fixed_input("different prompt","マイクは90秒です。").is_none());
}
