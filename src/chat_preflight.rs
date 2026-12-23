//! An explicit setup check. No HTTP/credential API or persistence dependencies.
use super::{
    AppSettings, LlmProvider, UiLanguage, effective_llm_http_endpoint, url_host_is_loopback,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProxyPolicy {
    NotApplicable,
    Bypass,
    SystemEnvironment,
    InvalidRoute,
}

pub(super) fn proxy_policy(settings: &AppSettings) -> ProxyPolicy {
    if settings.llm_provider == LlmProvider::Candle {
        return ProxyPolicy::NotApplicable;
    }
    match effective_llm_http_endpoint(settings) {
        Some(url) if url_host_is_loopback(&url) => ProxyPolicy::Bypass,
        Some(_) => ProxyPolicy::SystemEnvironment,
        None => ProxyPolicy::InvalidRoute,
    }
}
impl ProxyPolicy {
    pub(super) fn label(self, lang: UiLanguage) -> &'static str {
        match self {
            Self::NotApplicable => {
                lang.text("プロキシなし：端末内のCandle", "No proxy: on-device Candle")
            }
            Self::Bypass => lang.text("プロキシを使わない：ループバック", "Proxy bypass: loopback"),
            Self::SystemEnvironment => lang.text(
                "プロキシはシステム／環境設定に従う（利用有無は未確認）",
                "Uses system/environment proxy policy; actual use unverified",
            ),
            Self::InvalidRoute => lang.text(
                "URLを確認できず、プロキシ方式は未確定",
                "Invalid URL; proxy policy unavailable",
            ),
        }
    }
}

pub(super) fn check_settings(settings: &AppSettings) -> String {
    let lang = settings.ui_language;
    let model = if settings.model.trim().is_empty() {
        lang.text("モデルIDが未入力", "Model ID is missing")
    } else {
        lang.text(
            "モデルIDは入力済み、存在・応答は未確認",
            "Model ID is present; availability and replies are unverified",
        )
    };
    let duplicate_path = settings.llm_provider == LlmProvider::OpenAiCompatible
        && matches!(super::chat_endpoint_guide::path_hint(&settings.openai_compatible_url),
            Some(super::chat_endpoint_guide::PathHint::CheckDuplicate));
    let route = if duplicate_path {
        lang.text("URLのパスの重複を確認してください（自動変更なし）",
            "Check for a duplicate URL path; nothing is rewritten")
    } else { match proxy_policy(settings) {
        ProxyPolicy::InvalidRoute => lang.text(
            "URLの形式または接続方式が不適合",
            "URL format or connection type is invalid",
        ),
        _ => lang.text(
            "URLの形式を確認済み、到達性・認証は未確認",
            "URL syntax checked; reachability and authentication are unverified",
        ),
    }};
    format!(
        "{route} / {model} / {}. {}",
        proxy_policy(settings).label(lang),
        lang.text(
            "送信・生成・キー読み取り・保存はしていません。",
            "No requests, generation, key access or settings writes."
        )
    )
}

