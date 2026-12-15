use crate::tts_failure::SpeechFailure;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Serialize;

const MAX_AUDIO_BYTES: usize = 128 * 1024 * 1024;
const MAX_MODEL_LIST_BYTES: usize = 1024 * 1024;
const MAX_SCHEMA_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_TEXT_CHARS: usize = 4096;
const MAX_CAPTION_CHARS: usize = 2048;

#[derive(Serialize)]
struct SpeechRequest<'a> {
    model: &'a str,
    input: &'a str,
    voice: &'a str,
    speed: f32,
    response_format: &'static str,
    irodori: IrodoriOptions<'a>,
}

#[derive(Serialize)]
struct IrodoriOptions<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    caption: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    style_caption: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CaptionFormat {
    Legacy,
    Style,
}

impl<'a> IrodoriOptions<'a> {
    fn for_caption(caption: &'a str, format: Option<CaptionFormat>) -> Self {
        Self {
            caption: (format == Some(CaptionFormat::Legacy)).then_some(caption),
            style_caption: (format == Some(CaptionFormat::Style)).then_some(caption),
        }
    }
}

fn caption_format_from_schema(schema: &serde_json::Value) -> Option<CaptionFormat> {
    schema
        .pointer("/paths/~1v1~1audio~1speech/post")?
        .as_object()?;
    let schemas = schema.pointer("/components/schemas")?.as_object()?;
    let fields = schemas
        .get("IrodoriOptions")
        .or_else(|| schemas.get("IrodoriOptions-Input"))?
        .get("properties")?
        .as_object()?;
    if fields.contains_key("style_caption") && fields.contains_key("voice_caption") {
        Some(CaptionFormat::Style)
    } else if fields.contains_key("caption") && !fields.contains_key("style_caption") {
        Some(CaptionFormat::Legacy)
    } else {
        None
    }
}

async fn server_caption_format(
    client: &reqwest::Client,
    base_url: &reqwest::Url,
    cancel: Arc<AtomicBool>,
) -> Result<CaptionFormat, SpeechFailure> {
    let label = "Irodori-TTSスタイル仕様";
    let mut schema_url = base_url.clone();
    schema_url.set_path("/openapi.json");
    let request = client.get(schema_url).timeout(Duration::from_secs(5));
    let response = crate::http_cancel::send(request, cancel.clone())
        .await
        .map_err(|error| request_error(error, label))?;
    let response = reject_redirect(response, label)?;
    if !response.status().is_success() {
        return Err(SpeechFailure::Failed(format!(
            "Irodori-TTSのスタイル仕様を確認できません（HTTP {}）。サーバーのOpenAPIを有効にするか、スタイル欄を空にしてください。",
            response.status()
        )));
    }
    let bytes = crate::http_cancel::read_bounded_body(response, MAX_SCHEMA_BYTES, label, cancel)
        .await
        .map_err(|error| request_error(error, label))?;
    let schema = serde_json::from_slice(&bytes)
        .map_err(|_| "Irodori-TTSのスタイル仕様を読めません。".to_owned())?;
    caption_format_from_schema(&schema).ok_or_else(|| {
        "Irodori-TTSのスタイル形式を判定できません。スタイル欄を空にするか、対応版のサーバーを使ってください。".to_owned()
    }).map_err(SpeechFailure::Failed)
}

pub struct Synthesis {
    pub wav: Vec<u8>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum ReadinessError {
    Cancelled,
    InvalidSettings,
    Unreachable,
    TimedOut,
    Http(u16),
    InvalidResponse,
}

impl ReadinessError {
    pub(crate) fn retryable(self) -> bool {
        matches!(self, Self::Unreachable | Self::TimedOut | Self::Http(408 | 429 | 500..=599))
    }

    pub(crate) fn message(self) -> String {
        match self {
            Self::Cancelled => "Irodori-TTS準備確認を中止しました。".into(),
            Self::InvalidSettings => "Irodori-TTSのローカルURLとモデルIDを確認してください。".into(),
            Self::Unreachable => "Irodori-TTSに接続できません。HDD接続とサーバーの起動状態を確認してください。".into(),
            Self::TimedOut => "Irodori-TTSの確認がタイムアウトしました。サーバー負荷を確認してください。".into(),
            Self::Http(code) => format!("Irodori-TTSのモデル一覧取得に失敗しました（HTTP {code}）。サーバー設定を確認してください。"),
            Self::InvalidResponse => "Irodori-TTSのモデル一覧の応答形式または容量が不正です。対応するサーバーの版を確認してください。".into(),
        }
    }

