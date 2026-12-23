//! Fixed UI labels only. User names, file names and input are never lookup keys.
use super::UiLanguage;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum UiTextId {
    AvatarStep, ChatStep, VoiceStep, UnreadableCard, RegularCard, CardSize,
    CardEncoding, CardSyntax, CardFields, CardVersion, CardSaveFailure,
}
use UiTextId::*;

const JA: &[(UiTextId, &str)] = &[
    (AvatarStep, "1. アバター設定へ"), (ChatStep, "2. ローカルAI設定へ"),
    (VoiceStep, "3. 音声テスト画面へ"), (UnreadableCard, "カードを読み取れません。"),
    (RegularCard, "通常のTOMLファイルを選んでください。"), (CardSize, "カードが64 KiBを超えています。"),
    (CardEncoding, "文字コードが不正です。UTF-8で保存してください。"),
    (CardSyntax, "UTF-8ですがTOMLの書式が不正です。"),
    (CardFields, "カードの項目または形式が未対応です。"),
    (CardVersion, "このカードのバージョンは未対応です。"),
    (CardSaveFailure, "保存できませんでした。確認済みの内容から別の保存先を選び直せます。"),
];
const EN: &[(UiTextId, &str)] = &[
    (AvatarStep, "1. Open Avatar settings"), (ChatStep, "2. Open Local AI settings"),
    (VoiceStep, "3. Open Voice test"), (UnreadableCard, "The card could not be read."),
    (RegularCard, "Choose a regular TOML file."), (CardSize, "The card exceeds 64 KiB."),
    (CardEncoding, "Invalid text encoding. Save the card as UTF-8."),
    (CardSyntax, "The file is UTF-8, but the TOML syntax is invalid."),
    (CardFields, "The card fields or format are unsupported."),
    (CardVersion, "This card version is unsupported."),
    (CardSaveFailure, "Save failed. Choose another destination for the same reviewed card."),
];

pub(super) fn label(id: UiTextId, language: UiLanguage) -> &'static str {
    let rows = if language == UiLanguage::English { EN } else { JA };
    rows.iter().find_map(|(key, value)| (*key == id).then_some(*value))
        .unwrap_or_else(|| language.text("案内を表示できません。", "Help text unavailable."))
}

#[test]
fn v0900_v0901_dictionary_has_both_languages_and_english_errors_are_fixed_text() {
    let expected = [AvatarStep, ChatStep, VoiceStep, UnreadableCard, RegularCard, CardSize,
                    CardEncoding, CardSyntax, CardFields, CardVersion, CardSaveFailure];
    for rows in [JA, EN] {
        assert_eq!(rows.len(), expected.len());
        for id in expected {
            let mut matches = rows.iter().filter(|entry| entry.0 == id);
            assert!(!matches.next().unwrap().1.trim().is_empty());
            assert!(matches.next().is_none(), "{id:?} is duplicated");
        }
    }
    for id in expected { assert!(label(id, UiLanguage::English).is_ascii(), "{id:?}"); }
}