#[cfg(feature = "candle")]
pub(super) fn candle_result(
    report: aivtuber_candle_qwen2::preflight::Report,
    lang: UiLanguage,
) -> String {
    use aivtuber_candle_qwen2::preflight::{Architecture, Budget, FileFinding, Pair, limits};
    let tr = |ja, en| lang.text(ja, en);
    let finding = |value| match value {
        FileFinding::Unspecified => tr("未指定", "Not selected"),
        FileFinding::Missing => tr("ファイルがない", "File not found"),
        FileFinding::Inaccessible => tr("参照・読み取り不可", "Cannot access or read"),
        FileFinding::NotAFile => tr("通常のファイルではない", "Not a regular file"),
        FileFinding::Empty => tr("空のファイル", "Empty file"),
        FileFinding::WrongType => tr("形式が非対応か破損", "Unsupported or damaged format"),
        FileFinding::HeaderOnly => tr("形式の一部を確認", "Part of format verified"),
    };
    let arch = match report.architecture {
        Architecture::Qwen2 => "Qwen2 / Qwen2.5",
        Architecture::Gemma3 => "Gemma3",
        Architecture::Unsupported => tr("非対応のアーキテクチャ", "Unsupported model architecture"),
        Architecture::Unknown => tr("アーキテクチャ未確認", "Architecture unverified"),
    };
    let pair = match report.pair {
        Pair::PartialMatch => tr(
            "特殊トークン3種が一致。モデル全体は未確認",
            "Three special-token IDs match; full compatibility unverified",
        ),
        Pair::ConfirmedMismatch => tr(
            "特殊トークンIDが不一致。対応する組を選択",
            "Special-token IDs mismatch. Select a matching pair",
        ),
        Pair::Embedded => tr(
            "外部tokenizerは使わず、GGUF内を使用",
            "Uses the GGUF’s embedded tokenizer",
        ),
        Pair::Unverified => tr(
            "モデルとtokenizerの組は未確認",
            "Model/tokenizer compatibility unverified",
        ),
    };
    let (limit, reserve) = limits();
    let budget = match report.budget {
        Budget::Unknown => tr("入力トークン数は未確認", "Input token count unverified").to_owned(),
        Budget::Fits { input, remaining } => format!(
            "{}: {input}+{reserve}/{limit} · {} {remaining}",
            tr("入力+出力枠", "Input + output reserve"),
            tr("余裕", "Remaining")
        ),
        Budget::OmitsOlder {
            input,
            user_turns,
            remaining,
        } => format!(
            "{} {user_turns} · {input}+{reserve}/{limit} · {} {remaining}",
            tr("省略する古い発言の組", "Older user turns omitted"),
            tr("余裕", "Remaining")
        ),
        Budget::TooLong { input } => format!(
            "{}: {input}+{reserve}/{limit}",
            tr(
                "直近の必須入力だけでも上限超過",
                "Required input alone exceeds the limit"
            )
        ),
    };
    let tokenizer = if report.pair == Pair::Embedded {
        "GGUF"
    } else {
        finding(report.tokenizer)
    };
    format!(
        "GGUF: {} / {arch} / tokenizer: {tokenizer}\n{pair}\n{budget}. {}",
        finding(report.model),
        tr(
            "検査時の設定・下書きに対する結果です。生成は未確認。",
            "Applies to settings and draft at inspection; generation unverified."
        )
    )
}

#[test]
fn reconcile_v0200_chat_preflight_network_dry_run_never_echoes_url_or_tokens() {
    let mut settings = AppSettings {
        llm_provider: LlmProvider::OpenAiCompatible,
        ..Default::default()
    };
    for (url, policy) in [
        ("http://[::1]:8000/v1", ProxyPolicy::Bypass),
        (
            "https://example.invalid:8443/v1",
            ProxyPolicy::SystemEnvironment,
        ),
        (
            ({ let mut url = reqwest::Url::parse("https://example.invalid/v1").unwrap(); url.set_username("fixture-user").unwrap(); url.set_password(Some("fixture-pass")).unwrap(); url.to_string() }).as_str(),
            ProxyPolicy::InvalidRoute,
        ),
    ] {
        settings.openai_compatible_url = url.into();
        assert_eq!(proxy_policy(&settings), policy);
        let result = check_settings(&settings);
        assert!(
            !result.contains("offline-fixture.invalid")
                && !result.contains("fixture-user")
                && !result.contains("fixture-pass")
        );
        assert!(result.contains("保存はしていません"));
    }
}

#[test]
fn reconcile_v0201_dry_run_never_writes_settings_and_marks_duplicate_path() {
    let settings = AppSettings {
        llm_provider: LlmProvider::OpenAiCompatible,
        openai_compatible_url: "https://example.invalid/v1/v1/chat/completions".into(),
        model: "fixture-model".into(), ..Default::default()
    };
    let before = serde_json::to_value(&settings).unwrap();
    let check = check_settings(&settings);
    assert!(check.contains("パスの重複"));
    assert!(check.contains("送信・生成・キー読み取り・保存はしていません"));
    assert_eq!(serde_json::to_value(&settings).unwrap(), before);
}

#[cfg(all(test, feature = "candle"))]
mod fixtures {
    use aivtuber_candle_qwen2::preflight::{self, Architecture, Budget, FileFinding, Pair};
    use std::path::Path;

    fn gguf() -> Vec<u8> {
        fn count(out: &mut Vec<u8>, n: u64) {
            out.extend_from_slice(&n.to_le_bytes());
        }
        fn string(out: &mut Vec<u8>, text: &str) {
            count(out, text.len() as u64);
            out.extend_from_slice(text.as_bytes());
        }
        let mut out = b"GGUF".to_vec();
        out.extend_from_slice(&3_u32.to_le_bytes());
        count(&mut out, 0);
        count(&mut out, 2);
        string(&mut out, "general.architecture");
        out.extend_from_slice(&8_u32.to_le_bytes());
        string(&mut out, "qwen2");
        string(&mut out, "tokenizer.ggml.tokens");
        out.extend_from_slice(&9_u32.to_le_bytes());
        out.extend_from_slice(&8_u32.to_le_bytes());
        count(&mut out, 4);
        for token in ["[UNK]", "<|im_start|>", "<|im_end|>", "<|endoftext|>"] {
            string(&mut out, token);
        }
        out
    }

