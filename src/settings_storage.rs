//! Platform configuration location and non-overwriting atomic settings writes.

use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

pub(crate) fn instance_namespace() -> Option<&'static str> {
    option_env!("AIVTUBER_INSTANCE_NAMESPACE").filter(|name| !name.is_empty())
}

// Historical disk namespace; deliberately independent of the visible product name.
const LEGACY_SETTINGS_STORAGE_NAME: &str = "AIVTuber Public Preview";

pub(super) fn settings_dir_name(namespace: Option<&str>) -> String {
    match namespace {
        Some(namespace) => format!("{LEGACY_SETTINGS_STORAGE_NAME} - {namespace}"),
        None => LEGACY_SETTINGS_STORAGE_NAME.to_owned(),
    }
}

pub(crate) fn config_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let root = PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support");
    #[cfg(target_os = "windows")]
    let root = PathBuf::from(std::env::var_os("APPDATA")?);
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config_path_with_namespace(&root, instance_namespace()))
}

pub(super) fn config_path_with_namespace(root: &Path, namespace: Option<&str>) -> PathBuf {
    root.join(settings_dir_name(namespace)).join("settings.json")
}

/// Do not search for a different target or infer confirmation from a backup name.
pub(super) fn confirmed_settings_target<'a>(current: &'a Path, reviewed: Option<&Path>) -> Result<Option<&'a Path>, String> {
    match reviewed {
        None => Ok(None),
        Some(path) if path == current && path.is_absolute() => Ok(Some(current)),
        Some(_) => Err("The reviewed target does not match this instance’s settings path.".into()),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BackupAssessment { Compatible, UnsupportedVersion, InvalidJson, InvalidSettings }

impl BackupAssessment {
    fn code(self) -> &'static str {
        match self {
            Self::Compatible => "compatible",
            Self::UnsupportedVersion => "unsupported_version",
            Self::InvalidJson => "invalid_json",
            Self::InvalidSettings => "invalid_settings",
        }
    }

    fn refusal(self) -> String {
        match self {
            Self::UnsupportedVersion => "Unsupported backup version. Use the app build that last saved it.",
            Self::InvalidJson => "Backup JSON is malformed.",
            _ => "Backup is not a complete settings document for this app.",
        }.into()
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum RecoveryResult { Canceled, AlreadyIdentical, Restored(RecoveryReceipt) }

/// In-memory only, spent by an explicit undo. Never serialized or logged.
#[derive(Eq, PartialEq)]
pub(super) struct RecoveryReceipt {
    pub preserved: PathBuf,
    target: PathBuf,
    previous: Vec<u8>,
    applied: Vec<u8>,
}

impl std::fmt::Debug for RecoveryReceipt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RecoveryReceipt").finish_non_exhaustive()
    }
}

impl RecoveryReceipt {
    pub(super) fn undo(self, reviewed: &Path) -> Result<(), String> {
        confirmed_settings_target(&self.target, Some(reviewed))?;
        if bounded_settings_file(&self.preserved)? != self.previous {
            return Err("Restore undo refused: original backup has changed.".into());
        }
        if bounded_settings_file(&self.target)? != self.applied {
            return Err("Restore undo refused: the target was changed after recovery.".into());
        }
        write_settings_atomically_if(&self.target, &self.previous, &|| {
            bounded_settings_file(&self.target).is_ok_and(|current| current == self.applied)
                && bounded_settings_file(&self.preserved).is_ok_and(|original| original == self.previous)
        })
    }
}

pub(super) fn recover_confirmed(
    current: &Path, reviewed: Option<&Path>, backup: &Path,
    current_readable: impl Fn(&[u8]) -> bool,
    assess: impl Fn(&[u8]) -> BackupAssessment,
) -> Result<RecoveryResult, String> {
    let Some(target) = confirmed_settings_target(current, reviewed)? else { return Ok(RecoveryResult::Canceled) };
    let previous = bounded_settings_file(target)?;
    let replacement = bounded_backup_file(backup)?;
    let assessment = assess(&replacement);
    if assessment != BackupAssessment::Compatible { return Err(assessment.refusal()); }
    if previous == replacement { return Ok(RecoveryResult::AlreadyIdentical); }
    if current_readable(&previous) { return Err("Current settings are readable. Refusing to replace them.".into()); }
    let preserved = restore_reviewed_bytes(target, &previous, &replacement)?;
    Ok(RecoveryResult::Restored(RecoveryReceipt { preserved, target: target.to_path_buf(), previous, applied: replacement }))
}

