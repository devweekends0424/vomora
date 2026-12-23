//! Opt-in presentation and single-show exchange. No settings dump.
use super::*;
const LIMIT: usize = 16 * 1024;
const VERSION: u8 = 1;
const SHOW_VERSION: u8 = 2;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum DisplayLanguage { Japanese, English }

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DisplayExchange {
    version: u8,
    ui_language: DisplayLanguage,
    studio_background: StudioBackground,
    studio_fill_preset: StudioFillPreset,
}

impl DisplayExchange {
    fn capture(settings: &AppSettings) -> Self {
        Self { version: VERSION, ui_language: if settings.ui_language == UiLanguage::English {
            DisplayLanguage::English
        } else { DisplayLanguage::Japanese }, studio_background: settings.studio_background,
            studio_fill_preset: settings.studio_fill_preset }
    }
    fn add_to_document(self, target: &mut serde_json::Map<String, serde_json::Value>) -> Result<(), String> {
        if self.version != VERSION { return Err("Unsupported presentation file version.".into()); }
        for (name, value) in [
            ("ui_language", serde_json::to_value(self.ui_language)),
            ("studio_background", serde_json::to_value(self.studio_background)),
            ("studio_fill_preset", serde_json::to_value(self.studio_fill_preset)),
        ] { target.insert(name.into(), value.map_err(|_| "Invalid presentation preference.")?); }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum AssetKind { Vrm, Bgm }

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ShowExchange {
    version: u8,
    /// Always explicitly chosen for the shared file, never copied from local metadata.
    title: String,
    studio_background: StudioBackground,
    motion_amplitude_percent: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    asset_kinds: Option<Vec<AssetKind>>,
}

impl ShowExchange {
    fn capture(preset: &ShowPreset, title: String) -> Result<Self, String> {
        let mut kinds = vec![AssetKind::Vrm];
        if preset.bgm_path.is_some() || preset.metadata.imported_bgm_requested { kinds.push(AssetKind::Bgm); }
        let item = Self { version: SHOW_VERSION, title, studio_background: preset.studio_background,
            motion_amplitude_percent: preset.motion_amplitude_percent, asset_kinds: Some(kinds) };
        item.validate()?;
        Ok(item)
    }
    fn validate(&self) -> Result<(), String> {
        match (self.version, self.asset_kinds.as_deref()) {
            (VERSION, None) | (SHOW_VERSION, Some([AssetKind::Vrm] | [AssetKind::Vrm, AssetKind::Bgm])) => {}
            _ => return Err("Unsupported shared show version or asset-kind list.".into()),
        }
        if self.title.trim().is_empty() || self.title.chars().count() > MAX_SHOW_PRESET_NAME_CHARS
            || self.title.chars().any(char::is_control) || self.motion_amplitude_percent > 100
        { return Err("Shared show has an invalid title or motion setting.".into()); }
        Ok(())
    }
}

/// Add one inert, unbound candidate. Never invokes the live preset apply path.
fn append_show_candidate(settings: &mut AppSettings, item: ShowExchange, id: String) -> Result<(), String> {
    item.validate()?;
    if settings.show_presets.len() >= MAX_SHOW_PRESETS { return Err("Show preset slots are full.".into()); }
    if id.is_empty() || settings.show_presets.iter().any(|p| p.id == id) { return Err("New show identity is not unique.".into()); }
    if settings.show_presets.iter().any(|p| p.name.trim() == item.title.trim()) {
        return Err("A show with that title already exists; no preset overwritten.".into());
    }
    settings.show_presets.push(ShowPreset {
        id, name: item.title.trim().to_owned(), studio_background: item.studio_background,
        metadata: settings_schema::ShowPresetMetadata { origin: settings_schema::ShowPresetOrigin::Imported,
            imported_bgm_requested: item.asset_kinds.as_deref().is_some_and(|kinds| kinds.contains(&AssetKind::Bgm)),
            ..Default::default() },
        motion_amplitude_percent: item.motion_amplitude_percent, vrm_path: PathBuf::new(),
        persona_profile_id: String::new(), hotkey_slot: None, ..Default::default()
    });
    Ok(())
}

fn selected_exports(settings: &AppSettings, chosen: &[(&str, &str)]) -> Result<Vec<ShowExchange>, String> {
    if chosen.is_empty() || chosen.len() > MAX_SHOW_PRESETS {
        return Err("Select 1 to 32 shows to export.".into());
    }
    let mut selection = std::collections::BTreeMap::new();
    for &(id, title) in chosen {
        let (index, _) = unique_show_preset(settings, id).ok_or("Selected show identity not found or ambiguous.")?;
        if selection.insert(index, title).is_some() { return Err("A show was selected more than once.".into()); }
    }
    let mut titles = std::collections::BTreeSet::new();
    selection.into_iter().map(|(index, title)| {
        if !titles.insert(title.trim()) { return Err("Shared titles must be distinct.".into()); }
        ShowExchange::capture(&settings.show_presets[index], title.to_owned())
    }).collect()
}

fn inspect_show_shape(value: &serde_json::Value) -> Result<ShowExchange, String> {
    let fields = value.as_object().ok_or("Shared show must be a JSON object.")?;
    let required = ["version", "title", "studio_background", "motion_amplitude_percent"];
    let needs_kinds = fields.get("version").and_then(serde_json::Value::as_u64) == Some(u64::from(SHOW_VERSION));
    let missing = required.into_iter().chain(needs_kinds.then_some("asset_kinds"))
        .filter(|key| fields.get(*key).is_none_or(serde_json::Value::is_null)).collect::<Vec<_>>();
    let unknown = fields.keys().filter(|key| !required.contains(&key.as_str()) && *key != "asset_kinds").count();
    if unknown != 0 || !missing.is_empty() {
        let missing = if missing.is_empty() { "none".into() } else { missing.join(", ") };
        return Err(format!("Unknown fields: {unknown}; missing required fields: {missing}. File not modified."));
    }
    let item: ShowExchange = serde_json::from_value(value.clone())
        .map_err(|_| "Shared show has unsupported field values. File not modified.")?;
    item.validate()?;
    Ok(item)
}

fn imported_candidate<'a>(settings: &'a AppSettings, id: &str) -> Result<(usize, &'a ShowPreset), String> {
    let (index, candidate) = unique_show_preset(settings, id).ok_or("Show identity not found or ambiguous.")?;
    if candidate.metadata.origin != settings_schema::ShowPresetOrigin::Imported {
        return Err("Only a shared-import show can be reviewed or relinked here.".into());
    }
    Ok((index, candidate))
}

fn check_local_asset(path: &Path, kind: AssetKind) -> Result<(), String> {
    if !path.is_absolute() || path.to_str().is_none() {
        return Err("Choose an absolute, usable local file path.".into());
    }
    if kind == AssetKind::Vrm && !path.extension().and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("vrm")) {
        return Err("Choose a local .vrm file.".into());
    }
    settings_storage::check_settings_path(path)?;
    let meta = std::fs::symlink_metadata(path).map_err(|_| "Selected asset was not found.")?;
    if !meta.is_file() || meta.len() == 0 {
        return Err("Selected asset is not a nonempty regular file.".into());
    }
    if kind == AssetKind::Bgm { supported_bgm_file(path)?; }
    Ok(())
}

