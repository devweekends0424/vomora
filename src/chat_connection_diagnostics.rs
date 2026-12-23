use std::{
    io::Write,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use super::{
    AppSettings, ConversationTarget, LlmProvider, ResourceSafetySnapshot, UiLanguage,
    configured_llm_endpoint, effective_llm_http_endpoint, local_inference_memory_floor,
    url_host_is_loopback,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Code {
    Responded,
    RedirectDeclined,
    NoResponse,
    TimedOut,
    Cancelled,
}

impl Code {
    pub(super) fn text(self, lang: UiLanguage) -> &'static str {
        match self {
            Self::Responded => lang.text(
                "外部サーバーからHTTP応答あり。認証・モデルの返答は未確認。",
                "External endpoint returned HTTP. Authentication and model replies are unverified.",
            ),
            Self::RedirectDeclined => lang.text(
                "転送が要求されました。転送先には接続せず、モデル応答は未確認です。",
                "Redirect declined. Model replies remain unverified.",
            ),
            Self::NoResponse => lang.text(
                "外部サーバーからHTTP応答を受け取れません。モデル応答は未確認。",
                "No HTTP response from the external endpoint. Model replies are unverified.",
            ),
            Self::TimedOut => lang.text(
                "再確認は時間切れ。モデル応答は未確認です。",
                "Connectivity recheck timed out. Model replies are unverified.",
            ),
            Self::Cancelled => lang.text(
                "再確認を中止。結果は使用しません。",
                "Connectivity recheck cancelled. Result discarded.",
            ),
        }
    }
    pub(super) fn result_id(self) -> &'static str {
        match self {
            Self::Responded => "HTTP_RESPONDED",
            Self::RedirectDeclined => "REDIRECT_DECLINED",
            Self::NoResponse => "NO_RESPONSE",
            Self::TimedOut => "TIMEOUT",
            Self::Cancelled => "CANCELLED",
        }
    }
}

pub(super) fn is_same(original: &ConversationTarget, current: &ConversationTarget) -> bool {
    original == current
}

pub(super) fn external_endpoint(settings: &AppSettings) -> Option<reqwest::Url> {
    if settings.llm_provider != LlmProvider::OpenAiCompatible {
        return None;
    }
    effective_llm_http_endpoint(settings)
        .filter(|url| url.scheme() == "https" && !url_host_is_loopback(url))
}

fn response_code(status: reqwest::StatusCode) -> Code {
    if status.is_redirection() {
        Code::RedirectDeclined
    } else {
        Code::Responded
    }
}

/// Intentional one-shot probe, no credentials, conversation, redirect or provider fallback.
pub(super) fn probe(url: reqwest::Url, canceled: &AtomicBool) -> Code {
    if canceled.load(Ordering::Acquire) {
        return Code::Cancelled;
    }
    if url.scheme() != "https"
        || url_host_is_loopback(&url)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Code::NoResponse;
    }
    let Ok(client) = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(6))
        .build()
    else {
        return Code::NoResponse;
    };
    if canceled.load(Ordering::Acquire) {
        return Code::Cancelled;
    }
    let result = client.head(url).send();
    if canceled.load(Ordering::Acquire) {
        return Code::Cancelled;
    }
    match result {
        Ok(response) => response_code(response.status()),
        Err(error) if error.is_timeout() => Code::TimedOut,
        Err(_) => Code::NoResponse,
    }
}

pub(super) fn write_result(path: &Path, code: Code) -> std::io::Result<()> {
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    writeln!(
        out,
        "vomora_route_check_v1\nresult={}\ngeneration=UNVERIFIED",
        code.result_id()
    )?;
    out.sync_all()
}

fn memory_values(
    snapshot: &ResourceSafetySnapshot,
    now_ms: u128,
    floor: Option<u64>,
) -> (Option<u64>, Option<u64>) {
    let measured = now_ms
        .checked_sub(snapshot.sampled_at_unix_ms)
        .filter(|age| *age <= super::MEMORY_SAMPLE_MAX_AGE_MS)
        .and(snapshot.system_available_memory_bytes);
    (measured, floor)
}

pub(super) fn memory_notice(settings: &AppSettings, snapshot: &ResourceSafetySnapshot) -> String {
    let base = configured_llm_endpoint(settings);
    let floor = local_inference_memory_floor(
        settings.llm_provider,
        base,
        Path::new(settings.candle_model_path.trim()),
    )
    .ok()
    .flatten();
    let (measured, floor) = memory_values(snapshot, super::unix_time_millis(), floor);
    let lang = settings.ui_language;
    let size = |bytes: Option<u64>| {
        bytes.map_or_else(
            || lang.text("未計測／不明", "Unavailable").to_owned(),
            |n| format!("{:.2} GiB", n as f64 / 1_073_741_824.0),
        )
    };
    format!(
        "{}: {} / {}: {}",
        lang.text(
            "空きメモリ（直近の実測）",
            "Available memory (latest measurement)"
        ),
        size(measured),
        lang.text("起動判断の必要量（概算）", "Admission estimate"),
        size(floor)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reconcile_v0205_chat_connection_diagnostics_unknown_memory_is_not_zero_or_an_estimate() {
        let snapshot = ResourceSafetySnapshot {
            sampled_at_unix_ms: 1000,
            system_available_memory_bytes: Some(0),
            ..Default::default()
        };
        assert_eq!(
            memory_values(&snapshot, 1001, Some(33)),
            (Some(0), Some(33))
        );
        assert_eq!(
            memory_values(
                &snapshot,
                1000 + super::super::MEMORY_SAMPLE_MAX_AGE_MS + 1,
                Some(33)
            ),
            (None, Some(33))
        );
        assert_eq!(
            memory_values(&ResourceSafetySnapshot::default(), 0, None),
            (None, None)
        );
    }

    #[test]
    fn reconcile_v0209_chat_connection_diagnostics_redacted_report_and_external_scope() {
        let sample = AppSettings {
            llm_provider: LlmProvider::OpenAiCompatible,
            openai_compatible_url: "https://private-name.invalid/v1".into(),
            model: "private-model".into(),
            ..Default::default()
        };
        assert!(external_endpoint(&sample).is_some());
        let local = AppSettings {
            openai_compatible_url: "http://[::1]:8080/v1".into(),
            ..sample.clone()
        };
        assert!(external_endpoint(&local).is_none());
        let invalid = AppSettings {
            openai_compatible_url: ({ let mut url = reqwest::Url::parse("https://private-name.invalid/v1").unwrap(); url.set_username("fixture-user").unwrap(); url.set_password(Some("fixture-pass")).unwrap(); url.to_string() }).as_str().into(),
            ..sample.clone()
        };
        assert!(external_endpoint(&invalid).is_none());
        assert!(!is_same(
            &super::super::conversation_target(&sample),
            &super::super::conversation_target(&local)
        ));
        assert_eq!(
            response_code(reqwest::StatusCode::UNAUTHORIZED),
            Code::Responded
        );
        assert_eq!(
            response_code(reqwest::StatusCode::FOUND),
            Code::RedirectDeclined
        );
        let dir = super::super::stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
        let file = dir.audio();
        write_result(&file, Code::Responded).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "vomora_route_check_v1\nresult=HTTP_RESPONDED\ngeneration=UNVERIFIED\n"
        );
        assert!(write_result(&file, Code::NoResponse).is_err());
    }
}