    fn transport(error: crate::http_cancel::Error) -> Self {
        match error {
            crate::http_cancel::Error::Cancelled => Self::Cancelled,
            crate::http_cancel::Error::Request(error) if error.is_timeout() => Self::TimedOut,
            crate::http_cancel::Error::Request(_) => Self::Unreachable,
            crate::http_cancel::Error::Response(_) => Self::InvalidResponse,
        }
    }
}

fn model_list_ready(bytes: &[u8], model: &str) -> Result<bool, ReadinessError> {
    let models: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|_| ReadinessError::InvalidResponse)?;
    let entries = models.get("data").and_then(serde_json::Value::as_array)
        .ok_or(ReadinessError::InvalidResponse)?;
    let mut found = false;
    for entry in entries {
        let id = entry.get("id").and_then(serde_json::Value::as_str)
            .ok_or(ReadinessError::InvalidResponse)?;
        found |= id == model;
    }
    Ok(found)
}

pub async fn check_model_ready(base_url: &str, model: &str) -> Result<bool, String> {
    check_model_ready_cancellable(base_url, model, Arc::new(AtomicBool::new(false)))
        .await.map_err(ReadinessError::message)
}

pub(crate) async fn check_model_ready_cancellable(
    base_url: &str,
    model: &str,
    cancel: Arc<AtomicBool>,
) -> Result<bool, ReadinessError> {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(ReadinessError::Cancelled);
    }
    let mut models_url = local_base_url(base_url).map_err(|_| ReadinessError::InvalidSettings)?;
    let model = model.trim();
    if model.is_empty() || model.len() > 128 {
        return Err(ReadinessError::InvalidSettings);
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| ReadinessError::InvalidSettings)?;
    models_url.set_path("/v1/models");
    let response = crate::http_cancel::send(client.get(models_url), cancel.clone())
        .await.map_err(ReadinessError::transport)?;
    if !response.status().is_success() {
        return Err(ReadinessError::Http(response.status().as_u16()));
    }
    let bytes = crate::http_cancel::read_bounded_body(
        response,
        MAX_MODEL_LIST_BYTES,
        "Irodori-TTSモデル一覧",
        cancel.clone(),
    )
    .await.map_err(ReadinessError::transport)?;
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(ReadinessError::Cancelled);
    }
    model_list_ready(&bytes, model)
}

