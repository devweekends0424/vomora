//! Session-scoped, local UTF-8 output for the OBS text-source file reader.

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32},
};
use std::time::{Duration, Instant};

mod writer;

use crate::settings_storage::write_settings_atomically_if;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use writer::{Kind, Writer};

const AI_LABEL: &str = "AI（読み上げ済み）";
const MIC_LABEL: &str = "マイク（認識結果）";
const CAPTION_LIFETIME: Duration = Duration::from_secs(5);
const CLEAR_RETRY: Duration = Duration::from_secs(1);
// A full-width Japanese glyph consumes two of these estimated cells.
const LINE_CELLS: usize = 56;
const MAX_LINE_SCALARS: usize = 112;
const MAX_LABEL: usize = 15;
const MAX_AI_PAGES: usize = 32;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum CaptionTiming {
    #[default]
    AfterPlayback,
    PlaybackStart,
}

/// A fresh signal clock is allocated for each speech worker. Retaining the
/// Arc prevents reuse of its address while any caption can still own it.
#[derive(Clone, Debug)]
pub(crate) struct PlaybackId(Arc<AtomicU32>);

impl PlaybackId {
    pub(crate) fn from_clock(clock: &Arc<AtomicU32>) -> Self {
        Self(Arc::clone(clock))
    }
}

impl PartialEq for PlaybackId {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for PlaybackId {}

#[derive(Clone, Debug)]
pub(crate) struct MicRequestId(Arc<AtomicBool>);

impl MicRequestId {
    pub(crate) fn from_cancel(cancel: &Arc<AtomicBool>) -> Self {
        Self(Arc::clone(cancel))
    }
}

impl PartialEq for MicRequestId {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for MicRequestId {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LocalOffClear {
    #[default]
    NotRequested,
    Pending(Instant),
    AlreadyEmpty,
    Written(Duration),
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    Ai(PlaybackId),
    Microphone(MicRequestId),
}

struct PendingAi {
    id: PlaybackId,
    pages: VecDeque<String>,
    timing: CaptionTiming,
    published: bool,
}

struct FrameCandidate {
    source: Source,
    text: String,
}

#[derive(Default)]
pub(crate) struct ObsCaptions {
    path: Option<PathBuf>,
    writer: Option<Writer>,
    outstanding: Option<(u64, Kind)>,
    writer_unavailable: bool,
    pub(crate) enabled: bool,
    pub(crate) file_error: bool,
    timing: CaptionTiming,
    // Derived default zero represents the conventional two lines.
    maximum_lines: u8,
    pending_ai: Option<PendingAi>,
    queued_ai: Option<(PlaybackId, VecDeque<String>)>,
    visible_source: Option<Source>,
    pending_mic: Option<MicRequestId>,
    in_frame: bool,
    frame_candidate: Option<FrameCandidate>,
    off_clear: LocalOffClear,
    content_present: bool,
    expires: Option<Instant>,
    next_clear_attempt: Option<Instant>,
}

impl ObsCaptions {
    pub(crate) fn from_settings_path(settings_path: Option<PathBuf>) -> Self {
        Self::open_at(settings_path, true)
    }

    #[cfg(test)]
    pub(crate) fn fixture_from_settings_path(settings_path: Option<PathBuf>) -> Self {
        Self::open_at(settings_path, false)
    }

    fn open_at(settings_path: Option<PathBuf>, background: bool) -> Self {
        let path = settings_path
            .as_deref()
            .and_then(Path::parent)
            .map(|root| root.join("OBS Captions").join("vomora-live-caption.txt"));
        let mut state = Self::default();
        state.path = path;
        if background {
            if let Some(path) = state.path.clone() {
                match Writer::spawn(path) {
                    Ok(writer) => {
                        state.writer = Some(writer);
                        state.content_present = true; // Unknown until the worker checks.
                        state.schedule(Kind::Startup, String::new());
                    }
                    Err(_) => {
                        state.file_error = true;
                        state.writer_unavailable = true;
                    }
                }
            }
            return state;
        }
        // Deterministic in-process fixture path; the production initializer
        // performs its startup existence check and cleanup only on the worker.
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
        self.set_enabled_at(enabled, Instant::now());
    }

    fn set_enabled_at(&mut self, enabled: bool, now: Instant) {
        self.discard_memory();
        if self.writer_unavailable {
            return;
        }
        if self.writer.is_some() {
            self.enabled = false;
            if enabled {
                self.off_clear = LocalOffClear::NotRequested;
                self.schedule(Kind::Enable, String::new());
            } else if self.content_present || self.outstanding.is_some() {
                if !matches!(self.off_clear, LocalOffClear::Pending(_)) {
                    self.off_clear = LocalOffClear::Pending(now);
                }
                self.schedule(Kind::Clear, String::new());
            } else {
                self.off_clear = LocalOffClear::AlreadyEmpty;
            }
            return;
        }
        if enabled {
            self.off_clear = LocalOffClear::NotRequested;
            // OBS can select the empty file before any new audio is used.
            self.enabled = self.write("").is_ok();
            self.file_error = !self.enabled;
            if self.enabled {
                self.content_present = false;
                self.visible_source = None;
                self.next_clear_attempt = None;
            }
        } else {
            self.enabled = false;
            if self.content_present {
                if !matches!(self.off_clear, LocalOffClear::Pending(_)) {
                    self.off_clear = LocalOffClear::Pending(now);
                }
            } else {
                self.off_clear = LocalOffClear::AlreadyEmpty;
            }
            self.tick(now);
        }
    }

    pub(crate) fn activation_pending(&self) -> bool {
        self.outstanding
            .is_some_and(|(_, kind)| kind == Kind::Enable)
    }

    fn schedule(&mut self, kind: Kind, text: String) {
        if let Some(writer) = self.writer.as_ref() {
            self.outstanding = Some((writer.submit(kind, text), kind));
        }
    }

    fn apply_receipt(&mut self, receipt: writer::Receipt) {
        if self.outstanding != Some((receipt.stamp, receipt.kind)) {
            return;
        }
        self.outstanding = None;
        if receipt.result.is_err() {
            self.enabled = false;
            self.discard_memory();
            self.file_error = true;
            self.content_present = true; // A previous file may still be visible.
            self.next_clear_attempt = Some(receipt.completed + CLEAR_RETRY);
            return;
        }
        self.file_error = false;
        self.next_clear_attempt = None;
        if receipt.kind == Kind::Text {
            self.content_present = true;
            self.expires = Some(receipt.completed + CAPTION_LIFETIME);
        } else {
            self.content_present = false;
            self.visible_source = None;
            self.expires = None;
            if receipt.kind == Kind::Enable {
                self.enabled = true;
            }
            if let LocalOffClear::Pending(start) = self.off_clear {
                self.off_clear =
                    LocalOffClear::Written(receipt.completed.saturating_duration_since(start));
            }
        }
    }

