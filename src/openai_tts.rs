use crate::tts_failure::SpeechFailure;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use reqwest::Client;
use serde::Serialize;

const API_ENDPOINT: &str = "https://api.openai.com/v1/audio/speech";
const MODELS_ENDPOINT: &str = "https://api.openai.com/v1/models";
const MAX_AUDIO_BYTES: usize = 128 * 1024 * 1024;
const MAX_ERROR_BYTES: usize = 16 * 1024;
const MAX_MODELS_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_TEXT_CHARS: usize = 4096;
const MAX_INSTRUCTIONS_CHARS: usize = 4096;

#[derive(Serialize)]
struct SpeechRequest<'a> {
    model: &'a str,
    input: &'a str,
    voice: &'a str,
    speed: f32,
    response_format: &'static str,
    #[serde(skip_serializing_if = "str::is_empty")]
    instructions: &'a str,
}

#[derive(Debug)]
pub struct Synthesis {
    pub wav: Vec<u8>,
}

/// Checks whether a configured Speech API model ID appears in this API key's
/// model list. This does not synthesize audio or prove endpoint entitlement.
pub async fn speech_model_listed(api_key: &str, model: &str) -> Result<bool, String> {
    speech_model_listed_at(MODELS_ENDPOINT, api_key, model, false).await
}

async fn speech_model_listed_at(
    endpoint: &str,
    api_key: &str,
    model: &str,
    allow_test_loopback: bool,
) -> Result<bool, String> {
    let endpoint = validate_models_endpoint(endpoint, allow_test_loopback)?;
    let api_key = api_key.trim();
    let model = model.trim();
    if api_key.is_empty() || api_key.len() > 8192 || api_key.chars().any(char::is_whitespace) {
        return Err("AIVTUBER_PUBLIC_OPENAI_API_KEYが未設定または不正です。".to_owned());
    }
    if model.is_empty() || model.len() > 256 {
        return Err("OpenAI TTSモデル名を入力してください（256文字以内）。".to_owned());
    }
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|_| "OpenAIモデル一覧確認のHTTPクライアントを準備できません。".to_owned())?;
    let response = client
        .get(endpoint)
        .bearer_auth(api_key)
        .send()
        .await
        .map_err(|_| {
            "OpenAIモデル一覧へ接続できませんでした。ネットワークを確認してください。".to_owned()
        })?;
    if response.status().is_redirection() {
        return Err(
            "OpenAIモデル一覧がリダイレクトを返しました。安全のため追跡しません。".to_owned(),
        );
    }
    if !response.status().is_success() {
        return Err(format!(
            "OpenAIモデル一覧を取得できませんでした（HTTP {}）。APIキーと組織設定を確認してください。",
            response.status()
        ));
    }
    let bytes = crate::http_cancel::read_bounded_body(
        response,
        MAX_MODELS_BYTES,
        "OpenAIモデル一覧",
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .map_err(|_| "OpenAIモデル一覧の応答を安全に読み取れませんでした。".to_owned())?;
    model_list_contains(&bytes, model)
}

fn model_list_contains(body: &[u8], model: &str) -> Result<bool, String> {
    let value: serde_json::Value = serde_json::from_slice(body)
        .map_err(|_| "OpenAIモデル一覧が有効なJSONではありません。".to_owned())?;
    let models = value
        .get("data")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "OpenAIモデル一覧の形式を確認できません。".to_owned())?;
    Ok(models.iter().any(|entry| {
        entry
            .get("id")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|id| id == model)
    }))
}

pub async fn synthesize_cancellable(
    api_key: &str,
    model: &str,
    voice: &str,
    instructions: &str,
    speed: f32,
    text: &str,
    cancel: Arc<AtomicBool>,
) -> Result<Synthesis, SpeechFailure> {
    synthesize_at(
        API_ENDPOINT,
        api_key,
        model,
        voice,
        instructions,
        speed,
        text,
        cancel,
    )
    .await
}

