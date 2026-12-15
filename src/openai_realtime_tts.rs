//! One-shot text-to-audio through the OpenAI Realtime GA WebSocket API.
//!
//! This sends only the selected speech text and voice instructions. It does not
//! capture microphone input or share an LLM conversation history.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::time::Duration;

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

async fn enqueue_pcm(
    tx: &SyncSender<PcmPacket>,
    mut packet: PcmPacket,
    cancel: &AtomicBool,
) -> Result<(), SpeechFailure> {
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(SpeechFailure::Cancelled(None));
        }
        match tx.try_send(packet) {
            Ok(()) => return Ok(()),
            Err(TrySendError::Full(value)) => {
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
    let endpoint = format!("{base_endpoint}?model={DEFAULT_MODEL}");
    let mut request = endpoint
        .into_client_request()
        .map_err(|_| "OpenAI Realtime接続要求を作成できません。".to_owned())?;
    let bearer = HeaderValue::from_str(&format!("Bearer {api_key}"))
        .map_err(|_| "OpenAI APIキーの形式が不正です。".to_owned())?;
    request.headers_mut().insert(AUTHORIZATION, bearer);

    let connected = tokio::select! {
        biased;
        _ = cancellation_requested(cancel.clone()) => return Err(SpeechFailure::Cancelled(None)),
        result = timeout(CONNECT_TIMEOUT, connect_async(request)) => match result {
            Ok(Ok((socket, _response))) => socket,
            Ok(Err(_)) => return Err(SpeechFailure::Failed("OpenAI Realtimeへ接続できませんでした。接続先とネットワークを確認してください。".to_owned())),
            Err(_) => return Err(SpeechFailure::Failed("OpenAI Realtimeへの接続が時間内に完了しませんでした。".to_owned())),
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
    loop {
        let event = next_server_event(&mut socket, &cancel).await?;
        match response_audio.handle_event(&event, &audio_chunks, &cancel).await {
            Ok(ResponseAudioEvent::Completed) => break,
            Ok(ResponseAudioEvent::Continue) => {}
            Err(error) => {
                if matches!(error, SpeechFailure::Cancelled(_)) { return Err(cancel_response(&mut socket).await); }
                return Err(error);
            }
        }
    }
    response_audio.finish()?;
    enqueue_pcm(&audio_chunks, PcmPacket::Complete, &cancel).await
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResponseAudioEvent {
    Continue,
    Completed,
}

#[derive(Default)]
struct ResponseAudioState {
    total_pcm_bytes: usize,
    saw_audio: bool,
    seen_audio_events: std::collections::HashSet<String>,
}

impl ResponseAudioState {
    async fn handle_event(
        &mut self,
        event: &Value,
        audio_chunks: &SyncSender<PcmPacket>,
        cancel: &Arc<AtomicBool>,
    ) -> Result<ResponseAudioEvent, SpeechFailure> {
        match event.get("type").and_then(Value::as_str) {
            Some("response.output_audio.delta") => {
                if let Some(id) = event.get("event_id").and_then(Value::as_str).filter(|id| !id.is_empty()) {
                    if self.seen_audio_events.contains(id) {
                        return Ok(ResponseAudioEvent::Continue);
                    }
                    if id.len() > 128 || self.seen_audio_events.len() >= 65_536 {
                        return Err(SpeechFailure::Failed("Realtimeの音声イベント識別子の上限を超えました。".to_owned()));
                    }
                    self.seen_audio_events.insert(id.to_owned());
                }
                let delta = event
                    .get("delta")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "OpenAI Realtimeの音声チャンク形式が不正です。".to_owned())?;
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(delta)
                    .map_err(|_| "OpenAI Realtimeの音声チャンクを読み取れません。".to_owned())?;
                if decoded.is_empty()
                    || decoded.len() % 2 != 0
                    || decoded.len() > MAX_PCM_CHUNK_BYTES
                {
                    return Err(SpeechFailure::Failed("OpenAI Realtimeの音声チャンク長が不正です。".to_owned()));
                }
                let total_pcm_bytes = self.total_pcm_bytes.saturating_add(decoded.len());
                if total_pcm_bytes > MAX_PCM_BYTES {
                    return Err(SpeechFailure::Failed("OpenAI Realtimeの音声が48 MiBを超えました。".to_owned()));
                }
                enqueue_pcm(audio_chunks, PcmPacket::Data(decoded), cancel).await?;
                self.total_pcm_bytes = total_pcm_bytes;
                self.saw_audio = true;
                Ok(ResponseAudioEvent::Continue)
            }
            Some("error") => Err(SpeechFailure::Failed(server_error(event))),
            Some("response.done") => {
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
        if !self.saw_audio || self.total_pcm_bytes == 0 {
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
            Err(cancel_response(socket).await)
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
                return Err(cancel_response(socket).await);
            }
            message = socket.next() => match message {
                Some(Ok(message)) => message,
                Some(Err(_)) => return Err(SpeechFailure::Failed("OpenAI Realtime接続中に通信エラーが発生しました。".to_owned())),
                None => return Err(SpeechFailure::Failed("OpenAI Realtime接続が応答完了前に閉じられました。".to_owned())),
            }
        };
        match message {
            Message::Text(text) => {
                return serde_json::from_str(text.as_str())
                    .map_err(|_| SpeechFailure::Failed("OpenAI Realtimeから不正なイベントを受信しました。".to_owned()));
            }
            Message::Ping(payload) => {
                socket
                    .send(Message::Pong(payload))
                    .await
                    .map_err(|_| "OpenAI Realtimeへの接続が切れました。".to_owned())?;
            }
            Message::Close(_) => {
                return Err(SpeechFailure::Failed("OpenAI Realtime接続が応答完了前に閉じられました。".to_owned()));
            }
            Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
        }
    }
}

fn acknowledged_cancel(text: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Terminal<'a> {
        #[serde(rename = "type")]
        kind: &'a str,
        #[serde(borrow)]
        response: Response<'a>,
    }
    #[derive(serde::Deserialize)]
    struct Response<'a> { status: &'a str }

    serde_json::from_str::<Terminal<'_>>(text).is_ok_and(|event| {
        event.kind == "response.done" && event.response.status == "cancelled"
    })
}

