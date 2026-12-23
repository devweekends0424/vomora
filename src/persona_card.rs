//! Bounded, secret-free character-card import/export for AIVTuber profiles.

use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use toml_edit::DocumentMut;

use super::{
    AppSettings, FerraCharacterCard, MAX_PERSONA_NAME_CHARS, MAX_PERSONA_PROFILES, MAX_PERSONA_PROMPT_CHARS,
    PersonaProfile, new_persona_profile_id,
};

const MAX_PERSONA_CARD_BYTES: u64 = 64 * 1024;
const PERSONA_CARD_FORMAT: &str = "aivtuber-persona-card";
const PERSONA_CARD_VERSION: i64 = 1;
pub(super) const PORTABLE_CARD_KEYS: [&str; 8] = [
    "name", "persona", "speaking_style", "scenario", "greeting", "examples",
    "aivtuber_positive_prompt", "negative_prompt",
];

pub(super) fn active_card_for_export(settings: &AppSettings) -> Option<&PersonaProfile> {
    settings.persona_profiles.iter().find(|profile| profile.id == settings.active_persona_profile_id)
}

pub(super) fn capture_active_card_export(settings: &AppSettings) -> Result<String, String> {
    let profile = active_card_for_export(settings)
        .ok_or_else(|| "有効なプロフィールがありません。".to_owned())?;
    persona_profile_card_to_toml(profile)
}

fn validate_persona_card_fields(
    name: &str,
    positive_prompt: &str,
    negative_prompt: &str,
) -> Result<(), String> {
    if name.trim().is_empty()
        || name.chars().count() > MAX_PERSONA_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(format!(
            "プロフィール名は空でない{}文字以内にしてください。",
            MAX_PERSONA_NAME_CHARS
        ));
    }
    let prompt_chars = positive_prompt.chars().count() + negative_prompt.chars().count();
    if prompt_chars > MAX_PERSONA_PROMPT_CHARS {
        return Err(format!(
            "Positive / negative promptの合計は{}文字以内にしてください。",
            MAX_PERSONA_PROMPT_CHARS
        ));
    }
    Ok(())
}

fn validate_ferra_card_fields(card: &FerraCharacterCard) -> Result<(), String> {
    let fields = [
        card.persona.as_str(),
        card.speaking_style.as_str(),
        card.scenario.as_str(),
        card.greeting.as_str(),
        card.examples.as_str(),
    ];
    let total_chars = fields
        .iter()
        .map(|field| field.chars().count())
        .sum::<usize>();
    if total_chars > MAX_PERSONA_PROMPT_CHARS
        || fields
            .iter()
            .any(|field| {
                let mut chars = field.chars().peekable();
                while let Some(c) = chars.next() {
                    if c.is_control() && !matches!(c, '\n' | '\t')
                        && !(c == '\r' && chars.peek() == Some(&'\n')) { return true; }
                }
                false
            })
    {
        return Err(format!(
            "Ferra-VRMカードの各項目は改行・タブ以外の制御文字なし、合計{}文字以内にしてください。",
            MAX_PERSONA_PROMPT_CHARS
        ));
    }
    Ok(())
}

pub(super) fn persona_profile_card_to_toml(profile: &PersonaProfile) -> Result<String, String> {
    validate_persona_card_fields(
        &profile.name,
        &profile.positive_prompt,
        &profile.negative_prompt,
    )?;
    let ferra_card = profile
        .ferra_card
        .clone()
        .unwrap_or_else(|| FerraCharacterCard {
            persona: profile.positive_prompt.clone(),
            ..FerraCharacterCard::default()
        });
    validate_ferra_card_fields(&ferra_card)?;
    let mut document = DocumentMut::new();
    document["name"] = toml_edit::value(profile.name.trim());
    document["persona"] = toml_edit::value(&ferra_card.persona);
    document["speaking_style"] = toml_edit::value(&ferra_card.speaking_style);
    document["scenario"] = toml_edit::value(&ferra_card.scenario);
    document["greeting"] = toml_edit::value(&ferra_card.greeting);
    document["examples"] = toml_edit::value(&ferra_card.examples);
    // Ferra-VRM's serde card ignores unknown keys; these extensions preserve
    // AIVTuber's richer prompts while remaining outside its six-field schema.
    document["aivtuber_positive_prompt"] = toml_edit::value(&profile.positive_prompt);
    document["negative_prompt"] = toml_edit::value(&profile.negative_prompt);
    let serialized = document.to_string();
    if serialized.len() as u64 > MAX_PERSONA_CARD_BYTES {
        return Err("プロフィールカードの出力サイズが上限を超えています。".to_owned());
    }
    Ok(serialized)
}

