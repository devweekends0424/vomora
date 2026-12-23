use crate::tts_failure::SpeechFailure;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Deserialize;

const MAX_WAV_BYTES: usize = 128 * 1024 * 1024;
const MAX_SPEAKER_LIST_BYTES: usize = 4 * 1024 * 1024;
const MAX_QUERY_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_TEXT_CHARS: usize = 12_000;

#[derive(Clone, Copy, Debug)]
pub struct VowelCue {
    pub end_seconds: f64,
    pub vowel: Option<usize>,
}

#[derive(Debug)]
pub struct Synthesis {
    pub wav: Vec<u8>,
    pub cues: Vec<VowelCue>,
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn prepare_playback(
    synthesis: Synthesis, cancel: &AtomicBool,
) -> Result<(Vec<u8>, Vec<f32>, Vec<VowelCue>), SpeechFailure> {
    let (envelope, duration) = crate::wav_audio::wav_amplitude_envelope_cancellable(
        &synthesis.wav, Duration::from_millis(20), cancel,
    )?;
    Ok((synthesis.wav, envelope, align_cues_to_duration(synthesis.cues, duration)))
}

/// Adjust AudioQuery-derived cue positions to the actual synthesized media
/// duration so small engine timing differences do not accumulate as drift.
pub fn align_cues_to_duration(mut cues: Vec<VowelCue>, actual_duration: Duration) -> Vec<VowelCue> {
    let Some(predicted_duration) = cues.last().map(|cue| cue.end_seconds) else {
        return cues;
    };
    let actual_duration = actual_duration.as_secs_f64();
    if !predicted_duration.is_finite()
        || predicted_duration <= 0.0
        || !actual_duration.is_finite()
        || actual_duration <= 0.0
    {
        return cues;
    }
    let scale = actual_duration / predicted_duration;
    for cue in &mut cues {
        cue.end_seconds *= scale;
    }
    cues
}

#[derive(Clone, Debug)]
pub struct SpeakerStyle {
    pub speaker_name: String,
    pub style_name: String,
    pub id: u32,
}

impl SpeakerStyle {
    pub(crate) fn selection_label(&self) -> String {
        format!("{} — {} (ID {})", self.speaker_name, self.style_name, self.id)
    }
}

#[derive(Deserialize)]
struct EngineSpeaker {
    name: String,
    styles: Vec<EngineStyle>,
}

#[derive(Deserialize)]
struct EngineStyle {
    name: String,
    id: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AudioQuery {
    #[serde(alias = "accent_phrases")]
    accent_phrases: Vec<AccentPhrase>,
    pre_phoneme_length: f32,
    post_phoneme_length: f32,
    speed_scale: f32,
    #[serde(default)]
    pause_length: Option<f32>,
    #[serde(default)]
    pause_length_scale: Option<f32>,
}

#[derive(Deserialize)]
struct AccentPhrase {
    moras: Vec<Mora>,
    pause_mora: Option<Mora>,
}

#[derive(Deserialize)]
struct Mora {
    consonant: Option<String>,
    consonant_length: Option<f32>,
    vowel: String,
    vowel_length: f32,
}

pub async fn synthesize_cancellable(
    base_url: &str,
    text: &str,
    speaker: u32,
    speed_scale: f32,
    pitch_scale: f32,
    pitch_hz: f32,
    output_sampling_rate: u32,
    cancel: Arc<AtomicBool>,
) -> Result<Synthesis, SpeechFailure> {
    ensure_active(&cancel)?;
    let base_url = local_base_url(base_url)?;
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(SpeechFailure::Failed(format!(
            "VOICEVOXへ送る文章は{MAX_TEXT_CHARS}文字以内にしてください。"
        )));
    }
    if !speed_scale.is_finite() || !(0.5..=2.0).contains(&speed_scale) {
        return Err(SpeechFailure::Failed("VOICEVOX話速は0.5〜2.0の範囲で指定してください。".to_owned()));
    }
    if !pitch_scale.is_finite() || !(-0.15..=0.15).contains(&pitch_scale) {
        return Err(SpeechFailure::Failed("VOICEVOXピッチは-0.15〜0.15の範囲で指定してください。".to_owned()));
    }
    if !pitch_hz.is_finite() || !(80.0..=400.0).contains(&pitch_hz) {
        return Err(SpeechFailure::Failed("VOICEVOX基本音高は80〜400 Hzの範囲で指定してください。".to_owned()));
    }
    if ![22_050, 24_000, 44_100, 48_000, 96_000].contains(&output_sampling_rate) {
        return Err(SpeechFailure::Failed("音声サンプルレートは22,050 / 24,000 / 44,100 / 48,000 / 96,000 Hzから選んでください。"
                .to_owned()));
    }

    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(90));
    if base_url.host_str().is_some_and(crate::dialogue::loopback_host) {
        builder = builder.no_proxy();
    }
    let client = builder.build()
        .map_err(|error| format!("VOICEVOXクライアントを準備できません: {error}"))?;
    let mut query_url = base_url
        .join("audio_query")
        .map_err(|error| format!("VOICEVOX URLが不正です: {error}"))?;
    query_url
        .query_pairs_mut()
        .append_pair("text", text)
        .append_pair("speaker", &speaker.to_string());
    let query_response = crate::http_cancel::send(client.post(query_url), cancel.clone())
        .await
        .map_err(|error| voicevox_http_error(error, "VOICEVOX音声クエリ", &base_url))?;
    let query_response = reject_async_http_redirect(query_response, "VOICEVOX音声クエリ")?;
    if !query_response.status().is_success() {
        return Err(SpeechFailure::Failed(format!(
            "VOICEVOX音声クエリに失敗しました（HTTP {}）。URL・話者ID・エンジン状態を確認してください。",
            query_response.status()
        )));
    }
    let query_bytes = crate::http_cancel::read_bounded_body(
        query_response,
        MAX_QUERY_BYTES,
        "VOICEVOX音声クエリ",
        cancel.clone(),
    )
    .await
    .map_err(|error| voicevox_http_error(error, "VOICEVOX音声クエリ", &base_url))?;
    ensure_active(&cancel)?;
    let mut query: serde_json::Value = serde_json::from_slice(&query_bytes)
        .map_err(|error| format!("VOICEVOX音声クエリを読めません: {error}"))?;
    set_mean_pitch_hz(&mut query, pitch_hz)?;
    let mut timings: AudioQuery = serde_json::from_value(query.clone())
        .map_err(|error| format!("VOICEVOXのモーラ時間を読めません: {error}"))?;
    timings.speed_scale = speed_scale;
    let cues = vowel_cues(&timings)?;
    let query_object = query
        .as_object_mut()
        .ok_or_else(|| "VOICEVOX音声クエリの形式が不正です。".to_owned())?;
    query_object.insert("speedScale".to_owned(), speed_scale.into());
    query_object.insert("pitchScale".to_owned(), pitch_scale.into());
    query_object.insert("outputSamplingRate".to_owned(), output_sampling_rate.into());

