//! One-shot text-to-audio through the OpenAI Realtime GA WebSocket API.
//!
//! This sends only the selected speech text and voice instructions. It does not
//! capture microphone input or share an LLM conversation history.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, HeaderValue};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

pub const DEFAULT_MODEL: &str = "gpt-realtime-2.1-mini";

const WEBSOCKET_ENDPOINT: &str = "wss://api.openai.com/v1/realtime";
pub const OUTPUT_SAMPLE_RATE: u32 = 24_000;
pub(crate) const MAX_TEXT_CHARS: usize = 4096;
const MAX_INSTRUCTIONS_CHARS: usize = 4096;
const MAX_PCM_BYTES: usize = 48 * 1024 * 1024;
const MAX_PCM_CHUNK_BYTES: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);
use crate::tts_failure::{RemoteStop, SpeechFailure};

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

/// Only a validated response.done may authorize draining the remaining samples.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PcmPacket {
    Data(Vec<u8>),
    Complete,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct RealtimeWaits {
    pub(crate) receive_ms: u128,
    pub(crate) backpressure_ms: u128,
}
impl RealtimeWaits {
    fn observe(&mut self, queue: bool, elapsed: Duration) {
        let total=if queue { &mut self.backpressure_ms } else { &mut self.receive_ms };
        *total=total.saturating_add(elapsed.as_millis());
    }
}
static LOCAL_WAITS: std::sync::Mutex<RealtimeWaits> = std::sync::Mutex::new(RealtimeWaits {receive_ms:0,backpressure_ms:0});
pub(crate) fn local_waits() -> Option<RealtimeWaits> { Some(*LOCAL_WAITS.try_lock().ok()?) }
fn record_wait(queue:bool, elapsed:Duration) {
    if let Ok(mut waits)=LOCAL_WAITS.lock() { waits.observe(queue,elapsed); }
}
#[derive(Default)]
struct Backpressure(Option<Instant>);
impl Drop for Backpressure {
    fn drop(&mut self) {
        if let Some(first_full)=self.0 { record_wait(true,first_full.elapsed()); }
    }
}

#[test]
fn reconcile_v0056_provider_receive_and_sink_backpressure_delays_are_independent() {
    let fixture=|receive,queue| {
        let mut counts=RealtimeWaits::default();
        counts.observe(false,Duration::from_millis(receive));
        counts.observe(true,Duration::from_millis(queue));
        counts
    };
    assert_eq!(fixture(30,2),RealtimeWaits{receive_ms:30,backpressure_ms:2});
    assert_eq!(fixture(300,2),RealtimeWaits{receive_ms:300,backpressure_ms:2});
    assert_eq!(fixture(30,202),RealtimeWaits{receive_ms:30,backpressure_ms:202});
}

async fn enqueue_pcm(
    tx: &SyncSender<PcmPacket>,
    mut packet: PcmPacket,
    cancel: &AtomicBool,
) -> Result<(), SpeechFailure> {
    let mut backpressure=Backpressure::default();
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(SpeechFailure::Cancelled(None));
        }
        match tx.try_send(packet) {
            Ok(()) => return Ok(()),
            Err(TrySendError::Full(value)) => {
                backpressure.0.get_or_insert_with(Instant::now);
                packet = value;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(TrySendError::Disconnected(_)) => {
                return Err(if cancel.load(Ordering::Acquire) {
                    SpeechFailure::Cancelled(None)
                } else {
                    SpeechFailure::Failed("音声出力側が終了したため、Realtime音声を受け渡せませんでした。".to_owned())
                });
            }
        }
    }
}

pub async fn synthesize_stream_cancellable(
    api_key: &str,
    voice: &str,
    instructions: &str,
    speed: f32,
    text: &str,
    cancel: Arc<AtomicBool>,
    audio_chunks: SyncSender<PcmPacket>,
) -> Result<(), SpeechFailure> {
    validate_inputs(api_key, voice, instructions, speed, text)?;

    match timeout(
        REQUEST_TIMEOUT,
        synthesize_inner(
            WEBSOCKET_ENDPOINT,
            api_key.trim(),
            voice.trim(),
            instructions.trim(),
            speed,
            text.trim(),
            cancel.clone(),
            audio_chunks,
        ),
    )
    .await
    {
        Ok(result) => result,
        Err(_) if cancel.load(Ordering::Relaxed) => Err(SpeechFailure::Cancelled(Some(RemoteStop::SendUnconfirmed))),
        Err(_) => Err(SpeechFailure::Failed("OpenAI Realtime音声合成が時間内に完了しませんでした。".to_owned())),
    }
}

fn validate_inputs(
    api_key: &str,
    voice: &str,
    instructions: &str,
    speed: f32,
    text: &str,
) -> Result<(), SpeechFailure> {
    let api_key = api_key.trim();
    if api_key.is_empty() || api_key.len() > 8192 || api_key.chars().any(char::is_whitespace) {
        return Err(SpeechFailure::Failed("AIVTUBER_PUBLIC_OPENAI_API_KEYが未設定または不正です。".to_owned()));
    }
    if voice.trim().is_empty() || voice.chars().count() > 128 {
        return Err(SpeechFailure::Failed("OpenAI Realtimeの音声名を入力してください（128文字以内）。".to_owned()));
    }
    if instructions.chars().count() > MAX_INSTRUCTIONS_CHARS {
        return Err(SpeechFailure::Failed(format!(
            "OpenAI Realtimeの音声指示は{MAX_INSTRUCTIONS_CHARS}文字以内にしてください。"
        )));
    }
    if text.trim().is_empty() || text.chars().count() > MAX_TEXT_CHARS {
        return Err(SpeechFailure::Failed(format!(
            "OpenAI Realtimeへ送る文章は1〜{MAX_TEXT_CHARS}文字にしてください。"
        )));
    }
    if !speed.is_finite() || !(0.25..=1.5).contains(&speed) {
        return Err(SpeechFailure::Failed("OpenAI Realtimeの読み上げ速度は0.25〜1.5の範囲で指定してください。".to_owned()));
    }
    Ok(())
}

