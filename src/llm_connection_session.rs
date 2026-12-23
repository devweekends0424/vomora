use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};

/// Each start owns a fresh channel. Cancelling drops the receiver and also
/// prevents work that has not started. An already-sent GET cannot be unsent.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ListFailure {
    Transport(String),
    Protocol(String),
}
impl From<String> for ListFailure {
    fn from(message: String) -> Self {
        Self::Protocol(message)
    }
}
impl ListFailure {
    pub(super) fn message(self) -> String {
        match self {
            Self::Transport(message) | Self::Protocol(message) => message,
        }
    }
    pub(super) fn offline(&self) -> bool {
        matches!(self, Self::Transport(_))
    }
}

pub(super) struct ModelListRequest<T> {
    pub(super) endpoint: String,
    receiver: Mutex<Receiver<Result<T, ListFailure>>>,
    cancelled: Arc<AtomicBool>,
}

impl<T: Send + 'static> ModelListRequest<T> {
    pub(super) fn new(
        endpoint: String,
        receiver: Receiver<Result<T, ListFailure>>,
        cancelled: Arc<AtomicBool>,
    ) -> Self {
        Self {
            endpoint,
            receiver: Mutex::new(receiver),
            cancelled,
        }
    }

    pub(super) fn start(
        endpoint: String,
        load: impl FnOnce(&str, &AtomicBool) -> Result<T, ListFailure> + Send + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let request = Self::new(endpoint, rx, Arc::new(AtomicBool::new(false)));
        let url = request.endpoint.clone();
        let cancelled = request.cancelled.clone();
        std::thread::spawn(move || {
            if cancelled.load(Ordering::Acquire) {
                return;
            }
            let result = load(&url, &cancelled);
            if !cancelled.load(Ordering::Acquire) {
                let _ = tx.send(result);
            }
        });
        request
    }

    pub(super) fn poll(&self) -> Result<Result<T, ListFailure>, TryRecvError> {
        self.receiver
            .lock()
            .map(|rx| rx.try_recv())
            .unwrap_or(Err(TryRecvError::Disconnected))
    }
}

impl<T> Drop for ModelListRequest<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}