    let mut synthesis_url = base_url
        .join("synthesis")
        .map_err(|error| format!("VOICEVOX URLが不正です: {error}"))?;
    synthesis_url
        .query_pairs_mut()
        .append_pair("speaker", &speaker.to_string());
    let wav_response = begin_synthesis(&cancel, || {
        crate::http_cancel::send(client.post(synthesis_url).json(&query), cancel.clone())
    })?
            .await
            .map_err(|error| voicevox_http_error(error, "VOICEVOX音声合成", &base_url))?;
    let wav_response = reject_async_http_redirect(wav_response, "VOICEVOX音声合成")?;
    if !wav_response.status().is_success() {
        return Err(SpeechFailure::Failed(format!(
            "VOICEVOX音声合成に失敗しました（HTTP {}）。",
            wav_response.status()
        )));
    }
    if wav_response
        .content_length()
        .is_some_and(|length| length as usize > MAX_WAV_BYTES)
    {
        return Err(SpeechFailure::Failed("VOICEVOX音声が128 MiBを超えています。".to_owned()));
    }
    let wav =
        crate::http_cancel::read_bounded_body(wav_response, MAX_WAV_BYTES, "VOICEVOX音声", cancel.clone())
            .await
            .map_err(|error| voicevox_http_error(error, "VOICEVOX音声", &base_url))?;
    ensure_active(&cancel)?;
    if wav.get(0..4) != Some(b"RIFF") || wav.get(8..12) != Some(b"WAVE") {
        return Err(SpeechFailure::Failed("VOICEVOXが有効なWAV音声を返しませんでした。".to_owned()));
    }
    Ok(Synthesis { wav, cues })
}