pub(super) fn unique_imported_persona_name(name: &str, profiles: &[PersonaProfile]) -> String {
    let name_exists = |candidate: &str| {
        profiles
            .iter()
            .any(|profile| profile.name.eq_ignore_ascii_case(candidate))
    };
    if !name_exists(name) {
        return name.to_owned();
    }
    for ordinal in 2..=MAX_PERSONA_PROFILES + 1 {
        let suffix = format!("（インポート{ordinal}）");
        let prefix = name
            .chars()
            .take(MAX_PERSONA_NAME_CHARS.saturating_sub(suffix.chars().count()))
            .collect::<String>();
        let candidate = format!("{prefix}{suffix}");
        if !name_exists(&candidate) {
            return candidate;
        }
    }
    name.chars().take(MAX_PERSONA_NAME_CHARS).collect()
}

pub(super) struct PendingPersonaCard {
    pub(super) profile: PersonaProfile,
    pub(super) ignored_fields: usize,
    pub(super) format: CardFormat,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CardFormat { Portable, LegacyV1 }

impl CardFormat {
    pub(super) fn label(self, language: super::UiLanguage) -> &'static str {
        match self {
            Self::Portable => language.text("現行の可搬カード。", "Current portable card."),
            Self::LegacyV1 => language.text("対応する旧版（v1）。元ファイルは変更せず、次回の書き出しは現行形式です。", "Supported legacy card (v1). The source stays unchanged; the next export uses the current format."),
        }
    }
}

#[cfg(test)]
fn persona_profile_from_card_toml(source: &str) -> Result<PersonaProfile, String> {
    stage_card_toml(source).map(|card| card.profile)
}

pub(super) fn stage_card_toml(source: &str) -> Result<PendingPersonaCard, String> {
    if source.len() as u64 > MAX_PERSONA_CARD_BYTES {
        return Err("プロフィールカードが64 KiBの上限を超えています。".to_owned());
    }
    let document = source.parse::<DocumentMut>().map_err(|_| "プロフィールカードのTOML形式が不正です。".to_owned())?;
    stage_card_document(document).map_err(|err| err.message)
}

struct CardStageError { message: String, kind: CardReadError }

impl From<String> for CardStageError {
    fn from(message: String) -> Self { Self { message, kind: CardReadError::InvalidFields } }
}

impl From<CardReadError> for CardStageError {
    fn from(kind: CardReadError) -> Self { Self { message: kind.label(super::UiLanguage::Japanese), kind } }
}

