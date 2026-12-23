use serde::Serialize;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_RESOURCE_INCIDENT_REPORT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_RESOURCE_INCIDENT_REPORT_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_RESOURCE_INCIDENT_REPORT_FILES: usize = 128;

pub(crate) struct ResourceIncidentReportWriteOutcome {
    pub(crate) path: PathBuf,
    pub(crate) cleanup_warning: Option<String>,
    pub(crate) incomplete_inventory_trees: usize,
    pub(crate) total_inventory_trees: usize,
    pub(crate) storage_budget: ReportBudget,
}

#[derive(Serialize)]
pub(crate) struct ResourceIncidentReport<'a, O, R, D>
where
    O: Serialize,
    R: Serialize,
    D: Serialize,
{
    pub(crate) report_version: u8,
    pub(crate) generated_at_unix_ms: u128,
    pub(crate) observation_freshness: &'static str,
    pub(crate) build_context: BuildContext,
    pub(crate) observations: &'a O,
    pub(crate) runtime_debug: &'a R,
    pub(crate) runtime_log_bytes: Option<u64>,
    pub(crate) directory_inventory: &'a D,
    pub(crate) scope: &'static str,
    pub(crate) warning: Option<&'a str>,
}

#[derive(Serialize)]
pub(crate) struct BuildContext {
    application_version: &'static str,
    build_id: Option<&'static str>,
    build_timestamp_utc: Option<&'static str>,
    compile_feature_ids: Vec<&'static str>,
    target_os: &'static str,
    target_arch: &'static str,
    debug_assertions: bool,
    candle_feature_enabled: bool,
}

#[derive(Clone, Serialize)]
pub(crate) struct RuntimeDebugSnapshot {
    pub(crate) captured_at_unix_ms: u128,
    pub(crate) fps: Option<f64>,
    pub(crate) frame_time_ms: Option<f64>,
    pub(crate) background_execution_active: bool,
    pub(crate) stt_latency_ms: Option<u128>,
    pub(crate) llm_latency_ms: Option<u128>,
    pub(crate) tts_latency_ms: Option<u128>,
    pub(crate) motion_state: &'static str,
    pub(crate) idle_fidget_enabled: bool,
    pub(crate) idle_fidget_pulse_active: bool,
    pub(crate) idle_fidget_offset_mm: f32,
    pub(crate) vrm_spring_root_count: usize,
    pub(crate) vrm_spring_joint_count: usize,
    pub(crate) spring_frame_peak_degrees: f32,
    pub(crate) spring_frame_peak_joint: String,
    pub(crate) spring_frame_peak_root: String,
    pub(crate) spring_frame_peak_delta_ms: f32,
    pub(crate) spring_window_p95_degrees: f32,
    pub(crate) spring_window_max_degrees: f32,
    pub(crate) spring_window_samples: usize,
    pub(crate) mtoon_pipeline_ready: usize,
    pub(crate) mtoon_pipeline_queued: usize,
    pub(crate) mtoon_pipeline_failed: usize,
}

/// Remove model-specific bone labels from an incident report while retaining
/// the signal that a named peak was observed.
pub(crate) fn redact_incident_report_spring_names(snapshot: &mut RuntimeDebugSnapshot) {
    if !snapshot.spring_frame_peak_joint.is_empty() {
        snapshot.spring_frame_peak_joint = "model joint (name withheld)".to_owned();
    }
    if !snapshot.spring_frame_peak_root.is_empty() {
        snapshot.spring_frame_peak_root = "spring root (name withheld)".to_owned();
    }
}

impl BuildContext {
    pub(crate) fn display_label(&self) -> String {
        format!(
            "Build: {} · {} · {}/{} · 日時 {} · 機能 {}",
            self.application_version,
            self.build_id.unwrap_or("未設定"),
            self.target_os,
            self.target_arch,
            self.build_timestamp_utc.unwrap_or("未設定"),
            if self.compile_feature_ids.is_empty() {
                "標準".to_owned()
            } else {
                self.compile_feature_ids.join(", ")
            },
        )
    }
}