fn ensure_active(cancel: &AtomicBool) -> Result<(), SpeechFailure> {
    if cancel.load(Ordering::Acquire) { Err(SpeechFailure::Cancelled(None)) } else { Ok(()) }
}

fn begin_synthesis<T>(cancel: &AtomicBool, prepare: impl FnOnce() -> T) -> Result<T, SpeechFailure> {
    // Recheck the shared stop after query processing and before building the
    // second request. http_cancel::send also checks before the first poll.
    ensure_active(cancel)?;
    Ok(prepare())
}

fn voicevox_http_error(
    error: crate::http_cancel::Error,
    label: &str,
    base_url: &reqwest::Url,
) -> SpeechFailure {
    let endpoint = local_endpoint_label(base_url);
    SpeechFailure::Failed(match error {
        crate::http_cancel::Error::Cancelled => return SpeechFailure::Cancelled(None),
        crate::http_cancel::Error::Request(error) if error.is_connect() => format!(
            "{label}に接続できません（接続先 {endpoint}）。VOICEVOXエンジンがこの接続先で起動しているか確認してください。"
        ),
        crate::http_cancel::Error::Request(error) if error.is_timeout() => {
            format!(
                "{label}がタイムアウトしました（接続先 {endpoint}）。VOICEVOXエンジンの状態を確認してください。"
            )
        }
        // reqwest errors can include the full request URL; audio_query URLs
        // contain the utterance, so never surface the raw error to the UI.
        crate::http_cancel::Error::Request(_) => {
            format!(
                "{label}の通信に失敗しました（接続先 {endpoint}）。接続先とエンジン状態を確認してください。"
            )
        }
        crate::http_cancel::Error::Response(error) => error,
    })
}

fn local_endpoint_label(url: &reqwest::Url) -> String {
    let host = url.host_str().unwrap_or("localhost");
    let port = url.port_or_known_default().unwrap_or(80);
    format!("{host}:{port}")
}

fn reject_async_http_redirect(
    response: reqwest::Response,
    service: &str,
) -> Result<reqwest::Response, String> {
    if response.status().is_redirection() {
        return Err(format!(
            "{service}がHTTP {}へリダイレクトしました。安全のため転送先へは接続しません。",
            response.status()
        ));
    }
    Ok(response)
}

fn set_mean_pitch_hz(query: &mut serde_json::Value, target_hz: f32) -> Result<(), String> {
    let accent_phrases_key = if query.get("accentPhrases").is_some() {
        "accentPhrases"
    } else {
        "accent_phrases"
    };
    let phrases = query
        .get_mut(accent_phrases_key)
        .and_then(serde_json::Value::as_array_mut)
        .ok_or_else(|| "VOICEVOX音声クエリにアクセント句がありません。".to_owned())?;
    // VOICEVOX mora pitch is log(F0); zero marks an unvoiced mora.
    // Average in Hz, then translate the log contour instead of treating
    // the encoded numbers as Hz and multiplying them by a large factor.
    let mut voiced_hz_sum = 0.0_f64;
    let mut voiced_count = 0_usize;
    for mora in phrases
        .iter_mut()
        .filter_map(|phrase| {
            phrase
                .get_mut("moras")
                .and_then(serde_json::Value::as_array_mut)
        })
        .flatten()
    {
        if let Some(pitch) = mora.get("pitch").and_then(serde_json::Value::as_f64)
            && pitch.is_finite()
            && pitch > 0.0
        {
            voiced_hz_sum += pitch.exp();
            voiced_count += 1;
        }
    }
    if voiced_count == 0 || !voiced_hz_sum.is_finite() {
        return Err("VOICEVOX音声クエリに有声音の音高がありません。".to_owned());
    }
    let current_mean_hz = voiced_hz_sum / voiced_count as f64;
    let shift = (f64::from(target_hz) / current_mean_hz).ln();
    for mora in phrases
        .iter_mut()
        .filter_map(|phrase| {
            phrase
                .get_mut("moras")
                .and_then(serde_json::Value::as_array_mut)
        })
        .flatten()
    {
        if let Some(pitch_value) = mora.get_mut("pitch")
            && let Some(pitch) = pitch_value.as_f64()
            && pitch.is_finite()
            && pitch > 0.0
        {
            let adjusted = pitch + shift;
            if !adjusted.is_finite() || adjusted <= 0.0 {
                return Err("VOICEVOX音声クエリの補正後音高が不正です。".to_owned());
            }
            *pitch_value = serde_json::json!(adjusted);
        }
    }
    Ok(())
}

