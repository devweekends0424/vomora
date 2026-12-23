//! Advisory battery telemetry from the macOS Bluetooth reporter. The audio UID
//! must contain the exact Bluetooth address; aliases and display names are not IDs.
use serde_json::Value;
use std::io::{ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const REFRESH_EVERY: Duration = Duration::from_secs(3);
const PROBE_TIMEOUT: Duration = Duration::from_millis(1600);
const MAX_REPORT: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Address([u8; 6]);

fn address(text: &str) -> Option<Address> {
    let bytes = text.as_bytes();
    if bytes.len() != 17 || !matches!(bytes[2], b'-' | b':') {
        return None;
    }
    let mut canonical = [0; 6];
    for (i, byte) in canonical.iter_mut().enumerate() {
        let offset = i * 3;
        if i != 0 && bytes[offset - 1] != bytes[2] {
            return None;
        }
        let hi = char::from(bytes[offset]).to_digit(16)?;
        let lo = char::from(bytes[offset + 1]).to_digit(16)?;
        *byte = (hi * 16 + lo) as u8;
    }
    Some(Address(canonical))
}

fn output_address(uid: &str) -> Option<Address> {
    address(uid.strip_suffix(":output")?)
}

fn whole_device_percent(report: &[u8], wanted: Address) -> Option<u8> {
    let document: Value = serde_json::from_slice(report).ok()?;
    let mut matched = None;
    for section in document.get("SPBluetoothDataType")?.as_array()? {
        let Some(devices) = section.get("device_connected").and_then(Value::as_array) else {
            continue;
        };
        for wrapper in devices {
            for entry in wrapper.as_object()?.values() {
                if entry
                    .get("device_address")
                    .and_then(Value::as_str)
                    .and_then(address)
                    == Some(wanted)
                {
                    if matched.replace(entry).is_some() {
                        return None; // Ambiguous, even if the reported percentages agree.
                    }
                }
            }
        }
    }
    // Apple's reporter exposes Main alongside separate left/right/case keys.
    // Component readings, numeric values with unknown units, and missing values
    // cannot establish that the entire audio output has no remaining battery.
    let value = matched?.get("device_batteryLevelMain")?.as_str()?;
    let digits = value.trim().strip_suffix('%')?.trim();
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u8>().ok().filter(|&percent| percent <= 100)
}

fn read_battery(wanted: Address) -> Option<u8> {
    let mut child = Command::new("/usr/sbin/system_profiler")
        .args([
            "-timeout",
            "1",
            "-json",
            "-detailLevel",
            "basic",
            "SPBluetoothDataType",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let report = read_probe(&mut child, PROBE_TIMEOUT, MAX_REPORT)?;
    whole_device_percent(&report, wanted)
}

// Own the pipe on the probe worker itself: no blocking reader to orphan
// when the reporter exits unsuccessfully or the deadline expires.
fn read_probe(child: &mut Child, timeout: Duration, limit: usize) -> Option<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let result = drain_probe(child, deadline, limit);
    // Always reap the exact child we started. No process search or group kill.
    if !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn drain_probe(child: &mut Child, deadline: Instant, limit: usize) -> Option<Vec<u8>> {
    let mut stdout = child.stdout.take()?;
    let fd = stdout.as_raw_fd();
    // The ChildStdout owns this descriptor for the lifetime of both calls.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return None;
    }
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 8192];
    let mut eof = false;
    while Instant::now() < deadline {
        if !eof {
            // Bound each draining step so a continuously writable pipe
            // cannot prevent us from observing the deadline.
            for _ in 0..8 {
                match stdout.read(&mut chunk) {
                    Ok(0) => { eof = true; break; }
                    Ok(n) => {
                        if n > limit.saturating_sub(bytes.len()) {
                            return None;
                        }
                        bytes.extend_from_slice(&chunk[..n]);
                    }
                    Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => break,
                    Err(_) => return None,
                }
            }
        }
        match child.try_wait().ok()? {
            Some(status) if !status.success() => return None,
            Some(_) if eof => return Some(bytes),
            _ => {}
        }
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(5)));
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Probe {
    address: Address,
    generation: u64,
    serial: u64,
    started: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollState {
    Ready(Option<u8>),
    Pending,
}

/// Read-only diagnostic state, never used as a route authorization or logged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BatteryObservation {
    Pending,
    Unavailable,
    Reported { percent: u8, probe_started: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BatteryStatus { Pending, Unavailable, Expired, Reported { percent: u8, age: Duration } }

impl BatteryObservation {
    pub(crate) fn status(self, now: Instant) -> BatteryStatus {
        match self {
            Self::Pending => BatteryStatus::Pending,
            Self::Unavailable => BatteryStatus::Unavailable,
            Self::Reported { percent, probe_started } => {
                let age=now.saturating_duration_since(probe_started);
                if age >= REFRESH_EVERY { BatteryStatus::Expired } else { BatteryStatus::Reported {percent,age} }
            }
        }
    }
}

// Zero can close an output path, unlike a positive or unknown reading. Each
// preflight (and playback recheck after synthesis) gets a fresh fence.
#[derive(Clone, Copy)]
pub(super) struct ZeroFence(u64);

#[derive(Default)]
struct Cache {
    active: Option<Address>,
    generation: u64,
    serial: u64,
    in_flight: Option<Probe>,
    sample: Option<(Probe, Option<u8>)>,
}

impl Cache {
    fn fence(&self) -> ZeroFence {
        ZeroFence(self.serial)
    }

    fn request(&mut self, wanted: Address, now: Instant, fence: ZeroFence) -> (PollState, Option<Probe>) {
        if let Some((probe, percent)) = self.sample
            && self.active == Some(wanted)
            && probe.address == wanted
            && probe.generation == self.generation
            && now.saturating_duration_since(probe.started) < REFRESH_EVERY
            && (percent != Some(0) || probe.serial > fence.0)
        {
            return (PollState::Ready(percent), None);
        }
        if self.in_flight.is_some() {
            return (PollState::Pending, None);
        }
        if self.active != Some(wanted) {
            self.active = Some(wanted);
            self.generation = self.generation.wrapping_add(1);
        }
        self.sample = None;
        let Some(serial) = self.serial.checked_add(1) else {
            return (PollState::Ready(None), None);
        };
        self.serial = serial;
        let probe = Probe { address: wanted, generation: self.generation, serial, started: now };
        self.in_flight = Some(probe);
        (PollState::Pending, Some(probe))
    }

    fn finish(&mut self, probe: Probe, percent: Option<u8>) {
        if self.in_flight == Some(probe) {
            self.in_flight = None;
            if self.active == Some(probe.address) && self.generation == probe.generation {
                self.sample = Some((probe, percent));
            }
        }
    }

    fn diagnostic(&self, wanted: Address, fence: ZeroFence) -> BatteryObservation {
        if let Some((probe, value)) = self.sample
            && self.active == Some(wanted) && probe.address == wanted && probe.generation == self.generation
            && (value != Some(0) || probe.serial > fence.0)
        {
            return value.map_or(BatteryObservation::Unavailable, |percent|
                BatteryObservation::Reported {percent,probe_started:probe.started});
        }
        if self.in_flight.is_some_and(|p| p.address==wanted && p.generation==self.generation) {
            BatteryObservation::Pending
        } else {
            BatteryObservation::Unavailable
        }
    }

    fn invalidate(&mut self, wanted: Address) {
        if self.active == Some(wanted) {
            self.generation = self.generation.wrapping_add(1);
            self.sample = None;
        }
    }
}

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

pub(super) fn new_zero_fence() -> ZeroFence {
    // A poisoned cache never returns samples, including cached zero.
    cache().lock().map(|cache| cache.fence()).unwrap_or(ZeroFence(u64::MAX))
}

fn observe(wanted: Address, fence: ZeroFence) -> PollState {
    let (state, launch) = match cache().lock() {
        Ok(mut cache) => cache.request(wanted, Instant::now(), fence),
        Err(_) => return PollState::Ready(None),
    };
    if let Some(probe) = launch
        && std::thread::Builder::new()
            .name("vomora-bt-battery".into())
            .spawn(move || {
                let percent = read_battery(probe.address);
                if let Ok(mut cache) = cache().lock() {
                    cache.finish(probe, percent);
                }
            })
            .is_err()
    {
        if let Ok(mut cache) = cache().lock() {
            cache.finish(probe, None);
        }
        return PollState::Ready(None);
    }
    state
}

/// No waiting, settings changes, or playback are needed to poll.
pub(super) fn poll(uid: &str, fence: ZeroFence) -> Option<u8> {
    match observe(output_address(uid)?, fence) {
        PollState::Ready(percent) => percent,
        PollState::Pending => None,
    }
}

/// An observed disconnect invalidates positive, unknown and zero readings.
/// The old reporter still owns its slot but cannot publish into the new generation.
pub(super) fn invalidate_uid(uid: &str) {
    let Some(wanted) = output_address(uid) else {
        return;
    };
    if let Ok(mut cache) = cache().lock() {
        cache.invalidate(wanted);
    }
}

pub(super) fn diagnostic_observation(uid: &str, fence: ZeroFence) -> BatteryObservation {
    let Some(wanted) = output_address(uid) else { return BatteryObservation::Unavailable; };
    cache().lock().map(|cache| cache.diagnostic(wanted,fence)).unwrap_or(BatteryObservation::Unavailable)
}

pub(super) fn initial_percent(uid: &str, fence: ZeroFence) -> Option<u8> {
    let wanted = output_address(uid)?;
    wait_for_initial_percent(Instant::now, std::thread::sleep, || observe(wanted, fence))
}

fn wait_for_initial_percent(
    now: impl Fn() -> Instant,
    mut sleep: impl FnMut(Duration),
    mut poll: impl FnMut() -> PollState,
) -> Option<u8> {
    let deadline = now() + Duration::from_millis(250);
    loop {
        if let PollState::Ready(percent) = poll() {
            return percent;
        }
        let remaining = deadline.saturating_duration_since(now());
        if remaining.is_zero() {
            return None;
        }
        sleep(remaining.min(Duration::from_millis(5)));
        if now() >= deadline {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const UID: &str = "02-41-83-57-26-01:output";

    #[test]
    fn reconcile_v0018_probe_pending_empty_report_and_confirmed_zero_stay_distinct() {
        let wanted=output_address(UID).unwrap();
        let now=Instant::now();
        let mut cache=Cache::default();
        let fence=cache.fence();
        let (_,probe)=cache.request(wanted,now,fence);
        assert_eq!(cache.diagnostic(wanted,fence).status(now),BatteryStatus::Pending);
        cache.finish(probe.unwrap(),None);
        assert_eq!(cache.diagnostic(wanted,fence).status(now),BatteryStatus::Unavailable);
        let later=now+REFRESH_EVERY;
        let (_,probe)=cache.request(wanted,later,fence);
        cache.finish(probe.unwrap(),Some(0));
        assert_eq!(cache.diagnostic(wanted,fence).status(later),BatteryStatus::Reported{percent:0,age:Duration::ZERO});
        assert_eq!(cache.diagnostic(wanted,cache.fence()).status(later),BatteryStatus::Unavailable);
    }

    #[test]
    fn reconcile_v0019_preview_at_deadline_expires_instead_of_turning_into_zero() {
        let now=Instant::now();
        for percent in [0,1,85] {
            let report=BatteryObservation::Reported{percent,probe_started:now};
            assert_eq!(report.status(now+Duration::from_secs(2)),
                BatteryStatus::Reported{percent,age:Duration::from_secs(2)});
            assert_eq!(report.status(now+REFRESH_EVERY),BatteryStatus::Expired);
        }
    }

    #[test]
    fn initial_probe_wait_is_capped_at_250ms_and_unknown_is_not_zero() {
        use std::cell::Cell;
        let started = Instant::now();
        let elapsed = Cell::new(Duration::ZERO);
        let polls = Cell::new(0);
        let result = wait_for_initial_percent(
            || started + elapsed.get(),
            |sleep| elapsed.set(elapsed.get() + sleep),
            || { polls.set(polls.get() + 1); PollState::Pending },
        );
        assert_eq!(result, None);
        assert_eq!(elapsed.get(), Duration::from_millis(250));
        assert_eq!(polls.get(), 50);
        assert!(super::super::check_battery(result).is_ok());

        assert_eq!(wait_for_initial_percent(
            Instant::now, |_| panic!("zero is a finished reading"),
            || PollState::Ready(Some(0)),
        ), Some(0));
        assert_eq!(wait_for_initial_percent(
            Instant::now, |_| panic!("no reporter left to wait for"),
            || PollState::Ready(None),
        ), None);
    }

    #[test]
    fn probe_timeout_nonzero_and_large_report_are_reaped_before_next_success() {
        let fixture = |script: &str| Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn().unwrap();
        for (script, timeout, limit) in [
            ("while :; do :; done", Duration::from_millis(35), 64),
            ("printf bad; exit 7", Duration::from_secs(1), 64),
            ("printf '0123456789'", Duration::from_secs(1), 4),
        ] {
            let mut child = fixture(script);
            assert!(read_probe(&mut child, timeout, limit).is_none());
            assert!(child.try_wait().unwrap().is_some(), "child remains after {script}");
            assert!(child.stdout.is_none());
        }
        let mut child = fixture("printf good");
        assert_eq!(read_probe(&mut child, Duration::from_secs(1), 64).as_deref(), Some(b"good".as_slice()));
        assert!(child.try_wait().unwrap().unwrap().success());
    }


    fn read(connected: Value) -> Option<u8> {
        let report = json!({"SPBluetoothDataType":[{
            "device_connected": connected,
            "device_not_connected":[{"Same label":{
                "device_address":"02-41-83-57-26-01","device_batteryLevelMain":"0%"
            }}]
        }]});
        whole_device_percent(
            &serde_json::to_vec(&report).unwrap(),
            output_address(UID).unwrap(),
        )
    }


    #[test]
    fn reconcile_v0020_same_display_name_on_other_address_at_zero_cannot_block_selected_route() {
        use crate::audio_output::automatic_route::resolve;
        let neighbor=json!({"Twin": {"device_address":format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 2u8),"device_batteryLevelMain":"0%"}});
        let selected=json!({"Twin": {"device_address":format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 1u8)}});
        let selected_positive=json!({"Twin": {"device_address":format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 1u8),"device_batteryLevelMain":"1%"}});
        for percent in [read(json!([neighbor.clone(),selected])),read(json!([selected_positive,neighbor]))] {
            assert_ne!(percent,Some(0));
            assert_eq!(resolve(None, |_| panic!("not fixed"),
                || super::super::check_battery(percent).map(|()|"selected"),
                || panic!("other device cannot cause fallback")),Ok("selected"));
        }
    }

    #[test]
    fn reconcile_v0021_duplicate_exact_address_is_unknown_even_when_readings_agree() {
        for value in ["0%","45%","100%"] {
            let a=json!({"A": {"device_address":format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 1u8),"device_batteryLevelMain":value}});
            let b=json!({"B": {"device_address":"02-41-83-57-26-01","device_batteryLevelMain":value}});
            assert_eq!(read(json!([a.clone(),b.clone()])),None);
            assert_eq!(read(json!([b,a])),None);
        }
    }

    #[test]
    fn reconcile_v0022_only_confirmed_whole_device_percent_zero_reaches_the_battery_stop_gate() {
        for (value,blocked) in [(json!(0),false),(json!("0"),false),(json!("0mAh"),false),
            (json!("0 % remaining"),false),(json!("0.0%"),false),(json!("101%"),false),
            (json!(" 1 % "),false),(json!("0%"),true)]
        {
            let percent=read(json!([{"Selected": {"device_address":format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 1u8),"device_batteryLevelMain":value}}]));
            assert_eq!(super::super::check_battery(percent).is_err(),blocked);
        }
    }

    #[test]
    fn reconcile_v0023_component_only_zero_never_triggers_automatic_fallback() {
        component_only_zero_does_not_select_another_speaker();
    }

    #[test]
    fn reconcile_v0024_cached_and_late_zero_do_not_cross_disconnect_generation() {
        let uid=output_address(UID).unwrap();
        let now=Instant::now();
        let mut cache=Cache::default();
        let fence=cache.fence();
        let cached=cache.request(uid,now,fence).1.unwrap();
        cache.finish(cached,Some(0));
        assert_eq!(cache.request(uid,now,fence),(PollState::Ready(Some(0)),None));
        let old_again=cache.request(uid,now,cache.fence()).1.unwrap();
        cache.invalidate(uid);
        assert_eq!(cache.request(uid,now,fence),(PollState::Pending,None));
        cache.finish(old_again,Some(0));
        let new=cache.request(uid,now+Duration::from_millis(50),fence).1.unwrap();
        assert_ne!(new.generation,cached.generation);
        cache.finish(new,Some(38));
        cache.finish(old_again,Some(0)); // late completion cannot overwrite a newer sample, either
        assert_eq!(cache.request(uid,now+Duration::from_millis(51),fence),(PollState::Ready(Some(38)),None));
    }


    #[test]
    fn strict_identity_and_connected_whole_device_value() {
        assert_eq!(output_address(UID), address(&format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 1u8)));
        assert!(output_address("prefix-02-41-83-57-26-01:output").is_none());
        assert!(output_address("02-41:83-57-26-01:output").is_none());
        assert!(output_address("02-41-83-57-26-01:input").is_none());
        let other = json!({"Same label":{"device_address":format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 2u8),"device_batteryLevelMain":"0%"}});
        let exact = json!({"Different label":{"device_address":format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 1u8),"device_batteryLevelMain":" 78 % "}});
        assert_eq!(read(json!([other, exact])), Some(78));
        assert_eq!(
            read(
                json!([{"Portable":{"device_address":format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 1u8),"device_batteryLevelMain":"0%"}}])
            ),
            Some(0)
        );
        assert_eq!(read(json!([])), None);
    }

    #[test]
    fn rejects_duplicate_components_and_invalid_values() {
        let exact =
            json!({"Output":{"device_address":format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 1u8),"device_batteryLevelMain":"0%"}});
        assert_eq!(read(json!([exact, exact])), None);
        assert_eq!(
            read(
                json!([{"Output":{"device_address":format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 1u8),"device_batteryLevelCase":"0%","device_batteryLevelLeft":"0%"}}])
            ),
            None
        );
        for value in [
            json!(null),
            json!(0),
            json!("0"),
            json!("101%"),
            json!("-0%"),
            json!("not available"),
        ] {
            assert_eq!(
                read(
                    json!([{"Output":{"device_address":format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 1u8),"device_batteryLevelMain":value}}])
                ),
                None
            );
        }
        assert_eq!(
            whole_device_percent(b"incomplete-json", output_address(UID).unwrap()),
            None
        );
    }

    #[test]
    fn component_only_zero_does_not_select_another_speaker() {
        use super::super::check_battery;
        use crate::audio_output::automatic_route::resolve;

        for (left, right, case) in [("0%", "81%", "0%"), ("0%", "0%", "0%")] {
            let percent = read(json!([{"Earbuds":{
                "device_address":format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 1u8),
                "device_batteryLevelLeft":left,
                "device_batteryLevelRight":right,
                "device_batteryLevelCase":case
            }}]));
            assert_eq!(percent, None);
            assert_eq!(
                resolve(
                    None,
                    |_| panic!("no fixed output in automatic mode"),
                    || check_battery(percent).map(|()| "earbuds"),
                    || panic!("component readings must not switch the output"),
                ),
                Ok("earbuds")
            );
        }

        let percent = read(json!([{"Earbuds":{
            "device_address":format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", 2u8, 65u8, 131u8, 87u8, 38u8, 1u8),
            "device_batteryLevelMain":"0%",
            "device_batteryLevelLeft":"81%"
        }}]));
        assert_eq!(percent, Some(0));
        assert_eq!(
            resolve(
                None,
                |_| panic!("no fixed output in automatic mode"),
                || check_battery(percent).map(|()| "earbuds"),
                || Some("wired"),
            ),
            Ok("wired")
        );
    }

    #[test]
    fn reconcile_v0029_ten_quick_requests_share_positive_and_unknown_results_but_refresh_at_three_seconds() {
        let wanted = output_address(UID).unwrap();
        let now = Instant::now();
        for percent in [Some(82), None] {
            let mut cache = Cache::default();
            let mut starts = 0;
            for index in 0..10 {
                let time = now + Duration::from_millis(if index == 9 { 2999 } else { index * 300 });
                let (state, launch) = cache.request(wanted, time, cache.fence());
                if let Some(probe) = launch {
                    starts += 1;
                    assert_eq!(state, PollState::Pending);
                    cache.finish(probe, percent);
                } else {
                    assert_eq!(state, PollState::Ready(percent));
                }
            }
            assert_eq!(starts, 1);
            assert!(cache.request(wanted, now + REFRESH_EVERY, cache.fence()).1.is_some());
        }
    }

    #[test]
    fn waiters_share_worker_not_its_deadline_or_an_old_zero() {
        let wanted = output_address(UID).unwrap();
        let other = address("02-41-83-57-26-02").unwrap();
        let now = Instant::now();
        let mut cache = Cache::default();
        let first = cache.fence();
        let old = cache.request(wanted, now, first).1.unwrap();
        let joined = cache.fence();
        assert_eq!(cache.request(wanted, now + Duration::from_millis(200), joined), (PollState::Pending, None));
        assert_eq!(cache.request(other, now + Duration::from_millis(200), joined), (PollState::Pending, None));
        // The original caller can independently time out or cancel. Its
        // probe is still usable by other callers for a permissive result.
        assert_eq!(cache.in_flight, Some(old));
        assert_eq!(old.started, now);
        cache.finish(old, Some(0));
        assert_eq!(cache.request(wanted, now, first), (PollState::Ready(Some(0)), None));
        // Even if a disconnect was missed (or clock ticks are equal), a
        // new request cannot be rejected by the previously launched zero.
        let fresh = cache.request(wanted, now, joined).1.unwrap();
        cache.finish(old, Some(0)); // stale completion cannot replace the new in-flight observation
        assert_eq!(cache.in_flight, Some(fresh));
        cache.finish(fresh, Some(78));
        assert_eq!(cache.request(wanted, now, joined), (PollState::Ready(Some(78)), None));
        assert!(cache.request(other, now, joined).1.is_some());
    }

    #[test]
    fn abandoned_waiter_does_not_discard_joiners_permissive_observation() {
        let wanted = output_address(UID).unwrap();
        let now = Instant::now();
        let mut cache = Cache::default();
        let old = cache.request(wanted, now, cache.fence()).1.unwrap();
        let joined = cache.fence();
        assert_eq!(cache.request(wanted, now + Duration::from_millis(40), joined), (PollState::Pending, None));
        cache.finish(old, Some(60));
        assert_eq!(cache.request(wanted, now + Duration::from_millis(90), joined), (PollState::Ready(Some(60)), None));
    }

    #[test]
    fn disconnect_invalidates_same_uid_and_rejects_late_zero_probe() {
        let wanted = output_address(UID).unwrap();
        let now = Instant::now();
        let mut cache = Cache::default();
        let first = cache.fence();
        let old = cache.request(wanted, now, first).1.unwrap();
        cache.invalidate(wanted);
        assert_eq!(cache.request(wanted, now, first), (PollState::Pending, None));
        cache.finish(old, Some(0));
        let fresh = cache.request(wanted, now, cache.fence()).1.unwrap();
        assert_ne!(fresh.generation, old.generation);
        cache.finish(fresh, Some(78));
        assert_eq!(cache.request(wanted, now, first), (PollState::Ready(Some(78)), None));
    }

    #[test]
    fn reconcile_v0025_in_flight_zero_from_a_never_stops_or_labels_b() {
        use crate::audio_output::automatic_route::resolve;
        let a=output_address(UID).unwrap();
        let b=address("02-41-83-57-26-02").unwrap();
        let mut cache=Cache::default();
        let now=Instant::now();
        let fence=cache.fence();
        let old=cache.request(a,now,fence).1.unwrap();
        assert_eq!(cache.request(b,now,fence),(PollState::Pending,None));
        assert_eq!(cache.diagnostic(b,fence),BatteryObservation::Unavailable);
        cache.finish(old,Some(0));
        assert_eq!(cache.diagnostic(b,fence),BatteryObservation::Unavailable);
        let new=cache.request(b,now,fence).1.unwrap();
        assert_eq!(cache.diagnostic(b,fence),BatteryObservation::Pending);
        cache.finish(new,Some(1));
        let (PollState::Ready(battery),None)=cache.request(b,now,fence) else {panic!("fresh B missing")};
        let selected=resolve(None, |_| panic!("automatic"), || super::super::check_battery(battery).map(|()|"B"),
            || panic!("A's zero must not trigger alternate output"));
        assert_eq!(selected,Ok("B"));
        assert_eq!(cache.diagnostic(b,fence).status(now),BatteryStatus::Reported{percent:1,age:Duration::ZERO});
    }

    #[test]
    fn invalidating_another_device_does_not_discard_active_sample() {
        let wanted = output_address(UID).unwrap();
        let other = address("02-41-83-57-26-02").unwrap();
        let now = Instant::now();
        let mut cache = Cache::default();
        let first = cache.fence();
        let probe = cache.request(wanted, now, first).1.unwrap();
        cache.finish(probe, Some(0));
        cache.invalidate(other);
        assert_eq!(cache.request(wanted, now, first), (PollState::Ready(Some(0)), None));
        assert!(cache.request(other, now, first).1.is_some());
    }
}