fn stage_card_document(document: DocumentMut) -> Result<PendingPersonaCard, CardStageError> {
    let ignored_fields = document.iter().filter(|(key, _)| {
        !matches!(
            *key,
            "format"
                | "version"
                | "name"
                | "positive_prompt"
                | "negative_prompt"
                | "persona"
                | "speaking_style"
                | "scenario"
                | "greeting"
                | "examples"
                | "aivtuber_positive_prompt"
        )
    }).count();
    let optional_string = |field: &str| -> Result<String, String> {
        match document.get(field) {
            None => Ok(String::new()),
            Some(item) => item.as_str().map(str::to_owned).ok_or_else(|| {
                format!("プロフィールカードの{field}は文字列である必要があります。")
            }),
        }
    };
    let required_string = |field: &str| {
        match document.get(field) {
            None => Err(format!("必須項目 {field} がありません。")),
            Some(item) => item.as_str().map(str::to_owned)
                .ok_or_else(|| format!("必須項目 {field} は文字列である必要があります。")),
        }
    };
    let has_legacy_format = document.get("format").is_some();
    if has_legacy_format {
        if document.get("format").and_then(toml_edit::Item::as_str) != Some(PERSONA_CARD_FORMAT) {
            return Err("vomoraプロフィールカード形式ではありません。".to_owned().into());
        }
        if document.get("version").is_none() {
            return Err("必須項目 version がありません。".to_owned().into());
        }
        if document.get("version").and_then(toml_edit::Item::as_integer) != Some(PERSONA_CARD_VERSION) {
            return Err(CardReadError::UnsupportedVersion.into());
        }
    } else if document.get("version").is_some() {
        return Err("formatのないプロフィールカードにversionは指定できません。".to_owned().into());
    }
    let name = required_string("name")?;
    let ferra_card = FerraCharacterCard {
        persona: optional_string("persona")?,
        speaking_style: optional_string("speaking_style")?,
        scenario: optional_string("scenario")?,
        greeting: optional_string("greeting")?,
        examples: optional_string("examples")?,
    };
    let aivtuber_positive_prompt = optional_string("aivtuber_positive_prompt")?;
    let has_aivtuber_positive_prompt = document.get("aivtuber_positive_prompt").is_some();
    let ferra_fields = [("persona", &ferra_card.persona), ("speaking_style", &ferra_card.speaking_style),
        ("scenario", &ferra_card.scenario), ("greeting", &ferra_card.greeting), ("examples", &ferra_card.examples)];
    let mut total = 0;
    for (field, value) in ferra_fields {
        total += value.chars().count();
        if total > MAX_PERSONA_PROMPT_CHARS {
            return Err(CardReadError::TooLong(field, MAX_PERSONA_PROMPT_CHARS, true).into());
        }
    }
    let positive_prompt = if has_legacy_format {
        required_string("positive_prompt")?
    } else if has_aivtuber_positive_prompt {
        aivtuber_positive_prompt
    } else {
        let mut sections = Vec::new();
        if !ferra_card.persona.trim().is_empty() {
            sections.push(ferra_card.persona.clone());
        }
        if !ferra_card.speaking_style.trim().is_empty() {
            sections.push(format!("話し方: {}", ferra_card.speaking_style));
        }
        if !ferra_card.scenario.trim().is_empty() {
            sections.push(format!("場面: {}", ferra_card.scenario));
        }
        if !ferra_card.examples.trim().is_empty() {
            sections.push(format!("会話例: {}", ferra_card.examples));
        }
        if sections.is_empty() {
            return Err("必須の人物設定本文（persona等）がありません。".to_owned().into());
        }
        sections.join("\n")
    };
    let negative_prompt = optional_string("negative_prompt")?;
    if name.chars().count() > MAX_PERSONA_NAME_CHARS {
        return Err(CardReadError::TooLong("name", MAX_PERSONA_NAME_CHARS, false).into());
    }
    let positive_field = if has_legacy_format { "positive_prompt" }
        else if has_aivtuber_positive_prompt { "aivtuber_positive_prompt" } else { "combined persona text" };
    let positive_count = positive_prompt.chars().count();
    if positive_count > MAX_PERSONA_PROMPT_CHARS {
        return Err(CardReadError::TooLong(positive_field, MAX_PERSONA_PROMPT_CHARS, true).into());
    }
    if positive_count + negative_prompt.chars().count() > MAX_PERSONA_PROMPT_CHARS {
        return Err(CardReadError::TooLong("negative_prompt", MAX_PERSONA_PROMPT_CHARS, true).into());
    }
    validate_persona_card_fields(&name, &positive_prompt, &negative_prompt)?;
    validate_ferra_card_fields(&ferra_card)?;
    let format = if has_legacy_format { CardFormat::LegacyV1 } else { CardFormat::Portable };
    Ok(PendingPersonaCard { ignored_fields, format, profile: PersonaProfile {
        id: new_persona_profile_id(),
        name,
        positive_prompt,
        negative_prompt,
        restrict_self_introduction: Some(false),
        ferra_card: (!has_legacy_format).then_some(ferra_card),
        tts: None,
        voice_origin: None,
        call_name: String::new(),
    }})
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CardReadError {
    Unreadable, UnsupportedFile, TooLarge, InvalidUtf8, InvalidToml, InvalidFields, UnsupportedVersion,
    TooLong(&'static str, usize, bool),
}

impl CardReadError {
    pub(super) fn label(self, language: super::UiLanguage) -> String {
        let tr = |ja, en| language.text(ja, en);
        match self {
            Self::Unreadable => super::guide_i18n::label(super::guide_i18n::UiTextId::UnreadableCard, language),
            Self::UnsupportedFile => super::guide_i18n::label(super::guide_i18n::UiTextId::RegularCard, language),
            Self::TooLarge => super::guide_i18n::label(super::guide_i18n::UiTextId::CardSize, language),
            Self::InvalidUtf8 => super::guide_i18n::label(super::guide_i18n::UiTextId::CardEncoding, language),
            Self::InvalidToml => super::guide_i18n::label(super::guide_i18n::UiTextId::CardSyntax, language),
            Self::InvalidFields => super::guide_i18n::label(super::guide_i18n::UiTextId::CardFields, language),
            Self::UnsupportedVersion => super::guide_i18n::label(super::guide_i18n::UiTextId::CardVersion, language),
            Self::TooLong(field, limit, combined) => {
                return format!("{field}: {} {limit}{}", tr("上限", "Limit"),
                    if combined { tr("文字（関連する本文の合計）", " characters across the related text fields") }
                    else { tr("文字", " characters") });
            }
        }.to_owned()
    }
}

pub(super) fn read_persona_card_file(path: &Path) -> Result<PendingPersonaCard, CardReadError> {
    let metadata = std::fs::metadata(path)
        .map_err(|_| CardReadError::Unreadable)?;
    if !metadata.is_file() { return Err(CardReadError::UnsupportedFile); }
    if metadata.len() > MAX_PERSONA_CARD_BYTES { return Err(CardReadError::TooLarge); }
    let file = std::fs::File::open(path)
        .map_err(|_| CardReadError::Unreadable)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_PERSONA_CARD_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CardReadError::Unreadable)?;
    if bytes.len() as u64 > MAX_PERSONA_CARD_BYTES {
        return Err(CardReadError::TooLarge);
    }
    let source = std::str::from_utf8(&bytes).map_err(|_| CardReadError::InvalidUtf8)?;
    let parsed = source.strip_prefix('\u{feff}').unwrap_or(source).parse::<DocumentMut>()
        .map_err(|_| CardReadError::InvalidToml)?;
    stage_card_document(parsed).map_err(|err| err.kind)
}

pub(super) fn export_card_basename(serialized: &str) -> String {
    let mut stem = String::new();
    if let Ok(card) = serialized.parse::<DocumentMut>()
        && let Some(name) = card.get("name").and_then(toml_edit::Item::as_str)
    {
        for ch in name.trim().chars() {
            let kept = ch.is_alphanumeric() || ('\u{1f300}'..='\u{1faff}').contains(&ch);
            let ch = if kept || ch == '-' || ch == '_' { ch } else { '_' };
            if stem.len() + ch.len_utf8() > 48 { break; }
            if ch != '_' || !stem.ends_with('_') { stem.push(ch); }
        }
    }
    let stem = stem.trim_matches(['_', '-']);
    if stem.is_empty() { "persona.toml".to_owned() } else { format!("persona-{stem}.toml") }
}

pub(super) fn offline_card_help(language: super::UiLanguage) -> [&'static str; 3] {
    let tr = |ja, en| language.text(ja, en);
    [
        tr("UTF-8の .toml ファイル（64 KiB以下）を選びます。", "Use a UTF-8 .toml file up to 64 KiB."),
        tr("現行カードには name と persona、対応する旧版には format、version=1、name、positive_prompt が必要です。", "Current cards use name and persona; supported legacy cards use format, version=1, name and positive_prompt."),
        tr("確認後に新規追加します。現在のプロフィールや元ファイルは変更しません。", "Confirm to add a new profile without changing the current profile or source file."),
    ]
}

pub(super) fn write_persona_card_file(path: &Path, serialized: &str) -> Result<(), String> {
    write_persona_card_file_with(path, serialized, |file, bytes| {
        file.write_all(bytes).and_then(|()| file.sync_all())
    })
}

fn write_persona_card_file_with(
    path: &Path,
    serialized: &str,
    write_contents: impl FnOnce(&mut std::fs::File, &[u8]) -> std::io::Result<()>,
) -> Result<(), String> {
    if serialized.len() as u64 > MAX_PERSONA_CARD_BYTES {
        return Err("プロフィールカードは64 KiBの上限を超えています。".to_owned());
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(path)
        .map_err(|error| format!("既存ファイルを上書きせず保存できません: {error}"))?;
    if let Err(error) = write_contents(&mut file, serialized.as_bytes()) {
        let cleanup = remove_failed_persona_card(path, &file);
        drop(file);
        return Err(match cleanup {
            Ok(()) => format!(
                "プロフィールカードを書き込めず、不完全な新規ファイルを削除しました: {error}"
            ),
            Err(cleanup_error) => format!(
                "プロフィールカードを書き込めず、不完全な新規ファイルも削除できませんでした: {error}; {cleanup_error}"
            ),
        });
    }
    Ok(())
}

fn remove_failed_persona_card(path: &Path, file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let opened = file.metadata()?;
        let at_path = std::fs::symlink_metadata(path)?;
        if opened.dev() != at_path.dev() || opened.ino() != at_path.ino() {
            return Err(std::io::Error::other(
                "保存先が書き込み中に別ファイルへ置き換わったため削除していません",
            ));
        }
        std::fs::remove_file(path)
    }
    #[cfg(not(unix))]
    {
        let _ = (path, file);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "このOSでは不完全ファイルの安全な同一性確認ができません",
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::{write_persona_card_file, write_persona_card_file_with};

    #[test]
    fn ferra_six_fields_survive_an_aivtuber_prompt_round_trip() {
        let source = r#"name = "テスト"
persona = "案内係"
speaking_style = "ゆっくり"
scenario = "図書館"
greeting = "こんにちは"
examples = "こちらです"
"#;
        let mut imported = super::persona_profile_from_card_toml(source).unwrap();
        assert!(imported.tts.is_none());
        imported.positive_prompt = "短い文で答えます。".to_owned();
        imported.negative_prompt = "断定しない".to_owned();
        let encoded = super::persona_profile_card_to_toml(&imported).unwrap();
        let loaded = super::persona_profile_from_card_toml(&encoded).unwrap();
        assert_eq!(loaded.positive_prompt, imported.positive_prompt);
        assert_eq!(loaded.negative_prompt, imported.negative_prompt);
        let fields = loaded.ferra_card.unwrap();
        assert_eq!(loaded.name, "テスト");
        assert_eq!(fields.persona, "案内係");
        assert_eq!(fields.speaking_style, "ゆっくり");
        assert_eq!(fields.scenario, "図書館");
        assert_eq!(fields.greeting, "こんにちは");
        assert_eq!(fields.examples, "こちらです");
    }

    struct TestDirectory(std::path::PathBuf);

    impl TestDirectory {
        fn create() -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let path = std::env::temp_dir().join(format!(
                "aivtuber-persona-card-test-{}-{nonce}",
                std::process::id()
            ));
            std::fs::create_dir(&path).expect("create isolated test directory");
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn v0855_v0859_portable_checklist_matches_exact_bilingual_round_trip() {
        use super::{PORTABLE_CARD_KEYS, persona_profile_card_to_toml, stage_card_toml};
        for (name, persona, style, scenario, hello, examples, positive, negative) in [
            ("  ユキ  ", "人物設定", "丁寧", "駅前", "こんにちは", "『例』", "回答\r\nの本文", "断定しない"),
            ("  Yuki  ", "A host", "patient", "at the station", "Hello", "Example!", "Reply\nwith context", "Do not guess"),
        ] {
            let mut source = super::DocumentMut::new();
            let values = [name, persona, style, scenario, hello, examples, positive, negative];
            for (key, value) in PORTABLE_CARD_KEYS.into_iter().zip(values) { source[key] = toml_edit::value(value); }
            source["api_key"] = toml_edit::value("inert-fixture-settings");
            source["voice_path"] = toml_edit::value("inert-fixture-path");
            let staged = stage_card_toml(&source.to_string()).unwrap();
            let text = persona_profile_card_to_toml(&staged.profile).unwrap();
            assert!(!text.contains("inert-fixture"));
            let written = text.parse::<super::DocumentMut>().unwrap();
            assert_eq!(written.iter().map(|(k, _)| k).collect::<Vec<_>>(), PORTABLE_CARD_KEYS);
            for (key, value) in PORTABLE_CARD_KEYS.into_iter().zip(values) {
                assert_eq!(written[key].as_str(), Some(if key == "name" { value.trim() } else { value }));
            }
            let restored = stage_card_toml(&text).unwrap();
            assert_eq!(restored.profile.name, name.trim());
            assert_eq!(restored.profile.positive_prompt, positive);
            assert_eq!(restored.profile.negative_prompt, negative);
        }
    }

    #[test]
    fn v0856_legacy_current_and_unsupported_vary_without_source_writes() {
        use super::{CardFormat, CardReadError, read_persona_card_file};
        let dir = TestDirectory::create();
        let path = dir.0.join("version.toml");
        let current = "name='ユキ'\npersona='人物設定'\n";
        let legacy = "format='aivtuber-persona-card'\nversion=1\nname='ユキ'\npositive_prompt='人物設定'\n";
        for (text, format) in [(current, CardFormat::Portable), (legacy, CardFormat::LegacyV1)] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(read_persona_card_file(&path).unwrap().format, format);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        let future = legacy.replace("version=1", "version=2");
        std::fs::write(&path, &future).unwrap();
        assert_eq!(read_persona_card_file(&path).err(), Some(CardReadError::UnsupportedVersion));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), future);
    }

    #[test]
    fn v0858_distinguishes_name_and_combined_body_boundary() {
        use super::{CardReadError, MAX_PERSONA_NAME_CHARS, MAX_PERSONA_PROMPT_CHARS, read_persona_card_file};
        let dir = TestDirectory::create();
        let path = dir.0.join("bounds.toml");
        let name = "雪".repeat(MAX_PERSONA_NAME_CHARS);
        let prompt = "a".repeat(MAX_PERSONA_PROMPT_CHARS - 1);
        std::fs::write(&path, format!("name='{name}'\naivtuber_positive_prompt='{prompt}'\nnegative_prompt='え'\n")).unwrap();
        assert!(read_persona_card_file(&path).is_ok());
        std::fs::write(&path, format!("name='{name}雪'\naivtuber_positive_prompt='fixture'\n")).unwrap();
        assert_eq!(read_persona_card_file(&path).err(), Some(CardReadError::TooLong("name", MAX_PERSONA_NAME_CHARS, false)));
        std::fs::write(&path, format!("name='x'\naivtuber_positive_prompt='{prompt}'\nnegative_prompt='えい'\n")).unwrap();
        assert_eq!(read_persona_card_file(&path).err(), Some(CardReadError::TooLong("negative_prompt", MAX_PERSONA_PROMPT_CHARS, true)));
    }

    #[test]
    fn v0850_valid_utf8_vs_toml_errors_do_not_change_existing_cards() {
        use super::{CardReadError, read_persona_card_file};
        let folder = TestDirectory::create();
        let original = folder.0.join("original.toml");
        let original_bytes = "\u{feff}name='ユキ'\npersona='元のカード'\n";
        std::fs::write(&original, original_bytes).unwrap();
        assert_eq!(read_persona_card_file(&original).unwrap().profile.name, "ユキ");
        let bad = folder.0.join("bad.toml");
        for (bytes, reason) in [(&b"\xff\xfe"[..], CardReadError::InvalidUtf8),
                                (&b"name = ["[..], CardReadError::InvalidToml)] {
            std::fs::write(&bad, bytes).unwrap();
            assert_eq!(read_persona_card_file(&bad).err(), Some(reason));
            assert_eq!(std::fs::read(&original).unwrap(), original_bytes.as_bytes());
        }
    }

    #[test]
    fn v0851_basename_has_no_folder_component_and_respects_length() {
        use super::export_card_basename;
        for (name, expected) in [("../ユキ/朝🌸", "persona-ユキ_朝🌸.toml"),
                                 ("...", "persona.toml"), ("CON", "persona-CON.toml")] {
            let card = format!("name='{name}'\npersona='fixture'");
            let value = export_card_basename(&card);
            assert_eq!(value, expected);
            assert_eq!(std::path::Path::new(&value).components().count(), 1);
        }
        let long = export_card_basename(&format!("name='{}'", "ユキ🌸".repeat(40)));
        assert!(long.ends_with(".toml") && long.len() <= "persona-".len() + 48 + ".toml".len());
    }

    #[test]
    fn v0853_missing_parent_preserves_snapshot_for_successful_retry() {
        let folder = TestDirectory::create();
        let existing = folder.0.join("original.toml");
        std::fs::write(&existing, "original").unwrap();
        let missing = folder.0.join("gone/new.toml");
        let destination = folder.0.join("new.toml");
        let bytes = "name='ユキ'\npersona='captured'\n".to_owned();
        let mut review = None;
        assert!(super::super::export_card_or_keep_review(&missing, bytes.clone(), &mut review).is_err());
        assert!(!missing.exists());
        let retry = review.take().unwrap();
        assert_eq!(retry, bytes);
        assert!(super::super::export_card_or_keep_review(&existing, retry, &mut review).is_err());
        let retry = review.take().unwrap();
        super::super::export_card_or_keep_review(&destination, retry, &mut review).unwrap();
        assert_eq!(std::fs::read_to_string(&destination).unwrap(), bytes);
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "original");
        assert_eq!(std::fs::read_dir(&folder.0).unwrap().count(), 2);
        assert!(review.is_none());
    }

    #[test]
    fn failed_write_removes_only_the_new_partial_file() {
        let directory = TestDirectory::create();
        let path = directory.0.join("persona.toml");
        let result = write_persona_card_file_with(&path, "complete card", |file, bytes| {
            file.write_all(&bytes[..4])?;
            Err(std::io::Error::other("injected write failure"))
        });

        assert!(result.is_err());
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(&directory.0).unwrap().count(), 0);
    }

    #[test]
    fn export_refuses_to_overwrite_an_existing_card() {
        let directory = TestDirectory::create();
        let path = directory.0.join("persona.toml");
        std::fs::write(&path, "existing card").unwrap();

        assert!(write_persona_card_file(&path, "replacement card").is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "existing card");
    }
}