pub fn list_styles(base_url: &str) -> Result<Vec<SpeakerStyle>, String> {
    let base_url = local_base_url(base_url)?;
    let endpoint = local_endpoint_label(&base_url);
    let response = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| format!("VOICEVOXクライアントを準備できません: {error}"))?
        .get(
            base_url
                .join("speakers")
                .map_err(|error| format!("VOICEVOX URLが不正です: {error}"))?,
        )
        .send()
        .map_err(|error| {
            if error.is_connect() {
                format!(
                    "VOICEVOX話者一覧に接続できません（接続先 {endpoint}）。VOICEVOXエンジンがこの接続先で起動しているか確認してください。"
                )
            } else if error.is_timeout() {
                format!(
                    "VOICEVOX話者一覧の取得がタイムアウトしました（接続先 {endpoint}）。エンジンの状態を確認してください。"
                )
            } else {
                // reqwest errors may contain the request URL. Keep endpoint
                // diagnostics bounded to the validated local host and port.
                format!(
                    "VOICEVOX話者一覧の通信に失敗しました（接続先 {endpoint}）。接続先とエンジン状態を確認してください。"
                )
            }
        })?;
    let response = reject_http_redirect(response, "VOICEVOX話者一覧")?;
    if !response.status().is_success() {
        return Err(format!(
            "VOICEVOX話者一覧の取得に失敗しました（HTTP {}）。",
            response.status()
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_SPEAKER_LIST_BYTES as u64)
    {
        return Err("VOICEVOX話者一覧が4 MiBを超えています。".to_owned());
    }
    let body = read_bounded_body(response, MAX_SPEAKER_LIST_BYTES, "VOICEVOX話者一覧")?;
    let speakers: Vec<EngineSpeaker> = serde_json::from_slice(&body)
        .map_err(|error| format!("VOICEVOX話者一覧の形式が不正です: {error}"))?;
    let styles: Vec<_> = speakers
        .into_iter()
        .flat_map(|speaker| {
            speaker.styles.into_iter().map(move |style| SpeakerStyle {
                speaker_name: speaker.name.clone(),
                style_name: style.name,
                id: style.id,
            })
        })
        .collect();
    if styles.is_empty() {
        return Err("VOICEVOXエンジンに選択できる話者スタイルがありません。".to_owned());
    }
    Ok(styles)
}

fn reject_http_redirect(
    response: reqwest::blocking::Response,
    service: &str,
) -> Result<reqwest::blocking::Response, String> {
    if response.status().is_redirection() {
        return Err(format!(
            "{service}がHTTP {}へリダイレクトしました。安全のため転送先へは接続しません。",
            response.status()
        ));
    }
    Ok(response)
}

fn read_bounded_body(
    response: reqwest::blocking::Response,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, String> {
    let mut body = Vec::with_capacity(max_bytes.min(64 * 1024));
    response
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|error| format!("{label}を読み込めません: {error}"))?;
    if body.len() > max_bytes {
        return Err(format!(
            "{label}が{} MiBを超えています。",
            max_bytes / 1024 / 1024
        ));
    }
    Ok(body)
}

fn local_base_url(value: &str) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(value.trim())
        .map_err(|error| format!("VOICEVOX URLが不正です: {error}"))?;
    if url.scheme() != "http"
        || !matches!(
            url.host_str(),
            Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
        )
    {
        return Err("VOICEVOXはこのMac上のlocalhost URLだけ利用できます。".to_owned());
    }
    Ok(url)
}

