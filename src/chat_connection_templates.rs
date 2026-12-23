use super::{AppSettings, LlmProvider, configured_llm_endpoint, effective_llm_http_endpoint};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub(super) const MAX_TEMPLATES: usize = 12;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Template {
    pub(super) name: String,
    provider: LlmProvider,
    url: String,
    model: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Order {
    #[default]
    Saved,
    Name,
    Reverse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TemplateError {
    InvalidName,
    InvalidModel,
    InvalidRoute,
    Duplicate,
    Full,
}

impl TemplateError {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::InvalidName => "テンプレート名を1〜48文字で指定してください。",
            Self::InvalidModel => "モデルIDを1〜200文字で指定してください。",
            Self::InvalidRoute => {
                "テンプレートには、認証情報やクエリを含まない有効なHTTP(S)接続設定が必要です。Candleのファイルパスは含めません。"
            }
            Self::Duplicate => "同じ名前のテンプレートがあります。別の名前で保存してください。",
            Self::Full => "テンプレートは12件まで保存できます。",
        }
    }
}

fn bounded_text(value: &str, max: usize) -> bool {
    !value.is_empty() && value.chars().count() <= max && !value.chars().any(char::is_control)
}

impl Template {
    pub(super) fn capture(settings: &AppSettings, name: &str) -> Result<Self, TemplateError> {
        let name = name.trim();
        if !bounded_text(name, 48) {
            return Err(TemplateError::InvalidName);
        }
        let model = settings.model.trim();
        if !bounded_text(model, 200) {
            return Err(TemplateError::InvalidModel);
        }
        let raw = configured_llm_endpoint(settings);
        if !matches!(
            super::chat_endpoint_guide::path_hint(raw),
            Some(
                super::chat_endpoint_guide::PathHint::Base
                    | super::chat_endpoint_guide::PathHint::Complete
            )
        ) || effective_llm_http_endpoint(settings).is_none()
            || raw.len() > 512
        {
            return Err(TemplateError::InvalidRoute);
        }
        let url = reqwest::Url::parse(raw).map_err(|_| TemplateError::InvalidRoute)?;
        // Reject embedded URL credentials, query, and fragment;
        // the document contains no key or authorization state. Opaque path names remain
        // user-visible configuration, so callers should never publish the file.
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || settings.llm_provider == LlmProvider::Candle
        {
            return Err(TemplateError::InvalidRoute);
        }
        Ok(Self {
            name: name.to_owned(),
            provider: settings.llm_provider,
            url: url.to_string(),
            model: model.to_owned(),
        })
    }

    fn copy_route(&self, settings: &mut AppSettings) {
        settings.llm_provider = self.provider;
        settings.model.clone_from(&self.model);
        match self.provider {
            LlmProvider::Ollama => settings.ollama_url.clone_from(&self.url),
            LlmProvider::OpenAiCompatible => settings.openai_compatible_url.clone_from(&self.url),
            LlmProvider::MlxLmServer => settings.mlx_lm_url = Some(self.url.clone()),
            LlmProvider::Candle => {}
        }
    }

    pub(super) fn apply(&self, settings: &mut AppSettings) -> Result<(), TemplateError> {
        let mut candidate = settings.clone();
        self.copy_route(&mut candidate);
        let checked = Self::capture(&candidate, &self.name)?;
        checked.copy_route(settings);
        Ok(())
    }
}

pub(super) fn added(settings: &AppSettings, name: &str) -> Result<Vec<Template>, TemplateError> {
    if settings.connection_templates.len() >= MAX_TEMPLATES {
        return Err(TemplateError::Full);
    }
    let next = Template::capture(settings, name)?;
    if settings
        .connection_templates
        .iter()
        .any(|existing| existing.name == next.name)
    {
        return Err(TemplateError::Duplicate);
    }
    let mut output = settings.connection_templates.clone();
    output.push(next);
    Ok(output)
}

pub(super) fn save(path: &Path, templates: &[Template]) -> Result<(), String> {
    let mut document = AppSettings::editable_settings(path)?;
    document.insert(
        "connection_templates".to_owned(),
        serde_json::to_value(templates).map_err(|e| e.to_string())?,
    );
    super::write_settings_atomically(
        path,
        &serde_json::to_vec_pretty(&document).map_err(|e| e.to_string())?,
    )
}

pub(super) fn display_order(templates: &[Template], order: Order) -> Vec<usize> {
    let mut indices: Vec<_> = (0..templates.len().min(MAX_TEMPLATES)).collect();
    match order {
        Order::Saved => {}
        Order::Name => indices.sort_by(|a, b| templates[*a].name.cmp(&templates[*b].name)),
        Order::Reverse => indices.reverse(),
    }
    indices
}
