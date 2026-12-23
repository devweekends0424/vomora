use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const APP_BUNDLE_ID: &str = "org.example.aivtuberpreview";

fn instance_lock_path() -> Option<PathBuf> {
    Some(crate::settings_storage::config_path()?.with_file_name(".instance.lock"))
}

fn process_scope(namespace: Option<&str>) -> (String, bool) {
    match namespace {
        Some(namespace) => (format!("{APP_BUNDLE_ID}.{namespace}"), false),
        None => (APP_BUNDLE_ID.to_owned(), true),
    }
}

#[derive(serde::Serialize)]
pub(crate) struct RunningBundleProcess {
    pub(crate) pid: libc::pid_t,
    pub(crate) bundle_path: Option<String>,
    pub(crate) executable_path: Option<String>,
}

/// Held for the entire GUI lifetime so Launch Services and direct bundle
/// launches share the same single-instance boundary. The bundle lookup also
/// catches older app versions that predate this lock file.
pub(crate) struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    pub(crate) fn acquire() -> Result<Self, String> {
        let other_processes = other_running_bundle_processes()?;
        if !other_processes.is_empty() {
            let details = other_processes
                .iter()
                .map(|process| {
                    let path = process
                        .bundle_path
                        .as_deref()
                        .or(process.executable_path.as_deref());
                    match path {
                        Some(path) => format!("PID {}: {path}", process.pid),
                        None => format!("PID {}: パス不明", process.pid),
                    }
                })
                .collect::<Vec<_>>()
                .join("; ");
            return Err(format!(
                "別のvomoraがすでに起動しています ({details})。既存のウィンドウをご利用ください。"
            ));
        }

        let path = instance_lock_path()
            .ok_or_else(|| "ホームディレクトリを特定できません。".to_owned())?;
        Self::acquire_path(&path)
    }

    fn acquire_path(path: &Path) -> Result<Self, String> {
        if let Some(directory) = path.parent() {
            fs::create_dir_all(directory)
                .map_err(|error| format!("単一起動ロックの保存先を準備できません: {error}"))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|error| format!("単一起動ロックを開けません: {error}"))?;

        // SAFETY: flock acts on this open file descriptor; the descriptor stays
        // alive in `InstanceLock` for as long as the GUI event loop runs.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            return Ok(Self { _file: file });
        }

        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            Err("別のvomoraがすでに起動しています。既存のウィンドウをご利用ください。".to_owned())
        } else {
            Err(format!("単一起動ロックを取得できません: {error}"))
        }
    }
}

pub(crate) fn other_running_bundle_processes() -> Result<Vec<RunningBundleProcess>, String> {
    use objc2_app_kit::NSRunningApplication;
    use objc2_foundation::NSString;

    let (bundle_id, include_legacy_scan) = process_scope(crate::settings_storage::instance_namespace());
    let bundle_identifier = NSString::from_str(&bundle_id);
    let applications =
        NSRunningApplication::runningApplicationsWithBundleIdentifier(&bundle_identifier);
    let current_pid = std::process::id() as libc::pid_t;
    let mut other_processes = HashMap::new();
    for index in 0..applications.count() {
        let application = applications.objectAtIndex(index);
        let pid = application.processIdentifier();
        if pid <= 0 {
            return Err(
                "同じBundle IDを持つアプリのPIDを確認できません。重複起動を避けて中止します。"
                    .to_owned(),
            );
        }
        if pid == current_pid {
            continue;
        }
        let bundle_path = application
            .bundleURL()
            .and_then(|url| url.path())
            .map(|path| path.to_string());
        let executable_path = application
            .executableURL()
            .and_then(|url| url.path())
            .map(|path| path.to_string());
        other_processes.insert(
            pid,
            RunningBundleProcess {
                pid,
                bundle_path,
                executable_path,
            },
        );
    }

    if !include_legacy_scan {
        // An explicitly namespaced candidate uses its own Launch Services
        // identity and a cooperating lock in its own data directory.
        let mut processes: Vec<_> = other_processes.into_values().collect();
        processes.sort_unstable_by_key(|process| process.pid);
        return Ok(processes);
    }

    // Launch Services may omit older or unregistered bundles. Cross-check
    // executable paths so a running AIVTuber process cannot be missed merely
    // because its application record is absent from that API's results.
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        false,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    for (pid, process) in system.processes() {
        let process_pid = pid.as_u32() as libc::pid_t;
        if process_pid == current_pid {
            continue;
        }
        let executable = process.exe().map(Path::to_path_buf);
        let executable_name = executable
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str());
        if !process
            .name()
            .to_string_lossy()
            .eq_ignore_ascii_case("aivtuber")
            && !executable_name.is_some_and(|name| name.eq_ignore_ascii_case("aivtuber"))
        {
            continue;
        }
        let executable_path = executable
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        let bundle_path = executable
            .as_deref()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .and_then(Path::parent)
            .filter(|path| path.extension().is_some_and(|extension| extension == "app"))
            .map(|path| path.to_string_lossy().into_owned());
        other_processes
            .entry(process_pid)
            .or_insert_with(|| RunningBundleProcess {
                pid: process_pid,
                bundle_path,
                executable_path,
            });
    }

    let mut other_processes = other_processes.into_values().collect::<Vec<_>>();
    other_processes.sort_unstable_by_key(|process| process.pid);
    Ok(other_processes)
}