pub async fn synthesize_cancellable(
    base_url: &str,
    model: &str,
    voice: &str,
    caption: &str,
    speed: f32,
    text: &str,
    cancel: Arc<AtomicBool>,
) -> Result<Synthesis, SpeechFailure> {
    let base_url = local_base_url(base_url)?;
    let model = model.trim();
    let voice = voice.trim();
    let caption = caption.trim();
    if model.is_empty() || model.len() > 128 {
        return Err(SpeechFailure::Failed("Irodori-TTSのモデルIDを設定してください。".to_owned()));
    }
    if voice.is_empty() || voice.len() > 128 {
        return Err(SpeechFailure::Failed("Irodori-TTSの音声IDを設定してください（Voice Designでは none）。".to_owned()));
    }
    if caption.chars().count() > MAX_CAPTION_CHARS {
        return Err(SpeechFailure::Failed(format!(
            "Irodori-TTSの音声スタイルは{MAX_CAPTION_CHARS}文字以内にしてください。"
        )));
    }
    if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
        return Err(SpeechFailure::Failed(format!(
            "Irodori-TTSへ送る文章は1〜{MAX_TEXT_CHARS}文字にしてください。"
        )));
    }
    if !speed.is_finite() || !(0.25..=4.0).contains(&speed) {
        return Err(SpeechFailure::Failed("Irodori-TTSの読み上げ速度は0.25〜4.0の範囲で指定してください。".to_owned()));
    }

    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|error| format!("Irodori-TTSクライアントを準備できません: {error}"))?;

    let mut models_url = base_url.clone();
    models_url.set_path("/v1/models");
    let response = crate::http_cancel::send(client.get(models_url), cancel.clone())
        .await
        .map_err(|error| request_error(error, "Irodori-TTSモデル一覧"))?;
    let response = reject_redirect(response, "Irodori-TTSモデル一覧")?;
    if !response.status().is_success() {
        return Err(SpeechFailure::Failed(format!(
            "Irodori-TTSモデル一覧を取得できません（HTTP {}）。localhostのサーバー状態を確認してください。",
            response.status()
        )));
    }
    let bytes = crate::http_cancel::read_bounded_body(
        response,
        MAX_MODEL_LIST_BYTES,
        "Irodori-TTSモデル一覧",
        cancel.clone(),
    )
    .await
    .map_err(|error| request_error(error, "Irodori-TTSモデル一覧"))?;
    let models: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|_| "Irodori-TTSモデル一覧の応答形式を読み取れません。".to_owned())?;
    let loaded = models
        .get("data")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("id").and_then(serde_json::Value::as_str))
        .any(|id| id == model);
    if !loaded {
        return Err(SpeechFailure::Failed(format!(
            "Irodori-TTSモデル「{model}」がlocalhostサーバーで利用可能と確認できません。サーバーのモデルIDと読込状態を確認してください。"
        )));
    }

    let caption_format = if caption.is_empty() {
        None
    } else {
        Some(server_caption_format(&client, &base_url, cancel.clone()).await?)
    };
    let mut speech_url = base_url;
    speech_url.set_path("/v1/audio/speech");
    let response = crate::http_cancel::send(
        client.post(speech_url).json(&SpeechRequest {
            model,
            input: text,
            voice,
            speed,
            response_format: "wav",
            irodori: IrodoriOptions::for_caption(caption, caption_format),
        }),
        cancel.clone(),
    )
    .await
    .map_err(|error| request_error(error, "Irodori-TTS音声合成"))?;
    let response = reject_redirect(response, "Irodori-TTS音声合成")?;
    if !response.status().is_success() {
        return Err(SpeechFailure::Failed(format!(
            "Irodori-TTS音声合成に失敗しました（HTTP {}）。モデル、音声ID、サーバーのログを確認してください。",
            response.status()
        )));
    }
    let wav =
        crate::http_cancel::read_bounded_body(response, MAX_AUDIO_BYTES, "Irodori-TTS音声", cancel)
            .await
            .map_err(|error| request_error(error, "Irodori-TTS音声"))?;
    if wav.get(0..4) != Some(b"RIFF") || wav.get(8..12) != Some(b"WAVE") {
        return Err(SpeechFailure::Failed("Irodori-TTSが有効なWAV音声を返しませんでした。".to_owned()));
    }
    Ok(Synthesis { wav })
}

fn local_base_url(value: &str) -> Result<reqwest::Url, String> {
    let url =
        reqwest::Url::parse(value.trim()).map_err(|_| "Irodori-TTSのURLが不正です。".to_owned())?;
    if url.scheme() != "http"
        || !matches!(
            url.host_str(),
            Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
        )
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return Err("Irodori-TTSはこのMac上のlocalhost基点URLだけ利用できます（例: http://127.0.0.1:8088）。".to_owned());
    }
    Ok(url)
}

fn reject_redirect(response: reqwest::Response, label: &str) -> Result<reqwest::Response, String> {
    if response.status().is_redirection() {
        return Err(format!(
            "{label}がリダイレクトされました。安全のため追跡しません。"
        ));
    }
    Ok(response)
}

