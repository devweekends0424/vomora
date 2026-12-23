//! A transcription job owns its temporary outputs and anonymous stage times.
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Mutex, atomic::{AtomicU64, Ordering}},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const CLEANUP_ERROR: &str = "文字起こしの一時ファイルを削除できませんでした。一時領域を確認してください。";
const AUDIO: &str = "recorded.wav";
const TEXT: &str = "recognized.txt";

pub(super) struct Workspace(PathBuf, bool);

impl Workspace {
    pub(super) fn create(parent: &Path) -> Result<Self, String> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        let millis = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        for _ in 0..8 {
            let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("vomora-stt-{}-{millis}-{sequence}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path, true)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(_) => break,
            }
        }
        Err("文字起こし用の一時領域を作成できません。".to_owned())
    }

    pub(super) fn audio(&self) -> PathBuf { self.0.join(AUDIO) }
    pub(super) fn output_base(&self) -> PathBuf { self.0.join("recognized") }

    fn cleanup(&self) -> io::Result<()> {
        let mut failure = None;
        // Only the two known outputs, not arbitrary paths or a recursive sweep.
        for result in [std::fs::remove_file(self.0.join(AUDIO)), std::fs::remove_file(self.0.join(TEXT)), std::fs::remove_dir(&self.0)] {
            if let Err(error) = result && error.kind() != io::ErrorKind::NotFound {
                failure.get_or_insert(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    pub(super) fn finish<T>(mut self, outcome: Result<T, String>) -> Result<T, String> {
        self.cleanup().map_err(|_| CLEANUP_ERROR.to_owned())?;
        self.1 = false;
        outcome
    }
}

impl Drop for Workspace {
    fn drop(&mut self) { if self.1 { let _ = self.cleanup(); } }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Phase {
    #[default]
    Preparing,
    Recording,
    Converting,
    Recognizing,
    Cleaning,
    Finished,
}

impl Phase {
    fn slot(self) -> Option<usize> {
        match self {
            Self::Recording => Some(0),
            Self::Converting => Some(1),
            Self::Recognizing => Some(2),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Timeline {
    phase: Phase,
    since: Option<Instant>,
    millis: [Option<u64>; 3],
    mix: Option<(usize, bool)>,
}

#[derive(Default)]
pub(super) struct Progress(Mutex<Timeline>);

impl Progress {
    pub(super) fn transition(&self, next: Phase, now: Instant) {
        let mut state = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.phase == next || state.phase == Phase::Finished { return; }
        if let Some(slot) = state.phase.slot() {
            state.millis[slot] = state.since.and_then(|since| now.checked_duration_since(since))
                .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64);
        }
        state.phase = next;
        state.since = Some(now);
    }

    pub(super) fn phase(&self) -> Phase {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).phase
    }

    pub(super) fn record_mix(&self, missing: usize, near_cancellation: bool) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).mix = Some((missing, near_cancellation));
    }

    pub(super) fn mix(&self) -> Option<(usize, bool)> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).mix
    }

    pub(super) fn millis(&self) -> [Option<u64>; 3] {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).millis
    }
}

pub(super) const INPUT_GONE: &str = "録音開始時に選んだマイクを確認できないため中止しました。別のマイクには切り替えません。再接続または入力を選び直して録音してください。";

pub(super) struct CaptureInput<Id>(pub(super) Id);
impl<Id> CaptureInput<Id> {
    pub(super) fn check(&self, alive: impl FnOnce(&Id) -> bool) -> Result<(), String> {
        alive(&self.0).then_some(()).ok_or_else(|| INPUT_GONE.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn stt_job_workspace_removes_only_its_own_recording_and_sidecar() {
        let parent = std::env::temp_dir();
        let outside = Workspace::create(&parent).unwrap();
        std::fs::write(outside.audio(), b"selected original").unwrap();
        for outcome in [Ok("fake"), Err("cancelled".to_owned()), Err("worker error".to_owned())] {
            let job = Workspace::create(&parent).unwrap();
            let path = job.audio();
            let sidecar = job.output_base().with_extension("txt");
            assert_ne!(path, outside.audio());
            std::fs::write(&path, b"fixture only").unwrap();
            std::fs::write(&sidecar, b"fake result").unwrap();
            assert_eq!(job.finish(outcome.clone()), outcome);
            assert!(!path.exists() && !sidecar.exists());
        }
        let dropped = Workspace::create(&parent).unwrap();
        let dropped_path = dropped.audio();
        std::fs::write(&dropped_path, b"fixture abnormal return").unwrap();
        drop(dropped);
        assert!(!dropped_path.exists());
        assert_eq!(std::fs::read(outside.audio()).unwrap(), b"selected original");
    }

    #[test]
    fn stt_job_timing_only_attributes_extra_time_to_conversion_and_finishes_once() {
        let start = Instant::now();
        for convert in [100, 700] {
            let timeline = Progress::default();
            let now = |ms| start + Duration::from_millis(ms);
            assert_eq!(timeline.millis(), [None; 3]);
            timeline.transition(Phase::Recording, now(500));
            timeline.transition(Phase::Converting, now(700));
            timeline.transition(Phase::Recognizing, now(700 + convert));
            assert_eq!(timeline.phase(), Phase::Recognizing);
            timeline.transition(Phase::Cleaning, now(1100 + convert));
            timeline.transition(Phase::Finished, now(1250 + convert));
            timeline.transition(Phase::Recognizing, now(5000));
            assert_eq!(timeline.phase(), Phase::Finished);
            assert_eq!(timeline.millis(), [Some(200), Some(convert), Some(400)]);
        }
    }

    #[test]
    fn stt_job_captured_identity_stops_when_gone_and_never_uses_new_default() {
        let new_default = "B";
        let original = CaptureInput("A");
        assert_eq!(original.check(|id| *id == "A"), Ok(()));
        assert_eq!(original.check(|id| *id == new_default), Err(INPUT_GONE.to_owned()));
        let next_user_request = CaptureInput(new_default);
        assert_eq!(next_user_request.check(|id| *id == new_default), Ok(()));
    }
}
