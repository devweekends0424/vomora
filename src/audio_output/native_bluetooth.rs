//! Native, in-memory WAV playback for a selected Bluetooth audio device.
use crate::{
    tts_failure::{
        OUTPUT_BATTERY_EMPTY, OUTPUT_DISCONNECTED, OUTPUT_DISCONNECTED_BEFORE_PLAY,
        OUTPUT_ROUTE_CHANGED, OUTPUT_UNAVAILABLE, SpeechFailure,
    },
    voice_gain::VoiceGain,
};
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_foundation::{NSData, NSString};
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null;
use std::time::Duration;

use super::port::{AudioOutputPort, CoreAudioPort};

#[path = "bluetooth_battery.rs"]
mod bluetooth_battery;
pub(crate) use bluetooth_battery::{BatteryObservation, BatteryStatus};

#[repr(C)]
struct Property {
    selector: u32,
    scope: u32,
    element: u32,
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyData(
        object_id: u32,
        address: *const Property,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> i32;
}

#[link(name = "AVFAudio", kind = "framework")]
unsafe extern "C" {}

fn read_u32_property(object: u32, selector: [u8; 4], uid: Option<&NSString>) -> Result<u32, ()> {
    let address = Property {
        selector: u32::from_be_bytes(selector),
        scope: u32::from_be_bytes(*b"glob"),
        element: 0,
    };
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let uid_pointer = uid.map(|uid| uid as *const NSString);
    // The CFStringRef qualifier is passed by reference.
    let (qualifier_size, qualifier) = uid_pointer.as_ref().map_or((0, null()), |pointer| {
        (
            size_of::<*const NSString>() as u32,
            (pointer as *const *const NSString).cast(),
        )
    });
    // Both of the properties used here return a single UInt32.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            &address,
            qualifier_size,
            qualifier,
            &mut size,
            (&mut value as *mut u32).cast(),
        )
    };
    property_value(status, size, value)
}

fn property_value(status: i32, size: u32, value: u32) -> Result<u32, ()> {
    if status == 0 && size == size_of::<u32>() as u32 {
        Ok(value)
    } else {
        Err(())
    }
}

fn device_object(uid: &NSString) -> Result<u32, ()> {
    // kAudioObjectSystemObject = 1; zero is kAudioObjectUnknown.
    read_u32_property(1, *b"uidd", Some(uid))
}

#[derive(Debug, PartialEq, Eq)]
enum OutputConnection {
    Registered,
    Disconnected,
    Unverified,
}

// A failed UID lookup still stops this pinned route, but is not evidence of
// disconnection. A registered object can lack a readable liveness property.
fn output_connection(
    object: Result<u32, ()>,
    alive: impl FnOnce(u32) -> Result<u32, ()>,
) -> OutputConnection {
    match object {
        Ok(0) => OutputConnection::Disconnected,
        Ok(object) if alive(object) == Ok(0) => OutputConnection::Disconnected,
        Ok(_) => OutputConnection::Registered,
        Err(()) => OutputConnection::Unverified,
    }
}

fn check_output_connection(uid: &str, disconnect_status: &'static str) -> Result<(), String> {
    let ns_uid = NSString::from_str(uid);
    let connection = output_connection(device_object(&ns_uid), |object| {
        read_u32_property(object, *b"livn", None)
    });
    connection_result(connection, disconnect_status, || bluetooth_battery::invalidate_uid(uid))
}

fn connection_result(connection: OutputConnection, disconnect_status: &'static str, invalidate: impl FnOnce()) -> Result<(), String> {
    match connection {
        OutputConnection::Registered => Ok(()),
        OutputConnection::Disconnected => {
            invalidate();
            Err(disconnect_status.to_owned())
        }
        OutputConnection::Unverified => Err(OUTPUT_UNAVAILABLE.to_owned()),
    }
}

#[test]
fn reconcile_v0028_failed_lookup_is_unavailable_and_never_invalidates_as_disconnect() {
    let invalidations=std::cell::Cell::new(0);
    for (outcome,wanted) in [
        (output_connection(Err(()), |_| panic!("no object from failed read")), OUTPUT_UNAVAILABLE),
        (output_connection(Ok(0), |_| panic!("no registered object")), OUTPUT_DISCONNECTED_BEFORE_PLAY),
        (output_connection(Ok(7), |_| Ok(0)), OUTPUT_DISCONNECTED_BEFORE_PLAY),
    ] {
        let outcome=connection_result(outcome,OUTPUT_DISCONNECTED_BEFORE_PLAY,
            || invalidations.set(invalidations.get()+1));
        assert_eq!(outcome,Err(wanted.to_owned()));
        if wanted == OUTPUT_UNAVAILABLE { assert_eq!(invalidations.get(),0); }
    }
    assert_eq!(invalidations.get(),2);
}