fn build_realtime_handshake(
    base_endpoint: &str, api_key: &str, allow_test_loopback: bool,
) -> Result<tokio_tungstenite::tungstenite::http::Request<()>, SpeechFailure> {
    let mut url = reqwest::Url::parse(base_endpoint)
        .map_err(|_| "OpenAI Realtime接続先が不正です。".to_owned())?;
    let official = url.scheme() == "wss" && url.host_str() == Some("api.openai.com")
        && url.port_or_known_default() == Some(443);
    let test_loopback = cfg!(test) && allow_test_loopback && url.scheme() == "ws"
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if (!official && !test_loopback) || url.path() != "/v1/realtime"
        || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some()
    {
        return Err(SpeechFailure::Failed("OpenAI Realtimeは公式の音声エンドポイントのみ利用できます。".into()));
    }
    url.query_pairs_mut().append_pair("model", DEFAULT_MODEL);
    let mut request = url.as_str().into_client_request()
        .map_err(|_| "OpenAI Realtime接続要求を作成できません。".to_owned())?;
    let mut bearer = HeaderValue::from_str(&format!("Bearer {api_key}"))
        .map_err(|_| "OpenAI APIキーの形式が不正です。".to_owned())?;
    bearer.set_sensitive(true);
    request.headers_mut().insert(AUTHORIZATION, bearer);
    Ok(request)
}

fn realtime_connect_error(error: tokio_tungstenite::tungstenite::Error) -> SpeechFailure {
    let message = match error {
        tokio_tungstenite::tungstenite::Error::Http(response) if matches!(response.status().as_u16(), 401 | 403) =>
            crate::tts_failure::REALTIME_HANDSHAKE_AUTH,
        _ => crate::tts_failure::REALTIME_TRANSPORT_INTERRUPTED,
    };
    SpeechFailure::Failed(message.to_owned())
}

async fn synthesize_inner(
    base_endpoint: &str,
    api_key: &str,
    voice: &str,
    instructions: &str,
    speed: f32,
    text: &str,
    cancel: Arc<AtomicBool>,
    audio_chunks: SyncSender<PcmPacket>,
) -> Result<(), SpeechFailure> {
    let request = build_realtime_handshake(base_endpoint, api_key, cfg!(test))?;

    let connected = tokio::select! {
        biased;
        _ = cancellation_requested(cancel.clone()) => return Err(SpeechFailure::Cancelled(None)),
        result = timeout(CONNECT_TIMEOUT, connect_async(request)) => match result {
            Ok(Ok((socket, _response))) => socket,
            Ok(Err(error)) => return Err(realtime_connect_error(error)),
            Err(_) => return Err(SpeechFailure::Failed(crate::tts_failure::REALTIME_TRANSPORT_INTERRUPTED.to_owned())),
        },
    };
    let mut socket = connected;

    let created = next_server_event(&mut socket, &cancel).await?;
    if created.get("type").and_then(Value::as_str) != Some("session.created") {
        return Err(SpeechFailure::Failed("OpenAI Realtimeからセッション開始を確認できませんでした。".to_owned()));
    }

    send_event(
        &mut socket,
        json!({
            "type": "session.update",
            "session": {
                "type": "realtime",
                "output_modalities": ["audio"],
                "audio": {
                    "output": {
                        "format": {"type": "audio/pcm", "rate": OUTPUT_SAMPLE_RATE},
                        "voice": voice,
                        "speed": speed
                    }
                }
            }
        }),
        &cancel,
    )
    .await?;
    wait_for_type(&mut socket, &cancel, "session.updated").await?;

    send_event(
        &mut socket,
        json!({
            "type": "conversation.item.create",
            "item": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": text}]
            }
        }),
        &cancel,
    )
    .await?;

    let mut response_instructions = String::from(
        "Speak the supplied text exactly as written. Do not answer it, paraphrase it, or add any words.",
    );
    if !instructions.trim().is_empty() {
        response_instructions.push_str(" Voice style: ");
        response_instructions.push_str(instructions.trim());
    }
    send_event(
        &mut socket,
        json!({
            "type": "response.create",
            "response": {
                "output_modalities": ["audio"],
                "instructions": response_instructions
            }
        }),
        &cancel,
    )
    .await?;

    let mut response_audio = ResponseAudioState::default();
    let result = async {
        loop {
            let started=Instant::now();
            let received=next_server_event(&mut socket, &cancel).await;
            record_wait(false,started.elapsed());
            let event=received?;
            if response_audio.handle_event(&event, &audio_chunks, &cancel).await?
                == ResponseAudioEvent::Completed
            {
                break;
            }
        }
        response_audio.finish()?;
        enqueue_pcm(&audio_chunks, PcmPacket::Complete, &cancel).await
    }.await;
    // Release the local producer before waiting for any network acknowledgement.
    // The playback worker observes the local stop flag independently.
    drop(audio_chunks);
    if matches!(result, Err(SpeechFailure::Cancelled(_))) {
        Err(cancel_response(&mut socket, response_audio.response_id.as_deref()).await)
    } else {
        result
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResponseAudioEvent {
    Continue,
    Completed,
}

#[derive(Default)]
struct ResponseAudioState {
    response_id: Option<String>,
    total_pcm_bytes: usize,
    trailing_pcm_byte: Option<u8>,
    seen_audio_events: std::collections::HashSet<String>,
}

fn usable_response_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        !id.is_empty() && id.len() <= 128 && id.trim() == *id && !id.chars().any(char::is_control)
    })
}

