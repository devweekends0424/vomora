//! Local process-lifetime counts. No per-event records, route identity,
//! provider data, clock timestamps, or externally exported diagnostics.
use std::time::Duration;
#[cfg(target_os = "macos")]
use std::{sync::Mutex, time::Instant};

const THRESHOLD: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct ResolveCounts {
    pub(crate) attempts: u64,
    pub(crate) over_120_ms: u64,
}

impl ResolveCounts {
    fn observe(&mut self, elapsed: Duration) {
        self.attempts = self.attempts.saturating_add(1);
        if elapsed > THRESHOLD {
            self.over_120_ms = self.over_120_ms.saturating_add(1);
        }
    }
}

#[cfg(target_os = "macos")]
static SPEECH: Mutex<ResolveCounts> = Mutex::new(ResolveCounts { attempts: 0, over_120_ms: 0 });
#[cfg(target_os = "macos")]
static PREVIEW: Mutex<ResolveCounts> = Mutex::new(ResolveCounts { attempts: 0, over_120_ms: 0 });

#[cfg(target_os = "macos")]
pub(crate) fn local_output_resolution_counts() -> Option<(ResolveCounts, ResolveCounts)> {
    Some((*SPEECH.try_lock().ok()?, *PREVIEW.try_lock().ok()?))
}

#[cfg(target_os = "macos")]
fn measure<T>(counts: &Mutex<ResolveCounts>, call: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let result = call();
    let elapsed = started.elapsed();
    if let Ok(mut counts) = counts.lock() {
        counts.observe(elapsed);
    }
    result
}

#[cfg(target_os = "macos")]
pub(super) fn measure_speech<T>(call: impl FnOnce() -> T) -> T {
    measure(&SPEECH, call)
}

#[cfg(target_os = "macos")]
pub(super) fn measure_preview<T>(call: impl FnOnce() -> T) -> T {
    measure(&PREVIEW, call)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_resolution_counts_only_strictly_over_120ms() {
        let mut counts = ResolveCounts::default();
        for duration in [
            Duration::from_millis(119),
            Duration::from_millis(120),
            Duration::from_nanos(120_000_001),
            Duration::from_millis(170),
        ] {
            counts.observe(duration);
        }
        assert_eq!(counts, ResolveCounts { attempts: 4, over_120_ms: 2 });
    }

    #[test]
    fn saturated_counters_never_wrap() {
        let mut counts = ResolveCounts { attempts: u64::MAX, over_120_ms: u64::MAX };
        counts.observe(Duration::from_secs(1));
        assert_eq!(counts.attempts, u64::MAX);
        assert_eq!(counts.over_120_ms, u64::MAX);
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct StageTotal { pub(crate) count: u64, pub(crate) total_ms: u128 }

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct StageRow { pub(crate) connection: StageTotal, pub(crate) config: StageTotal }

fn device_kind(transport: [u8;4]) -> usize {
    match &transport { b"bltn" => 0, b"usb " | b"pci " | b"1394" | b"thun" => 1, b"blue" | b"blea" => 2, _ => 3 }
}

fn record_stage(rows: &mut [StageRow;4], transport: [u8;4], config: bool, elapsed: Duration) {
    let row=&mut rows[device_kind(transport)];
    let total=if config { &mut row.config } else { &mut row.connection };
    total.count=total.count.saturating_add(1);
    total.total_ms=total.total_ms.saturating_add(elapsed.as_millis());
}

#[cfg(target_os="macos")]
static LOCAL_PREFLIGHT: Mutex<[StageRow;4]> = Mutex::new([StageRow { connection: StageTotal { count:0,total_ms:0 }, config:StageTotal {count:0,total_ms:0} };4]);

#[cfg(target_os="macos")]
pub(super) fn preflight_stage<T>(transport: [u8;4], config: bool, call: impl FnOnce() -> T) -> T {
    let now=Instant::now();
    let result=call();
    if let Ok(mut rows)=LOCAL_PREFLIGHT.lock() { record_stage(&mut rows,transport,config,now.elapsed()); }
    result
}

#[cfg(target_os="macos")]
pub(crate) fn local_preflight_stages() -> Option<[StageRow;4]> { Some(*LOCAL_PREFLIGHT.try_lock().ok()?) }

#[test]
fn reconcile_v0039_anonymous_preflight_stage_delays_are_independent() {
    let records = |connection, config| {
        let mut rows=[StageRow::default();4];
        record_stage(&mut rows,*b"usb ",false,Duration::from_millis(connection));
        record_stage(&mut rows,*b"usb ",true,Duration::from_millis(config));
        record_stage(&mut rows,*b"blue",false,Duration::from_millis(55));
        rows
    };
    let baseline=records(12,7);let slow_conn=records(42,7);let slow_config=records(12,37);
    assert_eq!(baseline[1].connection.total_ms,12);
    assert_eq!(slow_conn[1].connection.total_ms,42);
    assert_eq!(slow_conn[1].config,baseline[1].config);
    assert_eq!(slow_config[1].config.total_ms,37);
    assert_eq!(slow_config[1].connection,baseline[1].connection);
    assert_eq!(slow_conn[2],baseline[2]);assert_eq!(slow_config[2],baseline[2]);
    assert_eq!(baseline[2].config.count,0);
}
