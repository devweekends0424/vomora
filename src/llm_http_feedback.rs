//! User-facing classifications never include server response bodies or credentials.
use reqwest::StatusCode;
use std::time::{Duration, Instant};

pub(super) const MODEL_LIST_TTL: Duration = Duration::from_secs(300);

pub(super) fn list_is_stale(fetched_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(fetched_at) >= MODEL_LIST_TTL
}

pub(super) fn canonical_model_ids(ids: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut list: Vec<_> = ids.into_iter().map(|id| super::chat_route_settings::model_id(&id).to_owned()).filter(|id| !id.is_empty()).collect();
    list.sort_unstable();
    list.dedup();
    list
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CatalogMatch {
    Unverified,
    Exact,
    NotListed,
}

pub(super) fn match_fresh_catalog(
    model: &str,
    catalog: &[String],
    fetched_at: Option<Instant>,
    now: Instant,
) -> CatalogMatch {
    let model = super::chat_route_settings::model_id(model);
    if model.is_empty() || catalog.is_empty() || fetched_at.is_none_or(|at| list_is_stale(at, now)) {
        return CatalogMatch::Unverified;
    }
    if catalog.iter().any(|listed| listed == model) {
        CatalogMatch::Exact
    } else {
        CatalogMatch::NotListed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operation {
    List,
    Generate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Authentication,
    Forbidden,
    ListUnsupported,
    ModelOrRouteMissing,
    RateLimited,
    NotReady,
    Other(u16),
}

impl Failure {
    pub(super) fn classify(status: StatusCode, operation: Operation) -> Self {
        match status.as_u16() {
            401 => Self::Authentication,
            403 => Self::Forbidden,
            404 if operation == Operation::List => Self::ListUnsupported,
            404 => Self::ModelOrRouteMissing,
            429 => Self::RateLimited,
            503 => Self::NotReady,
            other => Self::Other(other),
        }
    }

    pub(super) fn message(self) -> String {
        match self {
            Self::Authentication => "HTTP 401: 認証できません。接続先専用キーを確認してください。",
            Self::Forbidden => "HTTP 403: この操作の権限がありません。アカウントや利用権限を確認してください。",
            Self::ListUnsupported => "HTTP 404: モデル一覧の経路が見つかりません。モデルIDは手入力できます。生成可否は未確認です。",
            Self::ModelOrRouteMissing => "HTTP 404: 指定モデルまたは生成経路が見つかりません。サーバー上のモデルIDとURLを確認してください。",
            Self::RateLimited => "HTTP 429: リクエスト制限に達しました。待ち時間や割当を確認してください。",
            Self::NotReady => "HTTP 503: サーバーが準備中または一時的に利用できません。起動状態を確認してください。",
            Self::Other(code) => return format!("HTTP {code}: リクエストが成功しませんでした。"),
        }.to_owned()
    }
}

pub(super) fn status_result(status: StatusCode, operation: Operation) -> Result<(), Failure> {
    if status.is_client_error() || status.is_server_error() {
        Err(Failure::classify(status, operation))
    } else {
        Ok(())
    }
}

pub(super) fn connection_failed(service: &str, error: &reqwest::Error) -> String {
    if error.is_connect() {
        format!("{service}へ接続できません。サーバーの起動とURLを確認してください。")
    } else if error.is_timeout() {
        format!("{service}の応答が時間内に届きませんでした。")
    } else {
        format!("{service}への通信に失敗しました。")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v0680_requires_full_case_sensitive_quantization_id_in_a_fresh_catalog() {
        let list = canonical_model_ids(["actor:Q4_K_M", "actor:Q8_0"].map(str::to_owned));
        let now = Instant::now();
        for id in ["actor:Q4_K_M", "actor:Q8_0"] {
            assert_eq!(match_fresh_catalog(id, &list, Some(now), now), CatalogMatch::Exact);
        }
        for id in ["actor", "actor:Q4", "actor:q8_0"] {
            assert_eq!(match_fresh_catalog(id, &list, Some(now), now), CatalogMatch::NotListed);
        }
        assert_eq!(match_fresh_catalog("actor", &list, Some(now), now + MODEL_LIST_TTL), CatalogMatch::Unverified);
        assert_eq!(match_fresh_catalog("actor", &[], Some(now), now), CatalogMatch::Unverified);
    }

    #[test]
    fn reconcile_v0196_llm_model_catalog_age_and_exact_model_ids() {
        let t = Instant::now();
        assert!(!list_is_stale(
            t,
            t + MODEL_LIST_TTL - Duration::from_millis(1)
        ));
        assert!(list_is_stale(t, t + MODEL_LIST_TTL));
        assert_eq!(
            canonical_model_ids(
                ["model:Q4", "model:Q8", "model:Q4", "Model:Q4", ""].map(str::to_owned)
            ),
            ["Model:Q4", "model:Q4", "model:Q8"]
        );
    }

    #[test]
    fn reconcile_v0198_llm_model_catalog_failure_distinguishes_status_and_operation_without_body() {
        for (code, expected) in [
            (401, Failure::Authentication),
            (403, Failure::Forbidden),
            (404, Failure::ModelOrRouteMissing),
            (429, Failure::RateLimited),
            (503, Failure::NotReady),
            (500, Failure::Other(500)),
        ] {
            let status = StatusCode::from_u16(code).unwrap();
            let failure = status_result(status, Operation::Generate).unwrap_err();
            assert_eq!(failure, expected);
            let message = failure.message();
            assert!(message.contains(&code.to_string()));
            assert!(!message.contains("private fixture body"));
        }
        let list = status_result(StatusCode::NOT_FOUND, Operation::List).unwrap_err();
        assert_eq!(list, Failure::ListUnsupported);
        assert!(list.message().contains("手入力"));
        assert!(
            !Failure::ModelOrRouteMissing
                .message()
                .contains("モデル一覧")
        );
        assert!(status_result(StatusCode::OK, Operation::Generate).is_ok());
    }
}