fn request_error(error: crate::http_cancel::Error, label: &str) -> SpeechFailure {
    SpeechFailure::Failed(match error {
        crate::http_cancel::Error::Cancelled => return SpeechFailure::Cancelled(None),
        crate::http_cancel::Error::Request(error) if error.is_timeout() => {
            format!("{label}がタイムアウトしました。Irodori-TTSサーバーの応答を確認してください。")
        }
        crate::http_cancel::Error::Request(_) => {
            format!(
                "{label}に接続できません。localhostでIrodori-TTSサーバーが起動しているか確認してください。"
            )
        }
        crate::http_cancel::Error::Response(error) => error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn readiness_distinguishes_not_loaded_from_incompatible_model_lists() {
        assert_eq!(model_list_ready(br#"{"data":[]}"#, "one"), Ok(false));
        assert_eq!(model_list_ready(br#"{"data":[{"id":"one"}]}"#, "one"), Ok(true));
        assert_eq!(model_list_ready(br#"{"models":[]}"#, "one"), Err(ReadinessError::InvalidResponse));
        assert!(!ReadinessError::InvalidResponse.retryable());
        assert!(!ReadinessError::Http(404).retryable());
        assert!(ReadinessError::Http(503).retryable());
        assert!(ReadinessError::TimedOut.retryable());
    }

    #[test]
    fn readiness_cancel_before_setup_does_not_contact_a_server() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        assert_eq!(
            runtime.block_on(check_model_ready_cancellable("", "", Arc::new(AtomicBool::new(true)))),
            Err(ReadinessError::Cancelled)
        );
    }

    fn schema(fields: serde_json::Value) -> serde_json::Value {
        json!({
            "paths": {"/v1/audio/speech": {"post": {}}},
            "components": {"schemas": {"IrodoriOptions": {"properties": fields}}}
        })
    }

    #[test]
    fn caption_contract_preserves_legacy_and_uses_style_only_for_v5() {
        for (fields, expected) in [
            (json!({"caption": {}}), json!({"caption":"穏やか"})),
            (
                json!({"voice_caption": {}, "style_caption": {}}),
                json!({"style_caption":"穏やか"}),
            ),
        ] {
            let format = caption_format_from_schema(&schema(fields)).unwrap();
            assert_eq!(
                serde_json::to_value(IrodoriOptions::for_caption("穏やか", Some(format))).unwrap(),
                expected,
            );
        }
        assert_eq!(
            serde_json::to_value(IrodoriOptions::for_caption("", None)).unwrap(),
            json!({}),
        );
    }

    #[test]
    fn caption_contract_loopback_sends_one_request_per_version() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        use std::thread;

        for (fields, expected) in [
            (json!({"caption": {}}), json!({"caption":"穏やか"})),
            (
                json!({"voice_caption": {}, "style_caption": {}}),
                json!({"style_caption":"穏やか"}),
            ),
        ] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let server = thread::spawn(move || {
                let deadline = std::time::Instant::now() + Duration::from_secs(6);
                for (route, reply, content_type) in [
                    ("/v1/models", json!({"data":[{"id":"irodori-tts"}]}).to_string().into_bytes(), "application/json"),
                    ("/openapi.json", schema(fields).to_string().into_bytes(), "application/json"),
                    ("/v1/audio/speech", b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data\x02\0\0\0\0\0".to_vec(), "audio/wav"),
                ] {
                    let (mut stream, _) = loop {
                        assert!(std::time::Instant::now() < deadline, "missing {route}");
                        match listener.accept() {
                            Ok(pair) => break pair,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(5));
                            }
                            Err(e) => panic!("{e}"),
                        }
                    };
                    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    let mut reader = BufReader::new(&mut stream);
                    let mut first = String::new();
                    reader.read_line(&mut first).unwrap();
                    let mut first_parts = first.split_whitespace();
                    let synthesis = route == "/v1/audio/speech";
                    assert_eq!(first_parts.next(), Some(if synthesis { "POST" } else { "GET" }));
                    assert_eq!(first_parts.next(), Some(route));
                    let mut content_length = 0;
                    loop {
                        let mut line = String::new();
                        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                        if line == "\r\n" { break; }
                        if let Some((key, value)) = line.split_once(':')
                            && key.eq_ignore_ascii_case("content-length")
                        {
                            content_length = value.trim().parse::<usize>().unwrap();
                        }
                    }
                    if synthesis {
                        assert!((1..4096).contains(&content_length));
                        let mut body = vec![0; content_length];
                        reader.read_exact(&mut body).unwrap();
                        let document: serde_json::Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(document["irodori"], expected);
                        assert_eq!(document["input"], "試験");
                    }
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", reply.len()).unwrap();
                    stream.write_all(&reply).unwrap();
                }
            });
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let result = runtime.block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(8),
                    synthesize_cancellable(
                        &url,
                        "irodori-tts",
                        "none",
                        "穏やか",
                        1.0,
                        "試験",
                        Arc::new(AtomicBool::new(false)),
                    ),
                )
                .await
            });
            server.join().unwrap();
            assert_eq!(result.unwrap().unwrap().wav.len(), 46);
        }
    }

    #[test]
    fn caption_contract_unknown_schema_does_not_guess() {
        assert!(caption_format_from_schema(&schema(json!({"unrelated": {}}))).is_none());
        assert!(caption_format_from_schema(&schema(json!({"style_caption": {}}))).is_none());
        let mut unsupported = schema(json!({"caption": {}}));
        unsupported["paths"] = json!({});
        assert!(caption_format_from_schema(&unsupported).is_none());
    }
}
