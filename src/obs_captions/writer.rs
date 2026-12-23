//! One caption-file owner. Slow disk operations never hold the mailbox lock.
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Startup,
    Enable,
    Clear,
    Text,
}

struct Job {
    stamp: u64,
    kind: Kind,
    text: String,
}

pub(super) struct Receipt {
    pub(super) stamp: u64,
    pub(super) kind: Kind,
    pub(super) completed: Instant,
    pub(super) result: io::Result<()>,
}

#[derive(Default)]
struct Mailbox {
    pending: Option<Job>,
    receipt: Option<Receipt>,
    closing: bool,
}

#[derive(Default)]
struct Shared {
    mailbox: Mutex<Mailbox>,
    wake: Condvar,
    wanted: AtomicU64,
}

pub(super) struct Writer(Arc<Shared>);

impl Writer {
    pub(super) fn spawn(path: PathBuf) -> io::Result<Self> {
        Self::with_io(move |job, current| {
            let result = super::write_caption(&path, &job.text, job.kind == Kind::Startup, current);
            (Instant::now(), result)
        })
    }

    fn with_io(
        mut io: impl FnMut(&Job, &dyn Fn() -> bool) -> (Instant, io::Result<()>) + Send + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let owner = shared.clone();
        std::thread::Builder::new()
            .name("vomora-caption-file".into())
            .spawn(move || {
                loop {
                    let job = {
                        let mut box_ = owner.mailbox.lock().unwrap_or_else(|p| p.into_inner());
                        while box_.pending.is_none() && !box_.closing {
                            box_ = owner.wake.wait(box_).unwrap_or_else(|p| p.into_inner());
                        }
                        let Some(job) = box_.pending.take() else {
                            return;
                        };
                        job
                    };
                    let current = || owner.wanted.load(Ordering::Acquire) == job.stamp;
                    if !current() {
                        continue;
                    }
                    let (completed, result) = io(&job, &current);
                    let mut box_ = owner.mailbox.lock().unwrap_or_else(|p| p.into_inner());
                    if current() {
                        box_.receipt = Some(Receipt {
                            stamp: job.stamp,
                            kind: job.kind,
                            completed,
                            result,
                        });
                        owner.wake.notify_all();
                    }
                }
            })?;
        Ok(Self(shared))
    }

    fn replace(&self, kind: Kind, text: String, closing: bool) -> u64 {
        let mut box_ = self.0.mailbox.lock().unwrap_or_else(|p| p.into_inner());
        let stamp = self.0.wanted.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        box_.pending = Some(Job { stamp, kind, text });
        box_.receipt = None;
        box_.closing |= closing;
        self.0.wake.notify_one();
        stamp
    }

    pub(super) fn submit(&self, kind: Kind, text: String) -> u64 {
        self.replace(kind, text, false)
    }

    pub(super) fn take_receipt(&self) -> Option<Receipt> {
        self.0
            .mailbox
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .receipt
            .take()
    }

    #[cfg(test)]
    pub(super) fn await_receipt(&self) -> Receipt {
        let box_ = self.0.mailbox.lock().unwrap();
        let (mut box_, _) = self
            .0
            .wake
            .wait_timeout_while(box_, std::time::Duration::from_secs(5), |state| {
                state.receipt.is_none()
            })
            .unwrap();
        box_.receipt
            .take()
            .expect("caption writer did not return a receipt")
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // No synchronous I/O or join on the app thread. A process kill can
        // still preempt cleanup; the next launch independently cleans up.
        self.replace(Kind::Startup, String::new(), true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn v0546_blocked_worker_does_not_block_ui_or_resurface_stale_text_after_clear() {
        let (entered, start) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let observed = Arc::new(Mutex::new(Vec::<String>::new()));
        let disk = observed.clone();
        let at = Instant::now();
        let writer = Writer::with_io(move |job, current| {
            if job.text == "old" {
                entered.send(()).unwrap();
                blocked.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            if current() {
                disk.lock().unwrap().push(job.text.clone());
            }
            (at + Duration::from_millis(500), Ok(()))
        })
        .unwrap();
        writer.submit(Kind::Text, "old".into());
        start.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(writer.take_receipt().is_none());
        for _ in 0..100 {
            writer.submit(Kind::Text, "queued stale".into());
        }
        let cleared = writer.submit(Kind::Clear, String::new());
        // The UI can enqueue the clear before the mock 500 ms I/O is released.
        assert!(writer.take_receipt().is_none());
        release.send(()).unwrap();
        let receipt = writer.await_receipt();
        assert!(receipt.result.is_ok());
        assert_eq!(
            (receipt.stamp, receipt.kind, receipt.completed),
            (cleared, Kind::Clear, at + Duration::from_millis(500))
        );
        assert_eq!(*observed.lock().unwrap(), [""]);
        writer.submit(Kind::Text, "new".into());
        assert!(writer.await_receipt().result.is_ok());
        assert_eq!(*observed.lock().unwrap(), ["", "new"]);
    }
}