    pub(crate) fn local_off_clear(&self) -> LocalOffClear {
        self.off_clear
    }

    pub(crate) fn begin_frame(&mut self) {
        self.in_frame = true;
    }

    pub(crate) fn timing(&self) -> CaptionTiming {
        self.timing
    }

    pub(crate) fn set_timing(&mut self, timing: CaptionTiming) {
        self.timing = timing;
    }

    pub(crate) fn line_limit(&self) -> u8 {
        match self.maximum_lines {
            1..=3 => self.maximum_lines,
            _ => 2,
        }
    }

    pub(crate) fn set_line_limit(&mut self, limit: u8) {
        self.maximum_lines = limit.clamp(1, 3);
    }

    pub(crate) fn prepare_ai(&mut self, id: PlaybackId, text: &str) {
        let label = if self.timing == CaptionTiming::PlaybackStart {
            "AI（読み上げ本文）"
        } else {
            AI_LABEL
        };
        self.prepare_ai_label(id, label, text);
    }

    pub(crate) fn prepare_dialogue(&mut self, id: PlaybackId, speaker: &str, text: &str) {
        self.prepare_ai_label(id, &format!("話者 {speaker}"), text);
    }

    fn prepare_ai_label(&mut self, id: PlaybackId, label: &str, text: &str) {
        self.queued_ai = None;
        self.pending_ai = None;
        if self.enabled {
            let pages = caption_pages(label, text, self.line_limit());
            if !pages.is_empty() {
                self.pending_ai = Some(PendingAi {
                    id,
                    pages,
                    timing: self.timing,
                    published: false,
                });
            }
        }
    }

    pub(crate) fn observe_playback_start(&mut self, id: &PlaybackId, now: Instant) {
        if !self.pending_ai.as_ref().is_some_and(|p| p.id == *id) {
            return;
        }
        let mut pending = self.pending_ai.take().unwrap();
        if pending.timing == CaptionTiming::PlaybackStart && !pending.published {
            if let Some(page) = pending.pages.pop_front() {
                pending.published = self.show(Source::Ai(id.clone()), &page, now);
            }
        }
        if self.enabled {
            self.pending_ai = Some(pending);
        }
    }

    pub(crate) fn finish_ai(&mut self, id: &PlaybackId, played: bool, now: Instant) {
        if !self.pending_ai.as_ref().is_some_and(|p| p.id == *id) {
            return;
        }
        let mut pending = self.pending_ai.take().unwrap();
        let source = Source::Ai(id.clone());
        if !played {
            // Clear only this worker's already visible start-mode caption.
            if pending.published {
                if self
                    .frame_candidate
                    .as_ref()
                    .is_some_and(|candidate| candidate.source == source)
                {
                    self.frame_candidate = None;
                }
                if self.visible_source.as_ref() == Some(&source) {
                    self.expire_current();
                }
            }
            return;
        }
        if pending.timing == CaptionTiming::AfterPlayback {
            if let Some(page) = pending.pages.pop_front() {
                if !self.show(source, &page, now) {
                    return;
                }
            }
        } else if !pending.published
            || self.frame_candidate.as_ref().map_or_else(
                || matches!(&self.visible_source, Some(Source::Microphone(_))),
                |candidate| matches!(&candidate.source, Source::Microphone(_)),
            )
        {
            // Terminal without an actual start observation is not a start.
            // Do not displace a newer microphone result with queued pages.
            return;
        }
        if !pending.pages.is_empty() {
            self.queued_ai = Some((pending.id, pending.pages));
        }
    }

    pub(crate) fn prepare_microphone(&mut self, id: Option<MicRequestId>) {
        self.pending_mic = if self.enabled { id } else { None };
        // A superseded mic's staged result does not survive a new request.
        if self
            .frame_candidate
            .as_ref()
            .is_some_and(|c| matches!(c.source, Source::Microphone(_)))
        {
            self.frame_candidate = None;
        }
    }

    pub(crate) fn finish_microphone(
        &mut self,
        id: &MicRequestId,
        transcript: Option<&str>,
        now: Instant,
    ) {
        if self.pending_mic.as_ref() != Some(id) {
            return;
        }
        self.pending_mic = None;
        if let Some(text) =
            transcript.and_then(|text| caption_lines(MIC_LABEL, text, self.line_limit()))
        {
            self.queued_ai = None;
            self.show(Source::Microphone(id.clone()), &text, now);
        } else if matches!(&self.visible_source, Some(Source::Microphone(_))) {
            // No write of an error, silence, or a cancelled transcript.
            // Only the current mic can clear superseded mic content.
            self.expire_current();
        }
    }

    fn expire_current(&mut self) {
        self.expires = None;
        if self.writer.is_some() {
            self.schedule(Kind::Clear, String::new());
        }
    }

    // Invalidate pending captions immediately; mute and stop enqueue, never write here.
    pub(crate) fn discard(&mut self) {
        self.discard_memory();
        if self.writer.is_some()
            && (self.content_present || self.outstanding.is_some())
            && !self
                .outstanding
                .is_some_and(|(_, kind)| matches!(kind, Kind::Clear | Kind::Startup))
        {
            self.schedule(Kind::Clear, String::new());
        }
    }

    fn discard_memory(&mut self) {
        self.pending_ai = None;
        self.queued_ai = None;
        self.pending_mic = None;
        self.frame_candidate = None;
        self.expires = None;
        self.next_clear_attempt = None;
    }

