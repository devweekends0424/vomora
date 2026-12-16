//! Session-scoped, local UTF-8 output for the OBS text-source file reader.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::settings_storage::write_settings_atomically;

const AI_LABEL: &str = "AI（読み上げ済み）";
const MIC_LABEL: &str = "マイク（認識結果）";
const CAPTION_LIFETIME: Duration = Duration::from_secs(5);
const CLEAR_RETRY: Duration = Duration::from_secs(1);
const MAX_CHARS: usize = 160;

#[derive(Default)]
pub(crate) struct ObsCaptions {
    path: Option<PathBuf>,
    pub(crate) enabled: bool,
    pub(crate) file_error: bool,
    pending_ai: Option<String>,
    pending_mic: bool,
    content_present: bool,
    expires: Option<Instant>,
    next_clear_attempt: Option<Instant>,
}

impl ObsCaptions {
    pub(crate) fn from_settings_path(settings_path: Option<PathBuf>) -> Self {
        let path = settings_path
            .as_deref()
            .and_then(Path::parent)
            .map(|root| root.join("OBS Captions").join("vomora-live-caption.txt"));
        let mut state = Self::default();
        state.path = path;
        // On launch do not create a file while disabled. Blank a leftover
        // caption from a previous crash; normal exit already blanks it.
        if let Some(path) = state.path.as_ref() {
            match path.symlink_metadata() {
                Ok(_) => {
                    state.content_present = true;
                    state.discard();
                    state.tick(Instant::now());
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => state.file_error = true,
            }
        }
        state
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.discard();
        if enabled {
            // OBS can select the empty file before any new audio is used.
            self.enabled = self.write("").is_ok();
            self.file_error = !self.enabled;
            if self.enabled {
                self.content_present = false;
                self.next_clear_attempt = None;
            }
        } else {
            self.enabled = false;
            self.tick(Instant::now());
        }
    }

    pub(crate) fn prepare_ai(&mut self, text: &str) {
        self.pending_ai = self.enabled.then(|| caption_line(AI_LABEL, text)).flatten();
    }

    pub(crate) fn finish_ai(&mut self, played: bool) {
        let text = self.pending_ai.take();
        if played && let Some(text) = text {
            self.show(&text);
        }
    }

    pub(crate) fn prepare_microphone(&mut self, armed: bool) {
        self.pending_mic = self.enabled && armed;
    }

    pub(crate) fn finish_microphone(&mut self, transcript: Option<&str>) {
        let allowed = std::mem::take(&mut self.pending_mic);
        if allowed
            && let Some(text) = transcript.and_then(|text| caption_line(MIC_LABEL, text))
        {
            self.show(&text);
        }
    }

    // Keep the signal path synchronous but I/O-free on mute and stop.
    pub(crate) fn discard(&mut self) {
        self.pending_ai = None;
        self.pending_mic = false;
        self.expires = None;
        self.next_clear_attempt = None;
    }

    pub(crate) fn tick(&mut self, now: Instant) {
        if !self.content_present
            || self.expires.is_some_and(|expiry| now < expiry)
            || self.next_clear_attempt.is_some_and(|next| now < next)
        {
            return;
        }
        if self.write("").is_ok() {
            self.content_present = false;
            self.expires = None;
            self.next_clear_attempt = None;
            self.file_error = false;
        } else {
            self.enabled = false;
            self.discard();
            self.file_error = true;
            self.next_clear_attempt = Some(now + CLEAR_RETRY);
        }
    }

    fn show(&mut self, text: &str) {
        if !self.enabled {
            return;
        }
        if self.write(text).is_ok() {
            self.content_present = true;
            self.expires = Some(Instant::now() + CAPTION_LIFETIME);
            self.file_error = false;
        } else {
            self.enabled = false;
            self.discard();
            self.file_error = true;
        }
    }

    fn write(&self, text: &str) -> io::Result<()> {
        let path = self.path.as_ref().ok_or_else(|| io::Error::other("no caption path"))?;
        let dir = path.parent().ok_or_else(|| io::Error::other("no caption folder"))?;
        // Never follow a symlink at the app or caption folder or overwrite a
        // nonregular destination. Use the existing temp+rename writer (0600).
        let app_dir = dir.parent().ok_or_else(|| io::Error::other("no app folder"))?;
        std::fs::create_dir_all(app_dir)?;
        if !app_dir.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("caption app path is not a directory"));
        }
        match dir.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(io::Error::other("caption path is not a directory")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut builder = std::fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                builder.create(dir)?;
            }
            Err(error) => return Err(error),
        }
        match path.symlink_metadata() {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(io::Error::other("caption path is not a regular file")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        write_settings_atomically(path, text.as_bytes()).map_err(io::Error::other)
    }
}

impl Drop for ObsCaptions {
    fn drop(&mut self) {
        if self.content_present {
            let _ = self.write("");
        }
    }
}

fn caption_line(label: &str, text: &str) -> Option<String> {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = normalized.chars()
        .filter(|c| !c.is_control())
        .peekable();
    chars.peek()?;
    let mut line = format!("{label}: ");
    line.extend(chars.by_ref().take(MAX_CHARS));
    if chars.next().is_some() {
        line.push('…');
    }
    Some(line)
}