#[test]
fn disconnect_requires_positive_evidence() {
    use OutputConnection::*;
    assert_eq!(
        output_connection(Ok(0), |_| panic!("unknown object must not be read")),
        Disconnected
    );
    assert_eq!(output_connection(Ok(2), |_| Ok(0)), Disconnected);
    assert_eq!(output_connection(Ok(2), |_| Ok(1)), Registered);
    assert_eq!(output_connection(Ok(2), |_| Err(())), Registered);
    assert_eq!(
        output_connection(Err(()), |_| panic!("failed lookup must not be read")),
        Unverified
    );
}

#[test]
fn uid_lookup_zero_and_os_error_remain_distinct_through_connection_mapping() {
    use OutputConnection::*;

    let no_device = property_value(0, size_of::<u32>() as u32, 0);
    let read_error = property_value(-1, size_of::<u32>() as u32, 0);
    assert_eq!(
        output_connection(no_device, |_| panic!("unknown object must not be read")),
        Disconnected
    );
    assert_eq!(
        output_connection(read_error, |_| panic!("failed lookup must not be read")),
        Unverified
    );

    let registered = property_value(0, size_of::<u32>() as u32, 42);
    let disconnected = property_value(0, size_of::<u32>() as u32, 0);
    assert_eq!(
        output_connection(registered, |_| disconnected),
        Disconnected
    );
}

pub(super) fn device_is_alive(uid: &str) -> bool {
    let uid = NSString::from_str(uid);
    device_object(&uid)
        .ok()
        .filter(|object| *object != 0)
        .and_then(|object| read_u32_property(object, *b"livn", None).ok())
        .is_some_and(|value| value != 0)
}

pub(super) fn output_transport_code(uid: &str) -> Option<[u8; 4]> {
    autoreleasepool(|_| {
        let uid = NSString::from_str(uid);
        let object = device_object(&uid).ok()?;
        if object == 0 {
            return None;
        }
        read_u32_property(object, *b"tran", None)
            .ok()
            .map(u32::to_be_bytes)
    })
}

pub(super) fn bluetooth_transport(uid: &str) -> Option<bool> {
    output_transport_code(uid).map(|transport| matches!(&transport, b"blue" | b"blea"))
}

pub(super) fn check_pinned_connection(
    uid: &str,
    disconnect_status: &'static str,
) -> Result<(), String> {
    autoreleasepool(|_| check_output_connection(uid, disconnect_status))
}

pub(super) fn check_user_pinned_bluetooth_route(
    uid: &str, report: Option<&std::cell::Cell<Option<BatteryObservation>>>,
) -> Result<(), SpeechFailure> {
    check_pinned_connection(uid, OUTPUT_DISCONNECTED_BEFORE_PLAY)?;
    let fence = bluetooth_battery::new_zero_fence();
    let percent = bluetooth_battery::initial_percent(uid, fence);
    if let Some(report) = report {
        report.set(Some(bluetooth_battery::diagnostic_observation(uid, fence)));
    }
    check_battery(percent)
}

fn check_battery(percent: Option<u8>) -> Result<(), SpeechFailure> {
    if percent == Some(0) {
        Err(SpeechFailure::Failed(OUTPUT_BATTERY_EMPTY.to_owned()))
    } else {
        Ok(())
    }
}

fn verify_player_route(obj: &AnyObject, uid: &NSString) -> Result<(), String> {
    let selected: Option<Retained<NSString>> = unsafe { msg_send![obj, currentDevice] };
    verify_current_identity(selected.as_deref(), uid)
}

fn verify_current_identity<T: PartialEq + ?Sized>(selected: Option<&T>, uid: &T) -> Result<(), String> {
    if selected == Some(uid) {
        Ok(())
    } else {
        Err(OUTPUT_ROUTE_CHANGED.to_owned())
    }
}

#[test]
fn reconcile_v0016_zero_alone_blocks_the_pinned_route() {
    assert_eq!(
        check_battery(Some(0)),
        Err(SpeechFailure::Failed(OUTPUT_BATTERY_EMPTY.to_owned()))
    );
    assert!(check_battery(Some(1)).is_ok());
    assert!(check_battery(None).is_ok());
}

