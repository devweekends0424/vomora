//! Read-only inventory of writer-owned partial names.
use std::{fs, io, path::Path};

const ENTRY_LIMIT: usize = 4096;
const NAME_LIMIT: usize = 32;

#[derive(Debug, Default)]
pub(super) struct Inventory {
    pub(super) names: Vec<String>,
    pub(super) capped: bool,
}

fn owned_partial(name: &str) -> bool {
    name.strip_prefix("avatar-")
        .and_then(|rest| rest.strip_suffix(".avi.partial"))
        .is_some_and(|stamp| {
            (1..=39).contains(&stamp.len())
                && stamp.bytes().all(|byte| byte.is_ascii_digit())
                && (stamp.len() == 1 || !stamp.starts_with('0'))
                && stamp.parse::<u128>().is_ok()
        })
}

pub(super) fn inspect(dir: &Path) -> io::Result<Inventory> {
    match fs::symlink_metadata(dir) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(io::Error::other("not a directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Inventory::default()),
        Err(error) => return Err(error),
    }
    let mut result = Inventory::default();
    for (index, entry) in fs::read_dir(dir)?.enumerate() {
        if index >= ENTRY_LIMIT {
            result.capped = true;
            break;
        }
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| owned_partial(name)) else {
            continue;
        };
        if !entry.file_type()?.is_file() {
            continue;
        }
        if result.names.len() >= NAME_LIMIT {
            result.capped = true;
            break;
        }
        result.names.push(name.to_owned());
    }
    result.names.sort_unstable();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicU32, Ordering},
        time::SystemTime,
    };

    #[test]
    fn v0569_inventory_leaves_final_and_partial_bytes_unchanged() {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "vomora-partials-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let files = [
            ("avatar-143.avi", b"final bytes".as_slice()),
            ("avatar-144.avi.partial", b"known partial".as_slice()),
            (
                "avatar-not-a-timestamp.avi.partial",
                b"other partial".as_slice(),
            ),
            ("avatar-145.mov.partial", b"other format".as_slice()),
        ];
        for (name, bytes) in files {
            fs::write(root.join(name), bytes).unwrap();
        }
        fs::create_dir(root.join("avatar-146.avi.partial")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("avatar-143.avi", root.join("avatar-147.avi.partial"))
                .unwrap();
        }
        let report = inspect(&root).unwrap();
        assert_eq!(report.names, ["avatar-144.avi.partial"]);
        assert!(!report.capped);
        for (name, bytes) in files {
            assert_eq!(fs::read(root.join(name)).unwrap(), bytes);
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn v0570_only_confirmed_inactive_marker_owned_partial_can_be_quarantined() {
        let root = std::env::temp_dir().join(format!(
            "vomora-quarantine-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let final_file = root.join("avatar-90.avi");
        let unknown = root.join("avatar-91.bin.partial");
        let ambiguous = root.join("avatar-92.avi.partial");
        fs::write(&final_file, b"final marker").unwrap();
        fs::write(&unknown, b"unrecognized").unwrap();
        fs::write(&ambiguous, b"missing receipt").unwrap();
        for name in [
            "avatar-90.avi",
            "avatar-91.bin.partial",
            "avatar-92.avi.partial",
            "../avatar-90.avi",
        ] {
            assert!(quarantine(&root, name, false).is_err());
        }
        std::os::unix::fs::symlink("avatar-90.avi", root.join("avatar-93.avi.partial")).unwrap();
        assert!(quarantine(&root, "avatar-93.avi.partial", false).is_err());
        let name = "avatar-94.avi.partial";
        let source = root.join(name);
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&source)
            .unwrap();
        let (hold, proof) = protect_active(&file, &source).unwrap();
        fs::write(&source, b"owned bytes").unwrap();
        assert!(quarantine(&root, name, true).is_err());
        assert!(quarantine(&root, name, false).is_err());
        drop(file);
        drop(hold);
        let target_dir = root.join("partial-quarantine");
        fs::create_dir(&target_dir).unwrap();
        let target = target_dir.join(name);
        fs::write(&target, b"do not overwrite").unwrap();
        assert!(quarantine(&root, name, false).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"do not overwrite");
        fs::remove_file(&target).unwrap();
        quarantine(&root, name, false).unwrap();
        assert!(!source.exists() && proof.is_file());
        assert_eq!(fs::read(target).unwrap(), b"owned bytes");
        assert_eq!(fs::read(final_file).unwrap(), b"final marker");
        assert_eq!(fs::read(unknown).unwrap(), b"unrecognized");
        assert_eq!(fs::read(ambiguous).unwrap(), b"missing receipt");
    }
}

#[cfg(target_os = "macos")]
fn ownership_receipt(file: &fs::File) -> io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok(format!("vomora-partial-v1 {} {}\n", meta.dev(), meta.ino()))
}

