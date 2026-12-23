use super::{AppSettings, LlmProvider};

pub(super) fn model_id(raw: &str) -> &str {
    raw.trim()
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct RoutingSnapshot {
    provider: LlmProvider,
    ollama: String,
    compatible: String,
    mlx: Option<String>,
    model: String,
    gguf: String,
    tokenizer: String,
}
impl RoutingSnapshot {
    pub(super) fn capture(s: &AppSettings) -> Self {
        Self {
            provider: s.llm_provider,
            ollama: s.ollama_url.trim().to_owned(),
            compatible: s.openai_compatible_url.trim().to_owned(),
            mlx: s.mlx_lm_url.as_deref().map(str::trim).map(str::to_owned),
            model: model_id(&s.model).to_owned(),
            gguf: s.candle_model_path.trim().to_owned(),
            tokenizer: s.candle_tokenizer_path.trim().to_owned(),
        }
    }
    pub(super) fn status_label(&self) -> String {
        let endpoint = match self.provider {
            LlmProvider::Ollama => Some(self.ollama.as_str()),
            LlmProvider::OpenAiCompatible => Some(self.compatible.as_str()),
            LlmProvider::MlxLmServer => self.mlx.as_deref(),
            LlmProvider::Candle => None,
        };
        let host = endpoint
            .and_then(|url| reqwest::Url::parse(url).ok())
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .map(|url| url.origin().ascii_serialization());
        let model = if self.provider == LlmProvider::Candle {
            std::path::Path::new(&self.gguf)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
        } else {
            &self.model
        };
        let model = if model.is_empty() {
            "（モデル未指定）".to_owned()
        } else {
            super::bounded_profile_label(model, 70)
        };
        format!(
            "{} · {} / {model}",
            self.provider.label(),
            host.as_deref()
                .unwrap_or(if self.provider == LlmProvider::Candle {
                    "端末内"
                } else {
                    "URL未確定"
                })
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum LegacyMlx {
    #[default]
    Separate,
    CopiedCompatibleLoopback,
    AssignedDefault,
}
impl LegacyMlx {
    pub(super) fn note(self) -> Option<&'static str> {
        match self {
            Self::Separate => None,
            Self::CopiedCompatibleLoopback => Some(
                "旧設定のローカル互換URLをMLX-LM用にも引き継ぎました。互換APIの元URLはそのままです。",
            ),
            Self::AssignedDefault => Some(
                "旧設定にMLX-LM専用URLがなかったため、その欄だけに既定のローカルURLを補いました。互換APIの元URLはそのままです。",
            ),
        }
    }
}

pub(super) struct ExampleUndo {
    previous: String,
    applied: String,
}
pub(super) fn apply_example(
    s: &mut AppSettings,
    undo: &mut Option<ExampleUndo>,
    index: usize,
) -> bool {
    if s.llm_provider != LlmProvider::OpenAiCompatible {
        return false;
    }
    let Some((_, next)) = super::chat_endpoint_guide::EXAMPLES.get(index) else {
        return false;
    };
    if s.openai_compatible_url == *next {
        return false;
    }
    let applied = (*next).to_owned();
    let previous = std::mem::replace(&mut s.openai_compatible_url, applied.clone());
    *undo = Some(ExampleUndo { previous, applied });
    true
}
pub(super) fn can_undo(s: &AppSettings, undo: Option<&ExampleUndo>) -> bool {
    undo.is_some_and(|undo| {
        s.llm_provider == LlmProvider::OpenAiCompatible && s.openai_compatible_url == undo.applied
    })
}
pub(super) fn undo_example(s: &mut AppSettings, undo: &mut Option<ExampleUndo>) -> bool {
    if !can_undo(s, undo.as_ref()) {
        *undo = None;
        return false;
    }
    s.openai_compatible_url = undo.take().unwrap().previous;
    true
}