    pub(crate) fn tick(&mut self, now: Instant) {
        self.in_frame = false;
        if let Some(receipt) = self.writer.as_ref().and_then(Writer::take_receipt) {
            self.apply_receipt(receipt);
        }
        if let Some(candidate) = self.frame_candidate.take() {
            if matches!(candidate.source, Source::Microphone(_)) {
                self.queued_ai = None;
            }
            self.write_visible(candidate.source, &candidate.text, now);
        }
        // Expiration is anchored to the write receipt, not the enqueue time.
        if self.outstanding.is_some() {
            return;
        }
        if self.enabled && self.expires.is_none_or(|expiry| now >= expiry) {
            if let Some((id, mut pages)) = self.queued_ai.take() {
                if let Some(page) = pages.pop_front() {
                    let shown = self.show(Source::Ai(id.clone()), &page, now);
                    if shown && !pages.is_empty() {
                        self.queued_ai = Some((id, pages));
                    }
                    return;
                }
            }
        }
        if !self.content_present
            || self.expires.is_some_and(|expiry| now < expiry)
            || self.next_clear_attempt.is_some_and(|next| now < next)
        {
            return;
        }
        if self.writer.is_some() {
            self.schedule(Kind::Clear, String::new());
            return;
        }
        if self.write("").is_ok() {
            if let LocalOffClear::Pending(start) = self.off_clear {
                self.off_clear = LocalOffClear::Written(now.saturating_duration_since(start));
            }
            self.content_present = false;
            self.visible_source = None;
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

    fn show(&mut self, source: Source, text: &str, now: Instant) -> bool {
        if self.in_frame && self.enabled {
            // One write per frame; a mic result wins an AI tie regardless of arrival order.
            if matches!(source, Source::Ai(_))
                && self
                    .frame_candidate
                    .as_ref()
                    .is_some_and(|c| matches!(c.source, Source::Microphone(_)))
            {
                return false;
            }
            self.frame_candidate = Some(FrameCandidate {
                source,
                text: text.to_owned(),
            });
            return true;
        }
        self.write_visible(source, text, now)
    }

    fn write_visible(&mut self, source: Source, text: &str, now: Instant) -> bool {
        if !self.enabled {
            return false;
        }
        if self.writer.is_some() {
            self.visible_source = Some(source);
            self.content_present = true;
            self.expires = None;
            self.schedule(Kind::Text, text.to_owned());
            return true;
        }
        if self.write(text).is_ok() {
            self.content_present = true;
            self.visible_source = Some(source);
            self.expires = Some(now + CAPTION_LIFETIME);
            self.file_error = false;
            true
        } else {
            self.enabled = false;
            self.discard();
            self.file_error = true;
            false
        }
    }

    fn write(&self, text: &str) -> io::Result<()> {
        let path = self
            .path
            .as_ref()
            .ok_or_else(|| io::Error::other("no caption path"))?;
        write_caption(path, text, false, &|| true)
    }
}

fn write_caption(
    path: &Path,
    text: &str,
    existing_only: bool,
    current: &dyn Fn() -> bool,
) -> io::Result<()> {
    if !current() {
        return Ok(());
    }
    if existing_only {
        match path.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
            Ok(_) => {}
        }
    }
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("no caption folder"))?;
    // Never follow a symlink at the app or caption folder or overwrite a
    // nonregular destination. Use the existing temp+rename writer (0600).
    let app_dir = dir
        .parent()
        .ok_or_else(|| io::Error::other("no app folder"))?;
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
    write_settings_atomically_if(path, text.as_bytes(), current).map_err(io::Error::other)
}

impl Drop for ObsCaptions {
    fn drop(&mut self) {
        if self.writer.is_none() && !self.writer_unavailable && self.content_present {
            let _ = self.write("");
        }
    }
}

pub(super) fn dialogue_speaker_label(slot: usize, name: &str) -> String {
    let name = normalize_caption(name, MAX_LABEL + 1).replace([':', '：'], "");
    let slot = slot.max(1);
    if name.is_empty() {
        slot.to_string()
    } else {
        format!("{slot}・{name}")
    }
}

// Retain at most one complete cluster past the visible code-point budget.
fn normalize_caption(text: &str, limit: usize) -> String {
    let mut normalized = String::new();
    let mut pending_space = false;
    let mut used = 0;
    for cluster in text.graphemes(true) {
        if cluster.chars().all(char::is_whitespace) {
            pending_space |= !normalized.is_empty();
            continue;
        }
        let filtered: String = cluster.chars().filter(|&c| !c.is_control()
            && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
            .take(limit.saturating_add(1)).collect();
        if filtered.is_empty() {
            continue;
        }
        if used >= limit {
            break;
        }
        if pending_space && used + 1 < limit {
            normalized.push(' ');
            used += 1;
        }
        let width = filtered.chars().count();
        if width > limit {
            // Arbitrarily large single graphemes cannot fit even on an empty page.
            normalized.push('…');
            break;
        }
        normalized.push_str(&filtered);
        used += width;
        pending_space = false;
    }
    normalized
}

fn codepoint_boundaries(text: &str) -> Vec<bool> {
    let mut flags = vec![false; text.chars().count() + 1];
    flags[0] = true;
    let mut end = 0;
    for cluster in text.graphemes(true) {
        end += cluster.chars().count();
        flags[end] = true;
    }
    flags
}

fn caption_pages(label: &str, text: &str, limit: u8) -> VecDeque<String> {
    let mut pages = VecDeque::new();
    let capacity = MAX_LINE_SCALARS * usize::from(limit.clamp(1, 3));
    for paragraph in text.lines() {
        let normalized = normalize_caption(paragraph, MAX_AI_PAGES * capacity + 1);
        let chars: Vec<char> = normalized.chars().collect();
        let boundaries = codepoint_boundaries(&normalized);
        let mut start = 0;
        while start < chars.len() {
            if pages.len() == MAX_AI_PAGES {
                *pages.back_mut().unwrap() = caption_lines(label, "…", limit).unwrap();
                return pages;
            }
            let mut end = (start + capacity).min(chars.len());
            while end > start && (!boundaries[end] || splits_percent_escape(&chars, end)) {
                end -= 1;
            }
            if end == start {
                return pages;
            }
            loop {
                let part: String = chars[start..end].iter().collect();
                let Some((page, clipped)) = caption_layout(label, &part, limit) else {
                    break;
                };
                if !clipped {
                    pages.push_back(page);
                    break;
                }
                // A clipped layout ends before the input cursor. Reduce
                // the proposed prefix and reflow instead of dropping text.
                if end <= start + 1 {
                    return pages;
                }
                end -= 1;
                while end > start && (!boundaries[end] || splits_percent_escape(&chars, end)) {
                    end -= 1;
                }
                if end == start {
                    // Cannot fit this complete cluster on a labeled page.
                    pages.push_back(caption_lines(label, "…", limit).unwrap());
                    end = (start + 1..=chars.len()).find(|&n| boundaries[n]).unwrap();
                    break;
                }
            }
            start = end;
            while start < chars.len() && chars[start].is_whitespace() {
                start += 1;
            }
        }
    }
    pages
}

fn caption_lines(label: &str, text: &str, limit: u8) -> Option<String> {
    caption_layout(label, text, limit).map(|(text, _)| text)
}

/// Estimated terminal-style cells, not glyph measurements in the OBS font.
fn estimated_cells(text: &str) -> usize {
    text.graphemes(true)
        .map(|cluster| cluster.width_cjk())
        .sum()
}

fn splits_percent_escape(chars: &[char], end: usize) -> bool {
    // The string is never interpreted or loaded as a URL. This is a
    // line-layout guard for local text such as “%2F”.
    let hex = |index: usize| chars.get(index).is_some_and(char::is_ascii_hexdigit);
    (end >= 1 && chars[end - 1] == '%' && hex(end) && hex(end + 1))
        || (end >= 2 && chars[end - 2] == '%' && hex(end - 1) && hex(end))
}

fn caption_layout(label: &str, text: &str, limit: u8) -> Option<(String, bool)> {
    let limit = usize::from(limit.clamp(1, 3));
    let input_cap = MAX_LINE_SCALARS * limit;
    let text = normalize_caption(text, input_cap + 1);
    if text.is_empty() {
        return None;
    }
    let mut label = normalize_caption(label, MAX_LABEL + 1);
    if label.chars().count() > MAX_LABEL {
        let mut width = 0;
        label = label
            .graphemes(true)
            .take_while(|cluster| {
                width += cluster.chars().count();
                width < MAX_LABEL
            })
            .collect::<String>()
            + "…";
    }
    let full = format!("{label}: {text}");
    let chars: Vec<_> = full.chars().collect();
    let mut cumulative = vec![None; chars.len() + 1];
    cumulative[0] = Some(0usize);
    let mut boundary = 0;
    let mut total = 0;
    for cluster in full.graphemes(true) {
        boundary += cluster.chars().count();
        total += cluster.width_cjk();
        cumulative[boundary] = Some(total);
    }
    let mut rendered = String::new();
    let mut start = 0;
    for line in 0..limit {
        if start >= chars.len() {
            break;
        }
        if line > 0 {
            rendered.push('\n');
        }
        let origin = cumulative[start].expect("line starts at a grapheme boundary");
        let remaining_scalars = chars.len() - start;
        let remaining = total - origin;
        if remaining <= LINE_CELLS
            && remaining_scalars <= MAX_LINE_SCALARS
            && (text.chars().count() <= input_cap || line + 1 < limit)
        {
            rendered.extend(chars[start..].iter());
            return Some((rendered, text.chars().count() > input_cap));
        }

        let last = line + 1 == limit;
        let width_budget = if last {
            LINE_CELLS - estimated_cells("…")
        } else {
            LINE_CELLS
        };
        let scalar_budget = if last {
            MAX_LINE_SCALARS - 1
        } else {
            MAX_LINE_SCALARS
        };
        let upper = (start + scalar_budget).min(chars.len());
        let admissible = |end: usize| {
            cumulative[end].is_some_and(|cells| cells - origin <= width_budget)
                && !splits_percent_escape(&chars, end)
        };
        let stable = |end: usize| {
            let following = chars[end..].iter().find(|c| !c.is_whitespace());
            !no_line_end(chars[end - 1]) && !following.is_some_and(|&c| no_line_start(c))
        };
        let choices = (start + 1..=upper).rev();
        let end = if last {
            choices.clone().find(|&end| {
                admissible(end) && !chars[end - 1].is_whitespace() && !no_line_end(chars[end - 1])
            })
        } else {
            choices
                .clone()
                .find(|&end| {
                    admissible(end)
                        && stable(end)
                        && cumulative[end].unwrap() - origin >= LINE_CELLS / 2
                        && (chars.get(end).is_some_and(|c| c.is_whitespace())
                            || "。？！、/&=".contains(chars[end - 1]))
                })
                .or_else(|| choices.clone().find(|&end| admissible(end) && stable(end)))
        }
        .or_else(|| choices.clone().find(|&end| admissible(end)));

        if let Some(end) = end {
            rendered.extend(chars[start..end].iter());
            if last {
                rendered.push('…');
                return Some((rendered, true));
            }
            start = end;
            // Advance only through complete whitespace graphemes.
            while start < chars.len() {
                let next = (start + 1..=chars.len())
                    .find(|&n| cumulative[n].is_some())
                    .unwrap();
                if !chars[start..next].iter().all(|c| c.is_whitespace()) {
                    break;
                }
                start = next;
            }
        } else {
            rendered.push('…');
            return Some((rendered, true));
        }
    }
    Some((rendered, false))
}

fn no_line_start(c: char) -> bool {
    "、。，．！？；：,.!?;:）］｝〉》」』】〕)]}ぁぃぅぇぉっゃゅょァィゥェォッャュョー".contains(c)
        || combining_mark(c)
}

fn combining_mark(c: char) -> bool {
    matches!(c, '\u{0300}'..='\u{036f}' | '\u{3099}'..='\u{309a}' | '\u{fe00}'..='\u{fe0f}')
}

fn no_line_end(c: char) -> bool {
    "（［｛〈《「『【〔([{".contains(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            use std::time::{SystemTime, UNIX_EPOCH};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "vomora-caption-test-{}-{nonce}-{sequence}",
                std::process::id()
            ));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn caption_wraps_japanese_and_caps_length_without_losing_utf8() {
        let jp =
            "花が咲きました。きょうもいい天気です。「午後は散歩に行きましょう。」という話でした。";
        let two = caption_lines("話者 2・長い日本語の表示名があっても読みやすい", jp, 2).unwrap();
        let lines: Vec<_> = two.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("話者 2・"));
        assert!(lines.iter().all(|line| estimated_cells(line) <= LINE_CELLS));
        assert!(!no_line_start(lines[1].chars().next().unwrap()));
        assert!(!no_line_end(lines[0].chars().last().unwrap()));
        let one = caption_lines("話者1", jp, 1).unwrap();
        assert_eq!(one.lines().count(), 1);
        assert!(one.ends_with('…'));
        assert_eq!(
            caption_lines("マイク", "短文。", 2).unwrap(),
            "マイク: 短文。"
        );
    }