/// Both ends must cooperate with the marker and file-lock protocol. No
/// marker is ever synthesized for an older or otherwise ambiguous file.
#[cfg(target_os = "macos")]
pub(super) fn protect_active(
    file: &fs::File,
    path: &Path,
) -> io::Result<(fs::File, std::path::PathBuf)> {
    use std::io::Write;
    file.try_lock().map_err(io::Error::other)?;
    let held = file.try_clone()?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::other("invalid partial name"))?;
    if !owned_partial(name) {
        return Err(io::Error::other("invalid partial name"));
    }
    let proof = ownership_receipt(file)?;
    let receipt = path.with_file_name(format!("{name}.owner-v1"));
    let mut created = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&receipt)?;
    if let Err(error) = created
        .write_all(proof.as_bytes())
        .and_then(|_| created.sync_all())
    {
        let _ = fs::remove_file(&receipt);
        return Err(error);
    }
    Ok((held, receipt))
}

#[cfg(target_os = "macos")]
pub(super) fn quarantine(dir: &Path, name: &str, active: bool) -> io::Result<()> {
    use std::{
        ffi::CString,
        io::Read,
        os::unix::{
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawFd,
        },
    };
    if active || !owned_partial(name) {
        return Err(io::Error::other("active or invalid recording"));
    }
    let open_dir = |path: &Path| {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(path)
    };
    let source_dir = open_dir(dir)?;
    let path = dir.join(name);
    let source = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)?;
    let meta = source.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::Error::other("not an unlinked partial"));
    }
    source.try_lock().map_err(io::Error::other)?;
    let mut proof = Vec::new();
    let receipt_path = dir.join(format!("{name}.owner-v1"));
    let receipt = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(receipt_path)?;
    let receipt_meta = receipt.metadata()?;
    if !receipt_meta.is_file() || receipt_meta.uid() != meta.uid() || receipt_meta.nlink() != 1 {
        return Err(io::Error::other("ambiguous partial ownership"));
    }
    receipt.take(128).read_to_end(&mut proof)?;
    if proof != ownership_receipt(&source)?.as_bytes() {
        return Err(io::Error::other("ambiguous partial ownership"));
    }
    let final_name = dir.join(name.strip_suffix(".partial").unwrap());
    match fs::symlink_metadata(final_name) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        _ => {
            return Err(io::Error::other(
                "a matching final file exists or could not be checked",
            ));
        }
    }
    let destination_path = dir.join("partial-quarantine");
    let mut builder = fs::DirBuilder::new();
    use std::os::unix::fs::DirBuilderExt;
    builder.mode(0o700);
    match builder.create(&destination_path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let destination = open_dir(&destination_path)?;
    let found = fs::symlink_metadata(&path)?;
    if !found.is_file()
        || found.ino() != meta.ino()
        || found.dev() != meta.dev()
        || found.nlink() != 1
    {
        return Err(io::Error::other("partial changed during confirmation"));
    }
    let name = CString::new(name)?;
    // SAFETY: both directory handles and the NUL-terminated basename remain
    // live. RENAME_EXCL refuses to replace any existing destination entry.
    let result = unsafe {
        libc::renameatx_np(
            source_dir.as_raw_fd(),
            name.as_ptr(),
            destination.as_raw_fd(),
            name.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    // The ownership receipt is retained as provenance. Nothing is unlinked.
    Ok(())
}
