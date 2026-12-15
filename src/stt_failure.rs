/// Reduce a local speech-recognition error to a fixed diagnostic label.
/// Error text can contain local paths or command output, so never persist it.
pub(crate) fn classify_stt_failure_stage(error: &str) -> &'static str {
    if error.contains("入力信号を検出できません") {
        "no_signal"
    } else if error.contains("設定画面でWhisper.cpp日本語モデル") {
        "model_configuration"
    } else if error.contains("Whisper.cppモデル") {
        "model_file"
    } else if error.contains("Whisper.cpp CLI確認")
        || error.contains("whisper-cliを起動")
        || error.contains("whisper-cliの結果を取得")
        || error.contains("whisper-cliが終了")
    {
        "whisper_cli"
    } else if error.contains("一時ファイルを削除") {
        "cleanup"
    } else if error.contains("WAV") || error.contains("RIFF") {
        "wav_input"
    } else if error.contains("マイク")
        || error.contains("録音")
        || error.contains("CoreAudio")
        || error.contains("音声入力")
    {
        "audio_capture"
    } else if error.contains("whisper-cli")
        || error.contains("文字起こし")
        || error.contains("音声から文字")
        || error.contains("音声ファイル")
    {
        "transcription"
    } else {
        "unknown"
    }
}
