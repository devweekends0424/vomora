//! Native, in-memory WAV playback for a selected Bluetooth audio device.
use crate::tts_failure::SpeechFailure;
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};
use objc2_foundation::{NSData, NSString};
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null;
use std::time::{Duration, Instant};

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

fn read_u32_property(object: u32, selector: [u8; 4], uid: Option<&NSString>) -> Option<u32> {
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
    (status == 0 && size == size_of::<u32>() as u32).then_some(value)
}

fn device_object(uid: &NSString) -> Option<u32> {
    // kAudioObjectSystemObject = 1; zero is kAudioObjectUnknown.
    read_u32_property(1, *b"uidd", Some(uid)).filter(|object| *object != 0)
}

pub(super) fn is_bluetooth(uid: &str) -> bool {
    let uid = NSString::from_str(uid);
    let Some(object) = device_object(&uid) else {
        return false;
    };
    read_u32_property(object, *b"tran", None)
        .is_some_and(|transport| matches!(&transport.to_be_bytes(), b"blue" | b"blea"))
}

struct Playback(Retained<AnyObject>);

impl Drop for Playback {
    fn drop(&mut self) {
        let _: () = unsafe { msg_send![&*self.0, stop] };
    }
}

fn prepare_player(wav: &[u8], uid: &NSString) -> Result<(Playback, f64), String> {
    if device_object(uid).is_none() {
        return Err("音声出力: Bluetooth出力機器が接続されていません。".to_owned());
    }
    let data = NSData::with_bytes(wav);
    // AVAudioPlayer keeps the NSData alive; no file is created.
    let player: Allocated<AnyObject> = unsafe { msg_send![class!(AVAudioPlayer), alloc] };
    let player: Option<Retained<AnyObject>> = unsafe {
        msg_send![player, initWithData: &*data, error: std::ptr::null_mut::<*mut AnyObject>()]
    };
    let player = Playback(
        player.ok_or_else(|| "音声出力: Bluetooth用の音声データを開けません。".to_owned())?,
    );
    let obj = &*player.0;
    let _: () = unsafe { msg_send![obj, setCurrentDevice: uid] };
    let selected: Option<Retained<NSString>> = unsafe { msg_send![obj, currentDevice] };
    if selected.as_deref() != Some(uid) {
        return Err("音声出力: Bluetooth出力先を固定できません。".to_owned());
    }
    let duration: f64 = unsafe { msg_send![obj, duration] };
    if !duration.is_finite() || duration <= 0.0 {
        return Err("音声出力: Bluetooth用の音声時間が不正です。".to_owned());
    }
    Ok((player, duration))
}

pub(super) fn play(
    wav: &[u8],
    uid: &str,
    is_cancelled: impl Fn() -> bool,
    mut on_progress: impl FnMut(Duration),
) -> Result<(), SpeechFailure> {
    autoreleasepool(|_| {
        if is_cancelled() {
            return Err(SpeechFailure::Cancelled(None));
        }
        let uid = NSString::from_str(uid);
        let (player, duration) = prepare_player(wav, &uid)?;
        let obj = &*player.0;
        if is_cancelled() {
            return Err(SpeechFailure::Cancelled(None));
        }
        let started = Instant::now();
        let playing: Bool = unsafe { msg_send![obj, play] };
        if !playing.as_bool() {
            return Err(SpeechFailure::Failed("音声出力: Bluetooth音声を開始できません。".to_owned()));
        }
        let timeout = Duration::from_secs_f64(duration.min(1_740.0) + 60.0);
        let mut last = 0.0f64;
        let mut next_device_check = Duration::ZERO;
        loop {
            if is_cancelled() {
                return Err(SpeechFailure::Cancelled(None));
            }
            let elapsed = started.elapsed();
            if elapsed >= next_device_check {
                next_device_check = elapsed + Duration::from_millis(100);
                if device_object(&uid).is_none() {
                    return Err(SpeechFailure::Failed("音声出力: 再生中にBluetooth出力機器が切断されました。".to_owned()));
                }
            }
            let playing: Bool = unsafe { msg_send![obj, isPlaying] };
            let position: f64 = unsafe { msg_send![obj, currentTime] };
            if position.is_finite() && position > last {
                last = position.min(duration);
                on_progress(Duration::from_secs_f64(last));
            }
            if !playing.as_bool() && (last > 0.0 || elapsed >= Duration::from_millis(250)) {
                if last > 0.0 && duration - last <= 0.15f64.min(duration / 2.0) {
                    on_progress(Duration::from_secs_f64(duration));
                    return Ok(());
                }
                return Err(SpeechFailure::Failed("音声出力: Bluetooth音声が完了前に停止しました。".to_owned()));
            }
            if elapsed >= timeout {
                return Err(SpeechFailure::Failed("音声出力: Bluetooth音声が規定時間内に完了しませんでした。".to_owned()));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })
}
