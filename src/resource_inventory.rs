use serde::Serialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, RecvTimeoutError},
};
use std::thread;
use std::time::{Duration, Instant};
use toml_edit::DocumentMut;

pub(crate) const MAX_DIRECTORY_INVENTORY_DURATION: Duration = Duration::from_millis(1_500);
const INVENTORY_REPORT_DEADLINE: Duration = Duration::from_secs(7);
const MAX_ENTRIES: usize = 10_000;
const MAX_DEPTH: usize = 12;
static INVENTORY_WORKER_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Default, Serialize)]
pub(crate) struct DirectoryUsage {
    pub(crate) bytes: Option<u64>,
    pub(crate) files: u64,
    pub(crate) directories: u64,
    pub(crate) complete: bool,
    pub(crate) elapsed_ms: u64,
    pub(crate) incomplete_reasons: Vec<&'static str>,
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct DirectoryInventory {
    pub(crate) project: DirectoryUsage,
    pub(crate) cargo_target: DirectoryUsage,
    pub(crate) app_support: DirectoryUsage,
    pub(crate) runtime_logs: DirectoryUsage,
    pub(crate) max_entries_per_tree: usize,
    pub(crate) max_depth: usize,
    pub(crate) max_duration_ms_per_tree: u64,
    pub(crate) symlink_targets_followed: bool,
    pub(crate) measured_trees: usize,
    pub(crate) total_bytes: Option<u64>,
    pub(crate) total_bytes_reason: Option<&'static str>,
}

pub(crate) fn collect_directory_inventory(
    project_root: &'static Path,
    app_support: Option<PathBuf>,
) -> DirectoryInventory {
    inventory_with_deadline(
        &INVENTORY_WORKER_ACTIVE,
        INVENTORY_REPORT_DEADLINE,
        move |index, control| scan_tree(project_root, app_support.as_deref(), index, control),
    )
}

struct ScanControl {
    cancelled: AtomicBool,
    began: Instant,
    budget: Duration,
}

impl ScanControl {
    fn stopped(&self) -> bool {
        self.cancelled.load(Ordering::Acquire) || self.began.elapsed() >= self.budget
    }
}

/// A stalled syscall may eventually return, but it cannot extend the report's
/// budget or start another tree after this report has stopped waiting.
fn inventory_with_deadline(
    active: &'static AtomicBool,
    timeout: Duration,
    mut probe: impl FnMut(usize, &ScanControl) -> DirectoryUsage + Send + 'static,
) -> DirectoryInventory {
    let started = Instant::now();
    let fallback = |reason| {
        DirectoryInventory::from_trees(std::array::from_fn(|_| {
            unscanned_directory_usage(reason, elapsed_ms(started))
        }))
    };
    if active
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return fallback("inventory_worker_busy");
    }

