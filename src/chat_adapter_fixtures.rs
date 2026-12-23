//! Local synthetic response-shape fixtures; naming a server track is not evidence
//! about how any individual running instance or version behaves.
use super::{
    GeminiOpenAiCompatibleModelsResponse, OllamaResponse, OllamaTagsResponse,
    OpenAiCompatibleResponse, compatible_models_from_body, compatible_reply_from_body,
    ollama_models_from_body, ollama_reply_from_body,
};
use serde::de::DeserializeOwned;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResultKind {
    Parsed,
    InvalidSample,
    Unverified,
}

impl ResultKind {
    pub(super) fn label(self, lang: super::UiLanguage) -> &'static str {
        match self {
            Self::Parsed => lang.text("模擬応答を解析", "Synthetic response parsed"),
            Self::InvalidSample => lang.text("模擬形式エラー", "Synthetic format error"),
            Self::Unverified => lang.text("未確認", "Unverified"),
        }
    }
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    super::read_bounded_json_body(bytes, Some(bytes.len() as u64), "fixture", "fixture").ok()
}

#[derive(Clone, Copy)]
enum Wire {
    Ollama,
    Compatible,
}
#[derive(Clone, Copy)]
struct Sample {
    name: &'static str,
    wire: Wire,
    list: Option<&'static [u8]>,
    reply: Option<&'static [u8]>,
}

fn fact<T: DeserializeOwned>(
    sample: Option<&[u8]>,
    positive: impl FnOnce(T) -> bool,
) -> ResultKind {
    match sample {
        None => ResultKind::Unverified,
        Some(data) if decode(data).is_some_and(positive) => ResultKind::Parsed,
        Some(_) => ResultKind::InvalidSample,
    }
}

pub(super) fn matrix() -> Vec<(&'static str, ResultKind, ResultKind)> {
    const COMPATIBLE_LIST: &[u8] = br#"{"data":[{"id":"fixture-a"},{"id":"fixture-b:q4"}]}"#;
    const COMPATIBLE_REPLY: &[u8] = br#"{"choices":[{"message":{"content":"synthetic reply"}}]}"#;
    let inputs = [
        Sample {
            name: "Ollama",
            wire: Wire::Ollama,
            list: Some(br#"{"models":[{"name":"fixture:latest"}]}"#),
            reply: Some(br#"{"message":{"content":"synthetic reply"}}"#),
        },
        Sample {
            name: "LM Studio用の互換形式",
            wire: Wire::Compatible,
            list: Some(COMPATIBLE_LIST),
            reply: Some(COMPATIBLE_REPLY),
        },
        Sample {
            name: "llama.cpp用の互換形式",
            wire: Wire::Compatible,
            list: None,
            reply: Some(COMPATIBLE_REPLY),
        },
        Sample {
            name: "oMLX用の互換形式",
            wire: Wire::Compatible,
            list: Some(COMPATIBLE_LIST),
            reply: None,
        },
        Sample {
            name: "異常形式の対照",
            wire: Wire::Compatible,
            list: Some(br#"{"bad":[]}"#),
            reply: Some(br#"{"choices":[]}"#),
        },
    ];
    inputs
        .into_iter()
        .map(|row| match row.wire {
            Wire::Ollama => (
                row.name,
                fact(row.list, |x: OllamaTagsResponse| {
                    !ollama_models_from_body(x).is_empty()
                }),
                fact(row.reply, |x: OllamaResponse| {
                    ollama_reply_from_body(x).is_ok()
                }),
            ),
            Wire::Compatible => (
                row.name,
                fact(row.list, |x: GeminiOpenAiCompatibleModelsResponse| {
                    !compatible_models_from_body(x).is_empty()
                }),
                fact(row.reply, |x: OpenAiCompatibleResponse| {
                    compatible_reply_from_body(x).is_ok()
                }),
            ),
        })
        .collect()
}

#[test]
fn reconcile_v0210_chat_template_matrix_uses_json_decoders_and_keeps_unverified_distinct() {
    use ResultKind::*;
    let rows = matrix();
    assert_eq!(Unverified.label(super::UiLanguage::English), "Unverified");
    assert_eq!(Parsed.label(super::UiLanguage::Japanese), "模擬応答を解析");
    assert_ne!(Parsed.label(super::UiLanguage::English), InvalidSample.label(super::UiLanguage::English));
    assert_eq!(
        rows.iter()
            .map(|(_, list, chat)| (*list, *chat))
            .collect::<Vec<_>>(),
        [
            (Parsed, Parsed),
            (Parsed, Parsed),
            (Unverified, Parsed),
            (Parsed, Unverified),
            (InvalidSample, InvalidSample)
        ]
    );
}
