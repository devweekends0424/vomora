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

pub(crate) fn classify_speech_failure_stage(error: &str) -> &'static str {
    if error.starts_with("音声再生")
        || error.starts_with("音声出力")
        || error.starts_with("既定の音声出力デバイス")
    {
        "playback"
    } else if error.starts_with("TTS用の一時保存先")
        || error.starts_with("キャンセル可能なTTS通信を初期化")
    {
        "setup"
    } else {
        "synthesis"
    }
}

/// Reduce provider and playback errors to stable, privacy-safe diagnostic labels.
/// The original message may include a URL, response detail, or local path, so it
/// must remain in the UI only and must never be copied into event details.
pub(crate) fn classify_speech_failure_category(error: &str) -> &'static str {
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
    if let Some((_, status_text)) = error.split_once("HTTP ") {
        let status_digits = status_text
            .chars()
            .take_while(char::is_ascii_digit)
            .take(3)
            .collect::<String>();
        if let Ok(status) = status_digits.parse::<u16>() {
            return match status {
                400..=499 => "http_4xx",
                500..=599 => "http_5xx",
                _ => "http_other",
            };
        }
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

pub(crate) fn is_voicevox_connection_failure(error: &str) -> bool {
    error.starts_with("VOICEVOX音声クエリに接続できません")
        || error.starts_with("VOICEVOX音声合成に接続できません")
        || error.starts_with("VOICEVOX音声に接続できません")
        || error.starts_with("VOICEVOX話者一覧に接続できません")
}

#[cfg(test)]
mod tests {
    use super::classify_speech_failure_stage;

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