fn missing_assets(candidate: &ShowPreset) -> Vec<AssetKind> {
    let mut missing = Vec::new();
    if check_local_asset(&candidate.vrm_path, AssetKind::Vrm).is_err() { missing.push(AssetKind::Vrm); }
    if candidate.metadata.imported_bgm_requested && candidate.bgm_path.as_deref()
        .is_none_or(|path| check_local_asset(path, AssetKind::Bgm).is_err()) {
        missing.push(AssetKind::Bgm);
    }
    missing
}

fn update_asset_document(doc: &mut serde_json::Map<String, serde_json::Value>, id: &str, path: &Path,
    kind: AssetKind) -> Result<Vec<AssetKind>, String> {
    let settings = settings_from_document(doc.clone()).map_err(|_| "Invalid target settings.")?;
    let (index, candidate) = imported_candidate(&settings, id)?;
    if kind == AssetKind::Bgm && !candidate.metadata.imported_bgm_requested {
        return Err("This shared show does not request a BGM asset.".into());
    }
    check_local_asset(path, kind)?;
    let row = doc.get_mut("show_presets").and_then(serde_json::Value::as_array_mut)
        .and_then(|rows| rows.get_mut(index)).and_then(serde_json::Value::as_object_mut)
        .ok_or("Selected show record is unavailable.")?;
    let key = match kind { AssetKind::Vrm => "vrm_path", AssetKind::Bgm => "bgm_path" };
    row.insert(key.into(), serde_json::to_value(path).map_err(|_| "Cannot store selected path.")?);
    let updated = settings_from_document(doc.clone()).map_err(|_| "Invalid updated show.")?;
    Ok(missing_assets(imported_candidate(&updated, id)?.1))
}

fn missing_message(missing: &[AssetKind]) -> String {
    let kinds = missing.iter().map(|kind| match kind { AssetKind::Vrm => "VRM", AssetKind::Bgm => "BGM" })
        .collect::<Vec<_>>().join(", ");
    if missing.is_empty() { "No required file references missing. Assets were not loaded.".into() }
    else { format!("Missing or unavailable ({}): {kinds}.", missing.len()) }
}

