//! Availability wording for this build, independent of the selected engine.

pub(crate) fn unavailable_notice(is_macos: bool, english: bool) -> Option<&'static str> {
    if is_macos {
        return None;
    }
    Some(if english {
        "Live speech playback is not available on this OS in this build. You can read replies on screen or use Audio → offline WAV voice effects with an existing WAV file."
    } else {
        "このOSでのリアルタイム読み上げは未実装です。返答は画面で読めます。手持ちのWAVなら「音声設定」のファイル声色変換を使えます。"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_other_platforms_see_the_limitation_and_offline_alternative() {
        assert_eq!(unavailable_notice(true, false), None);
        assert_eq!(unavailable_notice(true, true), None);
        let ja = unavailable_notice(false, false).unwrap();
        let en = unavailable_notice(false, true).unwrap();
        assert!(ja.contains("未実装") && ja.contains("WAV"));
        assert!(en.contains("not available") && en.contains("existing WAV"));
    }
}
