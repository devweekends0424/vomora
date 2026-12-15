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
    target_os: &'static str,
    target_arch: &'static str,
    debug_assertions: bool,
    candle_feature_enabled: bool,
}

#[derive(Serialize)]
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

pub(crate) fn build_context() -> BuildContext {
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
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let cleanup_error = staging.cleanup().err();
        return Err(cleanup_error.map_or_else(
            || format!("レポートを書き込めず、一時ファイルを削除しました: {error}"),
            |cleanup_error| {
                format!(
                    "レポートを書き込めず、一時ファイルの削除も失敗しました: {error}; {cleanup_error}"
                )
            },
        ));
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
    })
}

fn ensure_resource_incident_report_storage_budget(
    report_directory: &Path,
    next_report_bytes: u64,
) -> Result<(), String> {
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
    Ok(())
}