    fn synthetic_tokenizer(marker: u32) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "version":"1.0", "truncation":null, "padding":null, "added_tokens":[],
            "normalizer":null, "pre_tokenizer":{"type":"WhitespaceSplit"}, "post_processor":null, "decoder":null,
            "model":{"type":"WordLevel","unk_token":"[UNK]","vocab":{
                "[UNK]":0, "<|im_start|>":1,"<|im_end|>":marker,"<|endoftext|>":3
            }}
        })).unwrap()
    }

    #[test]
    fn reconcile_v0204_chat_preflight_reports_file_shapes_without_using_names_as_types() {
        let temp = crate::stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
        let file = temp.audio(); // deliberately a non-GGUF suffix
        let tokenizer = temp.output_base().with_extension("txt");
        let check = |p: &Path| preflight::inspect(p, &tokenizer, "", &[]).model;
        assert_eq!(check(Path::new("")), FileFinding::Unspecified);
        assert_eq!(check(&file), FileFinding::Missing);
        assert_eq!(check(file.parent().unwrap()), FileFinding::NotAFile);
        std::fs::write(&file, b"").unwrap();
        assert_eq!(check(&file), FileFinding::Empty);
        let message = super::candle_result(preflight::inspect(&file, &tokenizer, "", &[]), super::UiLanguage::Japanese);
        assert!(message.contains("空のファイル"));
        std::fs::write(&file, b"RIFFjunk").unwrap();
        assert_eq!(check(&file), FileFinding::WrongType);
        std::fs::write(&file, b"GGUF").unwrap();
        assert_eq!(
            preflight::inspect(&file, &tokenizer, "", &[]).architecture,
            Architecture::Unknown
        );
        std::fs::write(&file, gguf()).unwrap();
        assert_eq!(check(&file), FileFinding::HeaderOnly);
    }

    #[test]
    fn reconcile_v0202_mismatched_fixture_has_no_budget_or_generation_confirmation() {
        let temp = crate::stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
        let model = temp.audio();
        let tokenizer = temp.output_base().with_extension("txt");
        std::fs::write(&model, gguf()).unwrap();
        std::fs::write(&tokenizer, synthetic_tokenizer(7)).unwrap();
        let report = preflight::inspect(&model, &tokenizer, "", &[("user".into(), "fixture".into())]);
        assert_eq!(report.pair, Pair::ConfirmedMismatch);
        assert_eq!(report.budget, Budget::Unknown);
        let shown = super::candle_result(report, super::UiLanguage::Japanese);
        assert!(shown.contains("不一致") && shown.contains("生成は未確認"));
    }

    #[test]
    fn reconcile_v0203_chat_preflight_detects_marker_mismatch_and_exact_context_boundary() {
        let temp = crate::stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
        let model = temp.audio();
        let tokenizer = temp.output_base().with_extension("txt");
        std::fs::write(&model, gguf()).unwrap();
        std::fs::write(&tokenizer, synthetic_tokenizer(7)).unwrap();
        let h = [("user".into(), "new".into())];
        let inspect = |h: &[(String, String)]| {
            preflight::inspect(&model, &tokenizer, "our configured persona", h)
        };
        let mismatch = inspect(&h);
        assert_eq!(mismatch.pair, Pair::ConfirmedMismatch);
        assert_eq!(mismatch.budget, Budget::Unknown);
        std::fs::write(&tokenizer, synthetic_tokenizer(2)).unwrap();
        let matching = inspect(&h);
        assert_eq!(matching.pair, Pair::PartialMatch);
        let Budget::Fits { input, .. } = matching.budget else {
            panic!("{matching:?}")
        };
        let (limit, reserve) = preflight::limits();
        let latest_at_limit = format!("new{}", " x".repeat(limit - reserve - input));
        let full = [("user".into(), latest_at_limit.clone())];
        assert_eq!(
            inspect(&full).budget,
            Budget::Fits {
                input: limit - reserve,
                remaining: 0
            }
        );
        let older = [
            ("user".into(), "previous".into()),
            ("assistant".into(), "reply".into()),
            ("user".into(), latest_at_limit.clone()),
        ];
        assert_eq!(
            inspect(&older).budget,
            Budget::OmitsOlder {
                input: limit - reserve,
                user_turns: 1,
                remaining: 0
            }
        );
        let overflow = [("user".into(), latest_at_limit + " x")];
        assert_eq!(
            inspect(&overflow).budget,
            Budget::TooLong {
                input: limit - reserve + 1
            }
        );
    }
}
