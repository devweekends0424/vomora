/// Reduce a local speech-recognition error to a fixed diagnostic label.
/// Error text can contain local paths or command output, so never persist it.
pub(crate) fn classify_stt_failure_stage(error: &str) -> &'static str {
    if error == crate::stt_input::OPPOSED_CHANNELS { return "channel_cancellation"; }
    if error == EMPTY_AFTER_SIGNAL { return "empty_after_signal"; }
    // Match emitted stage prefixes before considering diagnostics that may
    // contain paths or process stderr supplied by another program.
    if error.starts_with("録音前のWhisper.cpp CLI確認")
        || error.starts_with("Whisper.cpp CLI確認")
        || error.starts_with("whisper-cliの起動に失敗")
        || error.starts_with("whisper-cliのエラー出力を取得")
        || error.starts_with("whisper-cliが終了")
    {
        "whisper_cli"
    } else if error.starts_with("ローカル音声認識が") && error.ends_with("秒以内に終了しませんでした") {
        "whisper_timeout"
    } else if error.starts_with("音声処理の終了を確認できませんでした")
        || error.starts_with("ローカル音声認識の状態を確認できません")
    {
        "whisper_worker"
    } else if error.starts_with("選択した音声ファイルを読み取れません")
        || error.starts_with("選択した音声ファイルの情報を読み取れません")
    {
        "wav_access"
    } else if error.contains("入力信号を検出できません") {
        "no_signal"
    } else if error.contains("設定画面でWhisper.cpp日本語モデル") {
        "model_configuration"
    } else if error.contains("Whisper.cppモデル") {
        "model_file"
    } else if error.starts_with("whisper-cliを起動")
        || error.starts_with("whisper-cliの結果を取得")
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum WhisperInputLanguage {
    #[default]
    Japanese,
    Auto,
}

impl WhisperInputLanguage {
    pub(super) fn arguments(self) -> [&'static str; 2] {
        ["-l", match self { Self::Japanese => "ja", Self::Auto => "auto" }]
    }
}

pub(super) const EMPTY_AFTER_SIGNAL: &str = "入力信号はありましたが、文字起こし結果が空でした。";