async fn synthesize_at(
    endpoint: &str,
    api_key: &str,
    model: &str,
    voice: &str,
    instructions: &str,
    speed: f32,
    text: &str,
    cancel: Arc<AtomicBool>,
) -> Result<Synthesis, SpeechFailure> {
    let endpoint = validate_endpoint(endpoint, cfg!(test))?;
    let api_key = api_key.trim();
    let model = model.trim();
    let voice = voice.trim();
    if api_key.is_empty() || api_key.len() > 8192 || api_key.chars().any(char::is_whitespace) {
        return Err(SpeechFailure::Failed("AIVTUBER_PUBLIC_OPENAI_API_KEYが未設定または不正です。".to_owned()));
    }
    if model.is_empty() || model.len() > 256 {
        return Err(SpeechFailure::Failed("OpenAI TTSモデル名を入力してください（256文字以内）。".to_owned()));
    }
    if voice.is_empty() || voice.len() > 128 {
        return Err(SpeechFailure::Failed("OpenAI TTS音声名を入力してください（128文字以内）。".to_owned()));
    }
    if instructions.chars().count() > MAX_INSTRUCTIONS_CHARS {
        return Err(SpeechFailure::Failed(format!(
            "OpenAI TTSの音声指示は{MAX_INSTRUCTIONS_CHARS}文字以内にしてください。"
        )));
    }
    if text.trim().is_empty() || text.chars().count() > MAX_TEXT_CHARS {
        return Err(SpeechFailure::Failed(format!(
            "OpenAI TTSへ送る文章は1〜{MAX_TEXT_CHARS}文字にしてください。"
        )));
    }
    if !speed.is_finite() || !(0.25..=4.0).contains(&speed) {
        return Err(SpeechFailure::Failed("OpenAI TTS速度は0.25〜4.0の範囲で指定してください。".to_owned()));
    }

    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| "OpenAI TTS HTTPクライアントを準備できません。".to_owned())?;
    let response = crate::http_cancel::send(
        client
            .post(endpoint)
            .bearer_auth(api_key)
            .json(&SpeechRequest {
                model,
                input: text,
                voice,
                speed,
                response_format: "wav",
                instructions,
            }),
        cancel.clone(),
    )
    .await
    .map_err(openai_http_error)?;
    if response.status().is_redirection() {
        return Err(SpeechFailure::Failed("OpenAI TTSがリダイレクトを返しました。安全のため追跡しません。".to_owned()));
    }
    if !response.status().is_success() {
        let status = response.status();
        let body = crate::http_cancel::read_bounded_body(
            response,
            MAX_ERROR_BYTES,
            "OpenAI TTSエラー応答",
            cancel,
        )
        .await;
        let body = match body {
            Ok(body) => body,
            Err(crate::http_cancel::Error::Cancelled) => {
                return Err(SpeechFailure::Cancelled(None));
            }
            Err(_) => Vec::new(),
        };
        let code = openai_error_code(&body);
        return Err(SpeechFailure::Failed(openai_error_message(status.as_u16(), code)));
    }
    if let Some(content_type) = response.headers().get(reqwest::header::CONTENT_TYPE) {
        let supported = content_type.to_str().ok()
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| ["audio/wav", "audio/x-wav", "audio/wave",
                "audio/vnd.wave", "application/octet-stream"].iter()
                .any(|kind| value.trim().eq_ignore_ascii_case(kind)));
        if !supported {
            return Err(SpeechFailure::Failed(crate::tts_failure::CLOUD_TTS_INVALID_AUDIO.to_owned()));
        }
    }
    let wav = crate::http_cancel::read_bounded_body(
        response,
        MAX_AUDIO_BYTES,
        "OpenAI TTSの音声",
        cancel.clone(),
    )
    .await
    .map_err(openai_http_error)?;
    crate::wav_audio::parse_wav_layout(&wav, &cancel).map_err(|error| match error {
        SpeechFailure::Cancelled(_) => error,
        _ => SpeechFailure::Failed(crate::tts_failure::CLOUD_TTS_INVALID_AUDIO.to_owned()),
    })?;
    Ok(Synthesis { wav })
}

fn openai_error_code(body: &[u8]) -> Option<&'static str> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let error = value.get("error")?;
    let code = error
        .get("code")
        .and_then(serde_json::Value::as_str)
        .or_else(|| error.get("type").and_then(serde_json::Value::as_str))?
        .to_ascii_lowercase();
    match code.as_str() {
        "insufficient_quota" | "billing_hard_limit_reached" => Some("insufficient_quota"),
        "model_not_found" => Some("model_not_found"),
        "permission_denied" | "permission_error" => Some("permission_denied"),
        "invalid_api_key" => Some("invalid_api_key"),
        "organization_deactivated" => Some("organization_deactivated"),
        "rate_limit_exceeded" => Some("rate_limit_exceeded"),
        "unsupported_country_region_territory" => Some("unsupported_country_region_territory"),
        _ => None,
    }
}