fn vowel_cues(query: &AudioQuery) -> Result<Vec<VowelCue>, String> {
    if !query.speed_scale.is_finite() || query.speed_scale <= 0.0 {
        return Err("VOICEVOX音声クエリの話速が不正です。".to_owned());
    }
    let pause_length_scale = query.pause_length_scale.unwrap_or(1.0);
    if !pause_length_scale.is_finite() || pause_length_scale < 0.0 {
        return Err("VOICEVOX音声クエリの無音長スケールが不正です。".to_owned());
    }
    let speed = f64::from(query.speed_scale);
    let mut elapsed = 0.0_f64;
    let mut cues = Vec::new();
    append_silence(
        &mut cues,
        &mut elapsed,
        query.pre_phoneme_length / query.speed_scale,
    )?;
    for phrase in &query.accent_phrases {
        for mora in &phrase.moras {
            if mora.consonant.is_some() {
                append_cue(
                    &mut cues,
                    &mut elapsed,
                    mora.consonant_length.unwrap_or_default() as f64 / speed,
                    None,
                )?;
            }
            append_cue(
                &mut cues,
                &mut elapsed,
                f64::from(mora.vowel_length) / speed,
                vowel_index(&mora.vowel),
            )?;
        }
        if phrase.pause_mora.is_some() {
            let pause = query
                .pause_length
                .or_else(|| phrase.pause_mora.as_ref().map(|mora| mora.vowel_length))
                .unwrap_or_default();
            append_silence(
                &mut cues,
                &mut elapsed,
                pause * pause_length_scale / query.speed_scale,
            )?;
        }
    }
    append_silence(
        &mut cues,
        &mut elapsed,
        query.post_phoneme_length / query.speed_scale,
    )?;
    if cues.is_empty() {
        return Err("VOICEVOX音声クエリに母音タイミングがありません。".to_owned());
    }
    Ok(cues)
}

fn append_silence(cues: &mut Vec<VowelCue>, elapsed: &mut f64, seconds: f32) -> Result<(), String> {
    append_cue(cues, elapsed, f64::from(seconds), None)
}

fn append_cue(
    cues: &mut Vec<VowelCue>,
    elapsed: &mut f64,
    seconds: f64,
    vowel: Option<usize>,
) -> Result<(), String> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err("VOICEVOX音声クエリに不正な音素時間があります。".to_owned());
    }
    *elapsed += seconds;
    if seconds > 0.0 {
        cues.push(VowelCue {
            end_seconds: *elapsed,
            vowel,
        });
    }
    Ok(())
}