#[test]
fn battery_zero_unknown_and_fixed_default_relation_follow_the_route_policy() {
    use std::cell::Cell;

    for (selected_uid, default_uid) in [
        ("bluetooth-default", "bluetooth-default"),
        ("bluetooth-fixed", "other-default"),
    ] {
        let default_called = Cell::new(false);
        let fixed_zero = super::automatic_route::resolve(
            Some(selected_uid),
            |uid| {
                assert_eq!(uid, selected_uid);
                check_battery(Some(0)).map(|()| "fixed-route")
            },
            || {
                default_called.set(true);
                Ok::<_, SpeechFailure>(default_uid)
            },
            || panic!("fixed output must not fall back"),
        );
        assert_eq!(
            fixed_zero,
            Err(SpeechFailure::Failed(OUTPUT_BATTERY_EMPTY.to_owned()))
        );
        assert!(!default_called.get());

        let fixed_unknown = super::automatic_route::resolve(
            Some(selected_uid),
            |uid| {
                assert_eq!(uid, selected_uid);
                check_battery(None).map(|()| "fixed-route")
            },
            || panic!("fixed output must not inspect the default"),
            || panic!("fixed output must not fall back"),
        );
        assert_eq!(fixed_unknown, Ok("fixed-route"));
    }

    let fallback_called = Cell::new(false);
    let automatic_zero = super::automatic_route::resolve(
        None,
        |_| panic!("automatic selection has no fixed UID"),
        || check_battery(Some(0)).map(|()| "bluetooth-default"),
        || {
            fallback_called.set(true);
            Some("wired-fallback")
        },
    );
    assert_eq!(automatic_zero, Ok("wired-fallback"));
    assert!(fallback_called.get());

    let fallback_called = Cell::new(false);
    let automatic_unknown = super::automatic_route::resolve(
        None,
        |_| panic!("automatic selection has no fixed UID"),
        || check_battery(None).map(|()| "bluetooth-default"),
        || {
            fallback_called.set(true);
            Some("wired-fallback")
        },
    );
    assert_eq!(automatic_unknown, Ok("bluetooth-default"));
    assert!(!fallback_called.get());

    assert!(check_battery(Some(1)).is_ok());
}

struct Playback<'a>(Retained<AnyObject>, &'a CoreAudioPort);

impl Drop for Playback<'_> {
    fn drop(&mut self) {
        self.1.stop(|| {
            let _: () = unsafe { msg_send![&*self.0, stop] };
        });
    }
}

fn prepare_player<'a>(
    wav: &[u8],
    uid: &NSString,
    uid_text: &str,
    port: &'a CoreAudioPort,
) -> Result<(Playback<'a>, f64), String> {
    check_output_connection(uid_text, OUTPUT_DISCONNECTED_BEFORE_PLAY)?;
    let data = NSData::with_bytes(wav);
    // AVAudioPlayer keeps the NSData alive; no file is created.
    let player: Allocated<AnyObject> = unsafe { msg_send![class!(AVAudioPlayer), alloc] };
    let player: Option<Retained<AnyObject>> = unsafe {
        msg_send![player, initWithData: &*data, error: std::ptr::null_mut::<*mut AnyObject>()]
    };
    let player = Playback(
        player.ok_or_else(|| "音声出力: Bluetooth用の音声データを開けません。".to_owned())?,
        port,
    );
    let obj = &*player.0;
    let _: () = unsafe { msg_send![obj, setCurrentDevice: uid] };
    verify_player_route(obj, uid)?;
    let duration: f64 = unsafe { msg_send![obj, duration] };
    if !duration.is_finite() || duration <= 0.0 {
        return Err("音声出力: Bluetooth用の音声時間が不正です。".to_owned());
    }
    Ok((player, duration))
}

fn guard_pinned_playback(
    check_connection: impl FnOnce() -> Result<(), String>,
    verify_current_uid: impl FnOnce() -> Result<(), String>,
    read_battery: impl FnOnce() -> Option<u8>,
) -> Result<(), SpeechFailure> {
    check_connection()?;
    verify_current_uid()?;
    check_battery(read_battery())
}

#[test]
fn reconcile_v0017_changed_or_missing_player_uid_never_checks_another_battery_or_reopens() {
    let battery_calls = std::cell::Cell::new(0);
    for (selected, accepted) in [(Some("other"),false),(None,false),(Some("pinned"),true)] {
        let decision = guard_pinned_playback(|| Ok(()), || verify_current_identity(selected, "pinned"),
            || { battery_calls.set(battery_calls.get()+1); Some(1) });
        assert_eq!(decision, if accepted { Ok(()) } else { Err(SpeechFailure::Failed(OUTPUT_ROUTE_CHANGED.into())) });
    }
    assert_eq!(battery_calls.get(),1);
}