#[derive(Default)]
pub(super) struct RecoverySelection {
    selected: Option<PathBuf>,
    result: Option<Result<serde_json::Value, String>>,
}

impl RecoverySelection {
    pub(super) fn select(&mut self, path: &Path) {
        self.result = None;
        self.selected = Some(path.to_path_buf());
    }

    pub(super) fn review(&mut self, target: &Path, readable: impl Fn(&[u8]) -> bool,
        assess: impl Fn(&[u8]) -> BackupAssessment) -> Result<serde_json::Value, String> {
        let selected = self.selected.as_deref().ok_or_else(|| "No selected backup.".to_owned())?;
        let result = preview_assessed_settings_recovery(target, selected, readable, assess);
        self.result = Some(result.clone());
        result
    }

    #[cfg(test)]
    fn result_for(&self, path: &Path) -> Option<&Result<serde_json::Value, String>> {
        (self.selected.as_deref() == Some(path)).then_some(self.result.as_ref()).flatten()
    }
}

fn is_backup_candidate(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else { return false; };
    let name = name.to_ascii_lowercase();
    !name.starts_with('.')
        && !name.split('.').any(|part| part == "tmp" || part == "partial")
}

fn bounded_backup_file(path: &Path) -> Result<Vec<u8>, String> {
    if !is_backup_candidate(path) { return Err("Select a completed settings backup, not a temporary settings file.".into()); }
    bounded_settings_file(path)
}

pub(super) fn preview_assessed_settings_recovery(
    target: &Path, backup: &Path, current_readable: impl Fn(&[u8]) -> bool,
    assess: impl Fn(&[u8]) -> BackupAssessment,
) -> Result<serde_json::Value, String> {
    let previous = bounded_settings_file(target)?;
    let replacement = bounded_backup_file(backup)?;
    let assessment = assess(&replacement);
    let readable = current_readable(&previous);
    let same = previous == replacement;
    Ok(serde_json::json!({
        "scope": "read_only_preview",
        "backup_status": assessment.code(),
        "can_restore": assessment == BackupAssessment::Compatible && !readable && !same,
        "already_identical": assessment == BackupAssessment::Compatible && same,
        "current_readable": readable,
        "changed_top_level_fields": if assessment == BackupAssessment::Compatible {
            count_recovery_differences(&previous, &replacement)
        } else { None },
        "changed_categories": if assessment == BackupAssessment::Compatible {
            recovery_category_counts(&previous, &replacement)
        } else { None },
        "maximum_file_bytes": MAX_RECOVERY_SETTINGS,
        "effect": "none_preview_only",
    }))
}

pub(super) fn recovery_success_line(preserved: &Path) -> String {
    format!("Settings restored. Original unreadable bytes saved at: {}",
        preserved.display())
}

fn ensure_direct_settings_nodes(
    path: &Path, is_link: impl Fn(&Path) -> std::io::Result<bool>,
) -> Result<(), String> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    for node in [parent, path] {
        match is_link(node) {
            Ok(false) => {}
            Ok(true) => return Err("Linked settings file or direct parent refused.".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Settings path inspection failed: {}", error.kind())),
        }
    }
    Ok(())
}

pub(crate) fn check_settings_path(path: &Path) -> Result<(), String> {
    ensure_direct_settings_nodes(path, |p| std::fs::symlink_metadata(p).map(|m| m.is_symlink()))
}

pub(crate) fn write_settings_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_settings_atomically_if(path, bytes, &|| true)
}

pub(crate) fn write_settings_atomically_if(
    path: &Path, bytes: &[u8], ready: &dyn Fn() -> bool,
) -> Result<(), String> {
    write_settings_with(path, ready, |file| file.write_all(bytes))
}