// One response per socket. The playback worker observes the stop flag
// independently. Do not enqueue audio or retain provider content while waiting.
async fn cancel_response(socket: &mut Socket) -> SpeechFailure {
    let cancel = Message::Text(json!({"type": "response.cancel"}).to_string().into());
    let sent = matches!(
        timeout(Duration::from_millis(300), socket.send(cancel)).await,
        Ok(Ok(()))
    );
    let outcome = if sent {
        let ack = timeout(Duration::from_millis(300), async {
            for _ in 0..8 {
                match socket.next().await {
                    Some(Ok(Message::Text(text))) if acknowledged_cancel(text.as_str()) => return true,
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
            false
        }).await;
        if ack.unwrap_or(false) { RemoteStop::Acknowledged } else { RemoteStop::Sent }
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

    #[test]
    fn synthetic_response_cancel_requires_a_terminal_provider_ack() {
        assert!(acknowledged_cancel(r#"{"type":"response.done","response":{"status":"cancelled"}}"#));
        assert!(!acknowledged_cancel(r#"{"type":"response.done","response":{"status":"completed"}}"#));
        assert!(!acknowledged_cancel(r#"{"type":"response.created","response":{"status":"cancelled"}}"#));
        assert!(!acknowledged_cancel(r#"{"type":"session.updated"}"#));
        assert_ne!(RemoteStop::Sent.code(), RemoteStop::Acknowledged.code());
    }

    fn delta_event(pcm: &[u8]) -> Value {
        json!({
            "type": "response.output_audio.delta",
            "delta": base64::engine::general_purpose::STANDARD.encode(pcm)
        })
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
                        delta_event(&[0x34, 0x12]),
                        json!({"type":"response.done", "response":{"status":"completed"}}),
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
    async fn synthetic_response_deltas_reach_the_same_bounded_audio_channel() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(2);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut state = ResponseAudioState::default();
        let first = [0x34, 0x12];
        let second = [0x78, 0x56, 0xbc, 0x9a];

        assert_eq!(
            state
                .handle_event(&delta_event(&first), &sender, &cancel).await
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
                .handle_event(&delta_event(&second), &sender, &cancel).await
                .unwrap(),
            ResponseAudioEvent::Continue
        );
        assert_eq!(
            state
                .handle_event(
                    &json!({"type":"response.done", "response":{"status":"completed"}}),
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
        let mut state = ResponseAudioState::default();
        assert!(state.finish().is_err());
        assert!(
            state
                .handle_event(
                    &json!({"type":"response.done", "response":{"status":"failed"}}),
                    &sender,
                    &cancel,
                ).await
                .is_err()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn malformed_and_oversized_audio_deltas_are_rejected() {
        let (sender, _receiver) = std::sync::mpsc::sync_channel(4);
        let cancel = Arc::new(AtomicBool::new(false));
        for pcm in [Vec::new(), vec![0x01], vec![0; MAX_PCM_CHUNK_BYTES + 2]] {
            let mut state = ResponseAudioState::default();
            assert!(
                state
                    .handle_event(&delta_event(&pcm), &sender, &cancel).await
                    .is_err()
            );
        }
        let mut state = ResponseAudioState::default();
        assert!(
            state
                .handle_event(
                    &json!({"type":"response.output_audio.delta", "delta":"%%%"}),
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
        let mut state = ResponseAudioState::default();
        let error = state
            .handle_event(&delta_event(&[0x01, 0x00]), &sender, &cancel).await
            .unwrap_err();
        assert!(error.to_string().contains("音声出力側が終了"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn repeated_event_ids_are_ignored_only_within_the_same_utterance() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(3);
        let cancel = Arc::new(AtomicBool::new(false));
        let mut event = delta_event(&[2, 0]);
        event["event_id"] = json!("synthetic-event-1");
        for _ in 0..2 {
            let mut state = ResponseAudioState::default();
            for _ in 0..2 {
                state.handle_event(&event, &sender, &cancel).await.unwrap();
            }
            assert_eq!(state.total_pcm_bytes, 2);
        }
        assert_eq!(receiver.try_iter().count(), 2);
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