#[test]
fn connection_loss_or_uid_change_ends_the_pinned_playback_check() {
    let disconnected = guard_pinned_playback(
        || Err(OUTPUT_DISCONNECTED.to_owned()),
        || panic!("never examine another device after disconnect"),
        || panic!("never reuse a battery observation after disconnect"),
    );
    assert_eq!(disconnected, Err(SpeechFailure::Failed(OUTPUT_DISCONNECTED.to_owned())));
    let moved = guard_pinned_playback(
        || Ok(()),
        || Err(OUTPUT_ROUTE_CHANGED.to_owned()),
        || panic!("never accept current battery from the wrong route"),
    );
    assert_eq!(moved, Err(SpeechFailure::Failed(OUTPUT_ROUTE_CHANGED.to_owned())));
    assert_eq!(guard_pinned_playback(|| Ok(()), || Ok(()), || None), Ok(()));
}

pub(super) fn play(
    wav: &[u8],
    uid: &str,
    gain: VoiceGain,
    is_cancelled: impl Fn() -> bool,
    mut on_progress: impl FnMut(Duration),
) -> Result<(), SpeechFailure> {
    autoreleasepool(|_| {
        if is_cancelled() {
            return Err(SpeechFailure::Cancelled(None));
        }
        check_pinned_connection(uid, OUTPUT_DISCONNECTED_BEFORE_PLAY)?;
        // Synthesis may have taken time. Recheck without trusting a zero
        // from a probe predating this playback attempt.
        let battery_fence = bluetooth_battery::new_zero_fence();
        check_battery(bluetooth_battery::initial_percent(uid, battery_fence))?;
        let pinned_uid = uid;
        let uid = NSString::from_str(pinned_uid);
        let port = CoreAudioPort::default();
        let (player, duration) = prepare_player(wav, &uid, pinned_uid, &port)?;
        let obj = &*player.0;
        let _: () = unsafe { msg_send![obj, setVolume: gain.value()] };
        if is_cancelled() {
            return Err(SpeechFailure::Cancelled(None));
        }
        let started = port.now();
        port.start(|| {
            let playing: Bool = unsafe { msg_send![obj, play] };
            if playing.as_bool() {
                Ok(())
            } else {
                Err("音声出力: Bluetooth音声を開始できません。".to_owned())
            }
        })?;
        let timeout = Duration::from_secs_f64(duration.min(1_740.0) + 60.0);
        let mut last = 0.0f64;
        let mut clock_ticks = 0;
        let mut watchdog = super::port::ClockWatchdog::new(started);
        let mut next_device_check = Duration::ZERO;
        loop {
            if is_cancelled() {
                return Err(SpeechFailure::Cancelled(None));
            }
            let elapsed = port.now().saturating_duration_since(started);
            if elapsed >= next_device_check {
                next_device_check = elapsed + Duration::from_millis(100);
                guard_pinned_playback(
                    || check_output_connection(pinned_uid, OUTPUT_DISCONNECTED),
                    || verify_player_route(obj, &uid),
                    || bluetooth_battery::poll(pinned_uid, battery_fence),
                )?;
            }
            let playing: Bool = unsafe { msg_send![obj, isPlaying] };
            let position: f64 = unsafe { msg_send![obj, currentTime] };
            if position.is_finite() && position.min(duration) > last {
                last = position.min(duration);
                clock_ticks += 1;
                on_progress(Duration::from_secs_f64(last));
            }
            if !playing.as_bool() && (last > 0.0 || elapsed >= Duration::from_millis(250)) {
                if last > 0.0 && duration - last <= 0.15f64.min(duration / 2.0) {
                    on_progress(Duration::from_secs_f64(duration));
                    return Ok(());
                }
                return Err(SpeechFailure::Failed(
                    "音声出力: Bluetooth音声が完了前に停止しました。".to_owned(),
                ));
            }
            if watchdog.stalled(port.now(), clock_ticks) {
                return Err(SpeechFailure::Failed(crate::tts_failure::OUTPUT_CLOCK_STALLED.to_owned()));
            }
            if elapsed >= timeout {
                return Err(SpeechFailure::Failed(
                    "音声出力: Bluetooth音声が規定時間内に完了しませんでした。".to_owned(),
                ));
            }
            port.sleep(Duration::from_millis(10));
        }
    })
}
