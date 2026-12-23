use crate::tts_failure::SpeechFailure;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use reqwest::blocking::{Client, Response};
use serde::Serialize;

const MAX_AUDIO_BYTES: usize = 128 * 1024 * 1024;
const MAX_MODEL_LIST_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_TEXT_CHARS: usize = 12_000;

#[derive(Serialize)]
struct SpeechRequest<'a> {
    model: &'a str,
    input: &'a str,
    voice: &'a str,
    speed: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    lang_code: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instruct: Option<&'a str>,
    response_format: &'static str,
}

pub struct Synthesis {
    pub wav: Vec<u8>,
}

pub fn check_model_ready(
    base_url: &str,
    model: &str,
    api_key: Option<&str>,
) -> Result<bool, String> {
    let base_url = local_base_url(base_url)?;
    let model = model.trim();
    if model.is_empty() || model.len() > 512 {
        return Err("MLX-AudioのモデルIDまたはローカルモデルパスを設定してください。".to_owned());
    }
    let client = build_client()?;
    let api_key = validate_api_key(api_key)?;
    let model_ids = list_model_ids(&client, base_url, api_key)?;
    Ok(model_ids.iter().any(|loaded| loaded == model))
}

pub async fn synthesize_cancellable(
    base_url: &str,
    api_key: Option<&str>,
    model: &str,
    voice: &str,
    lang_code: &str,
    speed: f32,
    instruct: &str,
    text: &str,
    cancel: Arc<AtomicBool>,
) -> Result<Synthesis, SpeechFailure> {
    let base_url = local_base_url(base_url)?;
    let model = model.trim();
    let voice = voice.trim();
    let lang_code = lang_code.trim();
    if model.is_empty() || model.len() > 512 {
        return Err(SpeechFailure::Failed("MLX-AudioのモデルIDまたはローカルモデルパスを設定してください。".to_owned()));
    }
    if voice.is_empty() || voice.len() > 128 {
        return Err(SpeechFailure::Failed("MLX-Audioの音声IDを設定してください。".to_owned()));
    }
    let lang_code = optional_language_code(lang_code)?;
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(SpeechFailure::Failed(format!(
            "MLX-Audioへ送る文章は{MAX_TEXT_CHARS}文字以内にしてください。"
        )));
    }
    if !speed.is_finite() || !(0.5..=2.0).contains(&speed) {
        return Err(SpeechFailure::Failed("MLX-Audioの読み上げ速度は0.5〜2.0の範囲で指定してください。".to_owned()));
    }
    if instruct.chars().count() > 2048 {
        return Err(SpeechFailure::Failed("MLX-Audioのスタイル指示は2048文字以内にしてください。".to_owned()));
    }

    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|error| format!("MLX-Audioクライアントを準備できません: {error}"))?;
    let api_key = validate_api_key(api_key)?;
    let model_ids =
        list_model_ids_cancellable(&client, base_url.clone(), api_key, cancel.clone()).await?;
    if !model_ids.iter().any(|loaded| loaded == model) {
        return Err(SpeechFailure::Failed(format!(
            "MLX-Audioモデル「{model}」はサーバーで読み込まれていません。MLX-Audio側でモデルを明示的に読み込んでください。vomoraはモデルを自動取得・読込しません。"
        )));
    }

    let mut speech_url = base_url;
    speech_url.set_path("/v1/audio/speech");
    let mut request = client.post(speech_url).json(&SpeechRequest {
        model,
        input: text,
        voice,
        speed,
        lang_code,
        instruct: (!instruct.trim().is_empty()).then_some(instruct.trim()),
        response_format: "wav",
    });
    if let Some(api_key) = api_key {
        request = request.bearer_auth(api_key);
    }
    let response = crate::http_cancel::send(request, cancel.clone())
        .await
        .map_err(|error| mlx_audio_http_error(error, "MLX-Audio音声合成"))?;
    let response = reject_async_redirect(response, "MLX-Audio音声合成")?;
    if !response.status().is_success() {
        return Err(SpeechFailure::Failed(format!(
            "MLX-Audio音声合成に失敗しました（HTTP {}）。モデル・音声ID・言語コードを確認してください。",
            response.status()
        )));
    }
    let wav =
        crate::http_cancel::read_bounded_body(response, MAX_AUDIO_BYTES, "MLX-Audio音声", cancel)
            .await
            .map_err(|error| mlx_audio_http_error(error, "MLX-Audio音声"))?;
    if wav.get(0..4) != Some(b"RIFF") || wav.get(8..12) != Some(b"WAVE") {
        return Err(SpeechFailure::Failed("MLX-Audioが有効なWAV音声を返しませんでした。".to_owned()));
    }
    Ok(Synthesis { wav })
}