impl ResponseAudioState {
    async fn handle_event(
        &mut self,
        event: &Value,
        audio_chunks: &SyncSender<PcmPacket>,
        cancel: &Arc<AtomicBool>,
    ) -> Result<ResponseAudioEvent, SpeechFailure> {
        if cancel.load(Ordering::Acquire) {
            return Err(SpeechFailure::Cancelled(None));
        }
        match event.get("type").and_then(Value::as_str) {
            Some("response.created") => {
                if self.response_id.is_none() {
                    self.response_id = usable_response_id(&event["response"]["id"]).map(str::to_owned);
                }
                Ok(ResponseAudioEvent::Continue)
            }
            Some("response.output_audio.delta") => {
                if self.response_id.is_none()
                    || usable_response_id(&event["response_id"]) != self.response_id.as_deref()
                {
                    return Ok(ResponseAudioEvent::Continue);
                }
                // Use a usable protocol identity, not PCM bytes: real adjacent
                // frames can have identical samples. Unidentified frames keep
                // their existing bounded path and are not guessed duplicates.
                let id = event.get("event_id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.trim().is_empty() && id.trim() == *id && !id.chars().any(char::is_control));
                if let Some(id) = id {
                    if self.seen_audio_events.contains(id) {
                        return Ok(ResponseAudioEvent::Continue);
                    }
                    if id.len() > 128 || self.seen_audio_events.len() >= 65_536 {
                        return Err(SpeechFailure::Failed("Realtimeの音声イベント識別子の上限を超えました。".to_owned()));
                    }
                }
                let delta = event
                    .get("delta")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "OpenAI Realtimeの音声チャンク形式が不正です。".to_owned())?;
                let mut decoded = base64::engine::general_purpose::STANDARD
                    .decode(delta)
                    .map_err(|_| "OpenAI Realtimeの音声チャンクを読み取れません。".to_owned())?;
                if decoded.is_empty()
                    || decoded.len() > MAX_PCM_CHUNK_BYTES
                {
                    return Err(SpeechFailure::Failed("OpenAI Realtimeの音声チャンク長が不正です。".to_owned()));
                }
                let total_pcm_bytes = self.total_pcm_bytes.saturating_add(decoded.len());
                if total_pcm_bytes > MAX_PCM_BYTES {
                    return Err(SpeechFailure::Failed("OpenAI Realtimeの音声が48 MiBを超えました。".to_owned()));
                }
                // Delta boundaries are not sample boundaries. Keep at most
                // one byte across events and only send whole PCM16 samples.
                if let Some(low) = self.trailing_pcm_byte {
                    decoded.insert(0, low);
                }
                let trailing = if decoded.len().is_multiple_of(2) { None } else { decoded.pop() };
                if !decoded.is_empty() {
                    enqueue_pcm(audio_chunks, PcmPacket::Data(decoded), cancel).await?;
                }
                self.trailing_pcm_byte = trailing;
                if let Some(id) = id {
                    self.seen_audio_events.insert(id.to_owned());
                }
                self.total_pcm_bytes = total_pcm_bytes;
                Ok(ResponseAudioEvent::Continue)
            }
            Some("error") => Err(SpeechFailure::Failed(server_error(event))),
            Some("response.done") => {
                if self.response_id.is_none()
                    || usable_response_id(&event["response"]["id"]) != self.response_id.as_deref()
                {
                    return Ok(ResponseAudioEvent::Continue);
                }
                let status = event
                    .get("response")
                    .and_then(|response| response.get("status"))
                    .and_then(Value::as_str);
                if status != Some("completed") {
                    return Err(SpeechFailure::Failed("OpenAI Realtimeの音声応答が完了しませんでした。".to_owned()));
                }
                Ok(ResponseAudioEvent::Completed)
            }
            _ => Ok(ResponseAudioEvent::Continue),
        }
    }

    fn finish(&self) -> Result<(), SpeechFailure> {
        if self.trailing_pcm_byte.is_some() {
            return Err(SpeechFailure::Failed("OpenAI RealtimeのPCM音声がサンプルの途中で終了しました。".into()));
        }
        if self.total_pcm_bytes == 0 {
            return Err(SpeechFailure::Failed("OpenAI Realtimeが有効なPCM音声を返しませんでした。".to_owned()));
        }
        Ok(())
    }
}

async fn send_event(
    socket: &mut Socket,
    event: Value,
    cancel: &Arc<AtomicBool>,
) -> Result<(), SpeechFailure> {
    let message = Message::Text(event.to_string().into());
    tokio::select! {
        biased;
        _ = cancellation_requested(cancel.clone()) => {
            Err(SpeechFailure::Cancelled(None))
        }
        result = socket.send(message) => result.map_err(|_| SpeechFailure::Failed("OpenAI Realtimeへのイベント送信に失敗しました。".to_owned())),
    }
}