fn write_settings_with(
    path: &Path, ready: &dyn Fn() -> bool,
    write: impl Fn(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<(), String> {
    check_settings_path(path)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let file_name = path
        .file_name()
        .ok_or_else(|| "設定ファイル名が不正です。".to_owned())?
        .to_string_lossy();

    for attempt in 0..8 {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let temporary_path = parent.join(format!(
            ".{file_name}.{}.{}.{attempt}.tmp",
            std::process::id(),
            nonce
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = match options.open(&temporary_path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.to_string()),
        };

        let result = (|| {
            write(&mut file)?;
            file.sync_all()?;
            drop(file);
            if !ready() {
                return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "write superseded"));
            }
            std::fs::rename(&temporary_path, path)
        })();
        if let Err(error) = result {
            let _ = std::fs::remove_file(&temporary_path);
            return Err(error.to_string());
        }
        return Ok(());
    }
    Err("一時設定ファイルを安全に作成できませんでした。".to_owned())
}

const MAX_RECOVERY_SETTINGS: usize = 4 * 1024 * 1024;

pub(super) fn bounded_settings_file(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    check_settings_path(path)?;
    let meta = std::fs::symlink_metadata(path).map_err(|error| format!("Cannot inspect settings file: {}", error.kind()))?;
    if !meta.is_file() || meta.len() > MAX_RECOVERY_SETTINGS as u64 {
        return Err(format!("Recovery accepts only regular settings files up to 4 MiB ({MAX_RECOVERY_SETTINGS} bytes)."));
    }
    let file = std::fs::File::open(path).map_err(|error| format!("Cannot open settings file: {}", error.kind()))?;
    let mut bytes = Vec::new();
    file.take(MAX_RECOVERY_SETTINGS as u64 + 1).read_to_end(&mut bytes)
        .map_err(|error| format!("Cannot read settings file: {}", error.kind()))?;
    if bytes.len() > MAX_RECOVERY_SETTINGS { return Err(format!("Settings file exceeds the recovery limit: 4 MiB ({MAX_RECOVERY_SETTINGS} bytes).")); }
    Ok(bytes)
}

pub(super) fn describe_backup_choices(backups: &[PathBuf]) -> serde_json::Value {
    let choices: Vec<_> = backups.iter().enumerate().map(|(index, path)| {
        let metadata = is_backup_candidate(path).then(|| check_settings_path(path).ok()).flatten()
            .and_then(|()| std::fs::symlink_metadata(path).ok()).filter(|info| info.is_file());
        let timestamp = metadata.and_then(|info| info.modified().ok())
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok()).map(|elapsed| elapsed.as_secs());
        // Copy times are filesystem metadata, not verified backup creation time.
        // A folder/basename is never enough to establish the originating build.
        serde_json::json!({"choice": index + 1, "modified_unix_seconds": timestamp, "origin": "unknown"})
    }).collect();
    serde_json::json!({"scope": "read_only_choice_metadata", "choices": choices})
}

fn recovery_category_counts(current: &[u8], replacement: &[u8]) -> Option<std::collections::BTreeMap<&'static str, usize>> {
    let before: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(current).ok()?;
    let after: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(replacement).ok()?;
    let keys: std::collections::BTreeSet<_> = before.keys().chain(after.keys()).collect();
    let mut buckets = std::collections::BTreeMap::new();
    for key in keys {
        if before.get(key) == after.get(key) { continue; }
        let category = match key.as_str() {
            "ui_language" | "multiline_chat_draft" | "start_guide_resume" => "interface",
            "llm_provider" | "llm_endpoint" | "ollama_url" | "mlx_lm_url" | "model" => "connection",
            "tts_backend" | "tts_output_device_id" | "microphone_device_id" | "audio_muted_on_start" => "audio",
            "last_vrm_path" | "show_presets" | "studio_background" => "stage",
            "system_prompt" | "whisper_initial_prompt" | "persona_profiles" => "content_settings",
            _ => "other",
        };
        *buckets.entry(category).or_insert(0) += 1;
    }
    Some(buckets)
}

