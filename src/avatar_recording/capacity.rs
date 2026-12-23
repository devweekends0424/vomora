//! Disk-space admission policy for the silent recording worker.

const RESERVE: u64 = 16 * 1024 * 1024;

pub(super) fn may_keep_recording(available: Option<u64>) -> bool {
    // Unknown on platforms without a sampler. I/O errors still prohibit
    // promoting a partial file to a final AVI.
    available.is_none_or(|available| available >= RESERVE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_known_low_volume_prevents_finalize_without_claiming_unknown_is_measured() {
        assert!(!may_keep_recording(Some(0)));
        assert!(!may_keep_recording(Some(RESERVE - 1)));
        assert!(may_keep_recording(Some(RESERVE)));
        assert!(may_keep_recording(None));
    }
}

pub(super) const WAITING: u64 = u64::MAX;
const FAILED: u64 = u64::MAX - 1;
const WARNING: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Space {
    Waiting,
    Measured(u64),
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Admission {
    Continue,
    Warn,
    Stop,
}

impl Space {
    pub(super) fn from_query(bytes: Option<u64>) -> Self {
        bytes.map_or(Self::Failed, |n| Self::Measured(n.min(FAILED - 1)))
    }

    pub(super) fn encode(self) -> u64 {
        match self {
            Self::Waiting => WAITING,
            Self::Failed => FAILED,
            Self::Measured(bytes) => bytes.min(FAILED - 1),
        }
    }

    pub(super) fn decode(value: u64) -> Self {
        match value {
            WAITING => Self::Waiting,
            FAILED => Self::Failed,
            bytes => Self::Measured(bytes),
        }
    }

    pub(super) fn admission(self) -> Admission {
        match self {
            Self::Measured(n) if !may_keep_recording(Some(n)) => Admission::Stop,
            Self::Measured(n) if n < WARNING => Admission::Warn,
            _ => Admission::Continue,
        }
    }

    pub(super) fn label(self) -> String {
        match self {
            Self::Waiting => "未計測".to_owned(),
            Self::Failed => "計測不可（空きは不明）".to_owned(),
            Self::Measured(bytes) => {
                format!("{:.1} MiB（計測済み）", bytes as f64 / (1024.0 * 1024.0))
            }
        }
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;

    #[test]
    fn v0567_warning_before_unchanged_hard_reserve_vs_stopped() {
        for (bytes, expected) in [
            (WARNING, Admission::Continue),
            (WARNING - 1, Admission::Warn),
            (RESERVE, Admission::Warn),
            (RESERVE - 1, Admission::Stop),
        ] {
            let state = Space::from_query(Some(bytes));
            assert_eq!(state.admission(), expected);
        }
        assert_eq!(Space::from_query(None).admission(), Admission::Continue);
    }

    #[test]
    fn v0568_pending_measured_and_failed_have_distinct_storage_and_labels() {
        for state in [
            Space::Waiting,
            Space::Measured(0),
            Space::Measured(17 * 1024 * 1024),
            Space::Failed,
        ] {
            assert_eq!(Space::decode(state.encode()), state);
        }
        assert_eq!(Space::Waiting.label(), "未計測");
        assert_eq!(
            Space::Measured(17 * 1024 * 1024).label(),
            "17.0 MiB（計測済み）"
        );
        assert_eq!(Space::Failed.label(), "計測不可（空きは不明）");
    }
}