fn openai_error_message(status: u16, code: Option<&str>) -> String {
    let detail = match code {
        Some("insufficient_quota") => "APIプロジェクトの利用枠または請求設定を確認してください。",
        Some("model_not_found") => "APIプロジェクトでこのTTSモデルを利用できるか確認してください。",
        Some("permission_denied") => {
            "APIキーのプロジェクト権限とSpeech APIの利用可否を確認してください。"
        }
        Some("invalid_api_key") => "vomora用Keychain項目が有効なAPIキーか確認してください。",
        Some("organization_deactivated") => "OpenAI組織の状態を確認してください。",
        Some("rate_limit_exceeded") => {
            "APIプロジェクトのレート制限または利用枠を確認してください。"
        }
        Some("unsupported_country_region_territory") => {
            "APIを利用できる国・地域から接続しているか確認してください。"
        }
        _ if status == 403 => {
            "APIプロジェクト権限、接続地域・ネットワーク制限、TTSモデル利用可否を確認してください。"
        }
        _ => "モデル・音声・API利用枠を確認してください。",
    };
    match code {
        Some(code) => format!("OpenAI TTSに失敗しました（HTTP {status}, {code}）。{detail}"),
        None => format!("OpenAI TTSに失敗しました（HTTP {status}）。{detail}"),
    }
}

fn openai_http_error(error: crate::http_cancel::Error) -> SpeechFailure {
    SpeechFailure::Failed(match error {
        crate::http_cancel::Error::Cancelled => return SpeechFailure::Cancelled(None),
        crate::http_cancel::Error::Request(_) => {
            crate::tts_failure::CLOUD_SPEECH_TRANSPORT.to_owned()
        }
        crate::http_cancel::Error::Response(error) => error,
    })
}

fn validate_endpoint(value: &str, allow_test_loopback: bool) -> Result<reqwest::Url, String> {
    let endpoint =
        reqwest::Url::parse(value).map_err(|_| "OpenAI TTSの接続先URLが不正です。".to_owned())?;
    let official = endpoint.scheme() == "https" && endpoint.host_str() == Some("api.openai.com")
        && endpoint.port_or_known_default() == Some(443);
    let loopback_test = allow_test_loopback
        && endpoint.scheme() == "http"
        && matches!(endpoint.host_str(), Some("localhost" | "127.0.0.1" | "::1"));
    if (!official && !loopback_test)
        || endpoint.path() != "/v1/audio/speech"
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return Err("OpenAI TTSは公式HTTPSエンドポイントのみ利用できます。".to_owned());
    }
    Ok(endpoint)
}