async fn list_model_ids_cancellable(
    client: &reqwest::Client,
    mut base_url: reqwest::Url,
    api_key: Option<&str>,
    cancel: Arc<AtomicBool>,
) -> Result<Vec<String>, SpeechFailure> {
    base_url.set_path("/v1/models");
    let mut request = client.get(base_url);
    if let Some(api_key) = api_key {
        request = request.bearer_auth(api_key);
    }
    let response = crate::http_cancel::send(request, cancel.clone())
        .await
        .map_err(|error| mlx_audio_http_error(error, "MLX-Audioモデル一覧"))?;
    let response = reject_async_redirect(response, "MLX-Audioモデル一覧")?;
    if !response.status().is_success() {
        return Err(SpeechFailure::Failed(model_list_status_error(response.status())));
    }
    let bytes = crate::http_cancel::read_bounded_body(
        response,
        MAX_MODEL_LIST_BYTES,
        "MLX-Audioモデル一覧",
        cancel,
    )
    .await
    .map_err(|error| mlx_audio_http_error(error, "MLX-Audioモデル一覧"))?;
    parse_model_ids(&bytes).map_err(Into::into)
}

fn mlx_audio_http_error(error: crate::http_cancel::Error, label: &str) -> SpeechFailure {
    SpeechFailure::Failed(match error {
        crate::http_cancel::Error::Cancelled => return SpeechFailure::Cancelled(None),
        crate::http_cancel::Error::Request(error) => format!("{label}に失敗しました: {error}"),
        crate::http_cancel::Error::Response(error) => error,
    })
}

fn model_list_status_error(status: reqwest::StatusCode) -> String {
    if matches!(
        status,
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
    ) {
        return format!(
            "MLX-Audioモデル一覧を取得できません（HTTP {status}）。認証に失敗しました。APIキーが必要なサーバーでは有効なキーをvomoraのKeychainへ保存し、認証不要なサーバーでは保存キーを削除してください。"
        );
    }
    format!(
        "MLX-Audioモデル一覧を取得できません（HTTP {status}）。ローカルサーバーを確認してください。"
    )
}

fn reject_async_redirect(
    response: reqwest::Response,
    label: &str,
) -> Result<reqwest::Response, String> {
    if response.status().is_redirection() {
        return Err(format!(
            "{label}がリダイレクトされました。安全のため追跡しません。"
        ));
    }
    Ok(response)
}

fn list_model_ids(
    client: &Client,
    mut base_url: reqwest::Url,
    api_key: Option<&str>,
) -> Result<Vec<String>, String> {
    base_url.set_path("/v1/models");
    let mut request = client.get(base_url);
    if let Some(api_key) = api_key {
        request = request.bearer_auth(api_key);
    }
    let response = request
        .send()
        .map_err(|error| format!("MLX-Audioへ接続できません: {error}"))?;
    let response = reject_redirect(response, "MLX-Audioモデル一覧")?;
    if !response.status().is_success() {
        return Err(model_list_status_error(response.status()));
    }
    let bytes = read_bounded_body(response, MAX_MODEL_LIST_BYTES, "MLX-Audioモデル一覧")?;
    parse_model_ids(&bytes)
}

fn parse_model_ids(bytes: &[u8]) -> Result<Vec<String>, String> {
    #[derive(serde::Deserialize)]
    struct ModelList { data: Vec<ModelEntry> }
    #[derive(serde::Deserialize)]
    struct ModelEntry { id: String }
    let list: ModelList = serde_json::from_slice(bytes)
        .map_err(|_| "MLX-Audioのモデル一覧が不正です。読込済みか判断できません。".to_owned())?;
    if list.data.iter().any(|entry| entry.id.trim().is_empty()) {
        return Err("MLX-Audioのモデル一覧に空のIDがあります。読込済みか判断できません。".to_owned());
    }
    Ok(list.data.into_iter().map(|entry| entry.id).collect())
}