async fn wait_for_type(
    socket: &mut Socket,
    cancel: &Arc<AtomicBool>,
    expected: &str,
) -> Result<Value, SpeechFailure> {
    loop {
        let event = next_server_event(socket, cancel).await?;
        match event.get("type").and_then(Value::as_str) {
            Some(kind) if kind == expected => return Ok(event),
            Some("error") => return Err(SpeechFailure::Failed(server_error(&event))),
            _ => {}
        }
    }
}

async fn next_server_event(socket: &mut Socket, cancel: &Arc<AtomicBool>) -> Result<Value, SpeechFailure> {
    loop {
        let message = tokio::select! {
            biased;
            _ = cancellation_requested(cancel.clone()) => {
                return Err(SpeechFailure::Cancelled(None));
            }
            message = socket.next() => match message {
                Some(Ok(message)) => message,
                Some(Err(_)) => return Err(SpeechFailure::Failed(crate::tts_failure::REALTIME_TRANSPORT_INTERRUPTED.to_owned())),
                None => return Err(SpeechFailure::Failed(crate::tts_failure::REALTIME_TRANSPORT_INTERRUPTED.to_owned())),
            }
        };
        match message {
            Message::Text(text) => {
                return serde_json::from_str(text.as_str())
                    .map_err(|_| SpeechFailure::Failed("OpenAI Realtimeから不正なイベントを受信しました。".to_owned()));
            }
            Message::Ping(payload) => {
                tokio::select! {
                    biased;
                    _ = cancellation_requested(cancel.clone()) => return Err(SpeechFailure::Cancelled(None)),
                    result = timeout(Duration::from_millis(300), socket.send(Message::Pong(payload))) => {
                        if !matches!(result, Ok(Ok(()))) {
                            return Err(SpeechFailure::Failed(crate::tts_failure::REALTIME_TRANSPORT_INTERRUPTED.to_owned()));
                        }
                    }
                }
            }
            Message::Close(_) => {
                return Err(SpeechFailure::Failed(crate::tts_failure::REALTIME_TRANSPORT_INTERRUPTED.to_owned()));
            }
            Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
        }
    }
}

fn acknowledged_cancel(text: &str, expected_id: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Terminal<'a> {
        #[serde(rename = "type")]
        kind: &'a str,
        #[serde(borrow)]
        response: Response<'a>,
    }
    #[derive(serde::Deserialize)]
    struct Response<'a> { id: &'a str, status: &'a str }

    serde_json::from_str::<Terminal<'_>>(text).is_ok_and(|event| {
        event.kind == "response.done" && event.response.status == "cancelled" && event.response.id == expected_id
    })
}

