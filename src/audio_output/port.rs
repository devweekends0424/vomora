//! Replaceable boundary for output timing, enumeration, and lifecycle calls.
//! Route policy remains platform independent in `automatic_route`.

use std::time::Duration;
use std::time::Instant;

pub(super) trait AudioOutputPort {
    type Device;

    fn now(&self) -> Instant;
    fn sleep(&self, duration: Duration);
    fn fixed_output(&self, id: &str) -> Result<Self::Device, String>;
    fn default_output(&self) -> Result<Self::Device, String>;
    fn outputs(&self) -> Result<Vec<Self::Device>, String>;

    fn start(&self, operation: impl FnOnce() -> Result<(), String>) -> Result<(), String>;
    fn stop(&self, operation: impl FnOnce());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FallbackReason {
    BluetoothBatteryEmpty,
    BluetoothDisconnected,
    DefaultUnavailable,
    BuiltinExcluded,
}

fn fallback_reason(error: &str) -> FallbackReason {
    use crate::tts_failure::{
        OUTPUT_BATTERY_EMPTY, OUTPUT_BUILTIN_EXCLUDED, OUTPUT_DISCONNECTED_BEFORE_PLAY,
    };

    match error {
        OUTPUT_BATTERY_EMPTY => FallbackReason::BluetoothBatteryEmpty,
        OUTPUT_DISCONNECTED_BEFORE_PLAY => FallbackReason::BluetoothDisconnected,
        OUTPUT_BUILTIN_EXCLUDED => FallbackReason::BuiltinExcluded,
        _ => FallbackReason::DefaultUnavailable,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RouteSource {
    Fixed,
    SystemDefault,
    AutomaticFallback(FallbackReason),
}

/// Shared dispatch for the app and the no-device fixture. Only automatic mode
/// tries the default first, and only a failed default enumerates alternatives.
pub(super) fn resolve_with_port<P: AudioOutputPort, T>(
    port: &P,
    explicit: Option<&str>,
    fixed: impl FnOnce(P::Device) -> Result<T, String>,
    default: impl FnOnce(P::Device) -> Result<T, String>,
    fallback: impl FnOnce(Vec<P::Device>) -> Option<T>,
) -> Result<(T, RouteSource), String> {
    super::automatic_route::resolve_with_primary_error(
        explicit,
        |id| fixed(port.fixed_output(id)?).map(|item| (item, RouteSource::Fixed)),
        || default(port.default_output()?).map(|item| (item, RouteSource::SystemDefault)),
        |error: &String| {
            fallback(port.outputs().ok()?).map(|item| {
                (item, RouteSource::AutomaticFallback(fallback_reason(error)))
            })
        },
    )
}

/// Preview retains only UI display metadata, never the identity or hardware handle.
pub(super) fn observe_route<T, E>(
    query: impl FnOnce() -> Result<((T, Option<String>), RouteSource), E>,
) -> Result<(RouteSource, Option<String>), E> {
    query().map(|((_, label), source)| (source, label))
}

/// Bound a frozen media clock independently of the overall media deadline.
pub(super) const CLOCK_STALL_LIMIT: Duration = Duration::from_secs(5);

pub(super) struct ClockWatchdog {
    last_progress: Instant,
    last_tick: u64,
}

impl ClockWatchdog {
    pub(super) fn new(now: Instant) -> Self {
        Self { last_progress: now, last_tick: 0 }
    }

    pub(super) fn stalled(&mut self, now: Instant, tick: u64) -> bool {
        if tick > self.last_tick {
            self.last_tick = tick;
            self.last_progress = now;
        }
        now.saturating_duration_since(self.last_progress) >= CLOCK_STALL_LIMIT
    }
}

/// Wait via the same monotonic clock used by the concrete transport, while
/// allowing a fixture to advance time without opening or sleeping on a device.
pub(super) fn wait_for_output<P: AudioOutputPort, E>(
    port: &P,
    timeout: Duration,
    mut poll: impl FnMut() -> Option<Result<(), E>>,
    timed_out: impl FnOnce() -> E,
    stop: impl FnOnce(),
) -> Result<(), E> {
    let started = port.now();
    let result = loop {
        if let Some(result) = poll() {
            break result;
        }
        if port.now().saturating_duration_since(started) >= timeout {
            break Err(timed_out());
        }
        port.sleep(Duration::from_millis(10));
    };
    port.stop(stop);
    result
}

#[cfg(target_os = "macos")]
pub(crate) fn parse_fixed_output_id(id: &str) -> Result<cpal::DeviceId, &'static str> {
    use crate::tts_failure::OUTPUT_SAVED_ID_INVALID;

    let parsed = id.parse::<cpal::DeviceId>().map_err(|_| OUTPUT_SAVED_ID_INVALID)?;
    if parsed.0 != cpal::HostId::CoreAudio
        || parsed.1.trim().is_empty()
        || parsed.1.chars().any(char::is_control)
    {
        return Err(OUTPUT_SAVED_ID_INVALID);
    }
    Ok(parsed)
}

#[cfg(target_os = "macos")]
fn find_fixed_output<T, I: Iterator<Item = T>>(
    saved: &str,
    inventory: impl FnOnce() -> Result<I, String>,
    identity: impl Fn(&T) -> Option<cpal::DeviceId>,
    supports_output: impl Fn(&T) -> bool,
) -> Result<T, String> {
    use crate::tts_failure::{OUTPUT_FIXED_DEVICE_MISSING, OUTPUT_UNAVAILABLE};
    let wanted = parse_fixed_output_id(saved)?;
    let mut saw_unverified_id = false;
    for device in inventory()? {
        match identity(&device) {
            Some(id) if id == wanted => {
                return supports_output(&device).then_some(device).ok_or_else(|| OUTPUT_UNAVAILABLE.to_owned());
            }
            Some(_) => {}
            None => saw_unverified_id = true,
        }
    }
    Err(if saw_unverified_id { OUTPUT_UNAVAILABLE } else { OUTPUT_FIXED_DEVICE_MISSING }.to_owned())
}

#[cfg(target_os = "macos")]
pub(super) struct CoreAudioPort {
    host: cpal::Host,
}

#[cfg(target_os = "macos")]
impl Default for CoreAudioPort {
    fn default() -> Self {
        Self {
            host: cpal::default_host(),
        }
    }
}

#[cfg(target_os = "macos")]
impl AudioOutputPort for CoreAudioPort {
    type Device = cpal::Device;

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn fixed_output(&self, id: &str) -> Result<Self::Device, String> {
        use crate::tts_failure::OUTPUT_UNAVAILABLE;
        use cpal::traits::{DeviceTrait, HostTrait};
        find_fixed_output(
            id,
            || self.host.devices().map_err(|_| OUTPUT_UNAVAILABLE.to_owned()),
            |device| device.id().ok(),
            DeviceTrait::supports_output,
        )
    }

    fn default_output(&self) -> Result<Self::Device, String> {
        use cpal::traits::HostTrait;
        self.host
            .default_output_device()
            .ok_or_else(|| crate::tts_failure::DEFAULT_OUTPUT_UNAVAILABLE.to_owned())
    }

    fn outputs(&self) -> Result<Vec<Self::Device>, String> {
        use cpal::traits::HostTrait;
        self.host
            .output_devices()
            .map(|devices| devices.collect())
            .map_err(|_| crate::tts_failure::OUTPUT_UNAVAILABLE.to_owned())
    }

    fn start(&self, operation: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        operation()
    }

    fn stop(&self, operation: impl FnOnce()) {
        operation();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct MockPort {
        device_count: usize,
        events: RefCell<Vec<&'static str>>,
        fixed_now: Instant,
        elapsed: std::cell::Cell<Duration>,
    }

    impl AudioOutputPort for MockPort {
        type Device = usize;

        fn now(&self) -> Instant {
            self.events.borrow_mut().push("clock");
            self.fixed_now + self.elapsed.get()
        }

        fn sleep(&self, duration: Duration) {
            self.events.borrow_mut().push("sleep");
            self.elapsed.set(self.elapsed.get() + duration);
        }

        fn fixed_output(&self, _id: &str) -> Result<Self::Device, String> {
            self.events.borrow_mut().push("fixed");
            Ok(0)
        }

        fn default_output(&self) -> Result<Self::Device, String> {
            self.events.borrow_mut().push("default");
            Ok(0)
        }

        fn outputs(&self) -> Result<Vec<Self::Device>, String> {
            self.events.borrow_mut().push("enumerate");
            Ok((0..self.device_count).collect())
        }

        fn start(&self, operation: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
            self.events.borrow_mut().push("start");
            operation()
        }

        fn stop(&self, operation: impl FnOnce()) {
            self.events.borrow_mut().push("stop");
            operation();
        }
    }


    fn acceptance_port(n: usize) -> MockPort {
        MockPort { device_count: n, events: RefCell::new(Vec::new()), fixed_now: Instant::now(),
            elapsed: std::cell::Cell::new(Duration::ZERO) }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reconcile_v0001_mock_utterances_display_resolved_fixed_default_and_fallback_labels() {
        let p = acceptance_port(2);
        let summary = |(name, route)| crate::studio_controls::speech_route_summary(
            route, Some(name), crate::UiLanguage::Japanese
        );
        let fixed = resolve_with_port(&p, Some("saved-fixture"), |_| Ok("同名機器"),
            |_| panic!("fixed must not inspect default"), |_| panic!("fixed must not enumerate")).unwrap();
        let default = resolve_with_port(&p, None, |_| panic!("not fixed"), |_| Ok("同名機器"),
            |_| panic!("working default has no fallback")).unwrap();
        let alternate = resolve_with_port(&p, None, |_| panic!("not fixed"),
            |_| Err(crate::tts_failure::OUTPUT_UNAVAILABLE.into()), |_| Some("同名機器")).unwrap();
        let lines = [summary(fixed),summary(default),summary(alternate)];
        assert!(lines[0].contains("固定先"));
        assert!(lines[1].contains("システム既定"));
        assert!(lines[2].contains("代替出力") && lines[2].contains("利用できない"));
        assert!(lines.iter().all(|line| line.contains("同名機器")));
        assert_eq!(p.events.into_inner(), ["fixed","default","default","enumerate"]);
    }

    #[test]
    fn reconcile_v0004_only_excluded_builtin_leaves_no_route_to_start_speech() {
        use super::super::automatic_route::*;
        use crate::tts_failure::OUTPUT_BUILTIN_EXCLUDED;
        let p=acceptance_port(1);
        let result=resolve_with_port(&p,None,|_| panic!("automatic"),
            |_| allows_automatic_transport(*b"bltn",true).then_some(0).ok_or(OUTPUT_BUILTIN_EXCLUDED.to_owned()),
            |devices| first_configurable(devices.into_iter().filter_map(|id|
                implicit_fallback_priority(*b"bltn",true).map(|rank| (rank,"internal".into(),id))).collect(),&[],
                |_| panic!("excluded internal route must not be opened")));
        let launched=std::cell::Cell::new(0);
        if result.is_ok() { p.start(|| { launched.set(launched.get()+1); Ok(()) }).unwrap(); }
        assert_eq!(result,Err(OUTPUT_BUILTIN_EXCLUDED.into()));
        assert_eq!(launched.get(),0);
        assert_eq!(p.events.into_inner(),["default","enumerate"]);
    }

    #[test]
    fn reconcile_v0005_silent_observation_yields_alternate_name_without_lifecycle_events() {
        use crate::tts_failure::OUTPUT_DISCONNECTED_BEFORE_PLAY;
        let p=acceptance_port(2);
        let snapshot=observe_route(|| resolve_with_port(&p,None,|_| panic!("automatic"),
            |_| Err(OUTPUT_DISCONNECTED_BEFORE_PLAY.into()),
            |devices| devices.last().map(|_| ("private-uid",Some("Fixture USB".into()))))).unwrap();
        assert_eq!(snapshot,(RouteSource::AutomaticFallback(FallbackReason::BluetoothDisconnected),Some("Fixture USB".into())));
        assert_eq!(p.events.into_inner(), ["default","enumerate"]);
    }

    #[test]
    fn reconcile_v0006_internal_config_failure_passes_exactly_one_working_wired_uid() {
        use super::super::automatic_route::*;
        use crate::tts_failure::OUTPUT_UNAVAILABLE;
        let p=acceptance_port(3);
        let mut attempted=Vec::new();
        let devices=[("internal",*b"bltn",false),("wanted-usb",*b"usb ",true),("other-usb",*b"usb ",true)];
        let (uid,route)=resolve_with_port(&p,None,|_| panic!("automatic"),|_| Err(OUTPUT_UNAVAILABLE.into()),|inventory| {
            let ranked=inventory.into_iter().filter_map(|i| {
                let d=devices[i];
                implicit_fallback_priority(d.1,false).map(|rank|(rank,d.0.into(),d))
            }).collect();
            first_configurable(ranked,&["wanted-usb".into()], |d| { attempted.push(d.0); d.2.then_some(d.0) })
        }).unwrap();
        assert_eq!(attempted,["internal","wanted-usb"]);
        assert_eq!(route, RouteSource::AutomaticFallback(FallbackReason::DefaultUnavailable));
        let mut dispatched=Vec::new();
        p.start(|| { dispatched.push(uid); Ok(()) }).unwrap();
        assert_eq!(dispatched,["wanted-usb"]);
        assert_eq!(p.events.into_inner(),["default","enumerate","start"]);
    }


    fn silent_port_cycle(port: &impl AudioOutputPort<Device = usize>) -> Vec<usize> {
        let devices = resolve_with_port(
            port,
            None,
            |_| panic!("automatic mode must not resolve a fixed device"),
            |_| Err("fixture default unavailable".to_owned()),
            Some,
        )
        .unwrap();
        let fixed = resolve_with_port(
            port,
            Some("fixture-fixed"),
            Ok,
            |_| panic!("fixed mode must not try default"),
            |_| panic!("fixed mode must not enumerate devices"),
        )
        .unwrap();
        assert_eq!(fixed, (0, RouteSource::Fixed));
        port.start(|| Ok(())).unwrap();
        let mut polls = 0;
        assert_eq!(
            wait_for_output(
                port,
                Duration::from_millis(25),
                || {
                    polls += 1;
                    (polls == 2).then_some(Ok(()))
                },
                || "fixture timeout",
                || {},
            ),
            Ok(())
        );
        assert_eq!(polls, 2);
        assert_eq!(devices.1, RouteSource::AutomaticFallback(FallbackReason::DefaultUnavailable));
        devices.0
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reconcile_v0008_fixed_output_distinguishes_invalid_missing_unavailable_and_reconnect() {
        use crate::tts_failure::{
            OUTPUT_FIXED_DEVICE_MISSING, OUTPUT_SAVED_ID_INVALID, OUTPUT_UNAVAILABLE,
            speech_recovery_status,
        };
        let id = |uid: &str| cpal::DeviceId(cpal::HostId::CoreAudio, uid.to_owned());
        let a = (Some(id("a:output")), "Twin USB", true);
        let b = (Some(id("b:output")), "Twin USB", true);
        let unverified = (None, "Twin USB", true);
        let no_output = (Some(id("b:output")), "Twin USB", false);
        let fixed = id("b:output").to_string();
        let select = |devices: Vec<(Option<cpal::DeviceId>, &'static str, bool)>| {
            find_fixed_output(&fixed, || Ok(devices.into_iter()), |d| d.0.clone(), |d| d.2)
        };
        let malformed = [
            "not-a-cpal-id".to_owned(),
            id(" ").to_string(),
            id(&format!("b{}output", char::from(127))).to_string(),
        ];
        for invalid in malformed {
            let result = find_fixed_output(
                &invalid,
                || -> Result<std::iter::Empty<()>, String> { panic!("invalid ID must not query inventory") },
                |_| None,
                |_| false,
            );
            assert_eq!(result, Err(OUTPUT_SAVED_ID_INVALID.to_owned()));
        }
        assert_eq!(select(vec![a.clone(), b.clone()]), Ok(b.clone()));
        assert_eq!(select(vec![b.clone(), a.clone()]), Ok(b.clone()));
        assert_eq!(select(vec![a.clone()]), Err(OUTPUT_FIXED_DEVICE_MISSING.to_owned()));
        assert_eq!(select(vec![a.clone(), unverified]), Err(OUTPUT_UNAVAILABLE.to_owned()));
        assert_eq!(select(vec![a.clone(), no_output]), Err(OUTPUT_UNAVAILABLE.to_owned()));
        let inventory_failed = find_fixed_output(
            &fixed,
            || -> Result<std::iter::Empty<()>, String> { Err(OUTPUT_UNAVAILABLE.to_owned()) },
            |_| None,
            |_| false,
        );
        assert_eq!(inventory_failed, Err(OUTPUT_UNAVAILABLE.to_owned()));
        assert_eq!(select(vec![a, b.clone()]), Ok(b));
        assert!(speech_recovery_status(OUTPUT_SAVED_ID_INVALID).contains("選び直し"));
        assert!(speech_recovery_status(OUTPUT_FIXED_DEVICE_MISSING).contains("再接続"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reconcile_v0002_same_alternate_different_failure_returns_distinct_visible_reason() {
        use crate::tts_failure::{OUTPUT_BATTERY_EMPTY, OUTPUT_UNAVAILABLE};
        let p = acceptance_port(2);
        let resolve = |reason: &str| resolve_with_port(&p, None, |_| panic!("automatic"),
            |_| Err(reason.to_owned()), |_| Some("USB fixture")).unwrap();
        let (a, battery) = resolve(OUTPUT_BATTERY_EMPTY);
        let (b, config) = resolve(OUTPUT_UNAVAILABLE);
        assert_eq!(a, b);
        for (lang, one, other) in [(crate::UiLanguage::Japanese, "残量0%", "利用できない"),
            (crate::UiLanguage::English, "reported 0%", "output unavailable")] {
            let x = crate::studio_controls::speech_route_summary(battery, Some(a), lang);
            let y = crate::studio_controls::speech_route_summary(config, Some(b), lang);
            assert_ne!(x, y);
            assert!(x.contains(one) && !x.contains(other));
            assert!(y.contains(other) && !y.contains(one));
            assert_eq!(x.lines().count(), 1);
            assert_eq!(y.lines().count(), 1);
        }
        assert_eq!(p.events.into_inner(), ["default","enumerate","default","enumerate"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reconcile_v0007_same_name_disconnect_does_not_dispatch_until_new_utterance() {
        let id = |uid: &str| cpal::DeviceId(cpal::HostId::CoreAudio, uid.to_owned());
        let a = (Some(id("a:output")), "Twin USB");
        let b = (Some(id("b:output")), "Twin USB");
        let fixed = id("b:output").to_string();
        let mut issued = Vec::new();
        let mut launch = |turn, devices: Vec<(Option<cpal::DeviceId>, &'static str)>| {
            let result = find_fixed_output(&fixed, || Ok(devices.into_iter()), |d| d.0.clone(), |_| true);
            if let Ok((Some(actual), _)) = result.as_ref() {
                issued.push((turn, actual.to_string()));
            }
            result.map(|_| ())
        };
        assert_eq!(launch(1, vec![a.clone(), b.clone()]), Ok(()));
        assert_eq!(launch(2, vec![a.clone()]), Err(crate::tts_failure::OUTPUT_FIXED_DEVICE_MISSING.to_owned()));
        assert_eq!(launch(3, vec![a, b]), Ok(()));
        assert_eq!(issued, [(1, fixed.clone()), (3, fixed)]);
    }

    #[test]
    fn reconcile_v0045_fallback_leaves_bgm_input_and_mock_os_settings_unchanged() {
        let settings = crate::AppSettings { bgm_output_device_id: Some("music".into()), microphone_device_id: Some("mic".into()), ..Default::default() };
        let before = serde_json::to_value(&settings).unwrap();
        let default = std::cell::Cell::new("system-fixture");
        let p=acceptance_port(2);
        let policy = crate::SpeechOutputPolicy::capture(&settings);
        let selected = policy.resolve(|device,_,_| resolve_with_port(&p, device, |_| panic!("automatic"),
            |_| Err(crate::tts_failure::OUTPUT_UNAVAILABLE.into()), |_| Some("wired"))).unwrap();
        assert_eq!(selected.0,"wired");
        assert_eq!(serde_json::to_value(&settings).unwrap(),before);
        assert_eq!(default.get(),"system-fixture");
        assert_eq!(p.events.into_inner(),["default","enumerate"]);
    }

    #[test]
    fn same_fallback_device_keeps_the_exact_default_rejection_reason() {
        use crate::tts_failure::{
            OUTPUT_BATTERY_EMPTY, OUTPUT_BUILTIN_EXCLUDED, OUTPUT_DISCONNECTED_BEFORE_PLAY,
            OUTPUT_UNAVAILABLE,
        };
        let port = MockPort {
            device_count: 2,
            events: RefCell::new(Vec::new()),
            fixed_now: Instant::now(),
            elapsed: std::cell::Cell::new(Duration::ZERO),
        };
        for (error, reason) in [
            (OUTPUT_BATTERY_EMPTY, FallbackReason::BluetoothBatteryEmpty),
            (OUTPUT_DISCONNECTED_BEFORE_PLAY, FallbackReason::BluetoothDisconnected),
            (OUTPUT_UNAVAILABLE, FallbackReason::DefaultUnavailable),
            (OUTPUT_BUILTIN_EXCLUDED, FallbackReason::BuiltinExcluded),
        ] {
            let reject_default = |_| Err::<usize, _>(error.to_owned());
            assert_eq!(
                resolve_with_port(&port, None, Ok, reject_default, |outputs| outputs.last().copied()),
                Ok((1, RouteSource::AutomaticFallback(reason)))
            );
            assert_eq!(port.events.replace(Vec::new()), ["default", "enumerate"]);
            assert_eq!(
                resolve_with_port(&port, None, Ok, reject_default, |_| None),
                Err(error.to_owned())
            );
            assert_eq!(port.events.replace(Vec::new()), ["default", "enumerate"]);
        }
    }

    #[test]
    fn read_only_route_observation_tags_the_exact_branch_and_never_starts_audio() {
        let port = MockPort {
            device_count: 2,
            events: RefCell::new(Vec::new()),
            fixed_now: Instant::now(),
            elapsed: std::cell::Cell::new(Duration::ZERO),
        };
        assert_eq!(resolve_with_port(&port, None, Ok, Ok, |_| panic!()),
                   Ok((0, RouteSource::SystemDefault)));
        assert_eq!(port.events.replace(Vec::new()), ["default"]);
        let unavailable = |_| Err::<usize, _>("unavailable".to_owned());
        assert_eq!(resolve_with_port(&port, None, Ok, unavailable, |outputs| outputs.last().copied()),
                   Ok((1, RouteSource::AutomaticFallback(FallbackReason::DefaultUnavailable))));
        assert_eq!(port.events.replace(Vec::new()), ["default", "enumerate"]);
        assert_eq!(resolve_with_port(&port, Some("selected"), Ok, |_| panic!(), |_| panic!()),
                   Ok((0, RouteSource::Fixed)));
        assert_eq!(port.events.replace(Vec::new()), ["fixed"]);
        assert_eq!(resolve_with_port(&port, Some("selected"), unavailable, |_| panic!(), |_| panic!()),
                   Err("unavailable".to_owned()));
        assert_eq!(port.events.replace(Vec::new()), ["fixed"]);
        assert_eq!(resolve_with_port(&port, None, Ok, unavailable, |_| None),
                   Err("unavailable".to_owned()));
        assert_eq!(port.events.replace(Vec::new()), ["default", "enumerate"]);
    }

    #[test]
    fn reconcile_v0015_replaceable_port_emits_the_same_lifecycle_events_for_any_device_count() {
        let fixed_now = Instant::now();
        let small = MockPort {
            device_count: 1,
            events: RefCell::new(Vec::new()),
            fixed_now,
            elapsed: std::cell::Cell::new(Duration::ZERO),
        };
        let large = MockPort {
            device_count: 7,
            events: RefCell::new(Vec::new()),
            fixed_now,
            elapsed: std::cell::Cell::new(Duration::ZERO),
        };

        assert_eq!(silent_port_cycle(&small), [0]);
        assert_eq!(silent_port_cycle(&large), (0..7).collect::<Vec<_>>());
        assert_eq!(
            *small.events.borrow(),
            [
                "default",
                "enumerate",
                "fixed",
                "start",
                "clock",
                "clock",
                "sleep",
                "stop"
            ]
        );
        assert_eq!(
            *large.events.borrow(),
            [
                "default",
                "enumerate",
                "fixed",
                "start",
                "clock",
                "clock",
                "sleep",
                "stop"
            ]
        );
    }

    #[test]
    fn stalled_clock_fails_and_drops_before_another_session_can_start() {
        for progress in [false, true] {
            let port = MockPort {
                device_count: 0,
                events: RefCell::new(Vec::new()),
                fixed_now: Instant::now(),
                elapsed: std::cell::Cell::new(Duration::ZERO),
            };
            let mut clock = ClockWatchdog::new(port.now());
            let lifecycle = RefCell::new(Vec::new());
            port.start(|| { lifecycle.borrow_mut().push("old start"); Ok(()) }).unwrap();
            let result = wait_for_output(
                &port,
                Duration::from_secs(90),
                || {
                    let ticks = u64::from(progress && port.elapsed.get() >= Duration::from_secs(2));
                    clock.stalled(port.now(), ticks).then_some(Err("clock stalled"))
                },
                || "unexpected overall timeout",
                || lifecycle.borrow_mut().push("old drop"),
            );
            assert_eq!(result, Err("clock stalled"));
            lifecycle.borrow_mut().push("terminal available");
            port.start(|| { lifecycle.borrow_mut().push("next start"); Ok(()) }).unwrap();
            assert_eq!(port.elapsed.get(), CLOCK_STALL_LIMIT + Duration::from_secs(2 * u64::from(progress)));
            assert_eq!(*lifecycle.borrow(), ["old start", "old drop", "terminal available", "next start"]);
        }
    }

    #[test]
    fn timeout_and_cancellation_stop_once_using_the_same_wait_entry() {
        for cancel in [false, true] {
            let port = MockPort {
                device_count: 0,
                events: RefCell::new(Vec::new()),
                fixed_now: Instant::now(),
                elapsed: std::cell::Cell::new(Duration::ZERO),
            };
            let stopped = std::cell::Cell::new(0);
            let result = wait_for_output(
                &port,
                Duration::from_millis(20),
                || cancel.then_some(Err("cancelled")),
                || "timeout",
                || stopped.set(stopped.get() + 1),
            );
            assert_eq!(result, Err(if cancel { "cancelled" } else { "timeout" }));
            assert_eq!(stopped.get(), 1);
            assert_eq!(
                port.elapsed.get(),
                Duration::from_millis(if cancel { 0 } else { 20 })
            );
        }
    }
}