fn validate_api_key(api_key: Option<&str>) -> Result<Option<&str>, String> {
    let Some(api_key) = api_key.map(str::trim).filter(|key| !key.is_empty()) else {
        return Ok(None);
    };
    if api_key.len() > 4096 || !api_key.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
        return Err("MLX-Audio APIキーの形式が不正です。".to_owned());
    }
    Ok(Some(api_key))
}

fn optional_language_code(value: &str) -> Result<Option<&str>, String> {
    let value = value.trim();
    if value.len() > 32 {
        return Err("MLX-Audioの言語コードは32バイト以内にしてください。".to_owned());
    }
    Ok((!value.is_empty()).then_some(value))
}

fn build_client() -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|error| format!("MLX-Audioクライアントを準備できません: {error}"))
}

fn local_base_url(value: &str) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(value.trim())
        .map_err(|error| format!("MLX-Audio URLが不正です: {error}"))?;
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
        return Err(
            "MLX-AudioはこのMac上のlocalhost基点URLだけ利用できます（例: http://127.0.0.1:8000）。"
                .to_owned(),
        );
    }
    Ok(url)
}

fn reject_redirect(response: Response, label: &str) -> Result<Response, String> {
    if response.status().is_redirection() {
        return Err(format!(
            "{label}がリダイレクトされました。安全のため追跡しません。"
        ));
    }
    Ok(response)
}

fn read_bounded_body(
    mut response: Response,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(format!(
            "{label}が{} MiBを超えています。",
            max_bytes / 1024 / 1024
        ));
    }
    let mut body = Vec::with_capacity(max_bytes.min(64 * 1024));
    response
        .by_ref()
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|error| format!("{label}を読み取れません: {error}"))?;
    if body.len() > max_bytes {
        return Err(format!(
            "{label}が{} MiBを超えています。",
            max_bytes / 1024 / 1024
        ));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mlx_model_list_ready_missing_and_unknown_do_not_install_or_fallback() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for (status, response) in [
                ("200 OK", r#"{"data":[{"id":"chosen"},{"id":"default"}]}"#),
                ("200 OK", r#"{"data":[{"id":"default"}]}"#),
                ("200 OK", r#"{"status":"warming-up"}"#),
                ("503 Service Unavailable", "{}"),
                ("200 OK", r#"{"data":[{"id":"default"}]}"#),
            ] {
                let bound = std::time::Instant::now() + Duration::from_secs(3);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < bound => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(e) => panic!("fixture accept: {e}"),
                    }
                };
                stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut first = String::new();
                let mut reader = BufReader::new(&mut stream);
                reader.read_line(&mut first).unwrap();
                assert!(first.starts_with("GET /v1/models "), "{first}");
                while reader.read_line(&mut String::new()).unwrap() > 2 {}
                write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
            }
            let limit = std::time::Instant::now() + Duration::from_millis(80);
            while std::time::Instant::now() < limit {
                assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        assert_eq!(check_model_ready(&base, "chosen", None), Ok(true));
        assert_eq!(check_model_ready(&base, "chosen", None), Ok(false));
        assert!(check_model_ready(&base, "chosen", None).unwrap_err().contains("判断できません"));
        assert!(check_model_ready(&base, "chosen", None).unwrap_err().contains("503"));
        // The earlier probe was positive, but the server removed the model.
        // The actual utterance rechecks and must never POST a substitute model.
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let error = runtime.block_on(synthesize_cancellable(
            &base, None, "chosen", "fixture", "", 1.0, "", "fixture",
            Arc::new(AtomicBool::new(false)),
        )).err().expect("the selected model disappeared");
        assert_eq!(crate::tts_failure::classify_speech_failure_category(&error.to_string()), "local_model_not_ready");
        server.join().unwrap();
    }

    #[test]
    fn latest_mlx_audio_omits_blank_language_but_keeps_explicit_kokoro_setting() {
        for (configured, expected) in [(" ", None), (" j ", Some("j")), ("ja", Some("ja"))] {
            let request = SpeechRequest {
                model: "fixture",
                input: "試験",
                voice: "fixture",
                speed: 1.0,
                lang_code: optional_language_code(configured).unwrap(),
                instruct: None,
                response_format: "wav",
            };
            let value = serde_json::to_value(request).unwrap();
            assert_eq!(value.get("lang_code").and_then(|v| v.as_str()), expected);
            assert_eq!(value.get("lang_code").is_some(), expected.is_some());
        }
        assert!(optional_language_code(&"a".repeat(33)).is_err());
    }
}