fn preview_show(item: &ShowExchange, language: UiLanguage, transparent_output: bool) -> Result<String, String> {
    item.validate()?;
    let t = |ja, en| language.text(ja, en);
    let support = if item.studio_background.is_transparent() && !transparent_output {
        t("透過出力は指定した環境では非対応", "Transparent output is unavailable on the declared target")
    } else {
        t("指定した環境で表示設定に対応", "Stage settings are supported on the declared target")
    };
    Ok(format!("{}: {}。{}", t("事前確認", "Preview"), support,
        t("VRMは同梱されません。ローカルで選んでください。", "A local VRM must be selected; none is included.")))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BatchResult { Added, Invalid, Duplicate, Capacity }

fn duplicate_title(settings: &AppSettings, title: &str) -> bool {
    settings.show_presets.iter().any(|p| p.name.trim() == title.trim())
}

fn plan_batch(settings: &mut AppSettings, rows: Vec<serde_json::Value>,
    mut next_id: impl FnMut() -> String) -> Result<Vec<BatchResult>, String> {
    if rows.is_empty() || rows.len() > MAX_SHOW_PRESETS {
        return Err("A batch must contain 1 to 32 shows.".into());
    }
    let mut results = Vec::with_capacity(rows.len());
    for row in rows {
        let Ok(item) = serde_json::from_value::<ShowExchange>(row) else {
            results.push(BatchResult::Invalid);
            continue;
        };
        let result = if item.validate().is_err() {
            BatchResult::Invalid
        } else if duplicate_title(settings, &item.title) {
            BatchResult::Duplicate
        } else if settings.show_presets.len() >= MAX_SHOW_PRESETS {
            BatchResult::Capacity
        } else {
            append_show_candidate(settings, item, next_id())?;
            BatchResult::Added
        };
        results.push(result);
    }
    Ok(results)
}

fn append_document_shows(doc: &mut serde_json::Map<String, serde_json::Value>, new: &[ShowPreset]) -> Result<(), String> {
    if new.is_empty() { return Ok(()); }
    let values = new.iter().map(serde_json::to_value).collect::<Result<Vec<_>, _>>()
        .map_err(|_| "Could not encode show candidates.")?;
    let rows = doc.entry("show_presets").or_insert_with(|| serde_json::json!([]))
        .as_array_mut().ok_or("Invalid target show list.")?;
    rows.extend(values);
    Ok(())
}

fn resolve_title(settings: &AppSettings, item: &mut ShowExchange,
    rename: Option<&str>, skip: bool) -> Result<bool, String> {
    item.validate()?;
    if let Some(title) = rename { item.title = title.to_owned(); }
    item.validate()?;
    if duplicate_title(settings, &item.title) {
        if skip { return Ok(false); }
        return Err("A show with that title already exists; choose a new title or skip. No preset overwritten.".into());
    }
    Ok(true)
}

fn batch_report(results: &[BatchResult]) -> String {
    let mut counts = [0; 4];
    let mut lines = Vec::with_capacity(results.len() + 1);
    for (index, result) in results.iter().enumerate() {
        let (slot, label) = match result {
            BatchResult::Added => (0, "added"),
            BatchResult::Invalid => (1, "invalid"),
            BatchResult::Duplicate => (2, "duplicate skipped"),
            BatchResult::Capacity => (3, "capacity reached"),
        };
        counts[slot] += 1;
        lines.push(format!("#{}: {label}", index + 1));
    }
    lines.push(format!("Total {}: added {}, invalid {}, duplicates {}, capacity {}. No show activated.",
        results.len(), counts[0], counts[1], counts[2], counts[3]));
    lines.join("\n")
}

fn read_exchange<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    use std::io::Read;
    settings_storage::check_settings_path(path)?;
    let meta = std::fs::symlink_metadata(path).map_err(|_| "Exchange file unavailable.")?;
    if !meta.is_file() || meta.len() > LIMIT as u64 { return Err("Exchange requires a regular JSON file up to 16 KiB.".into()); }
    let mut data = Vec::new();
    std::fs::File::open(path).map_err(|_| "Exchange file unavailable.")?.take(LIMIT as u64 + 1)
        .read_to_end(&mut data).map_err(|_| "Exchange file could not be read.")?;
    if data.len() > LIMIT { return Err("Exchange file exceeds 16 KiB.".into()); }
    serde_json::from_slice(&data).map_err(|_| "Invalid or unrecognized exchange document.".into())
}

#[derive(Debug, PartialEq, Eq)]
struct ExchangeSaved(PathBuf);

impl ExchangeSaved {
    fn message(&self) -> String {
        format!("Saved to: {}", self.0.display())
    }
}

/// Canceled selection never writes and has no destination to open.
fn save_exchange(choice: Option<&Path>, item: &impl Serialize) -> Result<Option<ExchangeSaved>, String> {
    choice.map(|path| write_exchange(path, item)).transpose()
}

fn write_exchange(path: &Path, item: &impl Serialize) -> Result<ExchangeSaved, String> {
    settings_storage::check_settings_path(path)?;
    let json = serde_json::to_string_pretty(item).map_err(|_| "Could not encode exchange.")?;
    if json.len() > LIMIT { return Err("Exchange document exceeds 16 KiB.".into()); }
    // Shared non-overwriting new-file primitive, with failure cleanup.
    let destination = if path.is_absolute() { path.to_owned() }
        else { std::env::current_dir().map_err(|_| "Current directory unavailable.")?.join(path) };
    persona_card::write_persona_card_file(&destination, &json)
        .map_err(|_| "Could not write a new exchange file (existing files are not overwritten).")?;
    Ok(ExchangeSaved(destination))
}

