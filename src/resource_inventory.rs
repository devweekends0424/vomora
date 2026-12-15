use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use toml_edit::DocumentMut;

pub(crate) const MAX_DIRECTORY_INVENTORY_DURATION: Duration = Duration::from_millis(1_500);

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
}

pub(crate) fn collect_directory_inventory(
    project_root: &Path,
    app_support: Option<PathBuf>,
    mut progress: impl FnMut(&'static str),
) -> DirectoryInventory {
    let cargo_target = configured_cargo_target_dir(project_root);
    let runtime_logs = app_support.as_ref().map(|path| path.join("logs"));
    progress("容量調査: プロジェクト");
    let project = measure_directory_usage(project_root);
    progress("容量調査: Cargo target");
    let cargo_target = match cargo_target.as_deref() {
        Some(target_dir) => {
            let started_at = Instant::now();
            let target_is_project_local =
                target_dir.strip_prefix(project_root).is_ok_and(|relative| {
                    !relative
                        .components()
                        .any(|component| matches!(component, std::path::Component::ParentDir))
                });
            if !target_is_project_local {
                unscanned_directory_usage("shared_target_not_scanned", elapsed_ms(started_at))
            } else {
                match std::fs::symlink_metadata(target_dir) {
                    Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                        measure_directory_usage(target_dir)
                    }
                    Ok(_) => unscanned_directory_usage(
                        "target_root_not_a_directory",
                        elapsed_ms(started_at),
                    ),
                    Err(_) => unscanned_directory_usage("root_unavailable", elapsed_ms(started_at)),
                }
            }
        }
        None => unavailable_directory_usage(),
    };
    progress("容量調査: App Support");
    let app_support = app_support
        .as_deref()
        .map_or_else(unavailable_directory_usage, measure_directory_usage);
    progress("容量調査: runtime logs");
    let runtime_logs = runtime_logs
        .as_deref()
        .map_or_else(unavailable_directory_usage, measure_directory_usage);
    DirectoryInventory {
        project,
        cargo_target,
        app_support,
        runtime_logs,
        max_entries_per_tree: 10_000,
        max_depth: 12,
        max_duration_ms_per_tree: u64::try_from(MAX_DIRECTORY_INVENTORY_DURATION.as_millis())
            .unwrap_or(u64::MAX),
        symlink_targets_followed: false,
    }
}

fn measure_directory_usage(path: &Path) -> DirectoryUsage {
    const MAX_ENTRIES: usize = 10_000;
    const MAX_DEPTH: usize = 12;
    let started_at = Instant::now();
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
        if started_at.elapsed() >= MAX_DIRECTORY_INVENTORY_DURATION {
            mark_directory_inventory_incomplete(&mut usage, "time_limit");
            break;
        }
        let Ok(entries) = std::fs::read_dir(directory) else {
            mark_directory_inventory_incomplete(&mut usage, "read_error");
            continue;
        };
        for entry in entries {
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
            let Ok(file_type) = entry.file_type() else {
                mark_directory_inventory_incomplete(&mut usage, "file_type_error");
                continue;
            };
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

fn configured_cargo_target_dir(project_root: &Path) -> Option<PathBuf> {
    if let Some(target_dir) =
        std::env::var_os("CARGO_BUILD_TARGET_DIR").or_else(|| std::env::var_os("CARGO_TARGET_DIR"))
    {
        let target_dir = PathBuf::from(target_dir);
        return Some(if target_dir.is_absolute() {
            target_dir
        } else {
            std::env::current_dir().ok()?.join(target_dir)
        });
    }

    let mut directory = Some(project_root);
    while let Some(current) = directory {
        for config_name in ["config.toml", "config"] {
            let config_path = current.join(".cargo").join(config_name);
            match std::fs::read_to_string(&config_path) {
                Ok(contents) => {
                    let document = contents.parse::<DocumentMut>().ok()?;
                    if let Some(target_dir) = document
                        .get("build")
                        .and_then(|build| build.get("target-dir"))
                        .and_then(toml_edit::Item::as_str)
                    {
                        let target_dir = PathBuf::from(target_dir);
                        return Some(if target_dir.is_absolute() {
                            target_dir
                        } else {
                            current.join(target_dir)
                        });
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
        directory = current.parent();
    }

    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")));
    if let Some(cargo_home) = cargo_home {
        let config_path = cargo_home.join("config.toml");
        if let Ok(contents) = std::fs::read_to_string(config_path) {
            let document = contents.parse::<DocumentMut>().ok()?;
            if let Some(target_dir) = document
                .get("build")
                .and_then(|build| build.get("target-dir"))
                .and_then(toml_edit::Item::as_str)
            {
                let target_dir = PathBuf::from(target_dir);
                return Some(if target_dir.is_absolute() {
                    target_dir
                } else {
                    cargo_home.parent().unwrap_or(project_root).join(target_dir)
                });
            }
        }
    }

    Some(project_root.join("target"))
}