    struct Permit(&'static AtomicBool);
    impl Drop for Permit {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let permit = Permit(active);
    let control = Arc::new(ScanControl {
        cancelled: AtomicBool::new(false),
        began: started,
        budget: timeout,
    });
    let worker = Arc::clone(&control);
    let (sender, receiver) = mpsc::channel();
    let spawn = thread::Builder::new()
        .name("aivtuber-directory-inventory".to_owned())
        .spawn(move || {
            let _permit = permit; // A blocked worker retains the single-flight permit.
            for index in 0..4 {
                if worker.stopped() {
                    return;
                }
                let value = probe(index, &worker);
                if worker.stopped() || sender.send((index, value)).is_err() {
                    return;
                }
            }
        });
    if spawn.is_err() {
        return fallback("inventory_worker_unavailable");
    }
    let mut entries: [Option<DirectoryUsage>; 4] = std::array::from_fn(|_| None);
    let mut reason = "inventory_worker_unavailable";
    for _ in 0..4 {
        match receiver.recv_timeout(timeout.saturating_sub(started.elapsed())) {
            Ok((index, value)) => entries[index] = Some(value),
            Err(RecvTimeoutError::Timeout) => {
                reason = "inventory_deadline";
                break;
            }
            Err(RecvTimeoutError::Disconnected) => {
                if control.stopped() {
                    reason = "inventory_deadline";
                }
                break;
            }
        }
    }
    control.cancelled.store(true, Ordering::Release);
    // Bounded drain catches results already sent by the producer before expiry.
    for (index, value) in receiver.try_iter().take(4) {
        entries[index] = Some(value);
    }
    DirectoryInventory::from_trees(entries.map(|entry| {
        entry.unwrap_or_else(|| unscanned_directory_usage(reason, elapsed_ms(started)))
    }))
}

impl DirectoryInventory {
    pub(crate) fn incomplete_count(&self) -> usize {
        [
            &self.project,
            &self.cargo_target,
            &self.app_support,
            &self.runtime_logs,
        ]
        .iter()
        .filter(|tree| !tree.complete)
        .count()
    }

    pub(crate) fn ui_summary(&self) -> String {
        let known = self.measured_trees;
        let mut label = if known == 0 {
            "容量は未計測（0 Bとは判定しません）".to_owned()
        } else {
            format!("容量値あり {known}/4 ツリー（重複し得るため合計なし）")
        };
        if self.cargo_target.bytes.is_none() {
            let reason = self.cargo_target.incomplete_reasons.first().copied();
            let detail = match reason {
                Some("shared_target_not_scanned") => "共有ビルド領域は対象外",
                Some("target_config_unreadable") => "ビルド領域の設定を確認できない",
                Some("target_root_not_a_directory") => "ビルド領域は通常フォルダーではない",
                Some("root_unavailable") => "ビルド領域が見つからないか読み取れない",
                Some("inventory_deadline") => "ビルド領域は期限で未計測",
                _ => "ビルド領域は未計測",
            };
            label.push_str(" · ");
            label.push_str(detail);
        }
        label
    }

    fn from_trees([project, cargo_target, app_support, runtime_logs]: [DirectoryUsage; 4]) -> Self {
        let measured_trees = [&project, &cargo_target, &app_support, &runtime_logs]
            .iter()
            .filter(|tree| tree.bytes.is_some())
            .count();
        Self {
            project,
            cargo_target,
            app_support,
            runtime_logs,
            max_entries_per_tree: MAX_ENTRIES,
            max_depth: MAX_DEPTH,
            max_duration_ms_per_tree: u64::try_from(MAX_DIRECTORY_INVENTORY_DURATION.as_millis())
                .unwrap_or(u64::MAX),
            symlink_targets_followed: false,
            measured_trees,
            total_bytes: None,
            total_bytes_reason: Some(if measured_trees == 0 {
                "no_measurements"
            } else {
                "trees_may_overlap"
            }),
        }
    }
}

fn scan_tree(
    project_root: &Path,
    app_support: Option<&Path>,
    index: usize,
    control: &ScanControl,
) -> DirectoryUsage {
    match index {
        0 => measure_directory_usage(project_root, control),
        1 => {
            let target_dir = match configured_cargo_target_dir(project_root) {
                Ok(path) => path,
                Err(()) => return unscanned_directory_usage("target_config_unreadable", 0),
            };
            let started_at = Instant::now();
            if control.stopped() {
                return unscanned_directory_usage("inventory_deadline", elapsed_ms(started_at));
            }
            let target_is_project_local =
                target_dir.strip_prefix(project_root).is_ok_and(|relative| {
                    !relative
                        .components()
                        .any(|component| matches!(component, std::path::Component::ParentDir))
                });
            if !target_is_project_local {
                unscanned_directory_usage("shared_target_not_scanned", elapsed_ms(started_at))
            } else {
                match std::fs::symlink_metadata(&target_dir) {
                    Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                        measure_directory_usage(&target_dir, control)
                    }
                    Ok(_) => unscanned_directory_usage(
                        "target_root_not_a_directory",
                        elapsed_ms(started_at),
                    ),
                    Err(_) => unscanned_directory_usage("root_unavailable", elapsed_ms(started_at)),
                }
            }
        }
        2 => app_support.map_or_else(unavailable_directory_usage, |root| {
            measure_directory_usage(root, control)
        }),
        3 => app_support.map_or_else(unavailable_directory_usage, |root| {
            measure_directory_usage(&root.join("logs"), control)
        }),
        _ => unreachable!("inventory has exactly four trees"),
    }
}

fn measure_directory_usage(path: &Path, control: &ScanControl) -> DirectoryUsage {
    let started_at = Instant::now();
    if control.stopped() {
        return unscanned_directory_usage("inventory_deadline", elapsed_ms(started_at));
    }
    let Ok(root) = path.canonicalize() else {
        return DirectoryUsage {
            elapsed_ms: elapsed_ms(started_at),
            ..DirectoryUsage::default()
        };
    };
    let mut pending = vec![(root, 0_usize)];
    let mut usage = DirectoryUsage {
        bytes: Some(0),
        complete: true,
        ..DirectoryUsage::default()
    };
    let mut visited = 0_usize;
    while let Some((directory, depth)) = pending.pop() {
        if control.stopped() {
            return unscanned_directory_usage("inventory_deadline", elapsed_ms(started_at));
        }
        if started_at.elapsed() >= MAX_DIRECTORY_INVENTORY_DURATION {
            mark_directory_inventory_incomplete(&mut usage, "time_limit");
            break;
        }
        let Ok(entries) = std::fs::read_dir(directory) else {
            mark_directory_inventory_incomplete(&mut usage, "read_error");
            continue;
        };
        let mut entries = entries;
        loop {
            if control.stopped() {
                return unscanned_directory_usage("inventory_deadline", elapsed_ms(started_at));
            }
            let Some(entry) = entries.next() else {
                break;
            };
            if control.stopped() {
                return unscanned_directory_usage("inventory_deadline", elapsed_ms(started_at));
            }
            if started_at.elapsed() >= MAX_DIRECTORY_INVENTORY_DURATION {
                mark_directory_inventory_incomplete(&mut usage, "time_limit");
                pending.clear();
                break;
            }
            if visited >= MAX_ENTRIES {
                mark_directory_inventory_incomplete(&mut usage, "entry_limit");
                pending.clear();
                break;
            }
            visited += 1;
            let Ok(entry) = entry else {
                mark_directory_inventory_incomplete(&mut usage, "entry_error");
                continue;
            };
            if control.stopped() {
                return unscanned_directory_usage("inventory_deadline", elapsed_ms(started_at));
            }
            let Ok(file_type) = entry.file_type() else {
                mark_directory_inventory_incomplete(&mut usage, "file_type_error");
                continue;
            };
            if control.stopped() {
                return unscanned_directory_usage("inventory_deadline", elapsed_ms(started_at));
            }
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                usage.directories = usage.directories.saturating_add(1);
                if depth >= MAX_DEPTH {
                    mark_directory_inventory_incomplete(&mut usage, "depth_limit");
                } else {
                    pending.push((entry.path(), depth + 1));
                }
            } else if file_type.is_file() {
                usage.files = usage.files.saturating_add(1);
                match entry.metadata() {
                    Ok(metadata) => {
                        usage.bytes = usage
                            .bytes
                            .map(|bytes| bytes.saturating_add(metadata.len()));
                    }
                    Err(_) => mark_directory_inventory_incomplete(&mut usage, "metadata_error"),
                }
            }
        }
    }
    usage.elapsed_ms = elapsed_ms(started_at);
    usage
}

