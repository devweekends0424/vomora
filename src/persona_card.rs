//! Bounded, secret-free character-card import/export for AIVTuber profiles.

use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use toml_edit::DocumentMut;

use super::{
    FerraCharacterCard, MAX_PERSONA_NAME_CHARS, MAX_PERSONA_PROFILES, MAX_PERSONA_PROMPT_CHARS,
    PersonaProfile, new_persona_profile_id,
};

const MAX_PERSONA_CARD_BYTES: u64 = 64 * 1024;
const PERSONA_CARD_FORMAT: &str = "aivtuber-persona-card";
const PERSONA_CARD_VERSION: i64 = 1;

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
            .any(|field| field.chars().any(char::is_control))
    {
        return Err(format!(
            "Ferra-VRMカードの各項目は制御文字なし、合計{}文字以内にしてください。",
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

fn persona_profile_from_card_toml(source: &str) -> Result<PersonaProfile, String> {
    if source.len() as u64 > MAX_PERSONA_CARD_BYTES {
        return Err("プロフィールカードが64 KiBの上限を超えています。".to_owned());
    }
    let document = source
        .parse::<DocumentMut>()
        .map_err(|error| format!("TOML形式を読み取れません: {error}"))?;
    for (key, _) in document.iter() {
        if !matches!(
            key,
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
        ) {
            return Err(format!("プロフィールカードに未対応の項目があります: {key}"));
        }
    }
    let optional_string = |field: &str| -> Result<String, String> {
        match document.get(field) {
            None => Ok(String::new()),
            Some(item) => item.as_str().map(str::to_owned).ok_or_else(|| {
                format!("プロフィールカードの{field}は文字列である必要があります。")
            }),
        }
    };
    let required_string = |field: &str| {
        document
            .get(field)
            .and_then(toml_edit::Item::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("プロフィールカードに{field}文字列がありません。"))
    };
    let has_legacy_format = document.get("format").is_some();
    if has_legacy_format {
        if document.get("format").and_then(toml_edit::Item::as_str) != Some(PERSONA_CARD_FORMAT) {
            return Err("AIVTuberプロフィールカード形式ではありません。".to_owned());
        }
        if document
            .get("version")
            .and_then(toml_edit::Item::as_integer)
            != Some(PERSONA_CARD_VERSION)
        {
            return Err("未対応のプロフィールカードversionです。".to_owned());
        }
    } else if document.get("version").is_some() {
        return Err("formatのないプロフィールカードにversionは指定できません。".to_owned());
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
    let positive_prompt = if has_legacy_format {
        required_string("positive_prompt")?
    } else if has_aivtuber_positive_prompt {
        aivtuber_positive_prompt
    } else {
        let mut sections = Vec::new();
        if !ferra_card.persona.trim().is_empty() {
            sections.push(ferra_card.persona.trim().to_owned());
        }
        if !ferra_card.speaking_style.trim().is_empty() {
            sections.push(format!("話し方: {}", ferra_card.speaking_style.trim()));
        }
        if !ferra_card.scenario.trim().is_empty() {
            sections.push(format!("場面: {}", ferra_card.scenario.trim()));
        }
        if !ferra_card.examples.trim().is_empty() {
            sections.push(format!("会話例: {}", ferra_card.examples.trim()));
        }
        if sections.is_empty() {
            return Err("プロフィールカードにpersonaなどの内容がありません。".to_owned());
        }
        sections.join("\n")
    };
    let negative_prompt = optional_string("negative_prompt")?;
    validate_persona_card_fields(&name, &positive_prompt, &negative_prompt)?;
    validate_ferra_card_fields(&ferra_card)?;
    Ok(PersonaProfile {
        id: new_persona_profile_id(),
        name,
        positive_prompt,
        negative_prompt,
        restrict_self_introduction: Some(false),
        ferra_card: (!has_legacy_format).then_some(ferra_card),
        tts: None,
    })
}

pub(super) fn read_persona_card_file(path: &Path) -> Result<PersonaProfile, String> {
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("プロフィールカードを確認できません: {error}"))?;
    if !metadata.is_file() || metadata.len() > MAX_PERSONA_CARD_BYTES {
        return Err(
            "プロフィールカードは通常ファイルかつ64 KiB以下である必要があります。".to_owned(),
        );
    }
    let file = std::fs::File::open(path)
        .map_err(|error| format!("プロフィールカードを開けません: {error}"))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_PERSONA_CARD_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("プロフィールカードを読み込めません: {error}"))?;
    if bytes.len() as u64 > MAX_PERSONA_CARD_BYTES {
        return Err("プロフィールカードは64 KiBの上限を超えています。".to_owned());
    }
    let source = String::from_utf8(bytes)
        .map_err(|_| "プロフィールカードはUTF-8のTOMLである必要があります。".to_owned())?;
    persona_profile_from_card_toml(&source)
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