/// Count differing top-level fields, not values or names. An unparseable
/// current document has an unknown count and is not treated as empty.
fn count_recovery_differences(current: &[u8], replacement: &[u8]) -> Option<usize> {
    let object = |bytes: &[u8]| serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(bytes).ok();
    object(current).zip(object(replacement)).map(|(before, after)| {
        before.iter().filter(|(key, value)| after.get(*key) != Some(*value)).count()
            + after.keys().filter(|key| !before.contains_key(*key)).count()
    })
}

#[cfg(test)]
pub(crate) fn preview_settings_recovery(
    target: &Path, backup: &Path,
    current_readable: impl Fn(&[u8]) -> bool,
    compatible: impl Fn(&[u8]) -> bool,
) -> Result<serde_json::Value, String> {
    let current = bounded_settings_file(target)?;
    let replacement = bounded_backup_file(backup)?;
    if !compatible(&replacement) {
        return Err("Selected backup is not a readable settings document for this version.".into());
    }
    Ok(serde_json::json!({
        "scope": "read_only_preview",
        "changed_top_level_fields": count_recovery_differences(&current, &replacement),
        "current_readable": current_readable(&current),
    }))
}

/// Candidates are provided in newest-first order. Planning never removes
/// anything, and malformed or unreadable generations are not candidates.
pub(crate) fn backup_retention_preview(
    newest_first: &[PathBuf], compatible: impl Fn(&[u8]) -> bool,
) -> serde_json::Value {
    let mut seen = std::collections::HashSet::new();
    let valid: Vec<_> = newest_first.iter().enumerate()
        .filter_map(|(index, path)| {
            let bytes = bounded_backup_file(path).ok()?;
            let identity = std::fs::canonicalize(path).ok()?;
            (compatible(&bytes) && seen.insert(identity)).then_some(index + 1)
        })
        .collect();
    serde_json::json!({
        "scope": "read_only_plan_newest_first",
        "protected_position": valid.first(),
        "older_valid_positions": valid.iter().skip(1).copied().collect::<Vec<_>>(),
        "unverified_count": newest_first.len() - valid.len(),
    })
}

/// Explicit offline recovery. Never uses launch defaults to replace the
/// original. The original bytes are kept as a separate local file.
pub(crate) fn restore_settings_backup(
    target: &Path,
    backup: &Path,
    current_readable: impl Fn(&[u8]) -> bool,
    compatible: impl Fn(&[u8]) -> bool,
) -> Result<PathBuf, String> {
    let current = bounded_settings_file(target)?;
    if current_readable(&current) { return Err("Current settings are readable. Refusing to replace them.".into()); }
    let replacement = bounded_backup_file(backup)?;
    if !compatible(&replacement) { return Err("Selected backup is not a readable settings document for this version.".into()); }
    restore_reviewed_bytes(target, &current, &replacement)
}

fn restore_reviewed_bytes(target: &Path, current: &[u8], replacement: &[u8]) -> Result<PathBuf, String> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "Could not name the recovery copy.")?.as_nanos();
    let quarantine = target.with_extension(format!("damaged-{}-{stamp}.json", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&quarantine).map_err(|error| format!("Cannot preserve original settings: {}", error.kind()))?;
    if let Err(error) = file.write_all(current).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&quarantine);
        return Err(format!("Cannot preserve original settings: {}", error.kind()));
    }
    drop(file);
    write_settings_atomically_if(target, replacement, &|| {
        bounded_settings_file(target).is_ok_and(|found| found == current)
    })?;
    Ok(quarantine)
}

#[cfg(test)]
mod selected_backup_tests {
    use super::*;
    use crate::{assess_settings_backup, AppSettings, settings_readable};