fn validated_utc(value: &'static str) -> Option<&'static str> {
    let b = value.as_bytes();
    if b.len() != 20
        || ![
            (4, b'-'),
            (7, b'-'),
            (10, b'T'),
            (13, b':'),
            (16, b':'),
            (19, b'Z'),
        ]
        .into_iter()
        .all(|(index, ch)| b[index] == ch)
    {
        return None;
    }
    let field = |start: usize, end: usize| {
        b.get(start..end)?.iter().try_fold(0u16, |n, ch: &u8| {
            ch.is_ascii_digit().then(|| n * 10 + u16::from(ch - b'0'))
        })
    };
    let (year, month, day) = (field(0, 4)?, field(5, 7)?, field(8, 10)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_max = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    (year > 0
        && (1..=month_max).contains(&day)
        && field(11, 13)? < 24
        && field(14, 16)? < 60
        && field(17, 19)? < 60)
        .then_some(value)
}

/// Hardware-free startup information. Compile target labels do not describe
/// the host GPU, CPU instructions, operating system version, or translation.
pub(crate) fn platform_preflight(os: &str, arch: &str, camera_feature: bool) -> serde_json::Value {
    let os = match os {
        "macos" => "macos",
        "linux" => "linux",
        "windows" => "windows",
        _ => "other",
    };
    let arch = match arch {
        "aarch64" => "aarch64",
        "x86_64" => "x86_64",
        _ => "other",
    };
    let acceleration = match (os, arch) {
        ("macos" | "linux" | "windows", "aarch64" | "x86_64") => "not_probed",
        _ => "unknown_target",
    };
    serde_json::json!({
        "schema": 1,
        "scope": "compile_target_only",
        "os": os,
        "cpu_arch": arch,
        "acceleration": acceleration,
        "camera_helper": if os == "macos" && camera_feature { "optional_camera_only" } else {
            "not_required"
        },
        "desktop_runtime_verified": false,
    })
}

#[test]
fn v0756_headless_platform_json_is_explicitly_not_live() {
    let raw = platform_preflight("linux", "aarch64", false).to_string();
    let record: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(record["scope"], "compile_target_only");
    assert_eq!(record["os"], "linux");
    assert_eq!(record["acceleration"], "not_probed");
    assert_eq!(record["desktop_runtime_verified"], false);
}

#[test]
fn v0758_platform_cpu_never_guesses_acceleration() {
    for (os, arch, expected) in [
        ("macos", "aarch64", "not_probed"),
        ("windows", "x86_64", "not_probed"),
        ("linux", "riscv64", "unknown_target"),
        ("fixture-private-os", "x86_64", "unknown_target"),
    ] {
        let record = platform_preflight(os, arch, false);
        assert_eq!(record["acceleration"], expected);
        assert!(!record.to_string().contains("fixture-private"));
    }
}

#[test]
fn v0759_default_preflight_has_no_macos_helper_requirement() {
    for (os, arch, feature, helper) in [
        ("macos", "aarch64", false, "not_required"),
        ("macos", "x86_64", false, "not_required"),
        ("linux", "aarch64", true, "not_required"),
        ("windows", "x86_64", true, "not_required"),
        ("macos", "aarch64", true, "optional_camera_only"),
    ] {
        assert_eq!(platform_preflight(os, arch, feature)["camera_helper"], helper);
    }
}

pub(crate) fn build_context() -> BuildContext {
    build_context_with_timestamp(option_env!("AIVTUBER_BUILD_UTC"))
}

fn build_context_with_timestamp(timestamp: Option<&'static str>) -> BuildContext {
    let build_id = option_env!("AIVTUBER_BUILD_ID").filter(|value| {
        !value.is_empty()
            && value.len() <= 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    });
    BuildContext {
        application_version: env!("CARGO_PKG_VERSION"),
        build_id,
        build_timestamp_utc: timestamp.and_then(validated_utc),
        compile_feature_ids: [
            ("candle", cfg!(feature = "candle")),
            ("macos-camera", cfg!(feature = "macos-camera")),
            ("syphon", cfg!(feature = "syphon")),
        ]
        .into_iter()
        .filter_map(|(id, enabled)| enabled.then_some(id))
        .collect(),
        target_os: std::env::consts::OS,
        target_arch: std::env::consts::ARCH,
        debug_assertions: cfg!(debug_assertions),
        candle_feature_enabled: cfg!(feature = "candle"),
    }
}

struct StagingFile {
    path: PathBuf,
    cleanup_on_drop: bool,
}

impl StagingFile {
    fn cleanup(&mut self) -> Result<(), std::io::Error> {
        self.cleanup_on_drop = false;
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

impl Drop for StagingFile {
    fn drop(&mut self) {
        if self.cleanup_on_drop {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub(crate) fn observation_freshness(sample_ms: u128, generated_ms: u128, max_age_ms: u128) -> &'static str {
    if sample_ms == 0 { return "unknown"; }
    match generated_ms.checked_sub(sample_ms) {
        None => "clock_unverified",
        Some(age) if age > max_age_ms => "expired",
        Some(_) => "recent_at_export",
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DiagnosticExportKind {
    #[default]
    Resource,
    Detailed,
}

impl DiagnosticExportKind {
    pub(crate) fn scope_label(self) -> &'static str {
        match self {
            Self::Resource => "容量レポート：CPU・メモリ・空き容量と処理時間の概況。画面画像・会話本文なし。",
            Self::Detailed => "詳細診断：最大30分の計測履歴。座標・ポーズは下の個別選択で追加。画面画像・会話本文なし。",
        }
    }

    pub(crate) fn permits(self, requested: Self, pending: bool) -> bool {
        self == requested && !pending
    }
}

/// Serialize a diagnostic report as pretty JSON to stdout without exposing
/// report contents in an error returned to callers.
pub(crate) fn write_json_report(report: &impl Serialize) -> Result<(), &'static str> {
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    serde_json::to_writer_pretty(&mut output, report)
        .map_err(|_| "JSONレポートを直列化できません")?;
    output
        .write_all(b"\n")
        .map_err(|_| "JSONレポートを出力できません")
}

/// Publish already-serialized incident JSON without replacing an existing report.
/// The caller creates the directory and owns schema construction/redaction.
pub(crate) fn publish_resource_incident_report(
    report_directory: &Path,
    generated_at_unix_ms: u128,
    bytes: &[u8],
) -> Result<ResourceIncidentReportWriteOutcome, String> {
    let report_bytes = u64::try_from(bytes.len())
        .map_err(|_| "レポートサイズを確認できません。保存を中止しました。".to_owned())?;
    publish_resource_with(report_directory, generated_at_unix_ms, report_bytes, |file| file.write_all(bytes))
}

fn publish_resource_with(
    report_directory: &Path,
    generated_at_unix_ms: u128,
    report_bytes: u64,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<ResourceIncidentReportWriteOutcome, String> {
    let storage_budget =
        ensure_resource_incident_report_storage_budget(report_directory, report_bytes)?;
    let path = report_directory.join(format!(
        "aivtuber-resource-incident-{generated_at_unix_ms}.json"
    ));
    let staging_path = report_directory.join(format!(
        ".aivtuber-resource-incident-{generated_at_unix_ms}.partial"
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging_path)
        .map_err(|error| format!("レポート一時ファイルを安全に作成できません: {error}"))?;
    let mut staging = StagingFile {
        path: staging_path,
        cleanup_on_drop: true,
    };
    if let Err(error) = write(&mut file).and_then(|()| file.sync_all()) {
        drop(file);
        let message = report_io_message(&error);
        return Err(if staging.cleanup().is_ok() { message } else {
            format!("{message} 一時ファイルは確認のため残りました。")
        });
    }
    drop(file);
    if let Err(error) = std::fs::hard_link(&staging.path, &path) {
        let cleanup_error = staging.cleanup().err();
        return Err(cleanup_error.map_or_else(
            || format!("既存レポートを上書きせず確定できませんでした: {error}"),
            |cleanup_error| {
                format!(
                    "既存レポートを上書きせず確定できず、一時ファイルの削除も失敗しました: {error}; {cleanup_error}"
                )
            },
        ));
    }
    let cleanup_warning = staging
        .cleanup()
        .err()
        .map(|_| "保存済みレポートの一時ファイルを削除できませんでした。".to_owned());
    Ok(ResourceIncidentReportWriteOutcome {
        path,
        cleanup_warning,
        incomplete_inventory_trees: 0,
        total_inventory_trees: 0,
        storage_budget,
    })
}

pub(crate) struct ReportBudget {
    saved_reports: usize,
    report_limit: usize,
    saved_bytes: u64,
    byte_limit: u64,
}

impl ReportBudget {
    pub(crate) fn label(&self) -> String {
        let mib = |value: u64| value as f64 / (1024.0 * 1024.0);
        let pct =
            |used: u128, limit: u128| used.saturating_mul(100).checked_div(limit).unwrap_or(0);
        format!(
            "件数 {}/{}（{}%、残り{}件） · 容量 {:.2}/{:.2} MiB（{}%、残り{:.2} MiB）",
            self.saved_reports,
            self.report_limit,
            pct(self.saved_reports as u128, self.report_limit as u128),
            self.report_limit.saturating_sub(self.saved_reports),
            mib(self.saved_bytes),
            mib(self.byte_limit),
            pct(self.saved_bytes.into(), self.byte_limit.into()),
            mib(self.byte_limit.saturating_sub(self.saved_bytes)),
        )
    }
}

fn ensure_resource_incident_report_storage_budget(
    report_directory: &Path,
    next_report_bytes: u64,
) -> Result<ReportBudget, String> {
    if next_report_bytes > MAX_RESOURCE_INCIDENT_REPORT_BYTES {
        return Err(
            "1件あたり8 MiBの保存上限を超えました。既存レポートは変更していません。".to_owned(),
        );
    }

    let entries = std::fs::read_dir(report_directory)
        .map_err(|_| "既存レポートの容量を確認できないため保存を中止しました。".to_owned())?;
    let mut report_count = 0_usize;
    let mut existing_bytes = 0_u64;

    for entry in entries {
        let entry = entry
            .map_err(|_| "既存レポートの一覧を確認できないため保存を中止しました。".to_owned())?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".aivtuber-resource-incident-") && name.ends_with(".partial") {
            return Err(
                "未完了のレポート一時ファイルが残っています。既存データを保護するため保存を中止しました。"
                    .to_owned(),
            );
        }
        if !name.starts_with("aivtuber-resource-incident-") || !name.ends_with(".json") {
            continue;
        }
        let file_type = entry
            .file_type()
            .map_err(|_| "既存レポートの種類を確認できないため保存を中止しました。".to_owned())?;
        if !file_type.is_file() {
            return Err(
                "既存レポート名が通常ファイルではないため、安全のため保存を中止しました。"
                    .to_owned(),
            );
        }
        let metadata = entry
            .metadata()
            .map_err(|_| "既存レポートのサイズを確認できないため保存を中止しました。".to_owned())?;
        report_count = report_count
            .checked_add(1)
            .ok_or_else(|| "既存レポート数を確認できないため保存を中止しました。".to_owned())?;
        existing_bytes = existing_bytes
            .checked_add(metadata.len())
            .ok_or_else(|| "既存レポート容量を確認できないため保存を中止しました。".to_owned())?;
    }

    if report_count >= MAX_RESOURCE_INCIDENT_REPORT_FILES {
        return Err(
            "保存できるレポートは最大128件です。既存レポートを保護するため新規保存を中止しました。"
                .to_owned(),
        );
    }
    let total_bytes = existing_bytes
        .checked_add(next_report_bytes)
        .ok_or_else(|| "合計レポート容量を確認できないため保存を中止しました。".to_owned())?;
    if total_bytes > MAX_RESOURCE_INCIDENT_REPORT_TOTAL_BYTES {
        return Err(
            "レポートの合計保存上限64 MiBに達します。既存レポートは削除していません。".to_owned(),
        );
    }
    Ok(ReportBudget {
        saved_reports: report_count + 1,
        report_limit: MAX_RESOURCE_INCIDENT_REPORT_FILES,
        saved_bytes: total_bytes,
        byte_limit: MAX_RESOURCE_INCIDENT_REPORT_TOTAL_BYTES,
    })
}

pub(crate) fn report_io_message(error: &std::io::Error) -> String {
    use std::io::ErrorKind as K;
    match error.kind() {
        K::ReadOnlyFilesystem => "保存先は読み取り専用です。書き込める保存先で再試行してください。",
        K::PermissionDenied => {
            "保存先への書き込み権限がありません。アクセス設定を確認して再試行してください。"
        }
        K::StorageFull | K::QuotaExceeded => {
            "保存先の空き容量が不足しています。空きを確保して再試行してください。"
        }
        K::AlreadyExists => {
            "同名のレポートがあり上書きしませんでした。少し待って再試行してください。"
        }
        K::NotFound => "保存先が見つかりません。接続と保存先を確認して再試行してください。",
        K::Unsupported | K::CrossesDevices => {
            "保存先は安全な確定に対応していません。対応するローカル保存先で再試行してください。"
        }
        _ => "レポートを保存できませんでした。保存先の状態を確認して再試行してください。",
    }
    .to_owned()
}

#[cfg(test)]
pub(crate) fn publish_snapshot_bytes(
    directory: &Path,
    stem: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    publish_snapshot_with(directory, stem, |file| {
        file.write_all(bytes).and_then(|()| file.sync_all())
    })
}

// Only generated staging paths belong to this request. Final files appear
// atomically on the same filesystem after sync; no overwrite fallback.
#[cfg(test)]
fn publish_snapshot_with(
    directory: &Path,
    stem: &str,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<PathBuf, String> {
    publish_snapshot_with_guard(directory, stem, write, || true)
}

pub(crate) const SNAPSHOT_CANCELED: &str = "詳細診断の保存をキャンセルしました。";

pub(crate) fn publish_snapshot_bytes_guarded(
    directory: &Path, stem: &str, bytes: &[u8], ready: impl Fn() -> bool,
) -> Result<PathBuf, String> {
    publish_snapshot_with_guard(directory, stem, |file| {
        file.write_all(bytes).and_then(|()| file.sync_all())
    }, ready)
}

fn publish_snapshot_with_guard(
    directory: &Path,
    stem: &str,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
    ready: impl Fn() -> bool,
) -> Result<PathBuf, String> {
    use std::io::ErrorKind;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    if !ready() { return Err(SNAPSHOT_CANCELED.to_owned()); }
    let mut candidate = None;
    for _ in 0..16 {
        let nonce = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(".{stem}-{}-{nonce}.partial", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => {
                candidate = Some((
                    file,
                    StagingFile {
                        path,
                        cleanup_on_drop: true,
                    },
                ));
                break;
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(report_io_message(&error)),
        }
    }
    let (mut file, mut staging) = candidate
        .ok_or_else(|| report_io_message(&std::io::Error::from(ErrorKind::AlreadyExists)))?;
    let written = write(&mut file);
    drop(file);
    written.map_err(|error| report_io_message(&error))?;

    for suffix in 0..16 {
        if !ready() { return Err(SNAPSHOT_CANCELED.to_owned()); }
        let name = if suffix == 0 {
            format!("{stem}.json.gz")
        } else {
            format!("{stem}-{suffix:02}.json.gz")
        };
        let final_path = directory.join(name);
        match std::fs::hard_link(&staging.path, &final_path) {
            Ok(()) => {
                if staging.cleanup().is_err() {
                    // Already published. Retrying as a save failure would duplicate it.
                    bevy::log::warn!(
                        "Saved diagnostic snapshot, but could not remove its staging file"
                    );
                }
                return Ok(final_path);
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(report_io_message(&error)),
        }
    }
    Err(report_io_message(&std::io::Error::from(
        ErrorKind::AlreadyExists,
    )))
}

#[cfg(test)]
mod safe_snapshot_tests {
    use super::*;
    use std::sync::Barrier;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "vomora-save-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn v0815_collision_preserves_previous_and_publishes_one_retry_candidate() {
        let fixture = Fixture::new();
        let previous = fixture.0.join("collision.json.gz");
        std::fs::write(&previous, b"first").unwrap();
        let candidate = publish_snapshot_bytes_guarded(&fixture.0, "collision", b"second", || true).unwrap();
        assert_eq!(candidate.file_name().unwrap(), "collision-01.json.gz");
        assert_eq!(std::fs::read(candidate).unwrap(), b"second");
        assert_eq!(std::fs::read(previous).unwrap(), b"first");
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 2);
    }

    #[test]
    fn v0817_cancel_after_staging_removes_only_staging() {
        use std::cell::Cell;
        let fixture = Fixture::new();
        let previous = fixture.0.join("previous.json.gz");
        let settings = fixture.0.join("synthetic-unsaved-settings.json");
        std::fs::write(&previous, b"first").unwrap();
        std::fs::write(&settings, b"keep settings").unwrap();
        let ready = Cell::new(true);
        let result = publish_snapshot_with_guard(&fixture.0, "cancel", |file| {
            file.write_all(b"incomplete")?;
            ready.set(false);
            Ok(())
        }, || ready.get());
        assert_eq!(result.unwrap_err(), SNAPSHOT_CANCELED);
        assert_eq!(std::fs::read(previous).unwrap(), b"first");
        assert_eq!(std::fs::read(settings).unwrap(), b"keep settings");
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 2);
    }

    #[test]
    fn v0810_resource_write_failure_preserves_existing_report_and_retry() {
        let fixture = Fixture::new();
        let original = fixture.0.join("aivtuber-resource-incident-10.json");
        std::fs::write(&original, b"original").unwrap();
        let aborted = publish_resource_with(&fixture.0, 12, 10, |file| {
            file.write_all(b"partial")?;
            Err(std::io::Error::new(std::io::ErrorKind::StorageFull, "synthetic-path-private"))
        }).err().unwrap();
        assert!(aborted.contains("再試行"));
        assert!(!aborted.contains("synthetic-path"));
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 1);
        let saved = publish_resource_incident_report(&fixture.0, 12, b"retry").ok().unwrap();
        assert_eq!(std::fs::read(saved.path).unwrap(), b"retry");
        assert_eq!(std::fs::read(original).unwrap(), b"original");
    }

    #[test]
    fn v0811_same_operation_id_cannot_publish_twice() {
        let fixture = Fixture::new();
        assert!(publish_resource_incident_report(&fixture.0, 42, b"first").is_ok());
        assert!(publish_resource_incident_report(&fixture.0, 42, b"second").is_err());
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 1);
        assert_eq!(std::fs::read(fixture.0.join("aivtuber-resource-incident-42.json")).unwrap(), b"first");
    }

    #[test]
    fn v0812_export_time_does_not_refresh_stale_observations() {
        assert_eq!(observation_freshness(0, 100, 20), "unknown");
        assert_eq!(observation_freshness(100, 95, 20), "clock_unverified");
        assert_eq!(observation_freshness(100, 120, 20), "recent_at_export");
        assert_eq!(observation_freshness(100, 121, 20), "expired");
    }

    #[test]
    fn v0813_resource_retention_holds_on_distinct_limits_without_deletion() {
        let fixture = Fixture::new();
        let original = fixture.0.join("aivtuber-resource-incident-0.json");
        let sparse = std::fs::File::create(&original).unwrap();
        sparse.set_len(MAX_RESOURCE_INCIDENT_REPORT_TOTAL_BYTES).unwrap();
        let limit = |bytes| ensure_resource_incident_report_storage_budget(&fixture.0, bytes).err().unwrap();
        assert!(limit(MAX_RESOURCE_INCIDENT_REPORT_BYTES + 1).contains("1件あたり"));
        assert!(limit(1).contains("合計保存上限"));
        for i in 1..MAX_RESOURCE_INCIDENT_REPORT_FILES {
            std::fs::write(fixture.0.join(format!("aivtuber-resource-incident-{i}.json")), b"x").unwrap();
        }
        assert!(limit(1).contains("最大128件"));
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 128);
        assert_eq!(std::fs::metadata(original).unwrap().len(), MAX_RESOURCE_INCIDENT_REPORT_TOTAL_BYTES);
    }

    #[test]
    fn v0814_report_selection_controls_scope_and_blocks_other_kind() {
        assert_ne!(DiagnosticExportKind::Resource.scope_label(), DiagnosticExportKind::Detailed.scope_label());
        assert!(DiagnosticExportKind::Detailed.permits(DiagnosticExportKind::Detailed, false));
        assert!(!DiagnosticExportKind::Resource.permits(DiagnosticExportKind::Detailed, false));
        assert!(!DiagnosticExportKind::Detailed.permits(DiagnosticExportKind::Detailed, true));
    }

    #[test]
    fn v0605_failed_staging_write_can_retry_without_duplicates_or_leftover() {
        let fixture = Fixture::new();
        let existing = fixture.0.join("keep.json.gz");
        std::fs::write(&existing, b"existing marker").unwrap();
        let aborted = publish_snapshot_with(&fixture.0, "retry", |file| {
            file.write_all(b"incomplete")?;
            Err(std::io::ErrorKind::StorageFull.into())
        });
        assert!(aborted.is_err());
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 1);
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(b"{\"retried\":true}").unwrap();
        let saved = publish_snapshot_bytes(&fixture.0, "retry", &gzip.finish().unwrap()).unwrap();
        assert_eq!(saved.file_name().unwrap(), "retry.json.gz");
        let result: serde_json::Value = serde_json::from_reader(flate2::read::GzDecoder::new(
            std::fs::File::open(saved).unwrap(),
        ))
        .unwrap();
        assert_eq!(result["retried"], true);
        assert_eq!(std::fs::read(&existing).unwrap(), b"existing marker");
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 2);
    }

    #[test]
    fn v0606_count_and_byte_budgets_are_displayed_independently() {
        let budget = ReportBudget {
            saved_reports: 6,
            report_limit: 8,
            saved_bytes: 3 * 1024 * 1024,
            byte_limit: 4 * 1024 * 1024,
        };
        assert_eq!(
            budget.label(),
            "件数 6/8（75%、残り2件） · 容量 3.00/4.00 MiB（75%、残り1.00 MiB）"
        );
    }

    #[test]
    fn v0603_simultaneous_same_timestamp_keeps_two_complete_disjoint_snapshots() {
        let fixture = Fixture::new();
        let barrier = Barrier::new(2);
        let save = |marker| {
            barrier.wait();
            publish_snapshot_with(
                &fixture.0,
                "aivtuber-diagnostic-snapshot-fixture-42",
                |file| {
                    let mut zip = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
                    serde_json::to_writer(&mut zip, &serde_json::json!({"marker": marker}))?;
                    let file = zip.finish()?;
                    file.sync_all()?;
                    Ok(())
                },
            )
            .unwrap()
        };
        std::thread::scope(|scope| {
            let a = scope.spawn(|| save(1));
            let b = scope.spawn(|| save(2));
            let paths = [a.join().unwrap(), b.join().unwrap()];
            assert_ne!(paths[0], paths[1]);
            for (i, p) in paths.iter().enumerate() {
                let value: serde_json::Value = serde_json::from_reader(
                    flate2::read::GzDecoder::new(std::fs::File::open(p).unwrap()),
                )
                .unwrap();
                assert_eq!(value["marker"], i + 1);
            }
        });
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 2);
    }

    #[test]
    fn v0604_injected_save_faults_name_reason_without_leaking_path_or_publishing() {
        use std::io::ErrorKind as K;
        let fixture = Fixture::new();
        for (kind, label) in [
            (K::ReadOnlyFilesystem, "読み取り専用"),
            (K::PermissionDenied, "権限"),
            (K::StorageFull, "空き容量"),
            (K::AlreadyExists, "同名"),
            (K::NotFound, "見つかりません"),
        ] {
            let error = publish_snapshot_with(&fixture.0, "fixture", |file| {
                file.write_all(b"incomplete payload")?;
                Err(std::io::Error::new(kind, "secret-path-canary"))
            })
            .unwrap_err();
            assert!(error.contains(label));
            assert!(error.contains("再試行"));
            assert!(!error.contains("secret-path-canary"));
            assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 0);
        }
    }
}