/// Observe the existing single-instance lock without creating the file.
/// `held` is positive evidence that a cooperating app instance is alive;
/// `available` or `missing` cannot rule out a legacy app that predates flock.
pub(crate) fn inspect_instance_lock() -> &'static str {
    let Some(path) = instance_lock_path() else {
        return "unknown";
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return "missing",
        Err(_) => return "unknown",
    };

    // SAFETY: this short-lived descriptor is used only to attempt and release
    // a non-blocking advisory lock; it is never stored or written to.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        "available"
    } else if io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock {
        "held"
    } else {
        "unknown"
    }
}

#[cfg(test)]
fn other_running_process_ids(
    current_pid: libc::pid_t,
    running_pids: impl IntoIterator<Item = libc::pid_t>,
) -> Result<Vec<libc::pid_t>, String> {
    let mut other_pids = Vec::new();
    for pid in running_pids {
        if pid <= 0 {
            return Err(
                "同じBundle IDを持つアプリのPIDを確認できません。重複起動を避けて中止します。"
                    .to_owned(),
            );
        }
        if pid != current_pid {
            other_pids.push(pid);
        }
    }
    Ok(other_pids)
}

#[cfg(test)]
mod tests {
    use super::{InstanceLock, other_running_process_ids};
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn lock_rejects_a_second_owner_and_releases_on_drop() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after Unix epoch")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "aivtuber-instance-lock-{}-{unique}",
            std::process::id()
        ));
        let path: PathBuf = directory.join(".instance.lock");

        let first = InstanceLock::acquire_path(&path).expect("first owner should acquire lock");
        let second = InstanceLock::acquire_path(&path);
        assert!(second.is_err(), "second owner must be refused");

        drop(first);
        let third = InstanceLock::acquire_path(&path)
            .expect("lock should become available after owner exits");
        drop(third);
        fs::remove_dir_all(directory).expect("remove only this test's unique temp directory");
    }

    #[test]
    fn process_inventory_ignores_self_and_detects_legacy_instances() {
        assert_eq!(
            other_running_process_ids(700, [700, 701, 702]).unwrap(),
            vec![701, 702]
        );
        assert!(other_running_process_ids(700, [700, -1]).is_err());
    }
}

#[cfg(test)]
#[test]
fn explicit_named_build_has_own_bundle_scope_and_no_legacy_scan() {
    assert_eq!(process_scope(None), (APP_BUNDLE_ID.to_owned(), true));
    assert_eq!(
        process_scope(Some("latency-test")),
        ("org.example.aivtuberpreview.latency-test".to_owned(), false),
    );
}