fn validate_models_endpoint(
    value: &str,
    allow_test_loopback: bool,
) -> Result<reqwest::Url, String> {
    let endpoint =
        reqwest::Url::parse(value).map_err(|_| "OpenAIモデル一覧のURLが不正です。".to_owned())?;
    let official = endpoint.scheme() == "https" && endpoint.host_str() == Some("api.openai.com")
        && endpoint.port_or_known_default() == Some(443);
    let loopback_test = allow_test_loopback
        && endpoint.scheme() == "http"
        && matches!(endpoint.host_str(), Some("localhost" | "127.0.0.1" | "::1"));
    if (!official && !loopback_test)
        || endpoint.path() != "/v1/models"
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return Err("OpenAIモデル一覧は公式HTTPSエンドポイントのみ利用できます。".to_owned());
    }
    Ok(endpoint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn mock_response(response: &'static [u8]) -> (String, thread::JoinHandle<String>) {
        mock_response_at_path(response, "/v1/audio/speech")
    }

    fn mock_response_at_path(
        response: &'static [u8],
        path: &'static str,
    ) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            let mut body_size = None;
            loop {
                let count = stream.read(&mut buffer).unwrap();
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..count]);
                if body_size.is_none()
                    && let Some(boundary) =
                        request.windows(4).position(|window| window == b"\r\n\r\n")
                {
                    let headers = String::from_utf8_lossy(&request[..boundary]);
                    body_size = headers.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    });
                    if body_size.is_none() {
                        break;
                    }
                }
                if let (Some(body_size), Some(boundary)) = (
                    body_size,
                    request.windows(4).position(|window| window == b"\r\n\r\n"),
                ) && request.len() >= boundary + 4 + body_size
                {
                    break;
                }
            }
            stream.write_all(response).unwrap();
            String::from_utf8_lossy(&request).into_owned()
        });
        (format!("http://{address}{path}"), handle)
    }

    fn run_synthesize_at(
        endpoint: &str,
        api_key: &str,
        model: &str,
        voice: &str,
        instructions: &str,
        speed: f32,
        text: &str,
    ) -> Result<Synthesis, String> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(synthesize_at(
                endpoint,
                api_key,
                model,
                voice,
                instructions,
                speed,
                text,
                Arc::new(AtomicBool::new(false)),
            )).map_err(|error| error.to_string())
    }

    #[test]
    fn exposes_only_allowlisted_openai_error_codes() {
        assert_eq!(
            openai_error_code(br#"{"error":{"code":"insufficient_quota","message":"secret"}}"#),
            Some("insufficient_quota")
        );
        assert_eq!(
            openai_error_code(br#"{"error":{"code":"MODEL_NOT_FOUND"}}"#),
            Some("model_not_found")
        );
        assert_eq!(
            openai_error_code(
                br#"{"error":{"code":null,"type":"unsupported_country_region_territory"}}"#
            ),
            Some("unsupported_country_region_territory")
        );
        assert_eq!(
            openai_error_code(br#"{"error":{"code":null,"type":"permission_error"}}"#),
            Some("permission_denied")
        );
        assert_eq!(
            openai_error_code(br#"{"error":{"code":"arbitrary-provider-text"}}"#),
            None
        );
        assert!(openai_error_message(403, None).contains("APIプロジェクト権限"));
        assert!(!openai_error_message(403, None).contains("secret"));
    }

    #[test]
    fn model_list_check_uses_exact_ids_and_ignores_other_fields() {
        let body =
            br#"{"data":[{"id":"gpt-4o-mini-tts","permission":"read"},{"id":"gpt-4o-mini"}]}"#;
        assert!(model_list_contains(body, "gpt-4o-mini-tts").unwrap());
        assert!(!model_list_contains(body, "gpt-4o-mini-tts-preview").unwrap());
        assert!(model_list_contains(body, "gpt-4o-mini").unwrap());
        assert!(model_list_contains(b"{}", "gpt-4o-mini").is_err());
    }

    #[test]
    fn model_list_check_uses_fixed_get_endpoint_and_bearer_auth() {
        let response = b"HTTP/1.1 200 OK\r\nContent-Length: 35\r\nConnection: close\r\n\r\n{\"data\":[{\"id\":\"gpt-4o-mini-tts\"}]}";
        let (endpoint, server) = mock_response_at_path(response, "/v1/models");
        let listed = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(speech_model_listed_at(
                &endpoint,
                "local-test-key",
                "gpt-4o-mini-tts",
                true,
            ))
            .unwrap();
        assert!(listed);
        let request = server.join().unwrap();
        assert!(request.starts_with("GET /v1/models HTTP/1.1"));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer local-test-key")
        );
        assert!(!request.contains("input"));
    }

    #[test]
    fn model_list_check_refuses_redirects_and_non_official_hosts() {
        let response = b"HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:1/collect\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (endpoint, server) = mock_response_at_path(response, "/v1/models");
        let error = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(speech_model_listed_at(
                &endpoint,
                "local-test-key",
                "gpt-4o-mini-tts",
                true,
            ))
            .unwrap_err();
        assert!(error.contains("リダイレクト"));
        assert!(
            server
                .join()
                .unwrap()
                .starts_with("GET /v1/models HTTP/1.1")
        );
        assert!(validate_models_endpoint("https://example.com/v1/models", false).is_err());
        assert!(validate_models_endpoint("https://api.openai.com/v1/audio/speech", false).is_err());
    }

    #[test]
    fn reports_allowlisted_code_for_a_bounded_http_error_body() {
        let response = b"HTTP/1.1 403 Forbidden\r\nContent-Length: 65\r\nConnection: close\r\n\r\n{\"error\":{\"code\":\"permission_denied\",\"message\":\"private detail\"}}";
        let (endpoint, server) = mock_response(response);
        let error = run_synthesize_at(
            &endpoint,
            "local-test-key",
            "model",
            "alloy",
            "",
            1.0,
            "hello",
        )
        .unwrap_err();
        assert!(error.contains("HTTP 403, permission_denied"));
        assert!(!error.contains("private detail"));
        let request = server.join().unwrap();
        assert!(request.contains("POST /v1/audio/speech HTTP/1.1"));
    }

    #[test]
    fn production_endpoint_is_fixed_to_official_https_host() {
        assert!(API_ENDPOINT.starts_with("https://api.openai.com/"));
        assert!(validate_endpoint("http://127.0.0.1:1234/v1/audio/speech", false).is_err());
        assert!(validate_endpoint("https://api.openai.com:8443/v1/audio/speech", false).is_err());
        assert!(validate_endpoint("https://api.openai.com/v1/audio/speech", false).is_ok());
    }

    #[test]
    fn validates_text_voice_speed_and_secret_before_network() {
        assert!(run_synthesize_at(API_ENDPOINT, "", "model", "alloy", "", 1.0, "hello").is_err());
        assert!(run_synthesize_at(API_ENDPOINT, "key", "model", "", "", 1.0, "hello").is_err());
        assert!(
            run_synthesize_at(API_ENDPOINT, "key", "model", "alloy", "", 4.1, "hello").is_err()
        );
        assert!(run_synthesize_at(API_ENDPOINT, "key", "model", "alloy", "", 1.0, " ").is_err());
        assert!(
            run_synthesize_at(
                API_ENDPOINT,
                "key",
                "model",
                "alloy",
                "x".repeat(MAX_INSTRUCTIONS_CHARS + 1).as_str(),
                1.0,
                "hello"
            )
            .is_err()
        );
    }

    #[test]
    fn sends_explicit_request_and_accepts_only_wav_body() {
        let body = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data\x02\0\0\0\x01\0";
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        let response: &'static [u8] = Box::leak(response.into_boxed_slice());
        let (endpoint, server) = mock_response(response);
        let result = run_synthesize_at(
            &endpoint,
            "local-test-key",
            "gpt-test",
            "alloy",
            "gentle",
            1.25,
            "hello",
        )
        .unwrap();
        assert_eq!(result.wav, body);
        let request = server.join().unwrap();
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer local-test-key")
        );
        assert!(request.contains("\"response_format\":\"wav\""));
        assert!(request.contains("\"instructions\":\"gentle\""));
        assert!(request.contains("\"speed\":1.25"));
        assert!(!request.contains("api-key"));
    }

    #[test]
    fn rejects_non_audio_and_truncated_waveforms_without_exposing_body_text() {
        for (kind, body) in [
            ("application/json", &b"{\"message\":\"private fixture\"}"[..]),
            ("audio/wav", &b"RIFF\x04\0\0\0WAVE"[..]),
        ] {
            let mut response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len(),
            ).into_bytes();
            response.extend_from_slice(body);
            let (endpoint, server) = mock_response(Box::leak(response.into_boxed_slice()));
            let error = run_synthesize_at(&endpoint, "fixture-key", "model", "alloy", "", 1.0, "fixture").unwrap_err();
            assert_eq!(error, crate::tts_failure::CLOUD_TTS_INVALID_AUDIO);
            assert!(server.join().unwrap().starts_with("POST /v1/audio/speech HTTP/1.1"));
        }
    }

    #[test]
    fn interrupted_speech_is_not_automatically_resent_and_manual_retry_sends_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/v1/audio/speech", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let observed = count.clone();
        let done = Arc::new(AtomicBool::new(false));
        let finish = done.clone();
        let server = thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(4);
            while !finish.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                        let mut bytes = [0; 1024];
                        let n = stream.read(&mut bytes).unwrap();
                        assert!(bytes[..n].starts_with(b"POST /v1/audio/speech"));
                        observed.fetch_add(1, Ordering::Release);
                        // Simulate a disconnect after the request reaches the sink,
                        // before any response shape is available.
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(2)),
                    Err(e) => panic!("fixture accept: {e}"),
                }
            }
        });
        let request = || run_synthesize_at(&endpoint, "fixture-key", "model", "alloy", "", 1.0, "fixture");
        assert_eq!(request().unwrap_err(), crate::tts_failure::CLOUD_SPEECH_TRANSPORT);
        assert_eq!(count.load(Ordering::Acquire), 1);
        assert_eq!(request().unwrap_err(), crate::tts_failure::CLOUD_SPEECH_TRANSPORT);
        assert_eq!(count.load(Ordering::Acquire), 2);
        done.store(true, Ordering::Release);
        server.join().unwrap();
    }

    #[test]
    fn refuses_redirects_without_following_them() {
        let response = b"HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:1/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let response: &'static [u8] = Box::leak(response.to_vec().into_boxed_slice());
        let (endpoint, server) = mock_response(response);
        let error = run_synthesize_at(
            &endpoint,
            "local-test-key",
            "model",
            "alloy",
            "",
            1.0,
            "hello",
        )
        .unwrap_err();
        assert!(error.contains("リダイレクト"));
        let request = server.join().unwrap();
        assert!(request.contains("POST /v1/audio/speech HTTP/1.1"));
    }
}