#[test]
fn v0824_card_from_active_settings_has_strict_portable_keys() {
    let profile = PersonaProfile {
        id: "fixture-selected-id".to_owned(),
        name: "選んだ人物".to_owned(),
        call_name: "fixture-private-call-name".to_owned(),
        positive_prompt: "人物設定".to_owned(),
        ..Default::default()
    };
    let settings = AppSettings {
        active_persona_profile_id: profile.id.clone(),
        persona_profiles: vec![PersonaProfile::default(), profile],
        openai_compatible_url: "fixture-auth-value-and-provider".to_owned(),
        candle_model_path: "/fixture/private-model-dir/model".to_owned(),
        ..Default::default()
    };
    let encoded = persona_profile_card_to_toml(active_card_for_export(&settings).unwrap()).unwrap();
    let doc = encoded.parse::<DocumentMut>().unwrap();
    assert_eq!(doc.iter().map(|(key, _)| key).collect::<Vec<_>>(), vec![
        "name", "persona", "speaking_style", "scenario", "greeting", "examples",
        "aivtuber_positive_prompt", "negative_prompt",
    ]);
    assert_eq!(doc["name"].as_str(), Some("選んだ人物"));
    for value in ["fixture-selected-id", "fixture-private-call-name", "fixture-auth-value", "/fixture/private-model-dir"] {
        assert!(!encoded.contains(value));
    }
}