    #[test]
    fn v0976_changing_candidate_invalidates_previous_review_without_writing() {
        let scratch = crate::stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
        let root = scratch.audio().parent().unwrap().to_path_buf();
        let current = root.join("current.json");
        let good = root.join("good.json");
        let bad = root.join("bad.json");
        std::fs::write(&current, b"{broken").unwrap();
        AppSettings::default().save_to_path(&good).unwrap();
        std::fs::write(&bad, br#"{"settings_schema_version":999}"#).unwrap();
        let before = [&current, &good, &bad].map(|path| std::fs::read(path).unwrap());
        let mut review = RecoverySelection::default();
        review.select(&good);
        assert_eq!(review.review(&current, settings_readable, assess_settings_backup).unwrap()["can_restore"], true);
        review.select(&bad);
        assert!(review.result_for(&good).is_none() && review.result_for(&bad).is_none());
        let assessment = review.review(&current, settings_readable, assess_settings_backup).unwrap();
        assert_eq!(assessment["backup_status"], "unsupported_version");
        assert_eq!(assessment["can_restore"], false);
        assert_eq!([&current, &good, &bad].map(|path| std::fs::read(path).unwrap()), before);
        for file in [current, good, bad] { std::fs::remove_file(file).unwrap(); }
    }

    #[test]
    fn v0977_atomic_write_temporary_files_are_never_backup_candidates() {
        let scratch = crate::stt_job::Workspace::create(&std::env::temp_dir()).unwrap();
        let root = scratch.audio().parent().unwrap().to_path_buf();
        let tmp = root.join(".settings.json.1.2.0.tmp");
        let twin = root.join("settings.tmp.json");
        let good = root.join("backup.json");
        AppSettings::default().save_to_path(&good).unwrap();
        std::fs::copy(&good, &tmp).unwrap();
        std::fs::copy(&good, &twin).unwrap();
        let paths = [tmp.clone(), twin.clone(), good.clone()];
        let plan = backup_retention_preview(&paths, crate::settings_backup_compatible);
        assert_eq!(plan["protected_position"], 3);
        assert_eq!(plan["unverified_count"], 2);
        assert!(bounded_backup_file(&tmp).is_err());
        assert!(bounded_backup_file(&twin).is_err());
        for path in paths { std::fs::remove_file(path).unwrap(); }
    }
}

#[cfg(test)]
mod tests {
    use super::{config_path_with_namespace, settings_dir_name};

    struct FixtureDir(std::path::PathBuf);
    impl FixtureDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("vomora-settings-fixture-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for FixtureDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn v0776_link_policy_rejects_direct_parent_or_file_before_writes() {
        let dir = FixtureDir::new();
        let other = dir.0.join("unrelated.json");
        let target = dir.0.join("profile").join("settings.json");
        let sentinel = b"synthetic neighboring fixture";
        std::fs::write(&other, sentinel).unwrap();
        for blocked in [target.as_path(), target.parent().unwrap()] {
            let result = super::ensure_direct_settings_nodes(&target, |path| Ok(path == blocked));
            assert!(result.unwrap_err().contains("Linked settings"));
        }
        assert!(super::ensure_direct_settings_nodes(&target, |_| Ok(false)).is_ok());
        assert_eq!(std::fs::read(&other).unwrap(), sentinel);
        assert!(!target.exists());
    }

