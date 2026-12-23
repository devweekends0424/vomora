//! Cheap invalidation evidence, not a content hash or a guarantee of immutability.
use std::{
    fs::{File, Metadata},
    io,
    path::Path,
    time::SystemTime,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    platform: (u64, u64, i64, i64),
}
impl FileStamp {
    fn from_metadata(meta: Metadata) -> io::Result<Self> {
        if !meta.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            platform: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
    pub fn for_path(path: &Path) -> io::Result<Self> {
        Self::from_metadata(std::fs::metadata(path)?)
    }
    pub(crate) fn for_handle(file: &File) -> io::Result<Self> {
        Self::from_metadata(file.metadata()?)
    }
    pub fn is_current(&self, path: &Path) -> bool {
        Self::for_path(path).is_ok_and(|current| current == *self)
    }
}

pub fn reusable_file_pair(
    cached_model: &FileStamp,
    model: &Path,
    cached_tokenizer: Option<&FileStamp>,
    tokenizer: &Path,
) -> bool {
    // Without device/inode/ctime comparison choose a cold load rather than
    // promising the old allocation represents the current file.
    cfg!(unix)
        && cached_model.is_current(model)
        && cached_tokenizer.is_none_or(|stamp| stamp.is_current(tokenizer))
}