#[test]
fn persona_review_fixture_optional_fields_are_inert_and_required_errors_are_distinct() {
    let inert_value = "persona-fixture-inert-value";
    let mut extras = toml_edit::DocumentMut::new();
    extras["api_key"] = toml_edit::value(inert_value);
    let source = format!( r#"name = "案内役"
persona = "少し丁寧に話す"
future_flag = true
{extras}
[future_hooks]
command = "never run this"
"#);
    let candidate = stage_card_toml(&source).unwrap();
    assert_eq!(candidate.ignored_fields, 3);
    assert!(candidate.profile.tts.is_none());
    assert!(candidate.profile.call_name.is_empty());
    let encoded = persona_profile_card_to_toml(&candidate.profile).unwrap();
    assert!(!encoded.contains(inert_value) && !encoded.contains("future_hooks") && !encoded.contains("api_key"));
    assert!(stage_card_toml("future_flag=true").err().unwrap().contains("必須項目 name がありません"));
    assert!(stage_card_toml("name=42\n").err().unwrap().contains("name は文字列"));
    assert!(stage_card_toml("name='人物'\nfuture_flag=true").err().unwrap().contains("必須の人物設定本文"));
    assert!(!stage_card_toml("name=PRIVATE_CARD_SENTINEL").err().unwrap().contains("PRIVATE_CARD_SENTINEL"));
}

#[test]
fn persona_review_fixture_japanese_punctuation_and_crlf_pairs_survive_portable_roundtrip() {
    let source = r#"name = "人物。"
persona = "一行目。\n「二行目」、です！\r\n三行目？"
speaking_style = "語尾は、です。\nゆっくり！"
scenario = "駅前。\n傘を見つける。"
greeting = "こんにちは！\nお元気ですか？"
examples = "「はい。」\n「いいえ…」"
aivtuber_positive_prompt = "質問１：どうする？\n手順２：順に。\r\n次へ。"
negative_prompt = "決めつけない。\n誤読を避ける！"
"#;
    let original = stage_card_toml(source).unwrap().profile;
    let serialized = persona_profile_card_to_toml(&original).unwrap();
    let copy = stage_card_toml(&serialized).unwrap().profile;
    assert_eq!(copy.name, original.name);
    assert_eq!(copy.positive_prompt, "質問１：どうする？\n手順２：順に。\r\n次へ。");
    assert_eq!(copy.positive_prompt, original.positive_prompt);
    assert_eq!(copy.negative_prompt, original.negative_prompt);
    let a = original.ferra_card.unwrap();
    let b = copy.ferra_card.unwrap();
    assert_eq!(a.persona, b.persona);
    assert_eq!(a.speaking_style, b.speaking_style);
    assert_eq!(a.scenario, b.scenario);
    assert_eq!(a.greeting, b.greeting);
    assert_eq!(a.examples, b.examples);
}