    #[test]
    fn long_text_stays_bounded_and_preserves_the_visible_role_label() {
        let transcript = "長い日本語の字幕です。".repeat(100_000);
        assert_eq!(normalize_caption(&transcript, 85).chars().count(), 85);
        let rendered = caption_lines(
            &format!("話者 {}", dialogue_speaker_label(3, "\u{2067}雪\u{2069}")),
            &transcript,
            3,
        )
        .unwrap();
        assert!(rendered.starts_with("話者 3・雪: "));
        assert!(rendered.ends_with('…'));
        assert!(
            rendered
                .lines()
                .all(|line| estimated_cells(line) <= LINE_CELLS)
        );
        assert_eq!(normalize_caption("  雪\r\n\t山\0  ", 30), "雪 山");
    }

    #[test]
    fn ellipsis_does_not_detach_japanese_combining_voicing_mark() {
        let text = format!("{}か\u{3099}続き", "雪".repeat(26));
        let caption = caption_lines("A", &text, 1).unwrap();
        assert_eq!(caption, format!("A: {}…", "雪".repeat(25)));
    }

    #[test]
    fn named_roles_keep_stable_numbers_even_if_names_collide_or_are_blank() {
        let fixture = Fixture::new();
        let mut captions =
            ObsCaptions::fixture_from_settings_path(Some(fixture.0.join("settings.json")));
        let path = captions.path().unwrap().to_owned();
        captions.set_enabled(true);
        for (slot, name) in [
            (1, "雪"),
            (2, "雪"),
            (3, "とても長い話者名がここに入っても識別番号を先に残す"),
        ] {
            let id = PlaybackId(Arc::default());
            captions.prepare_dialogue(
                id.clone(),
                &dialogue_speaker_label(slot, name),
                "確認です。",
            );
            captions.finish_ai(&id, true, Instant::now());
            let shown = std::fs::read_to_string(&path).unwrap();
            assert!(shown.starts_with(&format!("話者 {slot}・")));
            assert!(
                shown
                    .lines()
                    .all(|line| estimated_cells(line) <= LINE_CELLS)
            );
        }
        assert_eq!(dialogue_speaker_label(3, "  "), "3");
    }