fn elapsed_ms(started_at: Instant) -> u64 {
    u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn mark_directory_inventory_incomplete(usage: &mut DirectoryUsage, reason: &'static str) {
    usage.complete = false;
    if !usage.incomplete_reasons.contains(&reason) {
        usage.incomplete_reasons.push(reason);
    }
}

fn unavailable_directory_usage() -> DirectoryUsage {
    DirectoryUsage {
        complete: false,
        incomplete_reasons: vec!["root_unavailable"],
        ..DirectoryUsage::default()
    }
}

fn unscanned_directory_usage(reason: &'static str, elapsed_ms: u64) -> DirectoryUsage {
    DirectoryUsage {
        complete: false,
        elapsed_ms,
        incomplete_reasons: vec![reason],
        ..DirectoryUsage::default()
    }
}

fn configured_cargo_target_dir(project_root: &Path) -> Result<PathBuf, ()> {
    cargo_target_with(
        project_root,
        || std::env::current_dir().map_err(|_| ()),
        |key| std::env::var_os(key),
        |path| std::fs::read_to_string(path),
    )
}

// A bounded interpretation for the diagnostic, not an invocation of Cargo.
// CLI --target-dir/--config overrides of other processes are not observable here.
fn cargo_target_with(
    project_root: &Path,
    cwd: impl FnOnce() -> Result<PathBuf, ()>,
    var: impl Fn(&str) -> Option<OsString>,
    read: impl Fn(&Path) -> std::io::Result<String>,
) -> Result<PathBuf, ()> {
    if let Some(target) = var("CARGO_TARGET_DIR").or_else(|| var("CARGO_BUILD_TARGET_DIR")) {
        let target = PathBuf::from(target);
        return if target.is_absolute() {
            Ok(target)
        } else {
            Ok(cwd()?.join(target))
        };
    }

    let read_config = |directory: &Path, base: &Path| -> Result<Option<PathBuf>, ()> {
        // Cargo selects legacy config if both are present, even if the
        // legacy file lacks target-dir, rather than merging the sibling files.
        for name in ["config", "config.toml"] {
            match read(&directory.join(name)) {
                Ok(contents) => {
                    let document = contents.parse::<DocumentMut>().map_err(|_| ())?;
                    let key = document
                        .get("build")
                        .and_then(|build| build.get("target-dir"));
                    return key
                        .map(|item| item.as_str().map(|path| base.join(path)).ok_or(()))
                        .transpose();
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(()),
            }
        }
        Ok(None)
    };
    for current in project_root.ancestors() {
        if let Some(path) = read_config(&current.join(".cargo"), current)? {
            return Ok(path);
        }
    }

    let cargo_home = var("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|home| PathBuf::from(home).join(".cargo")));
    if let Some(home) = cargo_home {
        let base = home.parent().unwrap_or(project_root);
        if let Some(path) = read_config(&home, base)? {
            return Ok(path);
        }
    }
    Ok(project_root.join("target"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_collection_preserves_successful_filesystem_measurements() {
        let fixture = std::env::temp_dir().join(format!(
            "vomora-inventory-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let logs = fixture.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("fixture.log"), "abcdef").unwrap();
        static ACTIVE: AtomicBool = AtomicBool::new(false);
        let folder = fixture.clone();
        let inventory =
            inventory_with_deadline(&ACTIVE, Duration::from_secs(2), move |index, control| {
                if index == 3 {
                    scan_tree(&folder, Some(&folder), index, control)
                } else {
                    unavailable_directory_usage()
                }
            });
        std::fs::remove_dir_all(fixture).unwrap();
        assert_eq!(inventory.runtime_logs.bytes, Some(6));
        assert_eq!(inventory.runtime_logs.files, 1);
        assert!(inventory.runtime_logs.complete);
    }

    #[test]
    fn blocked_scan_yields_serializable_fallback_without_spawning_another_worker() {
        static ACTIVE: AtomicBool = AtomicBool::new(false);
        let (release, wait) = mpsc::channel();
        let first = inventory_with_deadline(&ACTIVE, Duration::from_millis(10), move |_, _| {
            let _ = wait.recv();
            DirectoryUsage::default()
        });
        let value = serde_json::to_value(first).unwrap();
        for key in ["project", "cargo_target", "app_support", "runtime_logs"] {
            assert!(value[key]["bytes"].is_null());
            assert_eq!(value[key]["complete"], false);
            assert_eq!(value[key]["incomplete_reasons"][0], "inventory_deadline");
        }
        assert_eq!(value["max_entries_per_tree"], MAX_ENTRIES);
        assert!(!value["symlink_targets_followed"].as_bool().unwrap());
        assert!(ACTIVE.load(Ordering::Acquire));

        let second = inventory_with_deadline(&ACTIVE, Duration::from_secs(1), |_, _| {
            panic!("busy inventory helper started another scan")
        });
        assert_eq!(second.project.incomplete_reasons, ["inventory_worker_busy"]);
        release.send(()).unwrap();

        let released = Instant::now();
        while ACTIVE.load(Ordering::Acquire) {
            assert!(
                released.elapsed() < Duration::from_secs(5),
                "inventory permit was not released after the scan finished"
            );
            thread::sleep(Duration::from_millis(1));
        }
        let third =
            inventory_with_deadline(&ACTIVE, Duration::from_secs(5), |_, _| DirectoryUsage {
                bytes: Some(42),
                complete: true,
                ..DirectoryUsage::default()
            });
        assert_eq!(third.project.bytes, Some(42));
        assert!(third.project.complete);
    }
}

#[cfg(test)]
mod deadline_acceptance {
    use super::*;
    use crate::{
        AvatarState, ChatState, DiagnosticSnapshotPhase, DiagnosticSnapshotWorkerMessage,
        ResourceSafetySnapshot, StudioTelemetry, run_diagnostic_snapshot_worker,
        runtime_debug_snapshot, write_runtime_diagnostic_snapshot,
    };
    use std::sync::atomic::AtomicUsize;

    fn measured(bytes: u64) -> DirectoryUsage {
        DirectoryUsage {
            bytes: Some(bytes),
            complete: true,
            ..DirectoryUsage::default()
        }
    }

    struct Stall {
        entered: mpsc::Receiver<()>,
        release: mpsc::Sender<()>,
        calls: Arc<AtomicUsize>,
        result: thread::JoinHandle<DirectoryInventory>,
        active: &'static AtomicBool,
    }

    // Each case gets a different guard. A failed test never blocks indefinitely:
    // if the release sender is dropped the receiver completes with disconnect.
    fn blocked_inventory(active: &'static AtomicBool, block_index: usize) -> Stall {
        let (release, wait) = mpsc::channel();
        let (started, entered) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let worker_calls = Arc::clone(&calls);
        let result = thread::spawn(move || {
            inventory_with_deadline(active, Duration::from_millis(270), move |index, _| {
                worker_calls.fetch_add(1, Ordering::AcqRel);
                if index == block_index {
                    let _ = started.send(());
                    let _ = wait.recv();
                }
                measured((index as u64 + 1) * 11)
            })
        });
        Stall {
            entered,
            release,
            calls,
            result,
            active,
        }
    }

    fn wait_released(active: &AtomicBool) {
        let start = Instant::now();
        while active.load(Ordering::Acquire) {
            assert!(start.elapsed() < Duration::from_secs(4));
            thread::sleep(Duration::from_millis(1));
        }
    }

    struct FixtureDir(PathBuf);
    impl FixtureDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "vomora-diagnostic-contract-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for FixtureDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn v0596_deadline_report_is_readable_on_disk_before_stalled_probe_returns() {
        static ACTIVE: AtomicBool = AtomicBool::new(false);
        let stall = blocked_inventory(&ACTIVE, 0);
        stall.entered.recv_timeout(Duration::from_secs(2)).unwrap();
        let inventory = stall.result.join().unwrap();
        assert!(ACTIVE.load(Ordering::Acquire));
        let dir = FixtureDir::new();
        let runtime = runtime_debug_snapshot(
            &StudioTelemetry::default(),
            &ChatState::default(),
            &AvatarState::default(),
        );
        let saved = write_runtime_diagnostic_snapshot(
            &dir.0,
            &ResourceSafetySnapshot::default(),
            &runtime,
            &inventory,
            &[],
            &[],
            &[],
            &[],
            &[],
            0,
            crate::DiagnosticSnapshotContext::default(),
        )
        .unwrap();
        assert_eq!(std::fs::metadata(&saved.path).unwrap().len(), saved.bytes);
        let gz = flate2::read::GzDecoder::new(std::fs::File::open(saved.path).unwrap());
        let report: serde_json::Value = serde_json::from_reader(gz).unwrap();
        for tree in ["project", "cargo_target", "app_support", "runtime_logs"] {
            let row = &report["directory_inventory"][tree];
            assert!(row["bytes"].is_null());
            assert_eq!(row["incomplete_reasons"][0], "inventory_deadline");
        }
        assert!(
            !report
                .to_string()
                .contains(&dir.0.to_string_lossy().to_string())
        );
        stall.release.send(()).unwrap();
        wait_released(stall.active);
    }

    #[test]
    fn v0597_three_finished_trees_survive_deadline_on_fourth() {
        static ACTIVE: AtomicBool = AtomicBool::new(false);
        let stall = blocked_inventory(&ACTIVE, 3);
        stall.entered.recv_timeout(Duration::from_secs(2)).unwrap();
        let result = stall.result.join().unwrap();
        assert_eq!(
            (
                result.project.bytes,
                result.cargo_target.bytes,
                result.app_support.bytes
            ),
            (Some(11), Some(22), Some(33))
        );
        assert!(
            result.project.complete && result.cargo_target.complete && result.app_support.complete
        );
        assert_eq!(result.runtime_logs.bytes, None);
        assert_eq!(
            result.runtime_logs.incomplete_reasons,
            ["inventory_deadline"]
        );
        stall.release.send(()).unwrap();
        wait_released(stall.active);
    }

    #[test]
    fn v0598_unblocking_after_deadline_performs_no_later_tree_probes() {
        static ACTIVE: AtomicBool = AtomicBool::new(false);
        let stall = blocked_inventory(&ACTIVE, 1);
        stall.entered.recv_timeout(Duration::from_secs(2)).unwrap();
        let result = stall.result.join().unwrap();
        assert_eq!(result.project.bytes, Some(11));
        assert_eq!(
            result.cargo_target.incomplete_reasons,
            ["inventory_deadline"]
        );
        assert_eq!(stall.calls.load(Ordering::Acquire), 2);
        stall.release.send(()).unwrap();
        wait_released(stall.active);
        assert_eq!(stall.calls.load(Ordering::Acquire), 2);
    }

    #[test]
    fn v0599_progress_distinguishes_inventory_timeout_from_verified_save() {
        for incomplete in [0, 1] {
            let (sender, receiver) = mpsc::channel();
            let roots = std::array::from_fn(|index| {
                if index < incomplete {
                    unscanned_directory_usage("inventory_deadline", 7_000)
                } else {
                    measured(42)
                }
            });
            run_diagnostic_snapshot_worker(
                &sender,
                Some(PathBuf::from("fixture")),
                move || DirectoryInventory::from_trees(roots),
                |_, inventory| {
                    assert_eq!(inventory.incomplete_count(), incomplete);
                    if incomplete == 0 {
                        Ok(crate::DiagnosticSnapshotSaved {
                            path: PathBuf::from("fixture.json.gz"),
                            bytes: 45,
                            encode_elapsed: Duration::ZERO,
                            publish_elapsed: Duration::ZERO,
                        })
                    } else {
                        Err("fixture write blocked".into())
                    }
                },
            );
            let first = receiver.try_recv().unwrap();
            assert!(matches!(
                first,
                DiagnosticSnapshotWorkerMessage::Progress(DiagnosticSnapshotPhase::Sampling)
            ));
            let DiagnosticSnapshotWorkerMessage::Progress(phase) = receiver.try_recv().unwrap()
            else {
                panic!("missing saving stage");
            };
            assert!(matches!(
                &phase,
                DiagnosticSnapshotPhase::Saving { incomplete_trees, .. } if *incomplete_trees == incomplete
            ));
            let label = phase.label();
            assert!(label.contains("未確定"));
            assert!(!label.contains("保存完了"));
            let DiagnosticSnapshotWorkerMessage::Finished(result) = receiver.try_recv().unwrap()
            else {
                panic!("missing terminal result");
            };
            assert_eq!(result.is_ok(), incomplete == 0);
            assert!(receiver.try_recv().is_err());
        }
    }
}

#[cfg(test)]
mod capacity_policy_tests {
    use super::*;

    #[test]
    fn v0600_unknown_overlapping_and_measured_zero_use_distinct_fields() {
        let unknown =
            DirectoryInventory::from_trees(std::array::from_fn(|_| unavailable_directory_usage()));
        assert!(unknown.ui_summary().contains("未計測"));
        let value = serde_json::to_value(unknown).unwrap();
        assert_eq!(value["measured_trees"], 0);
        assert!(value["total_bytes"].is_null());
        assert_eq!(value["total_bytes_reason"], "no_measurements");
        let count = DirectoryInventory::from_trees([
            DirectoryUsage {
                bytes: Some(0),
                complete: true,
                ..DirectoryUsage::default()
            },
            unavailable_directory_usage(),
            DirectoryUsage {
                bytes: Some(46),
                complete: true,
                ..DirectoryUsage::default()
            },
            DirectoryUsage {
                bytes: Some(46),
                complete: true,
                ..DirectoryUsage::default()
            },
        ]);
        let value = serde_json::to_value(count).unwrap();
        assert_eq!(value["project"]["bytes"], 0);
        assert_eq!(value["measured_trees"], 3);
        assert!(value["total_bytes"].is_null()); // Logs may already be included in app support.
        assert_eq!(value["total_bytes_reason"], "trees_may_overlap");
    }

    #[test]
    fn v0601_four_cargo_precedence_cases_without_real_configuration() {
        let project = Path::new("/fixture/work/a");
        let cases = [
            (Some("env"), Some("alternate"), true, true, true, "env"),
            (None, Some("alternate"), true, true, true, "alternate"),
            (None, None, true, true, true, "legacy"),
            (None, None, false, true, true, "modern"),
        ];
        for (preferred, fallback, legacy, modern, ancestor, expected) in cases {
            let path = cargo_target_with(
                project,
                || Ok(project.into()),
                |key| {
                    match key {
                        "CARGO_TARGET_DIR" => preferred,
                        "CARGO_BUILD_TARGET_DIR" => fallback,
                        "CARGO_HOME" => Some("/fixture/settings/.cargo"),
                        _ => None,
                    }
                    .map(Into::into)
                },
                |path| {
                    let value = match path.to_str().unwrap() {
                        "/fixture/work/a/.cargo/config" if legacy => Some("legacy"),
                        "/fixture/work/a/.cargo/config.toml" if modern => Some("modern"),
                        "/fixture/work/.cargo/config.toml" if ancestor => Some("ancestor"),
                        "/fixture/settings/.cargo/config.toml" => Some("home"),
                        _ => None,
                    };
                    value
                        .map(|v| format!("[build]\ntarget-dir='{v}'"))
                        .ok_or(std::io::ErrorKind::NotFound.into())
                },
            )
            .unwrap();
            assert_eq!(path.file_name().unwrap(), expected);
        }
        let missing_target_in_legacy = cargo_target_with(
            project,
            || Ok(project.into()),
            |_| None,
            |path| match path.to_str().unwrap() {
                "/fixture/work/a/.cargo/config" => Ok(String::new()),
                "/fixture/work/a/.cargo/config.toml" => panic!("legacy sibling precedence ignored"),
                "/fixture/work/.cargo/config.toml" => Ok("[build]\ntarget-dir='ancestor'".into()),
                _ => Err(std::io::ErrorKind::NotFound.into()),
            },
        )
        .unwrap();
        assert_eq!(
            missing_target_in_legacy,
            PathBuf::from("/fixture/work/ancestor")
        );
    }

    #[test]
    fn v0602_same_null_value_explains_shared_vs_unreadable_without_path() {
        let report = |reason| {
            DirectoryInventory::from_trees([
                unavailable_directory_usage(),
                unscanned_directory_usage(reason, 0),
                unavailable_directory_usage(),
                unavailable_directory_usage(),
            ])
        };
        let shared = report("shared_target_not_scanned");
        let unreadable = report("target_config_unreadable");
        assert!(shared.ui_summary().contains("共有ビルド領域は対象外"));
        assert!(unreadable.ui_summary().contains("設定を確認できない"));
        for r in [shared, unreadable] {
            let value = serde_json::to_value(r).unwrap();
            assert!(value["cargo_target"]["bytes"].is_null());
            assert!(!value.to_string().contains("/"));
        }
    }
}