    #[test]
    fn v0770_concurrent_writers_publish_only_full_json_documents() {
        use std::sync::Barrier;
        const A: &[u8] = br#"{"selection":"a","length":1}"#;
        const B: &[u8] = br#"{"selection":"b","length":2}"#;
        let dir = FixtureDir::new();
        let path = dir.0.join("settings.json");
        std::fs::write(&path, A).unwrap();
        let barrier = Barrier::new(3);
        std::thread::scope(|scope| {
            for bytes in [A, B] {
                let (barrier, path) = (&barrier, &path);
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..24 {
                        super::write_settings_atomically(path, bytes).unwrap();
                    }
                });
            }
            barrier.wait();
            for _ in 0..96 {
                let found = std::fs::read(&path).unwrap();
                assert!(found == A || found == B);
                assert!(serde_json::from_slice::<serde_json::Value>(&found).is_ok());
            }
        });
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn v0771_write_failure_preserves_original_and_cleans_partial_stage() {
        use std::io::Write;
        let dir = FixtureDir::new();
        let path = dir.0.join("settings.json");
        let original = br#"{"original":true}"#;
        std::fs::write(&path, original).unwrap();
        let err = super::write_settings_with(&path, &|| true, |file| {
            file.write_all(b"{partial")?;
            Err(std::io::Error::new(std::io::ErrorKind::StorageFull, "synthetic storage full"))
        }).unwrap_err();
        assert!(err.contains("synthetic storage full"));
        assert_eq!(std::fs::read(path).unwrap(), original);
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn v0773_preview_shows_only_count_and_never_writes() {
        let dir = FixtureDir::new();
        let target = dir.0.join("settings.json");
        let backup = dir.0.join("backup.json");
        let original = br#"{"fixture_private_key":"synthetic-old","same":0}"#;
        let replacement = br#"{"fixture_private_key":"synthetic-new","same":0,"new_field":1}"#;
        std::fs::write(&target, original).unwrap();
        std::fs::write(&backup, replacement).unwrap();
        let result = super::preview_settings_recovery(&target, &backup, |_| true, |_| true).unwrap();
        assert_eq!(result["changed_top_level_fields"], 2);
        assert!(!result.to_string().contains("private"));
        assert!(!result.to_string().contains("synthetic"));
        assert_eq!(std::fs::read(&target).unwrap(), original);
        assert_eq!(std::fs::read(&backup).unwrap(), replacement);
        std::fs::write(&target, b"{broken").unwrap();
        assert!(super::preview_settings_recovery(&target, &backup, |_| false, |_| true)
                .unwrap()["changed_top_level_fields"].is_null());
    }

    #[test]
    fn v0774_invalid_newest_does_not_displace_latest_valid_backup() {
        let dir = FixtureDir::new();
        let paths = ["newest", "second", "oldest"].map(|name| dir.0.join(name));
        for (path, data) in paths.iter().zip([b"bad".as_slice(), b"valid", b"valid"]) {
            std::fs::write(path, data).unwrap();
        }
        let plan = super::backup_retention_preview(&paths, |bytes| bytes == b"valid");
        assert_eq!(plan["protected_position"], 2);
        assert_eq!(plan["older_valid_positions"], serde_json::json!([3]));
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 3);
    }

    #[test]
    fn v0769_default_dev_and_qa_settings_paths_are_distinct() {
        let root = std::path::Path::new("synthetic-settings-root");
        let paths = [None, Some("dev"), Some("qa")].map(|ns| config_path_with_namespace(root, ns));
        assert_eq!(paths[0], root.join("AIVTuber Public Preview").join("settings.json"));
        assert_eq!(paths[1], root.join("AIVTuber Public Preview - dev").join("settings.json"));
        assert_eq!(paths[2], root.join("AIVTuber Public Preview - qa").join("settings.json"));
        assert!(paths.iter().all(|path| path.starts_with(root)));
    }

    #[test]
    fn v0772_recovery_preserves_original_bytes_and_refuses_valid_or_bad_sources() {
        let d = std::env::temp_dir().join(format!("vomora-recovery-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&d).unwrap();
        let target = d.join("settings.json");
        let backup = d.join("manual-backup.json");
        let compatible = |bytes: &[u8]| bytes == b"{\"settings\":true}";
        std::fs::write(&target, b"{broken").unwrap();
        std::fs::write(&backup, b"not a settings backup").unwrap();
        assert!(super::restore_settings_backup(&target, &backup, compatible, compatible).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"{broken");
        assert_eq!(std::fs::read(&backup).unwrap(), b"not a settings backup");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2);
        std::fs::write(&backup, b"{\"settings\":true}").unwrap();
        let saved = super::restore_settings_backup(&target, &backup, compatible, compatible).unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), b"{broken");
        assert_eq!(std::fs::read(&target).unwrap(), b"{\"settings\":true}");
        assert!(super::restore_settings_backup(&target, &backup, compatible, compatible).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"{\"settings\":true}");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn isolate_named_configuration_without_renaming_standard() {
        assert_eq!(settings_dir_name(None), "AIVTuber Public Preview");
        assert_eq!(settings_dir_name(Some("latency-test")), "AIVTuber Public Preview - latency-test");
        assert_ne!(settings_dir_name(Some("audio")), settings_dir_name(Some("stage")));
    }
}