fn vowel_index(vowel: &str) -> Option<usize> {
    match vowel.to_ascii_lowercase().as_str() {
        "a" => Some(0),
        "i" => Some(1),
        "u" => Some(2),
        "e" => Some(3),
        "o" => Some(4),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{AccentPhrase, AudioQuery, Mora, VowelCue, align_cues_to_duration, vowel_cues};
    use std::time::Duration;

    fn read_request(listener: &std::net::TcpListener) -> (std::net::TcpStream, String, Vec<u8>) {
        use std::io::{BufRead, BufReader, Read};
        let until = std::time::Instant::now() + Duration::from_secs(3);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(e) => panic!("fixture accept: {e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut reader = BufReader::new(stream);
        let mut request = String::new();
        reader.read_line(&mut request).unwrap();
        let mut length = 0;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" { break; }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        (reader.into_inner(), request, body)
    }

    fn respond(mut stream: std::net::TcpStream, status: &str, json: &str) {
        use std::io::Write;
        write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}", json.len()).unwrap();
    }

    fn loopback_listener() -> (std::net::TcpListener, String) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        (listener, addr)
    }

    fn test_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    const QUERY_RESPONSE: &str = r#"{"accentPhrases":[{"moras":[{"vowel":"a","vowel_length":0.1,"pitch":5.5}],"pause_mora":null}],"prePhonemeLength":0.08,"postPhonemeLength":0.09,"speedScale":1.0,"volumeScale":0.8}"#;

    #[test]
    fn voicevox_inventory_does_not_prove_synthesis_and_retains_exact_style_and_parameters() {
        let (listener, addr) = loopback_listener();
        let server = std::thread::spawn(move || {
            let (stream, path, _) = read_request(&listener);
            assert!(path.starts_with("GET /speakers "));
            respond(stream, "200 OK", r#"[{"name":"same","styles":[{"name":"default","id":17},{"name":"default","id":28}]}]"#);
            let (stream, path, _) = read_request(&listener);
            assert!(path.starts_with("POST /audio_query?") && path.contains("speaker=28"));
            respond(stream, "200 OK", QUERY_RESPONSE);
            let (stream, path, body) = read_request(&listener);
            assert!(path.starts_with("POST /synthesis?speaker=28 "));
            let params: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(params["speedScale"], 1.25);
            assert_eq!(params["volumeScale"], 0.8);
            assert_eq!(params["prePhonemeLength"], 0.08);
            assert_eq!(params["outputSamplingRate"], 48000);
            respond(stream, "503 Service Unavailable", "{}");
        });
        let styles = super::list_styles(&addr).unwrap();
        assert_eq!(styles.iter().map(|style| style.id).collect::<Vec<_>>(), [17, 28]);
        assert_ne!(styles[0].selection_label(), styles[1].selection_label());
        let error = test_runtime().block_on(super::synthesize_cancellable(
            &addr, "fixture", 28, 1.25, 0.0, 220.0, 48_000,
            std::sync::Arc::new(super::AtomicBool::new(false)),
        )).unwrap_err();
        assert!(error.to_string().contains("503"));
        server.join().unwrap();
    }

    #[test]
    fn voicevox_invalid_selected_id_never_retries_with_a_different_speaker() {
        let (listener, addr) = loopback_listener();
        let server = std::thread::spawn(move || {
            let (stream, path, _) = read_request(&listener);
            assert!(path.starts_with("POST /audio_query?") && path.contains("speaker=9703"));
            respond(stream, "422 Unprocessable Entity", "{}");
            let limit = std::time::Instant::now() + Duration::from_millis(80);
            while std::time::Instant::now() < limit {
                assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let error = test_runtime().block_on(super::synthesize_cancellable(
            &addr, "fixture", 9703, 1.0, 0.0, 220.0, 24_000,
            std::sync::Arc::new(super::AtomicBool::new(false)),
        )).unwrap_err();
        assert!(error.to_string().contains("話者ID") && error.to_string().contains("422"));
        server.join().unwrap();
    }

    #[test]
    fn voicevox_cancel_after_query_prevents_preparing_the_synthesis_request() {
        let cancel = super::AtomicBool::new(true);
        let result = super::begin_synthesis(&cancel, || -> () { panic!("must not prepare or send") });
        assert_eq!(result, Err(super::SpeechFailure::Cancelled(None)));
        cancel.store(false, super::Ordering::Release);
        assert_eq!(super::begin_synthesis(&cancel, || 17), Ok(17));
    }

    #[test]
    fn voicevox_cancel_during_query_response_never_posts_synthesis() {
        let (listener, addr) = loopback_listener();
        let cancel = std::sync::Arc::new(super::AtomicBool::new(false));
        let server_cancel = cancel.clone();
        let server = std::thread::spawn(move || {
            let (stream, path, _) = read_request(&listener);
            assert!(path.starts_with("POST /audio_query?"));
            server_cancel.store(true, super::Ordering::Release);
            respond(stream, "200 OK", QUERY_RESPONSE);
            let limit = std::time::Instant::now() + Duration::from_millis(80);
            while std::time::Instant::now() < limit {
                assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        let result = test_runtime().block_on(super::synthesize_cancellable(
            &addr, "fixture", 17, 1.0, 0.0, 220.0, 24_000, cancel,
        ));
        assert!(matches!(result, Err(super::SpeechFailure::Cancelled(None))));
        server.join().unwrap();
    }

    fn mono_wav(format: u16, bits: u16, sample_bytes: &[u8]) -> Vec<u8> {
        let block = bits / 8;
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + sample_bytes.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16_u32.to_le_bytes());
        wav.extend(format.to_le_bytes());
        wav.extend(1_u16.to_le_bytes());
        wav.extend(24_000_u32.to_le_bytes());
        wav.extend((24_000_u32 * u32::from(block)).to_le_bytes());
        wav.extend(block.to_le_bytes());
        wav.extend(bits.to_le_bytes());
        wav.extend(b"data");
        wav.extend((sample_bytes.len() as u32).to_le_bytes());
        wav.extend(sample_bytes);
        wav
    }

    #[test]
    fn voicevox_true_silence_is_distinct_from_a_quiet_or_invalid_wav_at_playback_preparation() {
        use crate::tts_failure::{WAV_EXACT_SILENCE, classify_speech_failure_category};
        let cancel = super::AtomicBool::new(false);
        let preparation = |wav| super::prepare_playback(super::Synthesis { wav, cues: Vec::new() }, &cancel);
        for bytes in [mono_wav(1, 16, &[0, 0]), mono_wav(3, 64, &(-0.0_f64).to_le_bytes())] {
            let result = preparation(bytes);
            assert_eq!(result.unwrap_err(), super::SpeechFailure::Failed(WAV_EXACT_SILENCE.into()));
        }
        assert_eq!(classify_speech_failure_category(WAV_EXACT_SILENCE), "audio_silent");
        for bytes in [
            mono_wav(1, 32, &1_i32.to_le_bytes()),
            mono_wav(3, 32, &f32::MIN_POSITIVE.to_le_bytes()),
            mono_wav(3, 64, &f64::MIN_POSITIVE.to_le_bytes()),
        ] {
            let (at_output, _, _) = preparation(bytes.clone()).unwrap();
            assert_eq!(at_output, bytes);
        }
        for bytes in [mono_wav(1, 16, &[]), mono_wav(3, 32, &f32::NAN.to_le_bytes()), b"not-wav".to_vec()] {
            assert_ne!(preparation(bytes).unwrap_err(), super::SpeechFailure::Failed(WAV_EXACT_SILENCE.into()));
        }
    }

    fn voicevox_query() -> AudioQuery {
        AudioQuery {
            accent_phrases: vec![
                AccentPhrase {
                    moras: vec![
                        Mora {
                            consonant: None,
                            consonant_length: None,
                            vowel: "a".to_owned(),
                            vowel_length: 0.2,
                        },
                        Mora {
                            consonant: Some("k".to_owned()),
                            consonant_length: Some(0.08),
                            vowel: "i".to_owned(),
                            vowel_length: 0.3,
                        },
                    ],
                    pause_mora: Some(Mora {
                        consonant: None,
                        consonant_length: None,
                        vowel: "pau".to_owned(),
                        vowel_length: 0.16,
                    }),
                },
                AccentPhrase {
                    moras: vec![Mora {
                        consonant: None,
                        consonant_length: None,
                        vowel: "o".to_owned(),
                        vowel_length: 0.2,
                    }],
                    pause_mora: None,
                },
            ],
            pre_phoneme_length: 0.1,
            post_phoneme_length: 0.08,
            speed_scale: 2.0,
            pause_length: Some(0.4),
            pause_length_scale: Some(0.5),
        }
    }

    #[test]
    fn voicevox_mora_cues_preserve_vowels_consonants_pauses_and_speed() {
        let cues = vowel_cues(&voicevox_query()).expect("valid fixture query");
        let expected = [
            (0.05, None),
            (0.15, Some(0)),
            (0.19, None),
            (0.34, Some(1)),
            (0.44, None),
            (0.54, Some(4)),
            (0.58, None),
        ];
        assert_eq!(cues.len(), expected.len());
        for (cue, (expected_end, expected_vowel)) in cues.iter().zip(expected) {
            assert!((cue.end_seconds - expected_end).abs() < 1e-6);
            assert_eq!(cue.vowel, expected_vowel);
        }
    }

    #[test]
    fn voicevox_cue_alignment_scales_to_actual_wav_duration() {
        let cues = vowel_cues(&voicevox_query()).expect("valid fixture query");
        let predicted_end = cues.last().expect("fixture cues").end_seconds;
        let expected_first = cues[0].end_seconds / predicted_end * 2.0;
        let aligned = align_cues_to_duration(cues.clone(), Duration::from_secs(2));
        assert!((aligned.last().expect("aligned cues").end_seconds - 2.0).abs() < 1e-9);
        assert!((aligned[0].end_seconds - expected_first).abs() < 1e-9);

        let empty: Vec<VowelCue> = Vec::new();
        assert!(align_cues_to_duration(empty, Duration::from_secs(2)).is_empty());
    }

    #[test]
    fn voicevox_rejects_non_finite_or_negative_mora_timing() {
        let mut query = voicevox_query();
        query.accent_phrases[0].moras[0].vowel_length = f32::NAN;
        assert!(vowel_cues(&query).is_err());

        let mut query = voicevox_query();
        query.accent_phrases[0].moras[0].vowel_length = -0.1;
        assert!(vowel_cues(&query).is_err());
    }
}