fn source_settings(path: &Path) -> Result<AppSettings, String> {
    decode_settings(&settings_storage::bounded_settings_file(path)?)
        .map_err(|_| "Settings source is not supported or readable.".into())
}

fn commit_exchange(target: &Path, update: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> Result<(), String>) -> Result<(), String> {
    let original = settings_storage::bounded_settings_file(target)?;
    let mut document = settings_document(&original).map_err(|_| "Target settings cannot be read.")?;
    settings_from_document(document.clone()).map_err(|_| "Target settings cannot be read.")?;
    let before = document.clone();
    update(&mut document)?;
    if document == before { return Ok(()); }
    let bytes = serde_json::to_vec_pretty(&document).map_err(|_| "Could not write target settings.")?;
    settings_storage::write_settings_atomically_if(target, &bytes, &||
        settings_storage::bounded_settings_file(target).is_ok_and(|current| current == original))
}

fn confirmed_cli_target(path: &Path) -> Result<PathBuf, String> {
    let configured = config_path().ok_or_else(|| "Settings directory unavailable.".to_owned())?;
    settings_storage::confirmed_settings_target(&configured, Some(path))?;
    Ok(configured)
}

pub(super) fn cli(args: &[std::ffi::OsString]) -> Option<Result<String, String>> {
    let mode = args.first()?.to_str()?;
    if !matches!(mode, "--export-presentation-settings" | "--import-presentation-settings"
        | "--export-single-show" | "--import-show-as-candidate" | "--bind-shared-show-vrm"
        | "--preview-shared-show" | "--import-shared-show-batch" | "--export-selected-shows"
        | "--bind-shared-show-bgm" | "--check-shared-show-assets" | "--portable-show-limits") { return None; }
    Some((|| match mode {
        "--portable-show-limits" if args.len() == 1 => Ok(format!(
            "Before import: regular JSON file up to {} KiB; a batch may contain 1 to {} rows, subject to remaining preset slots. No file opened.",
            LIMIT / 1024, MAX_SHOW_PRESETS
        )),
        "--export-presentation-settings" if args.len() == 3 => {
            let source = source_settings(Path::new(&args[1]))?;
            let saved = save_exchange(Some(Path::new(&args[2])), &DisplayExchange::capture(&source))?
                .ok_or("Save was cancelled.")?;
            Ok(format!("Anonymous presentation settings exported. {}", saved.message()))
        }
        "--import-presentation-settings" if args.len() == 4 && args[2] == "--confirm-target" => {
            let target = confirmed_cli_target(Path::new(&args[3]))?;
            let item: DisplayExchange = read_exchange(Path::new(&args[1]))?;
            commit_exchange(&target, |doc| item.add_to_document(doc))?;
            Ok("Presentation settings saved for the next normal launch. Other settings were retained.".into())
        }
        "--export-single-show" if args.len() == 6 && args[4] == "--share-title" => {
            let source = source_settings(Path::new(&args[1]))?;
            let (_, preset) = unique_show_preset(&source, args[2].to_str().ok_or("Show identity must be UTF-8.")?).ok_or("Show identity not found or ambiguous.")?;
            let item = ShowExchange::capture(preset, args[5].to_str().ok_or("Shared title must be UTF-8.")?.to_owned())?;
            let saved = save_exchange(Some(Path::new(&args[3])), &item)?.ok_or("Save was cancelled.")?;
            Ok(format!("One reviewed portable show exported. {}", saved.message()))
        }
        "--export-selected-shows" if args.len() >= 6 && args[3] == "--select" && (args.len() - 4) % 2 == 0 => {
            let source = source_settings(Path::new(&args[1]))?;
            let chosen = args[4..].chunks_exact(2).map(|pair| {
                Ok::<_, String>((pair[0].to_str().ok_or("Show identity must be UTF-8.")?,
                    pair[1].to_str().ok_or("Shared title must be UTF-8.")?))
            }).collect::<Result<Vec<_>, _>>()?;
            let batch = selected_exports(&source, &chosen)?;
            let saved = save_exchange(Some(Path::new(&args[2])), &batch)?.ok_or("Save was cancelled.")?;
            Ok(format!("{} selected shows exported in saved order. No asset files or paths included. {}", batch.len(), saved.message()))
        }
        "--preview-shared-show" if args.len() == 5 && args[2] == "--transparent-output" => {
            let transparent_output = match args[3].to_str() {
                Some("supported") => true,
                Some("unavailable") => false,
                _ => return Err("Declare target transparent output as supported or unavailable.".into()),
            };
            let language = match args[4].to_str() {
                Some("ja") => UiLanguage::Japanese,
                Some("en") => UiLanguage::English,
                _ => return Err("Choose ja or en for the preview.".into()),
            };
            let path = Path::new(&args[1]);
            let item = match read_exchange::<ShowExchange>(path) {
                Ok(item) => item,
                Err(reason) => {
                    // Diagnostics only; never accept a loosely parsed document (including duplicate keys).
                    return Err(read_exchange::<serde_json::Value>(path).ok()
                        .and_then(|value| inspect_show_shape(&value).err()).unwrap_or(reason));
                }
            };
            preview_show(&item, language, transparent_output)
        }
        "--bind-shared-show-vrm" | "--bind-shared-show-bgm" if args.len() == 5 && args[3] == "--confirm-target" => {
            let target = confirmed_cli_target(Path::new(&args[4]))?;
            let id = args[1].to_str().ok_or("Show identity must be UTF-8.")?;
            let path = Path::new(&args[2]);
            let kind = if mode == "--bind-shared-show-vrm" { AssetKind::Vrm } else { AssetKind::Bgm };
            let mut missing = Vec::new();
            commit_exchange(&target, |doc| {
                missing = update_asset_document(doc, id, path, kind)?;
                Ok(())
            })?;
            Ok(format!("Local reference saved for selected candidate. {}", missing_message(&missing)))
        }
        "--check-shared-show-assets" if args.len() == 3 => {
            let source = source_settings(Path::new(&args[1]))?;
            let id = args[2].to_str().ok_or("Show identity must be UTF-8.")?;
            Ok(missing_message(&missing_assets(imported_candidate(&source, id)?.1)))
        }
        "--import-show-as-candidate" if args.len() >= 4 && args[2] == "--confirm-target" => {
            let (rename, skip) = match args.len() {
                4 => (None, false),
                5 if args[4] == "--skip-duplicate" => (None, true),
                6 if args[4] == "--share-title" => (Some(args[5].to_str().ok_or("Shared title must be UTF-8.")?), false),
                _ => return Err("Choose either a new title or skip-on-duplicate.".into()),
            };
            let target = confirmed_cli_target(Path::new(&args[3]))?;
            let mut item: ShowExchange = read_exchange(Path::new(&args[1]))?;
            let mut added = None;
            commit_exchange(&target, |doc| {
                let mut settings = settings_from_document(doc.clone()).map_err(|_| "Invalid target settings.")?;
                if !resolve_title(&settings, &mut item, rename, skip)? { return Ok(()); }
                let len = settings.show_presets.len();
                let id = new_show_preset_id();
                append_show_candidate(&mut settings, item, id.clone())?;
                append_document_shows(doc, &settings.show_presets[len..])?;
                added = Some(id);
                Ok(())
            })?;
            Ok(match added {
                Some(id) => format!("Unbound show candidate added: {id}. Nothing started."),
                None => "Duplicate skipped. No presets changed.".into(),
            })
        }
        "--import-shared-show-batch" if args.len() == 4 && args[2] == "--confirm-target" => {
            let target = confirmed_cli_target(Path::new(&args[3]))?;
            let rows = read_exchange(Path::new(&args[1]))?;
            let mut results = Vec::new();
            commit_exchange(&target, |doc| {
                let mut settings = settings_from_document(doc.clone()).map_err(|_| "Invalid target settings.")?;
                let len = settings.show_presets.len();
                results = plan_batch(&mut settings, rows, new_show_preset_id)?;
                append_document_shows(doc, &settings.show_presets[len..])
            })?;
            Ok(batch_report(&results))
        }
        _ => Err("Invalid portable settings arguments. See the bundled HELP.md.".into()),
    })())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn v0975_anonymous_export_round_trips_display_only_into_another_profile() {
        let source = AppSettings { ui_language: UiLanguage::English, studio_background: StudioBackground::BlueStudio,
            studio_fill_preset: StudioFillPreset::Soft, model: "private-model".into(),
            system_prompt: "private-prompt".into(), tts_output_device_id: Some("private-speaker".into()),
            last_vrm_path: Some("/private/example.vrm".into()), ..Default::default() };
        let encoded = serde_json::to_string(&DisplayExchange::capture(&source)).unwrap();
        assert!(!encoded.contains("private"));
        let mut doc = serde_json::json!({"model":"other-fixture","system_prompt":"local-only",
            "microphone_device_id":"local-input","unknown_setting":42}).as_object().unwrap().clone();
        let previous = doc.clone();
        let import: DisplayExchange = serde_json::from_str(&encoded).unwrap();
        import.add_to_document(&mut doc).unwrap();
        for (key, value) in previous { assert_eq!(doc[&key], value); }
        let target = settings_from_document(doc).unwrap();
        assert_eq!(target.ui_language, UiLanguage::English);
        assert_eq!(target.studio_background, StudioBackground::BlueStudio);
        assert_eq!(target.studio_fill_preset, StudioFillPreset::Soft);
        assert_eq!(target.model, "other-fixture");
    }

    #[test]
    fn v0978_v0979_single_shared_show_contains_only_allowlisted_data_and_never_activates() {
        let source = ShowPreset { id: "private-id".into(), name: "private-name".into(),
            vrm_path: "/private/source.vrm".into(), bgm_path: Some("/private/song.wav".into()),
            persona_profile_id: "private-actor".into(), hotkey_slot: Some(ShowPresetHotkey::Digit1),
            tts: Some(ShowPresetTts::default()), studio_background: StudioBackground::BlueStudio,
            motion_amplitude_percent: 65, ..Default::default() };
        let card = ShowExchange::capture(&source, "共有セット".into()).unwrap();
        let serialized = serde_json::to_string(&card).unwrap();
        assert!(!serialized.contains("private"));
        let mut settings = AppSettings { startup_show_preset_id: Some("existing".into()),
            show_presets: vec![ShowPreset { id: "existing".into(), name: "Existing".into(), ..Default::default() }],
            ..Default::default() };
        let before = settings.show_presets[0].clone();
        let chrome = ChatState { last_applied_show_id: Some("existing".into()), ..Default::default() };
        let work = PendingShowPresetApply::default();
        append_show_candidate(&mut settings, serde_json::from_str(&serialized).unwrap(), "new".into()).unwrap();
        assert_eq!(settings.show_presets.len(), 2);
        assert_eq!(settings.show_presets[0], before);
        let added = &settings.show_presets[1];
        assert!(added.vrm_path.as_os_str().is_empty() && added.bgm_path.is_none() && added.tts.is_none() && added.hotkey_slot.is_none());
        assert_eq!(added.motion_amplitude_percent, 65);
        assert_eq!(chrome.last_applied_show_id.as_deref(), Some("existing"));
        assert_eq!(settings.startup_show_preset_id.as_deref(), Some("existing"));
        assert!(work.preset.is_none());
        assert!(append_show_candidate(&mut settings, card, "other".into()).is_err());
        let injected = serialized.replacen('{', r#"{"endpoint":"https://example.invalid","#, 1);
        assert!(serde_json::from_str::<ShowExchange>(&injected).is_err());
    }
}

#[cfg(test)]
mod import_acceptance {
    use super::*;

    fn sample(title: &str) -> ShowExchange {
        ShowExchange { title: title.into(), version: VERSION, studio_background: StudioBackground::Transparent,
            motion_amplitude_percent: 42, asset_kinds: None }
    }

    #[test]
    fn v0980_relink_updates_only_reviewed_local_reference() {
        let tmp = stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
        let base = tmp.audio().parent().unwrap().canonicalize().unwrap();
        let target = base.join("settings.json");
        let absent = base.join("unknown.vrm");
        let asset = base.join("selected.VRM");
        std::fs::write(&asset, b"fixture path only; not a loaded model").unwrap();
        let initial = serde_json::json!({
            "startup_show_preset_id":"old", "future_field": 17, "show_presets":[
            {"id":"old","name":"Old","vrm_path":"/existing.vrm","future_nested":true},
            {"id":"candidate","name":"Shared","metadata":{"origin":"imported"},"vrm_path":""}
        ]});
        let bytes = serde_json::to_vec(&initial).unwrap();
        std::fs::write(&target, &bytes).unwrap();
        for (id, path) in [("candidate", &absent), ("old", &asset), ("unknown", &asset)] {
            assert!(commit_exchange(&target, |doc| update_asset_document(doc, id, path, AssetKind::Vrm).map(|_| ())).is_err());
            assert_eq!(std::fs::read(&target).unwrap(), bytes);
        }
        commit_exchange(&target, |doc| update_asset_document(doc, "candidate", &asset, AssetKind::Vrm).map(|_| ())).unwrap();
        let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
        std::fs::remove_file(&target).unwrap();
        std::fs::remove_file(&asset).unwrap();
        let mut expected = initial;
        expected["show_presets"][1]["vrm_path"] = serde_json::to_value(&asset).unwrap();
        assert_eq!(stored, expected);
    }

    #[test]
    fn v0981_preserves_shared_name_and_values_from_english_to_japanese() {
        let from = AppSettings { ui_language: UiLanguage::English, ..Default::default() };
        let preset = ShowPreset { name: "Private English display".into(),
            studio_background: StudioBackground::BlueStudio, motion_amplitude_percent: 42, ..Default::default() };
        let published = serde_json::to_vec(&ShowExchange::capture(&preset, "ユキ・Studio".into()).unwrap()).unwrap();
        assert!(!String::from_utf8_lossy(&published).contains(&preset.name));
        for lang in [from.ui_language, UiLanguage::Japanese] {
            let mut target = AppSettings { ui_language: lang, ..Default::default() };
            append_show_candidate(&mut target, serde_json::from_slice(&published).unwrap(), "id".into()).unwrap();
            let merged = &target.show_presets[0];
            assert_eq!(target.ui_language, lang);
            assert_eq!(merged.name, "ユキ・Studio");
            assert_eq!(merged.studio_background, preset.studio_background);
            assert_eq!(merged.motion_amplitude_percent, preset.motion_amplitude_percent);
        }
    }

    #[test]
    fn v0982_cross_target_capability_preview_is_read_only() {
        let tmp = stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
        let base = tmp.audio().parent().unwrap().canonicalize().unwrap();
        let target = base.join("settings.json");
        let card = base.join("shared.json");
        let original = br#"{"ui_language":"japanese","startup_show_preset_id":"old","future":12}"#;
        std::fs::write(&target, original).unwrap();
        write_exchange(&card, &sample("Shared")).unwrap();
        let args = |flag: &str, lang: &str| [
            "--preview-shared-show".into(), card.clone().into_os_string(),
            "--transparent-output".into(), flag.into(), lang.into()
        ];
        let transparent_fixture = cli(&args("supported", "en")).unwrap().unwrap();
        let opaque_fixture = cli(&args("unavailable", "ja")).unwrap().unwrap();
        assert!(transparent_fixture.contains("supported") && transparent_fixture.contains("local VRM"));
        assert!(opaque_fixture.contains("非対応") && opaque_fixture.contains("VRM"));
        assert_eq!(std::fs::read(&target).unwrap(), original);
        std::fs::remove_file(&target).unwrap();
        std::fs::remove_file(&card).unwrap();
    }

    #[test]
    fn v0983_duplicate_resolution_never_overwrites_existing_or_changes_startup() {
        let existing = ShowPreset { id:"old".into(), name:"Shared".into(), ..Default::default() };
        let mut target = AppSettings { show_presets: vec![existing.clone()], startup_show_preset_id: Some("old".into()), ..Default::default() };
        assert!(resolve_title(&target, &mut sample("Shared"), None, false).is_err());
        assert!(!resolve_title(&target, &mut sample("Shared"), None, true).unwrap());
        let mut duplicate = sample("Shared");
        assert!(resolve_title(&target, &mut duplicate, Some(" Shared "), false).is_err());
        assert!(resolve_title(&target, &mut duplicate, Some("New name"), false).unwrap());
        append_show_candidate(&mut target, duplicate, "new".into()).unwrap();
        assert_eq!(target.show_presets[0], existing);
        assert_eq!(target.show_presets[1].name, "New name");
        assert_eq!(target.startup_show_preset_id.as_deref(), Some("old"));
    }

    #[test]
    fn v0984_batch_counts_two_added_one_invalid_and_one_capacity() {
        let existing: Vec<_> = (0..MAX_SHOW_PRESETS-2).map(|i| ShowPreset {
            id: format!("existing{i}"), name: format!("Existing {i}"), ..Default::default()
        }).collect();
        let mut target = AppSettings { show_presets: existing.clone(), startup_show_preset_id: Some("existing0".into()), ..Default::default() };
        let val = |name| serde_json::to_value(sample(name)).unwrap();
        let mut ids = ["one", "two"].into_iter();
        let result = plan_batch(&mut target, vec![val("First"), serde_json::json!({"path":"/unknown"}), val("Second"), val("Full")],
            || ids.next().unwrap().into()).unwrap();
        assert_eq!(result, [BatchResult::Added, BatchResult::Invalid, BatchResult::Added, BatchResult::Capacity]);
        assert_eq!(batch_report(&result).lines().count(), 5);
        assert!(batch_report(&result).contains("Total 4: added 2, invalid 1, duplicates 0, capacity 1."));
        assert_eq!(&target.show_presets[..existing.len()], existing.as_slice());
        assert_eq!(target.startup_show_preset_id.as_deref(), Some("existing0"));
    }

    #[test]
    fn v0985_v0986_exports_only_selected_in_saved_order_with_kinds_not_assets() {
        let settings = AppSettings { show_presets: ["A","B","C"].into_iter().enumerate().map(|(i,id)| ShowPreset {
            id:id.into(), name:format!("private-{id}"), vrm_path:format!("/private/{id}.vrm").into(),
            bgm_path:(id=="C").then(|| "/private/music.wav".into()), motion_amplitude_percent: 25 * i as u32,
            ..Default::default()
        }).collect(), ..Default::default() };
        let batch = selected_exports(&settings, &[("C","Shared C"),("A","Shared A")]).unwrap();
        let json = serde_json::to_value(&batch).unwrap();
        assert_eq!(json, serde_json::json!([
            {"version":2,"title":"Shared A","motion_amplitude_percent":0,"studio_background":"midnight","asset_kinds":["vrm"]},
            {"version":2,"title":"Shared C","motion_amplitude_percent":50,"studio_background":"midnight","asset_kinds":["vrm","bgm"]}
        ]));
        assert!(selected_exports(&settings, &[("A","One"),("A","Two")]).is_err());
        assert!(selected_exports(&settings, &[("missing","One")]).is_err());
        assert_eq!(settings.show_presets.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["A","B","C"]);
    }

    #[test]
    fn v0987_unknown_share_fields_report_missing_allowlisted_key_without_touching_file() {
        let tmp = stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
        let path = tmp.audio().parent().unwrap().canonicalize().unwrap().join("invalid-share.json");
        let before = br#"{"version":2,"private_field":"private-value","motion_amplitude_percent":24,"studio_background":"midnight","asset_kinds":["vrm"]}"#;
        std::fs::write(&path, before).unwrap();
        let reason = cli(&["--preview-shared-show".into(),path.clone().into_os_string(),
            "--transparent-output".into(),"supported".into(),"en".into()]).unwrap().unwrap_err();
        assert!(reason.contains("Unknown fields: 1") && reason.contains("missing required fields: title"));
        assert!(!reason.contains("private"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn v0988_two_missing_assets_one_fixed_and_v1_has_no_bgm_requirement() {
        let tmp = stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
        let path = tmp.audio().parent().unwrap().canonicalize().unwrap().join("selected.vrm");
        std::fs::write(&path, b"fixture reference; not loaded").unwrap();
        let preset = ShowPreset { bgm_path:Some("/not/in/envelope.wav".into()), ..Default::default() };
        let mut settings = AppSettings::default();
        append_show_candidate(&mut settings, ShowExchange::capture(&preset,"Two assets".into()).unwrap(), "new".into()).unwrap();
        append_show_candidate(&mut settings, sample("Legacy"), "legacy".into()).unwrap();
        assert_eq!(missing_assets(&settings.show_presets[0]), [AssetKind::Vrm,AssetKind::Bgm]);
        assert_eq!(missing_assets(&settings.show_presets[1]), [AssetKind::Vrm]);
        let mut doc = serde_json::to_value(settings).unwrap().as_object().unwrap().clone();
        let pending = update_asset_document(&mut doc, "new", &path, AssetKind::Vrm).unwrap();
        assert_eq!(pending, [AssetKind::Bgm]);
        assert_eq!(missing_message(&pending), "Missing or unavailable (1): BGM.");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn v0989_highlight_latest_imported_in_many_rows_without_changing_active_show() {
        let mut settings = AppSettings { startup_show_preset_id:Some("active".into()),
            show_presets:(0..MAX_SHOW_PRESETS-2).map(|i| ShowPreset {
                id: if i == 0 { "active".into() } else { format!("local{i}") },
                name: format!("Local {i}"), ..Default::default()
            }).collect(), ..Default::default() };
        append_show_candidate(&mut settings,sample("Older import"),"older".into()).unwrap();
        append_show_candidate(&mut settings,sample("Latest import"),"new".into()).unwrap();
        let active = ChatState { last_applied_show_id:Some("active".into()), ..Default::default() };
        assert_eq!(latest_imported_show(&settings).unwrap().id, "new");
        assert_eq!(settings.show_presets.len(), MAX_SHOW_PRESETS);
        assert_eq!(settings.startup_show_preset_id.as_deref(), Some("active"));
        assert_eq!(active.last_applied_show_id.as_deref(), Some("active"));
    }

    #[test]
    fn v0990_oversize_preflight_is_bounded_and_next_valid_import_remains_available() {
        let tmp = stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
        let dir = tmp.audio().parent().unwrap().canonicalize().unwrap();
        let over = dir.join("large.json");
        let valid = dir.join("acceptable.json");
        let limit_notice = cli(&["--portable-show-limits".into()]).unwrap().unwrap();
        assert!(limit_notice.contains("16 KiB") && limit_notice.contains("32 rows"));
        let too_large = vec![b' '; LIMIT + 1];
        std::fs::write(&over, &too_large).unwrap();
        let args = |path: &Path| ["--preview-shared-show".into(), path.as_os_str().into(),
            "--transparent-output".into(), "supported".into(), "en".into()];
        assert!(cli(&args(&over)).unwrap().unwrap_err().contains("16 KiB"));
        assert_eq!(std::fs::read(&over).unwrap(), too_large);
        write_exchange(&valid, &sample("Next")).unwrap();
        assert!(cli(&args(&valid)).unwrap().unwrap().contains("supported"));
        let mut target = AppSettings::default();
        assert!(plan_batch(&mut target, vec![serde_json::json!({}); MAX_SHOW_PRESETS + 1],
            || panic!("must not allocate a slot")).is_err());
        assert!(target.show_presets.is_empty());
        for file in [over, valid] { std::fs::remove_file(file).unwrap(); }
    }

    #[test]
    fn v0991_cancel_and_failed_save_do_not_return_a_location_only_success_does() {
        let tmp = stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
        let dir = tmp.audio().parent().unwrap().canonicalize().unwrap();
        let selected = dir.join("exact selected.json");
        let item = sample("For sharing");
        assert_eq!(save_exchange(None, &item).unwrap(), None);
        assert!(!selected.exists());
        let success = save_exchange(Some(&selected), &item).unwrap().unwrap();
        assert_eq!(success.0, selected);
        assert!(success.message().ends_with("exact selected.json"));
        let stored = std::fs::read(&selected).unwrap();
        assert!(save_exchange(Some(&selected), &sample("Other")).is_err());
        assert_eq!(std::fs::read(&selected).unwrap(), stored);
        assert_eq!(read_exchange::<ShowExchange>(&selected).unwrap().title, item.title);
        std::fs::remove_file(selected).unwrap();
    }
}