pub(super) fn interpret_whisper_result(
    execution: Result<(), String>,
    signal_confirmed: bool,
    read: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    execution?; // stdout/stderr or an old sidecar cannot override a failed exit
    let text = read()?;
    let text = text.trim();
    if text.is_empty() {
        return Err(if signal_confirmed { EMPTY_AFTER_SIGNAL } else { "音声から文字を認識できませんでした" }.to_owned());
    }
    Ok(text.to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SavedInputStatus {
    NotListedYet,
    MissingAtLastList,
    ListWasTruncated,
    ListedNotTested,
    StaleList,
}

pub(super) fn saved_input_status(
    listing_age_secs: Option<u64>,
    was_listed: bool,
    listing_truncated: bool,
) -> SavedInputStatus {
    match listing_age_secs {
        None => SavedInputStatus::NotListedYet,
        Some(age) if age >= 60 => SavedInputStatus::StaleList,
        Some(_) if was_listed => SavedInputStatus::ListedNotTested,
        Some(_) if listing_truncated => SavedInputStatus::ListWasTruncated,
        Some(_) => SavedInputStatus::MissingAtLastList,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum InputSelectionError {
    FixedUnavailable,
    DefaultUnavailable,
}

pub(super) fn choose_live_input<K: Eq, D>(
    fixed: Option<&K>,
    lookup: impl FnOnce(&K) -> Option<D>,
    identity: impl FnOnce(&D) -> Option<K>,
    default: impl FnOnce() -> Option<D>,
) -> Result<D, InputSelectionError> {
    match fixed {
        Some(expected) => lookup(expected)
            .filter(|candidate| identity(candidate).as_ref() == Some(expected))
            .ok_or(InputSelectionError::FixedUnavailable),
        None => default().ok_or(InputSelectionError::DefaultUnavailable),
    }
}

pub(super) fn stt_recovery_status(stage: &str) -> &'static str {
    match stage {
        "channel_cancellation" => crate::stt_input::OPPOSED_CHANNELS,
        "no_signal" => "マイク入力に録音可能な信号がありませんでした。機器・ミュート・入力レベルを確認してください。",
        "empty_after_signal" => "入力信号はありましたが文字として認識されませんでした。認識言語や話し方を確認してください。",
        "transcription" => "ローカル認識から文字を取得できませんでした。無音とは判定していません。モデル・言語と入力レベルを確認してください。",
        "audio_capture" => "マイク入力を取得できませんでした。機器の接続、選択、macOSのマイク権限を確認してから手動で録音してください。",
        "model_configuration" | "model_file" => "Whisper.cppのモデルをローカルに置き、音声設定でファイルを指定してください。自動ダウンロードはしません。",
        "whisper_cli" => "ローカル認識を実行できませんでした。whisper-cliの起動設定を確認してください。",
        "whisper_timeout" => "ローカル認識が時間内に終わりませんでした。モデルと処理負荷を確認してください。",
        "whisper_worker" => "ローカル認識処理の状態を確認できませんでした。再試行の前にwhisper-cliの動作を確認してください。",
        "wav_access" => "選択した音声ファイルを読み取れません。ファイルがあることと、読み取り権限を確認してください。",
        "wav_input" => "文字起こしの音声形式を確認できませんでした。対応するPCM WAVを選択してください。",
        "cleanup" => "一時音声の削除を確認できません。再録音の前に一時保存領域を確認してください。",
        "worker" => "ローカル認識ワーカーが終了しました。音声設定を確認してから手動で試してください。",
        _ => "ローカル音声認識に失敗しました。音声設定を確認してから手動で試してください。",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whisper_exit_error_cannot_read_misleading_transcript_and_empty_after_signal_is_distinct() {
        let error = "whisper-cliが終了コード1で失敗しました: テストの偽発話";
        let rejected = interpret_whisper_result(Err(error.to_owned()), true, || panic!("failed child must not open result")).unwrap_err();
        assert_eq!(classify_stt_failure_stage(&rejected), "whisper_cli");
        assert!(!stt_recovery_status("whisper_cli").contains("偽発話"));
        let empty = interpret_whisper_result(Ok(()), true, || Ok("  \n".to_owned())).unwrap_err();
        assert_eq!(classify_stt_failure_stage(&empty), "empty_after_signal");
        let unknown = interpret_whisper_result(Ok(()), false, || Ok(String::new())).unwrap_err();
        assert_eq!(classify_stt_failure_stage(&unknown), "transcription");
        assert_eq!(interpret_whisper_result(Ok(()), true, || Ok(" はい ".to_owned())), Ok("はい".to_owned()));
    }

    #[test]
    fn reconcile_v0123_fixed_microphone_never_substitutes_same_name_or_default() {
        let a = ("shared name", 7);
        let b = ("shared name", 8);
        let none_expected = || -> Option<(&str,u32)> { panic!("fixed selection consulted default") };
        assert_eq!(choose_live_input(Some(&7), |_| Some(b), |d| Some(d.1), none_expected), Err(InputSelectionError::FixedUnavailable));
        assert_eq!(choose_live_input(Some(&7), |_| None, |d| Some(d.1), none_expected), Err(InputSelectionError::FixedUnavailable));
        assert_eq!(choose_live_input(Some(&7), |_| Some(a), |d| Some(d.1), none_expected), Ok(a));
        assert_eq!(choose_live_input(None, |_: &u32| panic!("automatic selection used fixed lookup"), |d: &(&str,u32)| Some(d.1), || Some(b)), Ok(b));
    }

    #[test]
    fn saved_selection_only_reports_scope_and_freshness_of_manual_list() {
        use SavedInputStatus::*;
        assert_eq!(saved_input_status(None, false, false), NotListedYet);
        assert_eq!(saved_input_status(Some(1), true, false), ListedNotTested);
        assert_eq!(saved_input_status(Some(1), false, false), MissingAtLastList);
        assert_eq!(saved_input_status(Some(1), false, true), ListWasTruncated);
        assert_eq!(saved_input_status(Some(60), true, false), StaleList);
    }

    #[test]
    fn actual_wav_access_and_structure_errors_do_not_claim_recognition() {
        for (error, expected) in [
            ("選択した音声ファイルを読み取れません", "wav_access"),
            ("選択した音声ファイルの情報を読み取れません", "wav_access"),
            ("選択したWAVファイルが空です", "wav_input"),
            ("WAVファイルが大きすぎます（上限256 MiB）", "wav_input"),
            ("正しいRIFF/WAVEファイルではありません", "wav_input"),
        ] {
            assert_eq!(classify_stt_failure_stage(error), expected);
        }
        assert!(stt_recovery_status("wav_access").contains("読み取り権限"));
    }

    #[test]
    fn worker_diagnostics_do_not_reclassify_cli_stderr_or_leak_it() {
        for (error, expected) in [
            (
                "whisper-cliが終了コード1で失敗しました: マイク入力信号を検出できません PRIVATE",
                "whisper_cli",
            ),
            (
                "録音前のWhisper.cpp CLI確認に失敗しました: Whisper.cppモデル PRIVATE",
                "whisper_cli",
            ),
            (
                "whisper-cliの起動に失敗しました: /PRIVATE/alternate-voice",
                "whisper_cli",
            ),
            ("ローカル音声認識が180秒以内に終了しませんでした", "whisper_timeout"),
            ("音声処理の終了を確認できませんでした", "whisper_worker"),
        ] {
            assert_eq!(classify_stt_failure_stage(error), expected);
            assert!(!stt_recovery_status(expected).contains("PRIVATE"));
        }
    }

    #[test]
    fn silence_and_recognizer_failure_are_distinct_and_redacted() {
        let silence = classify_stt_failure_stage("マイク入力信号を検出できません LOCAL_SECRET");
        let recognition = classify_stt_failure_stage("音声から文字を認識できませんでした LOCAL_SECRET");
        assert_eq!(silence, "no_signal");
        assert_eq!(recognition, "transcription");
        assert!(!stt_recovery_status(silence).contains("認識から文字"));
        assert!(stt_recovery_status(recognition).contains("無音とは判定していません"));
        assert!(!stt_recovery_status(recognition).contains("LOCAL_SECRET"));
    }
}
