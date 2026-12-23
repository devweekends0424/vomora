/// A worker cancellation is an outcome, never a localized error string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteStop {
    SendUnconfirmed,
    Sent,
    Acknowledged,
}

impl RemoteStop {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::SendUnconfirmed => "send_unconfirmed",
            Self::Sent => "sent_ack_unknown",
            Self::Acknowledged => "cancelled_observed",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::SendUnconfirmed => "提供側への中止通知は送信未確認",
            Self::Sent => "中止通知を送信、提供側の停止は未確認",
            Self::Acknowledged => "提供側の中止応答を確認",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SpeechFailure {
    Cancelled(Option<RemoteStop>),
    Failed(String),
}

impl From<String> for SpeechFailure {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl std::fmt::Display for SpeechFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled(None) => f.write_str("読み上げを中止しました。"),
            Self::Cancelled(Some(remote)) => write!(f, "読み上げを中止しました。{}", remote.label()),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

fn is_local_model_missing(error: &str) -> bool {
    (error.starts_with("MLX-Audioモデル「") && error.contains("はサーバーで読み込まれていません"))
        || (error.starts_with("Irodori-TTSモデル「") && error.contains("がlocalhostサーバーで利用可能と確認できません"))
}

pub(crate) fn classify_speech_failure_stage(error: &str) -> &'static str {
    if error.starts_with("音声再生")
        || error.starts_with("音声出力")
        || error.starts_with("既定の音声出力デバイス")
    {
        "playback"
    } else if error.starts_with("TTS用の一時保存先")
        || error.starts_with("キャンセル可能なTTS通信を初期化")
        || is_local_model_missing(error)
    {
        "setup"
    } else {
        "synthesis"
    }
}

/// Reduce provider and playback errors to stable, privacy-safe diagnostic labels.
/// The original message may include a URL, response detail, or local path, so it
/// must remain in the UI only and must never be copied into event details.
fn provider_http_status(error: &str) -> Option<u16> {
    let (_, status) = error.split_once("HTTP ")?;
    let digits = status.as_bytes().get(..3)?;
    if !digits.iter().all(u8::is_ascii_digit)
        || status.as_bytes().get(3).is_some_and(u8::is_ascii_digit)
    {
        return None;
    }
    status.get(..3)?.parse().ok()
}

// Fixed local messages; safe to map to stable codes without exporting device details.
pub(crate) const OUTPUT_SAVED_ID_INVALID: &str = "音声出力: 保存済みの機器IDを読み取れません。音声設定で出力先を選び直してください。";
pub(crate) const OUTPUT_FIXED_DEVICE_MISSING: &str = "音声出力: 固定した機器が見つかりません。機器を再接続してください。";
pub(crate) const OUTPUT_UNAVAILABLE: &str = "音声出力: 選んだ出力先を利用できません。接続と設定を確認してください。";
pub(crate) const DEFAULT_OUTPUT_UNAVAILABLE: &str = "音声出力: macOSのシステム既定出力を利用できません。「システム設定 > サウンド > 出力」を確認してください。";
pub(crate) const OUTPUT_DISCONNECTED: &str = "音声出力: Bluetooth出力機器が再生中に切断されました。";
pub(crate) const OUTPUT_DISCONNECTED_BEFORE_PLAY: &str = "音声出力: Bluetooth出力機器が再生前に切断されました。";

pub(crate) const OUTPUT_BUILTIN_EXCLUDED: &str = "音声出力: 自動選択から内蔵出力を除外しており、代替先が見つかりません。";
pub(crate) const OUTPUT_BATTERY_EMPTY: &str = "音声出力: Bluetooth出力機器の電池残量が0%と報告されました。";
pub(crate) const OUTPUT_CLOCK_STALLED: &str = "音声出力: 再生クロックが5秒間進まなかったため、読み上げを終了しました。";
pub(crate) const OUTPUT_ROUTE_CHANGED: &str = "音声出力: 固定したBluetooth出力先を維持できません。";

pub(crate) const WAV_EXACT_SILENCE: &str = "音声合成の結果は無音でした（すべての音声サンプルがゼロ）。";
pub(crate) const CLOUD_SPEECH_TRANSPORT: &str = "OpenAI Speechの通信を確認できません。提供側で処理済みの可能性があるため自動再送しません。接続を確認してから手動で試してください。";
pub(crate) const CLOUD_TTS_INVALID_AUDIO: &str = "OpenAI Speechから有効なWAV音声を受信できませんでした。";
pub(crate) const REALTIME_HANDSHAKE_AUTH: &str = "OpenAI Realtimeの認証または利用権限を確認してください。";
pub(crate) const REALTIME_TRANSPORT_INTERRUPTED: &str = "OpenAI Realtimeの応答を確認できません。提供側で処理済みの可能性があるため自動再送しません。接続を確認してから手動で試してください。";
pub(crate) const REALTIME_BUFFER_TIMEOUT: &str = "音声出力: Bluetooth用Realtime音声を時間内に受信できませんでした。";
pub(crate) const REALTIME_BUFFER_CAPACITY: &str = "音声出力: Bluetooth用Realtime音声がバッファ上限を超えました。";
pub(crate) const REALTIME_BUFFER_INCOMPLETE: &str = "音声出力: Realtime音声の正常終端がないか、PCM形式が不正です。";

pub(crate) fn speech_failure_notice(recovery: &str, output_seen: bool) -> String {
    if output_seen {
        format!("{recovery} 一部が再生された可能性があります。同じ台詞を手動で再試行すると重複する場合があります。")
    } else {
        recovery.to_owned()
    }
}

pub(crate) fn classify_speech_failure_category(error: &str) -> &'static str {
    match error {
        OUTPUT_SAVED_ID_INVALID => return "output_saved_id_invalid",
        OUTPUT_FIXED_DEVICE_MISSING => return "output_fixed_device_missing",
        OUTPUT_UNAVAILABLE | DEFAULT_OUTPUT_UNAVAILABLE | OUTPUT_BUILTIN_EXCLUDED => return "output_unavailable",
        OUTPUT_BATTERY_EMPTY => return "output_battery_empty",
        OUTPUT_CLOCK_STALLED => return "output_clock_stalled",
        WAV_EXACT_SILENCE => return "audio_silent",
        CLOUD_SPEECH_TRANSPORT => return "cloud_speech_transport",
        CLOUD_TTS_INVALID_AUDIO => return "cloud_invalid_audio",
        REALTIME_HANDSHAKE_AUTH => return "realtime_handshake_auth",
        REALTIME_TRANSPORT_INTERRUPTED => return "realtime_transport_interrupted",
        REALTIME_BUFFER_TIMEOUT => return "realtime_buffer_timeout",
        REALTIME_BUFFER_CAPACITY => return "realtime_buffer_capacity",
        REALTIME_BUFFER_INCOMPLETE => return "realtime_buffer_incomplete",
        OUTPUT_ROUTE_CHANGED => return "output_route_changed",
        OUTPUT_DISCONNECTED | OUTPUT_DISCONNECTED_BEFORE_PLAY => return "output_disconnected",
        _ => {}
    }
    if is_local_model_missing(error) {
        return "local_model_not_ready";
    }
    if let Some(code) = error
        .strip_prefix("OpenAI Realtime音声合成に失敗しました（")
        .and_then(|tail| tail.split_once("）。").map(|(code, _)| code))
    {
        match code {
            "rate_limit_exceeded" | "insufficient_quota" => return "provider_limit",
            "invalid_api_key" | "authentication_error" => return "provider_auth",
            _ => {}
        }
    }
    let lowered = error.to_ascii_lowercase();
    if error.contains("タイムアウト") || lowered.contains("timed out") {
        return "timeout";
    }
    if error.contains("接続できません")
        || error.contains("接続に失敗")
        || lowered.contains("connection refused")
    {
        return "connection_unavailable";
    }
    if let Some(status) = provider_http_status(error) {
        return match status {
            400..=499 => "http_4xx",
            500..=599 => "http_5xx",
            _ => "http_other",
        };
    }
    if error.starts_with("TTS用の一時保存先") {
        return "local_storage";
    }
    if error.contains("URLが不正") || error.contains("APIキーが必要") {
        return "configuration";
    }
    if classify_speech_failure_stage(error) == "playback" {
        return "playback";
    }
    if error.contains("WAV")
        || error.contains("PCM")
        || error.contains("RIFF")
        || error.contains("音声形式")
    {
        return "invalid_audio";
    }
    if classify_speech_failure_stage(error) == "setup" {
        return "local_setup";
    }
    "synthesis_other"
}