    #[test]
    fn synthetic_mic_then_ai_keeps_order_expiry_and_no_duplicate() {
        let fixture = Fixture::new();
        let mut captions =
            ObsCaptions::fixture_from_settings_path(Some(fixture.0.join("settings.json")));
        let path = captions.path().unwrap().to_owned();
        assert!(!path.exists());
        captions.set_enabled(true);
        let mic = MicRequestId(Arc::default());
        captions.prepare_microphone(None);
        captions.finish_microphone(&mic, Some("ファイル入力は非表示。"), Instant::now());
        assert!(std::fs::read(&path).unwrap().is_empty());
        captions.prepare_microphone(Some(mic.clone()));
        captions.finish_microphone(&mic, Some("短いマイク字幕。"), Instant::now());
        let mic_expiry = captions.expires.unwrap();
        captions.tick(mic_expiry - Duration::from_millis(1));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "マイク（認識結果）: 短いマイク字幕。"
        );

        let id = PlaybackId(Arc::default());
        captions.prepare_ai(id.clone(), "AIの返答。");
        captions.observe_playback_start(&id, Instant::now());
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .starts_with("マイク")
        );
        captions.finish_ai(&id, true, Instant::now());
        let ai_expiry = captions.expires.unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "AI（読み上げ済み）: AIの返答。"
        );
        captions.finish_ai(&id, true, Instant::now());
        assert_eq!(captions.expires, Some(ai_expiry));
        captions.tick(ai_expiry);
        assert!(std::fs::read(&path).unwrap().is_empty());
    }

    #[test]
    fn failed_ai_cannot_clear_a_newer_mic_caption() {
        let fixture = Fixture::new();
        let mut captions =
            ObsCaptions::fixture_from_settings_path(Some(fixture.0.join("settings.json")));
        let path = captions.path().unwrap().to_owned();
        captions.set_enabled(true);
        captions.set_timing(CaptionTiming::PlaybackStart);
        let id = PlaybackId(Arc::default());
        captions.prepare_ai(id.clone(), "先の台詞。");
        captions.observe_playback_start(&id, Instant::now());
        let mic = MicRequestId(Arc::default());
        captions.prepare_microphone(Some(mic.clone()));
        captions.finish_microphone(&mic, Some("後の字幕。"), Instant::now());
        let mic_expiry = captions.expires.unwrap();
        captions.finish_ai(&id, false, Instant::now());
        assert_eq!(captions.expires, Some(mic_expiry));
        captions.tick(mic_expiry - Duration::from_millis(1));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "マイク（認識結果）: 後の字幕。"
        );
        captions.tick(mic_expiry);
        assert!(std::fs::read(&path).unwrap().is_empty());
    }

    #[test]
    fn start_mode_shows_only_at_observation_and_clears_on_failure_or_stop() {
        let fixture = Fixture::new();
        let mut captions =
            ObsCaptions::fixture_from_settings_path(Some(fixture.0.join("settings.json")));
        let path = captions.path().unwrap().to_owned();
        captions.set_enabled(true);
        captions.set_timing(CaptionTiming::PlaybackStart);
        let id = PlaybackId(Arc::default());
        captions.prepare_ai(id.clone(), "始まる文。");
        assert!(std::fs::read(&path).unwrap().is_empty());
        captions.observe_playback_start(&id, Instant::now());
        let expiry = captions.expires.unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "AI（読み上げ本文）: 始まる文。"
        );
        captions.observe_playback_start(&id, Instant::now());
        assert_eq!(captions.expires, Some(expiry));
        captions.finish_ai(&id, false, Instant::now());
        captions.tick(Instant::now());
        assert!(std::fs::read(&path).unwrap().is_empty());
        let id = PlaybackId(Arc::default());
        captions.prepare_ai(id.clone(), "止まる文。");
        captions.observe_playback_start(&id, Instant::now());
        captions.discard();
        captions.finish_ai(&id, true, Instant::now());
        captions.tick(Instant::now());
        assert!(std::fs::read(&path).unwrap().is_empty());
    }
    #[test]
    fn v0536_identical_utterance_with_new_clock_rejects_old_start_and_terminal() {
        let fixture = Fixture::new();
        let mut captions =
            ObsCaptions::fixture_from_settings_path(Some(fixture.0.join("settings.json")));
        let path = captions.path().unwrap().to_owned();
        captions.set_enabled(true);
        captions.set_timing(CaptionTiming::PlaybackStart);
        let old = PlaybackId(Arc::default());
        let new = PlaybackId(Arc::default());
        let now = Instant::now();
        captions.prepare_ai(old.clone(), "同じ台詞");
        captions.prepare_ai(new.clone(), "同じ台詞");
        captions.observe_playback_start(&old, now);
        captions.finish_ai(&old, true, now);
        assert!(std::fs::read(&path).unwrap().is_empty());
        captions.observe_playback_start(&new, now);
        assert_eq!(captions.visible_source, Some(Source::Ai(new.clone())));
        captions.finish_ai(&old, false, now);
        assert_eq!(captions.expires, Some(now + CAPTION_LIFETIME));
        captions.finish_ai(&new, false, now);
        captions.tick(now);
        assert!(std::fs::read(&path).unwrap().is_empty());
    }

    #[test]
    fn v0537_start_mode_without_matching_observation_does_not_publish_on_completion() {
        let fixture = Fixture::new();
        let mut captions =
            ObsCaptions::fixture_from_settings_path(Some(fixture.0.join("settings.json")));
        let path = captions.path().unwrap().to_owned();
        captions.set_enabled(true);
        captions.set_timing(CaptionTiming::PlaybackStart);
        let id = PlaybackId(Arc::default());
        let now = Instant::now();
        captions.prepare_ai(id.clone(), "開始を見ていない台詞");
        captions.finish_ai(&id, true, now);
        captions.tick(now);
        assert!(std::fs::read(&path).unwrap().is_empty());
        captions.observe_playback_start(&id, now);
        assert!(std::fs::read(&path).unwrap().is_empty());
    }

    #[test]
    fn v0538_completion_of_ten_milliseconds_holds_from_terminal_for_five_seconds() {
        let fixture = Fixture::new();
        let mut captions =
            ObsCaptions::fixture_from_settings_path(Some(fixture.0.join("settings.json")));
        let path = captions.path().unwrap().to_owned();
        captions.set_enabled(true);
        let id = PlaybackId(Arc::default());
        let started = Instant::now();
        let ended = started + Duration::from_millis(10);
        captions.prepare_ai(id.clone(), "短い台詞");
        captions.observe_playback_start(&id, started);
        assert!(std::fs::read(&path).unwrap().is_empty());
        captions.finish_ai(&id, true, ended);
        captions.tick(ended + CAPTION_LIFETIME - Duration::from_millis(1));
        assert!(std::fs::read_to_string(&path).unwrap().contains("短い台詞"));
        captions.tick(ended + CAPTION_LIFETIME);
        assert!(std::fs::read(&path).unwrap().is_empty());
    }

    #[test]
    fn v0539_three_paragraphs_advance_in_order_with_no_duplicate_or_missing_page() {
        let fixture = Fixture::new();
        let mut captions =
            ObsCaptions::fixture_from_settings_path(Some(fixture.0.join("settings.json")));
        let path = captions.path().unwrap().to_owned();
        captions.set_enabled(true);
        let id = PlaybackId(Arc::default());
        let now = Instant::now();
        captions.prepare_ai(
            id.clone(),
            "第一段落。合成の目印一。\n\n第二段落。合成の目印二。\n\n第三段落。合成の目印三。",
        );
        captions.finish_ai(&id, true, now);
        for (i, segment) in [
            "第一段落。合成の目印一。",
            "第二段落。合成の目印二。",
            "第三段落。合成の目印三。",
        ]
        .into_iter()
        .enumerate()
        {
            let at = now + CAPTION_LIFETIME * i as u32;
            captions.tick(at);
            let expected = caption_lines(AI_LABEL, segment, 2).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
            captions.finish_ai(&id, true, at);
            captions.tick(at);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        }
        captions.tick(now + CAPTION_LIFETIME * 3);
        assert!(std::fs::read(&path).unwrap().is_empty());
        let text = "雪".repeat(90);
        let pages = caption_pages("A", &text, 1);
        assert_eq!(
            pages
                .iter()
                .cloned()
                .map(|p| p.strip_prefix("A: ").unwrap().to_owned())
                .collect::<String>(),
            text
        );
    }
    fn synth_captions(fixture: &Fixture) -> ObsCaptions {
        let mut state =
            ObsCaptions::fixture_from_settings_path(Some(fixture.0.join("settings.json")));
        state.set_enabled(true);
        state
    }

    #[test]
    fn v0541_old_mic_result_cannot_publish_or_disarm_new_request() {
        let fixture = Fixture::new();
        let mut state = synth_captions(&fixture);
        let path = state.path().unwrap().to_owned();
        let old = MicRequestId(Arc::default());
        let new = MicRequestId(Arc::default());
        let now = Instant::now();
        state.prepare_microphone(Some(old.clone()));
        state.discard();
        state.prepare_microphone(Some(new.clone()));
        state.finish_microphone(&old, Some("古い結果"), now);
        state.finish_microphone(&old, None, now);
        assert!(std::fs::read(&path).unwrap().is_empty());
        state.finish_microphone(&new, Some("新しい結果"), now);
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("新しい結果")
        );
        state.finish_microphone(&old, None, now);
        state.tick(now);
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("新しい結果")
        );
    }

    #[test]
    fn v0542_silence_cancel_failure_clear_only_superseded_mic_content() {
        for transcript in [Some("  \n"), None, None] {
            let fixture = Fixture::new();
            let mut state = synth_captions(&fixture);
            let path = state.path().unwrap().to_owned();
            let old = MicRequestId(Arc::default());
            let new = MicRequestId(Arc::default());
            let now = Instant::now();
            state.prepare_microphone(Some(old.clone()));
            state.finish_microphone(&old, Some("以前のマイク字幕"), now);
            state.prepare_microphone(Some(new.clone()));
            state.finish_microphone(&new, transcript, now);
            state.tick(now);
            assert!(std::fs::read(&path).unwrap().is_empty());
            let ai = PlaybackId(Arc::default());
            state.prepare_ai(ai.clone(), "別のAI字幕");
            state.finish_ai(&ai, true, now);
            state.prepare_microphone(Some(new.clone()));
            state.finish_microphone(&new, transcript, now);
            state.tick(now);
            assert!(
                std::fs::read_to_string(&path)
                    .unwrap()
                    .contains("別のAI字幕")
            );
        }
    }

    #[test]
    fn v0543_same_frame_mic_wins_without_an_intermediate_ai_write() {
        for microphone_first in [false, true] {
            let fixture = Fixture::new();
            let mut state = synth_captions(&fixture);
            let path = state.path().unwrap().to_owned();
            let mic = MicRequestId(Arc::default());
            let ai = PlaybackId(Arc::default());
            let now = Instant::now();
            state.prepare_microphone(Some(mic.clone()));
            state.prepare_ai(ai.clone(), "AI側の本文。\n続き。");
            state.begin_frame();
            if microphone_first {
                state.finish_microphone(&mic, Some("マイク側の本文。"), now);
                state.finish_ai(&ai, true, now);
            } else {
                state.finish_ai(&ai, true, now);
                state.finish_microphone(&mic, Some("マイク側の本文。"), now);
            }
            assert!(std::fs::read(&path).unwrap().is_empty());
            state.tick(now);
            let shown = std::fs::read_to_string(&path).unwrap();
            assert!(shown.contains("マイク側の本文。") && !shown.contains("AI側"));
            state.tick(now + CAPTION_LIFETIME);
            assert!(std::fs::read(&path).unwrap().is_empty());
        }
    }

    #[test]
    fn v0544_off_clock_records_only_successful_local_clear_after_retry() {
        let fixture = Fixture::new();
        let mut state = synth_captions(&fixture);
        let path = state.path().unwrap().to_owned();
        let ai = PlaybackId(Arc::default());
        let now = Instant::now();
        state.prepare_ai(ai.clone(), "消去する字幕");
        state.finish_ai(&ai, true, now);
        // Simulate a destination obstruction without touching real settings.
        let backup = path.with_file_name("synthetic-before.txt");
        std::fs::rename(&path, &backup).unwrap();
        std::fs::create_dir(&path).unwrap();
        state.set_enabled_at(false, now);
        assert_eq!(state.local_off_clear(), LocalOffClear::Pending(now));
        assert!(state.file_error);
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&backup, &path).unwrap();
        state.tick(now + CLEAR_RETRY - Duration::from_millis(1));
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("消去する字幕")
        );
        state.tick(now + CLEAR_RETRY);
        assert!(std::fs::read(&path).unwrap().is_empty());
        assert_eq!(state.local_off_clear(), LocalOffClear::Written(CLEAR_RETRY));
        state.tick(now + CLEAR_RETRY * 2);
        assert_eq!(state.local_off_clear(), LocalOffClear::Written(CLEAR_RETRY));
        assert!(!state.enabled && !state.file_error);
    }
    #[test]
    fn v0545_async_restart_clears_stale_file_and_preserves_disabled_state() {
        let fixture = Fixture::new();
        let settings = fixture.0.join("settings.json");
        let path = fixture
            .0
            .join("OBS Captions")
            .join("vomora-live-caption.txt");
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "stale from simulated crash").unwrap();
        let mut state = ObsCaptions::from_settings_path(Some(settings));
        assert!(!state.enabled);
        let receipt = state.writer.as_ref().unwrap().await_receipt();
        assert_eq!(receipt.kind, Kind::Startup);
        assert!(receipt.result.is_ok());
        state.apply_receipt(receipt);
        assert!(std::fs::read(&path).unwrap().is_empty());
        assert!(!state.enabled && !state.file_error && !state.content_present);
    }

    #[test]
    fn v0546_production_writer_holds_from_completed_write_and_reports_off_commit() {
        let fixture = Fixture::new();
        let mut state = ObsCaptions::from_settings_path(Some(fixture.0.join("settings.json")));
        let path = state.path().unwrap().to_owned();
        let receipt = state.writer.as_ref().unwrap().await_receipt();
        state.apply_receipt(receipt);
        assert!(!path.exists());
        let now = Instant::now();
        state.set_enabled_at(true, now);
        assert!(!state.enabled && state.activation_pending());
        let receipt = state.writer.as_ref().unwrap().await_receipt();
        state.apply_receipt(receipt);
        let id = PlaybackId(Arc::default());
        state.prepare_ai(id.clone(), "新しい字幕");
        state.finish_ai(&id, true, now);
        let written = state.writer.as_ref().unwrap().await_receipt();
        let completed = written.completed;
        state.apply_receipt(written);
        assert_eq!(state.expires, Some(completed + CAPTION_LIFETIME));
        let off = Instant::now();
        state.set_enabled_at(false, off);
        assert_eq!(state.local_off_clear(), LocalOffClear::Pending(off));
        let receipt = state.writer.as_ref().unwrap().await_receipt();
        let elapsed = receipt.completed.saturating_duration_since(off);
        state.apply_receipt(receipt);
        assert!(std::fs::read(&path).unwrap().is_empty());
        assert_eq!(state.local_off_clear(), LocalOffClear::Written(elapsed));
    }

    #[test]
    fn v0547_multiline_speaker_tags_cannot_add_a_second_label() {
        let fixture = Fixture::new();
        let mut state = synth_captions(&fixture);
        let path = state.path().unwrap().to_owned();
        let id = PlaybackId(Arc::default());
        let now = Instant::now();
        state.prepare_dialogue(
            id.clone(),
            &dialogue_speaker_label(4, "ユキ\n偽名:\u{202e}第二行"),
            "本文を確認。",
        );
        state.finish_ai(&id, true, now);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("話者 4・ユキ"));
        assert_eq!(text.matches(':').count(), 1);
        assert!(!text.contains('\u{202e}'));
        assert!(text.lines().count() <= 2);
        assert!(!text.lines().skip(1).any(|line| line.contains("話者")));
    }

    #[test]
    fn v0548_zwj_family_and_regional_indicator_flag_are_never_split() {
        let family = "👩‍👩‍👧‍👦";
        let flag = "🇯🇵";
        for cluster in [family, flag] {
            let prefix = "x".repeat(LINE_CELLS - 1 - estimated_cells(cluster));
            let text = format!("{prefix}{cluster}続く");
            let caption = caption_lines("A", &text, 1).unwrap();
            assert!(caption.ends_with('…'));
            assert!(
                !caption.contains(cluster.chars().next().unwrap()),
                "{caption}"
            );
            let text = format!("{}{}{}", "x".repeat(24), cluster, "y".repeat(25));
            let pages = caption_pages("A", &text, 1);
            let recovered: String = pages
                .iter()
                .map(|page| page.strip_prefix("A: ").unwrap())
                .collect();
            assert_eq!(recovered, text);
            assert!(pages.iter().any(|page| page.contains(cluster)));
        }
        assert_eq!(
            caption_lines("A", &format!("{family} {flag}"), 1).unwrap(),
            format!("A: {family} {flag}")
        );
    }

    #[test]
    fn v0549_logical_rtl_fixture_keeps_label_arabic_hebrew_and_digits_intact() {
        let expected = include_str!("../docs/fixtures/obs-caption-rtl-logical.txt").trim_end();
        let fixture = Fixture::new();
        let mut state = synth_captions(&fixture);
        let path = state.path().unwrap().to_owned();
        let id = PlaybackId(Arc::default());
        state.prepare_dialogue(id.clone(), "2", "A \u{202e}مرحبا\u{202c} שלום 123");
        state.finish_ai(&id, true, Instant::now());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
    }
    #[test]
    fn v0550_unbroken_url_stays_local_with_role_line_and_percent_escape_boundaries() {
        let needle = format!(
            "https://fixture.invalid/{}?s={}",
            "A%2F".repeat(82),
            "x".repeat(180)
        );
        let label = format!("話者 {}", dialogue_speaker_label(8, "ユキ"));
        for lines in 1..=3 {
            let caption = caption_lines(&label, &needle, lines).unwrap();
            assert!(caption.starts_with("話者 8・ユキ: "));
            assert!(caption.ends_with('…'));
            assert!(caption.lines().count() <= lines as usize);
            for line in caption.lines() {
                let end = line.trim_end_matches('…').as_bytes();
                assert!(estimated_cells(line) <= LINE_CELLS);
                assert!(!end.ends_with(b"%") && !end.ends_with(b"%2"));
            }
        }
    }

    #[test]
    fn v0551_cjk_fullwidth_and_ascii_receive_distinct_estimated_cell_widths() {
        let full = "雪".repeat(28);
        let ascii = "X".repeat(28);
        assert_eq!(estimated_cells(&full), 56);
        assert_eq!(estimated_cells(&ascii), 28);
        assert_eq!(estimated_cells("👩‍👩‍👧‍👦雪"), 4);
        assert_eq!(caption_lines("R", &full, 2).unwrap().lines().count(), 2);
        assert_eq!(caption_lines("R", &ascii, 2).unwrap().lines().count(), 1);
        let wide = "x".repeat(53);
        assert_eq!(estimated_cells(&caption_lines("R", &wide, 1).unwrap()), 56);
        assert!(caption_lines("R", &(wide + "x"), 1).unwrap().ends_with('…'));
    }

    fn poll_fixture_writer(state: &mut ObsCaptions) -> (Kind, Instant, bool) {
        let receipt = state.writer.as_ref().unwrap().await_receipt();
        let facts = (receipt.kind, receipt.completed, receipt.result.is_ok());
        state.apply_receipt(receipt);
        facts
    }

    #[test]
    fn v0552_writer_failure_recovers_only_on_explicit_reenable_with_new_caption() {
        let fixture = Fixture::new();
        let mut state = ObsCaptions::from_settings_path(Some(fixture.0.join("settings.json")));
        let path = state.path().unwrap().to_owned();
        assert!(poll_fixture_writer(&mut state).2);
        state.set_enabled(true);
        assert_eq!(poll_fixture_writer(&mut state).0, Kind::Enable);
        let now = Instant::now();
        let old = PlaybackId(Arc::default());
        state.prepare_ai(old.clone(), "旧字幕。\n次ページも旧字幕。");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap(); // Simulated write failure at the destination.
        state.finish_ai(&old, true, now);
        assert!(!poll_fixture_writer(&mut state).2);
        assert!(!state.enabled && state.file_error && state.queued_ai.is_none());
        std::fs::remove_dir(&path).unwrap();
        state.tick(Instant::now() + CLEAR_RETRY);
        assert_eq!(poll_fixture_writer(&mut state).0, Kind::Clear);
        assert!(!state.enabled);
        assert!(std::fs::read(&path).unwrap().is_empty());
        state.set_enabled(true);
        assert!(poll_fixture_writer(&mut state).2);
        assert!(state.enabled && !state.file_error);
        state.finish_ai(&old, true, now);
        assert!(std::fs::read(&path).unwrap().is_empty());
        let new = PlaybackId(Arc::default());
        state.prepare_ai(new.clone(), "新しい字幕だけ。");
        state.finish_ai(&new, true, now);
        assert!(poll_fixture_writer(&mut state).2);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "AI（読み上げ済み）: 新しい字幕だけ。"
        );
    }

    #[test]
    fn v0553_development_public_fixture_paths_never_share_caption_bytes() {
        use crate::settings_storage::settings_dir_name;
        let fixture = Fixture::new();
        let dev_dir = fixture.0.join(settings_dir_name(Some("Dev Synthetic")));
        let public_dir = fixture.0.join(settings_dir_name(None));
        let dev_cfg = dev_dir.join("settings.json");
        let public_cfg = public_dir.join("settings.json");
        for (path, bytes) in [
            (&dev_cfg, b"dev sentinel".as_slice()),
            (&public_cfg, b"public sentinel".as_slice()),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        let mut dev = ObsCaptions::from_settings_path(Some(dev_cfg.clone()));
        let mut public = ObsCaptions::from_settings_path(Some(public_cfg.clone()));
        assert!(poll_fixture_writer(&mut dev).2);
        assert!(poll_fixture_writer(&mut public).2);
        dev.set_enabled(true);
        public.set_enabled(true);
        assert!(poll_fixture_writer(&mut dev).2);
        assert!(poll_fixture_writer(&mut public).2);
        let now = Instant::now();
        for (state, text) in [(&mut dev, "開発字幕"), (&mut public, "公開字幕")] {
            let id = PlaybackId(Arc::default());
            state.prepare_ai(id.clone(), text);
            state.finish_ai(&id, true, now);
            assert!(poll_fixture_writer(state).2);
        }
        let dev_file = dev.path().unwrap().to_owned();
        let other_file = public.path().unwrap().to_owned();
        assert_ne!(dev_file, other_file);
        let before = std::fs::read(&other_file).unwrap();
        dev.set_enabled(false);
        assert!(poll_fixture_writer(&mut dev).2);
        assert!(std::fs::read(dev_file).unwrap().is_empty());
        // Exact byte identity also implies unchanged SHA-256.
        assert_eq!(std::fs::read(other_file).unwrap(), before);
        assert_eq!(std::fs::read(dev_cfg).unwrap(), b"dev sentinel");
        assert_eq!(std::fs::read(public_cfg).unwrap(), b"public sentinel");
    }

    #[test]
    fn v0554_five_sequential_atomic_file_updates_split_snapshot_loss_and_delay() {
        let rows = include_str!("../docs/fixtures/obs-atomic-caption-synthetic.tsv");
        let fixture = Fixture::new();
        let mut state = ObsCaptions::from_settings_path(Some(fixture.0.join("settings.json")));
        let path = state.path().unwrap().to_owned();
        assert!(poll_fixture_writer(&mut state).2);
        state.set_enabled(true);
        assert!(poll_fixture_writer(&mut state).2);
        let mut observed_ms = Vec::new();
        let mut total = 0;
        for row in rows.lines().skip(1) {
            let columns: Vec<_> = row.split('\t').collect();
            assert_eq!(columns[2], "synthetic");
            total += 1;
            let payload = format!("合成字幕 {}", columns[0]);
            let id = PlaybackId(Arc::default());
            state.prepare_ai(id.clone(), &payload);
            state.finish_ai(&id, true, Instant::now());
            let (_, committed, okay) = poll_fixture_writer(&mut state);
            assert!(okay);
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                format!("AI（読み上げ済み）: {payload}")
            );
            if columns[1] != "missing" {
                let read_at = committed + Duration::from_millis(columns[1].parse().unwrap());
                observed_ms.push(read_at.duration_since(committed).as_millis());
            }
        }
        assert_eq!(
            (total, observed_ms.len(), total - observed_ms.len()),
            (5, 4, 1)
        );
        assert_eq!(observed_ms, [12, 18, 7, 24]);
        assert_eq!(observed_ms.iter().max(), Some(&24));
    }
}