#[cfg(test)]
mod build_metadata_tests {
    use super::*;

    #[test]
    fn v0610_tracked_and_unset_build_time_render_differently() {
        let absent = build_context_with_timestamp(None);
        let timestamp = "2024-02-29T12:34:56Z";
        let tracked = build_context_with_timestamp(Some(timestamp));
        assert!(absent.display_label().contains("日時 未設定"));
        assert!(tracked.display_label().contains(timestamp));
        assert!(serde_json::to_value(absent).unwrap()["build_timestamp_utc"].is_null());
        assert_eq!(
            serde_json::to_value(tracked).unwrap()["build_timestamp_utc"],
            timestamp
        );
        for invalid in [
            "2023-02-29T12:34:56Z",
            "2024-12-01T24:00:00Z",
            "secret/path",
            "2024-12-01T10:30:00+09:00",
        ] {
            assert_eq!(validated_utc(invalid), None);
        }
        assert_eq!(
            build_context().build_timestamp_utc,
            option_env!("AIVTUBER_BUILD_UTC").and_then(validated_utc)
        );
    }

    #[test]
    fn v0611_fixed_feature_ids_express_standard_and_full_builds() {
        let build = build_context();
        let expected = ["candle", "macos-camera", "syphon"];
        let bits = [
            cfg!(feature = "candle"),
            cfg!(feature = "macos-camera"),
            cfg!(feature = "syphon"),
        ];
        for (id, enabled) in expected.into_iter().zip(bits) {
            assert_eq!(build.compile_feature_ids.contains(&id), enabled);
        }
        let json = serde_json::to_value(&build).unwrap();
        assert!(json["compile_feature_ids"].is_array());
        println!("feature-ids={}", json["compile_feature_ids"]);
        if bits.iter().all(|enabled| *enabled) {
            assert_eq!(build.compile_feature_ids, expected);
        } else if !bits.iter().any(|enabled| *enabled) {
            assert!(build.compile_feature_ids.is_empty());
            assert!(build.display_label().contains("機能 標準"));
        }
    }
}