// One response per socket. The playback worker observes the stop flag
// independently. Do not enqueue audio or retain provider content while waiting.
async fn cancel_response(socket: &mut Socket, response_id: Option<&str>) -> SpeechFailure {
    let request = response_id.map_or_else(
        || json!({"type": "response.cancel"}),
        |id| json!({"type": "response.cancel", "response_id": id}),
    );
    let cancel = Message::Text(request.to_string().into());
    let sent = matches!(
        timeout(Duration::from_millis(300), socket.send(cancel)).await,
        Ok(Ok(()))
    );
    let outcome = if sent && response_id.is_some() {
        let ack = timeout(Duration::from_millis(300), async {
            for _ in 0..8 {
                match socket.next().await {
                    Some(Ok(Message::Text(text))) if response_id.is_some_and(|id| acknowledged_cancel(text.as_str(), id)) => return true,
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
            false
        }).await;
        if ack.unwrap_or(false) { RemoteStop::Acknowledged } else { RemoteStop::Sent }
    } else if sent {
        RemoteStop::Sent // no bound response ID; even a reply cannot be attributed
    } else {
        RemoteStop::SendUnconfirmed
    };
    let _ = timeout(Duration::from_millis(100), socket.close(None)).await;
    SpeechFailure::Cancelled(Some(outcome))
}

async fn cancellation_requested(cancel: Arc<AtomicBool>) {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn server_error(event: &Value) -> String {
    let code = event
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        .filter(|code| {
            !code.is_empty()
                && code.len() <= 64
                && code.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
                })
        });
    code.map_or_else(
        || "OpenAI Realtime音声合成に失敗しました。モデル・音声・API利用枠を確認してください。".to_owned(),
        |code| format!("OpenAI Realtime音声合成に失敗しました（{code}）。モデル・音声・API利用枠を確認してください。"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE_RESPONSE: &str = "fixture-response";

    fn fixture_state() -> ResponseAudioState {
        ResponseAudioState { response_id: Some(FIXTURE_RESPONSE.into()), ..Default::default() }
    }

    fn created(id: &str) -> Value {
        json!({"type":"response.created", "response":{"id":id}})
    }

    fn done(id: &str, status: &str) -> Value {
        json!({"type":"response.done", "response":{"id":id, "status":status}})
    }

    #[test]
    fn realtime_handshake_binds_synthetic_authorization_only_to_official_voice_origin() {
        for other in [
            "https://api.openai.com/v1/realtime",
            "wss://api.openai.com/v1/audio/speech",
            "wss://api.openai.com:8443/v1/realtime",
            "wss://example.invalid/v1/realtime",
            "wss://api.openai.com/v1/realtime?model=override",
            "ws://127.0.0.1:8890/v1/realtime",
        ] {
            assert!(build_realtime_handshake(other, "fixture-key", false).is_err());
        }
        let request = build_realtime_handshake(WEBSOCKET_ENDPOINT, "fixture-key", false).unwrap();
        assert_eq!(request.uri().host(), Some("api.openai.com"));
        assert_eq!(request.uri().path(), "/v1/realtime");
        let auth = request.headers().get(AUTHORIZATION).unwrap();
        assert!(auth.is_sensitive());
        assert_eq!(auth, "Bearer fixture-key");
    }

    #[test]
    fn realtime_handshake_auth_and_network_errors_have_distinct_safe_messages() {
        use tokio_tungstenite::tungstenite::{Error, http::Response};
        let denied = Error::Http(Box::new(Response::builder().status(401).body(None).unwrap()));
        let refused = Error::Io(std::io::ErrorKind::ConnectionRefused.into());
        assert_eq!(realtime_connect_error(denied).to_string(), crate::tts_failure::REALTIME_HANDSHAKE_AUTH);
        let network = realtime_connect_error(refused).to_string();
        assert_eq!(network, crate::tts_failure::REALTIME_TRANSPORT_INTERRUPTED);
        assert!(network.contains("自動再送しません") && !network.contains("認証"));
    }

    #[test]
    fn synthetic_response_cancel_requires_a_matching_terminal_provider_ack() {
        assert!(acknowledged_cancel(&done(FIXTURE_RESPONSE, "cancelled").to_string(), FIXTURE_RESPONSE));
        for event in [done("previous-response", "cancelled"), done(FIXTURE_RESPONSE, "completed"),
            created(FIXTURE_RESPONSE), json!({"type":"response.done","response":{"status":"cancelled"}})] {
            assert!(!acknowledged_cancel(&event.to_string(), FIXTURE_RESPONSE));
        }
    }

    fn delta_event(id: &str, pcm: &[u8]) -> Value {
        json!({
            "type": "response.output_audio.delta",
            "event_id": id,
            "response_id": FIXTURE_RESPONSE,
            "delta": base64::engine::general_purpose::STANDARD.encode(pcm)
        })
    }

    #[test]
    fn reconcile_v0060_fresh_realtime_response_never_mixes_old_deltas_or_partial_pcm() {
        let rt=tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            let generation_cancel=Arc::new(AtomicBool::new(false));
            let packet=|response: &str, id: &str, sample: &[u8]| {
                let mut event=delta_event(id,sample);
                event["response_id"]=json!(response);
                event
            };
            let (old_tx,old_rx)=std::sync::mpsc::sync_channel(8);
            let mut old=ResponseAudioState::default();
            old.handle_event(&created("old"),&old_tx,&generation_cancel).await.unwrap();
            old.handle_event(&packet("old","first",&[7,8,9]),&old_tx,&generation_cancel).await.unwrap();
            assert_eq!(old_rx.try_recv().unwrap(),PcmPacket::Data(vec![7,8]));
            assert!(old.trailing_pcm_byte.is_some());
            drop((old,old_rx,old_tx));

            let (new_tx,new_rx)=std::sync::mpsc::sync_channel(8);
            let mut fresh=ResponseAudioState::default();
            assert_eq!(fresh.handle_event(&packet("old","late",&[2,2]),&new_tx,&generation_cancel).await,
                Ok(ResponseAudioEvent::Continue));
            fresh.handle_event(&created("new"),&new_tx,&generation_cancel).await.unwrap();
            fresh.handle_event(&packet("old","first",&[4,4]),&new_tx,&generation_cancel).await.unwrap();
            fresh.handle_event(&packet("new","first",&[53]),&new_tx,&generation_cancel).await.unwrap();
            fresh.handle_event(&packet("new","second",&[54,55,56]),&new_tx,&generation_cancel).await.unwrap();
            assert_eq!(fresh.handle_event(&done("old","completed"),&new_tx,&generation_cancel).await,
                Ok(ResponseAudioEvent::Continue));
            assert_eq!(fresh.handle_event(&done("new","completed"),&new_tx,&generation_cancel).await,
                Ok(ResponseAudioEvent::Completed));
            fresh.finish().unwrap();
            assert_eq!(new_rx.try_recv().unwrap(),PcmPacket::Data(vec![53,54,55,56]));
            assert!(new_rx.try_recv().is_err());
        });
    }

    #[test]
    fn realtime_migration_text_to_pcm_websocket_loopback() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            timeout(Duration::from_secs(8), async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let endpoint = format!("ws://{}/v1/realtime", listener.local_addr().unwrap());
                let server = async {
                    let (connection, _) = listener.accept().await.unwrap();
                    let mut ws = tokio_tungstenite::accept_hdr_async(
                        connection,
                        |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                         response: tokio_tungstenite::tungstenite::handshake::server::Response| {
                            assert_eq!(request.uri().path(), "/v1/realtime");
                            assert_eq!(request.uri().query(), Some("model=gpt-realtime-2.1-mini"));
                            assert_eq!(request.headers()[AUTHORIZATION], "Bearer synthetic-key");
                            Ok(response)
                        },
                    ).await.unwrap();
                    ws.send(Message::Text(json!({"type":"session.created"}).to_string().into()))
                        .await.unwrap();
                    for expected in ["session.update", "conversation.item.create", "response.create"] {
                        let frame = ws.next().await.unwrap().unwrap();
                        let value: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                        assert_eq!(value["type"], expected);
                        match expected {
                            "session.update" => {
                                assert_eq!(value["session"]["audio"]["output"]["format"]["rate"], 24000);
                                assert_eq!(value["session"]["output_modalities"], json!(["audio"]));
                                ws.send(Message::Text(json!({"type":"session.updated"}).to_string().into()))
                                    .await.unwrap();
                            }
                            "conversation.item.create" => {
                                assert_eq!(value["item"]["content"], json!([{
                                    "type":"input_text", "text":"短いテスト"
                                }]));
                            }
                            _ => assert_eq!(value["response"]["output_modalities"], json!(["audio"])),
                        }
                    }
                    for value in [
                        created(FIXTURE_RESPONSE),
                        delta_event("ws-fixture-1", &[0x34, 0x12]),
                        done(FIXTURE_RESPONSE, "completed"),
                    ] {
                        ws.send(Message::Text(value.to_string().into())).await.unwrap();
                    }
                };
                let (send, receive) = std::sync::mpsc::sync_channel(2);
                let client = synthesize_inner(
                    &endpoint, "synthetic-key", "marin", "", 1.0, "短いテスト",
                    Arc::new(AtomicBool::new(false)), send,
                );
                let (_, result) = tokio::join!(server, client);
                result.unwrap();
                assert_eq!(receive.try_recv().unwrap(), PcmPacket::Data(vec![0x34, 0x12]));
                assert_eq!(receive.try_recv().unwrap(), PcmPacket::Complete);
            }).await.unwrap();
        });
    }

    #[tokio::test(flavor = "current_thread")]
    async fn late_cancelled_session_audio_cannot_enter_the_next_utterance_channel() {
        timeout(Duration::from_secs(8), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("ws://{}/v1/realtime", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                for (turn, pcm) in [(0, vec![0x11, 0x00]), (1, vec![0x22, 0x00])] {
                    let (connection, _) = listener.accept().await.unwrap();
                    let mut ws = tokio_tungstenite::accept_async(connection).await.unwrap();
                    ws.send(Message::Text(json!({"type":"session.created"}).to_string().into()))
                        .await.unwrap();

                    let update = ws.next().await.unwrap().unwrap();
                    assert_eq!(serde_json::from_str::<Value>(update.to_text().unwrap()).unwrap()["type"], "session.update");
                    ws.send(Message::Text(json!({"type":"session.updated"}).to_string().into()))
                        .await.unwrap();
                    for expected in ["conversation.item.create", "response.create"] {
                        let frame = ws.next().await.unwrap().unwrap();
                        assert_eq!(serde_json::from_str::<Value>(frame.to_text().unwrap()).unwrap()["type"], expected);
                    }

                    let response_id = if turn == 0 { "old-response" } else { "new-response" };
                    ws.send(Message::Text(created(response_id).to_string().into())).await.unwrap();
                    let mut audio = delta_event(if turn == 0 { "old-first" } else { "new-only" }, &pcm);
                    audio["response_id"] = json!(response_id);
                    ws.send(Message::Text(audio.to_string().into())).await.unwrap();
                    if turn == 0 {
                        let cancel = ws.next().await.unwrap().unwrap();
                        let cancel: Value = serde_json::from_str(cancel.to_text().unwrap()).unwrap();
                        assert_eq!(cancel["type"], "response.cancel");
                        assert_eq!(cancel["response_id"], response_id);
                        ws.send(Message::Text(done(response_id, "cancelled").to_string().into()))
                            .await.unwrap();
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        // A delayed frame on the old socket must not be routed through
                        // the separately-created sender for the following utterance.
                        let _ = ws.send(Message::Text(delta_event("old-late", &[0x33, 0x00]).to_string().into())).await;
                    } else {
                        ws.send(Message::Text(done("old-response", "completed").to_string().into())).await.unwrap();
                        ws.send(Message::Text(done(response_id, "completed").to_string().into()))
                            .await.unwrap();
                    }
                }
            });

            let cancel_old = Arc::new(AtomicBool::new(false));
            let (old_sender, old_receiver) = std::sync::mpsc::sync_channel(4);
            let first_endpoint = endpoint.clone();
            let first_cancel_flag = cancel_old.clone();
            let first = tokio::spawn(async move {
                synthesize_inner(&first_endpoint, "synthetic-key", "marin", "", 1.0, "旧発話", first_cancel_flag, old_sender).await
            });
            let first_packet = timeout(Duration::from_secs(3), async {
                loop {
                    if let Ok(packet) = old_receiver.try_recv() {
                        break packet;
                    }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
            assert_eq!(first_packet, PcmPacket::Data(vec![0x11, 0x00]));
            cancel_old.store(true, Ordering::Release);
            assert!(matches!(first.await.unwrap(), Err(SpeechFailure::Cancelled(Some(RemoteStop::Acknowledged)))));

            let (new_sender, new_receiver) = std::sync::mpsc::sync_channel(4);
            synthesize_inner(&endpoint, "synthetic-key", "marin", "", 1.0, "新発話", Arc::new(AtomicBool::new(false)), new_sender).await.unwrap();
            server.await.unwrap();

            assert!(old_receiver.try_iter().next().is_none());
            assert_eq!(new_receiver.try_iter().collect::<Vec<_>>(), [
                PcmPacket::Data(vec![0x22, 0x00]),
                PcmPacket::Complete,
            ]);
        }).await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn already_closing_websocket_cannot_deliver_cancel_and_reports_unconfirmed() {
        timeout(Duration::from_secs(3), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("ws://{}", listener.local_addr().unwrap());
            let server = async {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                // Once a close is delivered, attempting to send on the
                // client must not put a cancellation text frame on the wire.
                let first = ws.next().await.unwrap().unwrap();
                assert!(matches!(first, Message::Close(_)));
                let _ = ws.flush().await;
                if let Some(Ok(frame)) = ws.next().await {
                    assert!(!matches!(frame, Message::Text(_)));
                }
            };
            let client = async {
                let (mut ws, _) = connect_async(endpoint).await.unwrap();
                ws.close(None).await.unwrap();
                assert_eq!(cancel_response(&mut ws, Some(FIXTURE_RESPONSE)).await,
                           SpeechFailure::Cancelled(Some(RemoteStop::SendUnconfirmed)));
            };
            tokio::join!(server, client);
        }).await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn local_stop_drops_audio_before_foreign_ack_and_abrupt_close_never_sends_complete() {
        for stop in [false, true] {
            timeout(Duration::from_secs(5), async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let endpoint = format!("ws://{}/v1/realtime", listener.local_addr().unwrap());
                let cancel = Arc::new(AtomicBool::new(false));
                let cancel_client = cancel.clone();
                let (tx, rx) = std::sync::mpsc::sync_channel(4);
                let server = async move {
                    let (connection, _) = listener.accept().await.unwrap();
                    let mut ws = tokio_tungstenite::accept_async(connection).await.unwrap();
                    async fn send(ws: &mut WebSocketStream<tokio::net::TcpStream>, event: Value) {
                        ws.send(Message::Text(event.to_string().into())).await.unwrap();
                    }
                    send(&mut ws, json!({"type":"session.created"})).await;
                    for name in ["session.update", "conversation.item.create", "response.create"] {
                        let request = ws.next().await.unwrap().unwrap();
                        assert_eq!(serde_json::from_str::<Value>(request.to_text().unwrap()).unwrap()["type"], name);
                        if name == "session.update" { send(&mut ws, json!({"type":"session.updated"})).await; }
                    }
                    send(&mut ws, created(FIXTURE_RESPONSE)).await;
                    send(&mut ws, delta_event("first", &[1, 0])).await;
                    // A valid, but wrong, response ending must never authorize Complete.
                    send(&mut ws, done("old", "completed")).await;
                    let first = loop {
                        match rx.try_recv() {
                            Ok(packet) => break packet,
                            Err(std::sync::mpsc::TryRecvError::Empty) => tokio::task::yield_now().await,
                            Err(e) => panic!("fixture producer unexpectedly closed: {e}"),
                        }
                    };
                    assert_eq!(first, PcmPacket::Data(vec![1, 0]));
                    if stop {
                        cancel.store(true, Ordering::Release);
                        let request = ws.next().await.unwrap().unwrap();
                        assert_eq!(serde_json::from_str::<Value>(request.to_text().unwrap()).unwrap()["response_id"], FIXTURE_RESPONSE);
                        // Waiting here cannot depend on receiving a provider ack.
                        loop {
                            match rx.try_recv() {
                                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                                Err(std::sync::mpsc::TryRecvError::Empty) => tokio::task::yield_now().await,
                                Ok(packet) => panic!("unexpected post-stop packet: {packet:?}"),
                            }
                        }
                        send(&mut ws, done("old", "cancelled")).await;
                        send(&mut ws, json!({"type":"response.done","response":{"status":"cancelled"}})).await;
                        send(&mut ws, delta_event("post-stop", &[2, 0])).await;
                    }
                    ws.send(Message::Close(None)).await.unwrap();
                    if !stop {
                        loop {
                            match rx.try_recv() {
                                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                                Err(std::sync::mpsc::TryRecvError::Empty) => tokio::task::yield_now().await,
                                Ok(packet) => panic!("unexpected packet on disconnect: {packet:?}"),
                            }
                        }
                    }
                };
                let client = synthesize_inner(
                    &endpoint, "synthetic-key", "marin", "", 1.0, "fixture",
                    cancel_client, tx,
                );
                let (_, result) = tokio::join!(server, client);
                assert_eq!(result, if stop { Err(SpeechFailure::Cancelled(Some(RemoteStop::Sent))) }
                else { Err(SpeechFailure::Failed(crate::tts_failure::REALTIME_TRANSPORT_INTERRUPTED.into())) });
            }).await.unwrap();
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn synthetic_response_deltas_reach_the_same_bounded_audio_channel() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(2);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut state = fixture_state();
        let first = [0x34, 0x12];
        let second = [0x78, 0x56, 0xbc, 0x9a];

        assert_eq!(
            state
                .handle_event(&delta_event("synthetic-first", &first), &sender, &cancel).await
                .unwrap(),
            ResponseAudioEvent::Continue
        );
        assert_eq!(
            state
                .handle_event(&json!({"type":"rate_limits.updated"}), &sender, &cancel).await
                .unwrap(),
            ResponseAudioEvent::Continue
        );
        assert_eq!(
            state
                .handle_event(&delta_event("synthetic-second", &second), &sender, &cancel).await
                .unwrap(),
            ResponseAudioEvent::Continue
        );
        assert_eq!(
            state
                .handle_event(
                    &done(FIXTURE_RESPONSE, "completed"),
                    &sender,
                    &cancel,
                ).await
                .unwrap(),
            ResponseAudioEvent::Completed
        );
        state.finish().unwrap();
        assert_eq!(receiver.recv().unwrap(), PcmPacket::Data(first.to_vec()));
        assert_eq!(receiver.recv().unwrap(), PcmPacket::Data(second.to_vec()));
        assert_eq!(state.total_pcm_bytes, first.len() + second.len());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn response_must_complete_and_contain_audio() {
        let (sender, _receiver) = std::sync::mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut state = fixture_state();
        assert!(state.finish().is_err());
        assert!(
            state
                .handle_event(
                    &done(FIXTURE_RESPONSE, "failed"),
                    &sender,
                    &cancel,
                ).await
                .is_err()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recover_split_pcm16_samples_and_reject_a_dangling_last_byte() {
        let (tx, rx) = std::sync::mpsc::sync_channel(4);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut state = fixture_state();
        let first = delta_event("split-a", &[0x34]);
        for _ in 0..2 {
            state.handle_event(&first, &tx, &cancel).await.unwrap();
        }
        assert!(rx.try_recv().is_err());
        assert!(state.finish().is_err());
        state.handle_event(&delta_event("split-b", &[0x12, 0x78, 0x56]), &tx, &cancel).await.unwrap();
        assert_eq!(rx.try_recv().unwrap(), PcmPacket::Data(vec![0x34, 0x12, 0x78, 0x56]));
        assert_eq!(state.total_pcm_bytes, 4);
        assert!(state.finish().is_ok());
        state.handle_event(&delta_event("split-c", &[0x90]), &tx, &cancel).await.unwrap();
        assert!(state.finish().is_err());
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn malformed_and_oversized_audio_deltas_are_rejected() {
        let (sender, _receiver) = std::sync::mpsc::sync_channel(4);
        let cancel = Arc::new(AtomicBool::new(false));
        for pcm in [Vec::new(), vec![0; MAX_PCM_CHUNK_BYTES + 2]] {
            let mut state = fixture_state();
            assert!(
                state
                    .handle_event(&delta_event("malformed-fixture", &pcm), &sender, &cancel).await
                    .is_err()
            );
        }
        let mut state = fixture_state();
        assert!(
            state
                .handle_event(
                    &json!({"type":"response.output_audio.delta", "event_id":"bad-base64", "response_id":FIXTURE_RESPONSE, "delta":"%%%"}),
                    &sender,
                    &cancel,
                ).await
                .is_err()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn closed_playback_channel_is_reported_without_network_fallback() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        drop(receiver);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut state = fixture_state();
        let error = state
            .handle_event(&delta_event("closed-output", &[0x01, 0x00]), &sender, &cancel).await
            .unwrap_err();
        assert!(error.to_string().contains("音声出力側が終了"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn repeated_event_ids_are_ignored_only_within_the_same_utterance() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(3);
        let cancel = Arc::new(AtomicBool::new(false));
        let event = delta_event("synthetic-event-1", &[2, 0]);
        for _ in 0..2 {
            let mut state = fixture_state();
            for _ in 0..2 {
                state.handle_event(&event, &sender, &cancel).await.unwrap();
            }
            assert_eq!(state.total_pcm_bytes, 2);
        }
        assert_eq!(receiver.try_iter().count(), 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unidentified_audio_and_same_pcm_with_distinct_ids_are_not_guessed_duplicates() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(4);
        let cancel = Arc::new(AtomicBool::new(false));
        let pcm = [2, 0];
        for identity in [None, Some(Value::Null), Some(json!(6)), Some(json!("")), Some(json!("  ")), Some(json!(" id")), Some(json!("id\n"))] {
            let mut event = delta_event("fixture", &pcm);
            if let Some(id) = identity {
                event["event_id"] = id;
            } else {
                event.as_object_mut().unwrap().remove("event_id");
            }
            let mut state = fixture_state();
            for _ in 0..2 {
                state.handle_event(&event, &sender, &cancel).await.unwrap();
                assert_eq!(receiver.try_recv().unwrap(), PcmPacket::Data(pcm.to_vec()));
            }
            assert_eq!(state.total_pcm_bytes, 4);
            assert!(state.seen_audio_events.is_empty());
        }
        let mut state = fixture_state();
        for id in ["frame-1", "frame-1", "frame-2"] {
            state.handle_event(&delta_event(id, &pcm), &sender, &cancel).await.unwrap();
        }
        assert_eq!(receiver.try_iter().collect::<Vec<_>>(), [PcmPacket::Data(pcm.to_vec()), PcmPacket::Data(pcm.to_vec())]);
        assert_eq!(state.total_pcm_bytes, 4);
        cancel.store(true, Ordering::Release);
        assert_eq!(
            state.handle_event(&delta_event("frame-1", &pcm), &sender, &cancel).await,
            Err(SpeechFailure::Cancelled(None)),
        );
        assert!(receiver.try_recv().is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_full_pcm_channel_observes_stop_without_a_reader() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        tx.try_send(PcmPacket::Data(vec![1, 0])).unwrap();
        let cancel = AtomicBool::new(false);
        let wait = enqueue_pcm(&tx, PcmPacket::Complete, &cancel);
        let stop = async {
            tokio::task::yield_now().await;
            cancel.store(true, Ordering::Release);
        };
        let (result, _) = tokio::join!(wait, stop);
        assert_eq!(result.unwrap_err(), SpeechFailure::Cancelled(None));
        assert_eq!(rx.try_iter().count(), 1);
    }

    #[test]
    fn server_error_output_keeps_only_safe_error_codes() {
        let safe = server_error(&json!({
            "type":"error",
            "error":{"code":"rate_limit_exceeded"}
        }));
        assert!(safe.contains("rate_limit_exceeded"));
        let unsafe_error = server_error(&json!({
            "type":"error",
            "error":{"code":"key=secret"}
        }));
        assert!(!unsafe_error.contains("secret"));
    }
}