pub(crate) const SPEECH_CALLBACK_ENDED: &str = "アプリ内の音声出力処理が終了しました。実際の音やOBSへの到達は未確認です。";
pub(crate) const SPEECH_WORKER_ENDED: &str = "音声ワーカーは終了しましたが、アプリ内の出力は確認できませんでした。";
pub(crate) const VOICEVOX_CONNECTION_STATUS: &str = "VOICEVOX接続失敗。サーバーを確認して、手動で新しい発話を試してください。";

pub(crate) fn speech_completion_status(output_observed: bool) -> &'static str {
    if output_observed { SPEECH_CALLBACK_ENDED } else { SPEECH_WORKER_ENDED }
}

/// UI summary draws only from fixed categories, never the raw provider detail.
/// Retrying is a separate user action: no fallback or paid request is automatic.
pub(crate) fn speech_recovery_status(error: &str) -> &'static str {
    if is_voicevox_connection_failure(error) {
        return VOICEVOX_CONNECTION_STATUS;
    }
    match classify_speech_failure_category(error) {
        "output_disconnected" => "Bluetooth出力機器の切断を検出しました。再接続後に手動で試してください。出力先の自動変更や再生し直しは行いません。",
        "output_battery_empty" => "Bluetooth出力機器の電池が0%と報告されたため、発話を止めました。充電・再接続後に手動で試してください。",
        "output_clock_stalled" => OUTPUT_CLOCK_STALLED,
        "audio_silent" => WAV_EXACT_SILENCE,
        "cloud_speech_transport" => CLOUD_SPEECH_TRANSPORT,
        "cloud_invalid_audio" => CLOUD_TTS_INVALID_AUDIO,
        "realtime_handshake_auth" => REALTIME_HANDSHAKE_AUTH,
        "realtime_transport_interrupted" => REALTIME_TRANSPORT_INTERRUPTED,
        "realtime_buffer_timeout" => REALTIME_BUFFER_TIMEOUT,
        "realtime_buffer_capacity" => REALTIME_BUFFER_CAPACITY,
        "realtime_buffer_incomplete" => REALTIME_BUFFER_INCOMPLETE,
        "output_route_changed" => "固定したBluetooth出力先を確認できないため、発話を止めました。設定を確認してから手動で試してください。",
        "output_saved_id_invalid" => "保存済みの出力先を読み取れません。音声設定で機器を選び直してから、新しい発話を試してください。",
        "output_fixed_device_missing" => "固定先が見つかりません。機器を再接続してから、新しい発話を試してください。別の出力には切り替えません。",
        "output_unavailable" => "出力先を利用できません。接続と選択を確認して、手動で新しい発話を試してください。",
        "playback" => "音声出力に失敗しました。出力先の接続と選択を確認してから、新しい発話を手動で試してください。",
        "local_model_not_ready" => "音声モデルが未準備です。サーバーで指定モデルを読み込み、音声設定で状態を確認してください。",
        "connection_unavailable" | "timeout" | "http_5xx" => "音声サービスの応答を確認できませんでした。接続先と稼働状況を確認し、必要なら手動で再試行してください。",
        "provider_limit" => "音声サービスの利用上限に達しました。制限を確認し、改めて手動で試してください。",
        "provider_auth" => "音声サービスの認証または権限に問題があります。音声設定で確認してください。",
        "configuration" => "音声設定に問題があります。接続先と認証設定を確認してください。",
        "local_storage" | "local_setup" => "音声の準備に失敗しました。空き容量とアプリの音声設定を確認してください。",
        "invalid_audio" => "音声の形式が無効です。音声方式とモデルを確認してください。",
        "http_4xx" => match provider_http_status(error) {
            Some(401 | 403) if error.starts_with("OpenAI TTS") =>
                "OpenAI Speechの認証または利用権限に問題があります。音声設定で公式APIキーとプロジェクト権限を確認してください。",
            Some(401 | 403) => "音声サービスの認証または権限に問題があります。音声設定で確認してください。",
            Some(429) => "音声サービスの利用上限に達しました。制限を確認し、改めて手動で試してください。",
            _ => "音声サービスに拒否されました。音声方式・モデル・声の設定を確認してください。",
        },
        _ => "読み上げに失敗しました。音声設定を確認してから、必要なら手動で音声テストを行ってください。",
    }
}

pub(crate) fn is_voicevox_connection_failure(error: &str) -> bool {
    error == VOICEVOX_CONNECTION_STATUS
        || error.starts_with("VOICEVOX音声クエリに接続できません")
        || error.starts_with("VOICEVOX音声合成に接続できません")
        || error.starts_with("VOICEVOX音声に接続できません")
        || error.starts_with("VOICEVOX話者一覧に接続できません")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_reports_callback_not_audibility() {
        assert_eq!(speech_completion_status(true), SPEECH_CALLBACK_ENDED);
        assert!(SPEECH_CALLBACK_ENDED.contains("OBSへの到達は未確認"));
        assert_eq!(speech_completion_status(false), SPEECH_WORKER_ENDED);
        assert!(!SPEECH_WORKER_ENDED.contains("読み上げ完了"));
    }

    #[test]
    fn recovery_distinguishes_fixed_actions_without_echoing_private_detail() {
        for (error, wanted) in [
            ("OpenAI Speech HTTP 401: FIXTURE_SECRET", "認証または権限"),
            ("OpenAI Realtime HTTP 429: FIXTURE_SECRET", "利用上限"),
            ("OpenAI Realtime音声合成に失敗しました（rate_limit_exceeded）。FIXTURE_SECRET", "利用上限"),
            ("OpenAI Realtime音声合成に失敗しました（invalid_api_key）。FIXTURE_SECRET", "認証または権限"),
            ("音声出力: FIXTURE_SECRET", "出力先の接続"),
            ("VOICEVOX音声合成に接続できません FIXTURE_SECRET", "サーバー"),
            ("OpenAI Speech HTTP 500: FIXTURE_SECRET", "稼働状況"),
            ("機密の未知エラー FIXTURE_SECRET", "手動"),
        ] {
            let label = speech_recovery_status(error);
            assert!(label.contains(wanted), "{label}");
            assert!(!label.contains("FIXTURE_SECRET"));
        }
        assert!(is_voicevox_connection_failure(VOICEVOX_CONNECTION_STATUS));
    }

    #[test]
    fn responding_local_server_with_missing_model_is_not_a_synthesis_or_output_failure() {
        let missing = [
            "MLX-Audioモデル「fixture」 はサーバーで読み込まれていません。",
            "Irodori-TTSモデル「fixture」がlocalhostサーバーで利用可能と確認できません。",
        ];
        for message in missing {
            assert_eq!(classify_speech_failure_stage(message), "setup");
            assert_eq!(classify_speech_failure_category(message), "local_model_not_ready");
        }
        let rejected = "Irodori-TTS音声合成を実行できません（HTTP 422）。";
        assert_eq!(classify_speech_failure_stage(rejected), "synthesis");
        assert_eq!(classify_speech_failure_category(rejected), "http_4xx");
    }

    #[test]
    fn classifies_setup_failures() {
        assert_eq!(
            classify_speech_failure_stage("TTS用の一時保存先に書き込めません"),
            "setup"
        );
        assert_eq!(
            classify_speech_failure_stage("キャンセル可能なTTS通信を初期化できません"),
            "setup"
        );
    }

    #[test]
    fn classifies_synthesis_failures() {
        assert_eq!(
            classify_speech_failure_stage("TTS WAVの形式が不正です"),
            "synthesis"
        );
        assert_eq!(
            classify_speech_failure_stage("macOS音声合成が音声フレームを出力しませんでした。"),
            "synthesis"
        );
    }

    #[test]
    fn classifies_playback_failures() {
        assert_eq!(
            classify_speech_failure_stage("音声再生が終了コード1で失敗しました。"),
            "playback"
        );
        assert_eq!(
            classify_speech_failure_stage("音声再生を起動できません"),
            "playback"
        );
    }
}


#[test]
fn output_disconnect_and_unavailability_have_distinct_private_safe_codes() {
    for error in [OUTPUT_DISCONNECTED, OUTPUT_DISCONNECTED_BEFORE_PLAY] {
        assert_eq!(classify_speech_failure_stage(error), "playback");
        assert_eq!(classify_speech_failure_category(error), "output_disconnected");
    }
    for error in [OUTPUT_UNAVAILABLE, DEFAULT_OUTPUT_UNAVAILABLE] {
        assert_eq!(classify_speech_failure_stage(error), "playback");
        assert_eq!(classify_speech_failure_category(error), "output_unavailable");
    }
    assert_eq!(classify_speech_failure_category("音声出力: Bluetooth音声が完了前に停止しました。"), "playback");
}
