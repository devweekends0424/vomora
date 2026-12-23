//! Native macOS BGM supports fixed device routing and optional ducking.
use objc2::{
    class, msg_send,
    rc::{Allocated, Retained, autoreleasepool},
    runtime::{AnyObject, Bool},
};
use objc2_foundation::{NSData, NSString};
use std::{
    ffi::CString,
    os::unix::ffi::OsStrExt,
    path::Path,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    thread,
    time::{Duration, Instant},
};

use super::{Change, Ducking};
use crate::bgm_route::{End, MediaClock};

#[link(name = "AVFAudio", kind = "framework")]
unsafe extern "C" {}

struct Player(Retained<AnyObject>);

impl Drop for Player {
    fn drop(&mut self) {
        let _: () = unsafe { msg_send![&*self.0, stop] };
    }
}

fn pinned_route_verified(player: &AnyObject, expected_uid: &str) -> bool {
    let active: Option<Retained<NSString>> = unsafe { msg_send![player, currentDevice] };
    let observed = active.map(|id| id.to_string());
    crate::bgm_route::pinned_route_is_ready(
        expected_uid,
        observed.as_deref(),
        crate::audio_output::native_output_is_alive(expected_uid),
    )
}

pub(crate) fn play(
    path: &Path,
    volume: f32,
    looping: bool,
    smooth_loop: bool,
    stop: &AtomicBool,
    speaking: Option<&AtomicBool>,
    pinned_uid: Option<&str>,
    gain: &AtomicU32,
    media_clock: &MediaClock,
) -> Result<End, String> {
    autoreleasepool(|_| {
        if stop.load(Ordering::Acquire) {
            return Ok(End::StoppedBeforePlay);
        }
        let smooth_bytes=crate::bgm_loop_seam::read_conditioned_wav(path, looping && smooth_loop, stop);
        if stop.load(Ordering::Acquire) { return Ok(End::StoppedBeforePlay); }
        let path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| "BGM音源のファイル名が不正です。".to_owned())?;
        // The Apple SDK declares these AVAudioPlayer and NSURL selectors.
        // The CString lives through construction and NSURL owns its own path.
        let nil = std::ptr::null::<AnyObject>();
        let url: Retained<AnyObject> = unsafe {
            msg_send![class!(NSURL), fileURLWithFileSystemRepresentation: path.as_ptr(),
                isDirectory: Bool::NO, relativeToURL: nil]
        };
        let player: Option<Retained<AnyObject>> = smooth_bytes.as_deref().and_then(|bytes| {
            let data = NSData::with_bytes(bytes);
            let player: Allocated<AnyObject> = unsafe { msg_send![class!(AVAudioPlayer), alloc] };
            unsafe { msg_send![player, initWithData: &*data, error: std::ptr::null_mut::<*mut AnyObject>()] }
        }).or_else(|| {
            let player: Allocated<AnyObject> = unsafe { msg_send![class!(AVAudioPlayer), alloc] };
            unsafe { msg_send![player, initWithContentsOfURL: &*url, error: std::ptr::null_mut::<*mut AnyObject>()] }
        });
        let player = Player(player.ok_or_else(|| {
            "指定したBGMファイルを再生プレーヤーで開けません。音源形式と出力先を確認してください。".to_owned()
        })?);
        let obj = &*player.0;
        if let Some(uid) = pinned_uid {
            let device = NSString::from_str(uid);
            let _: () = unsafe { msg_send![obj, setCurrentDevice: &*device] };
            if !pinned_route_verified(obj, uid) {
                return Err(
                    "BGM出力を指定の機器に固定できません。既定の出力には切り替えません。"
                        .to_owned(),
                );
            }
        }
        let loops: isize = if looping { -1 } else { 0 };
        let _: () = unsafe { msg_send![obj, setNumberOfLoops: loops] };
        let is_speaking = || speaking.is_some_and(|flag| flag.load(Ordering::Acquire));
        let (mut ducking, initial) = Ducking::start(volume, is_speaking());
        let clock = Instant::now();
        gain.store(initial.to_bits(), Ordering::Release);
        let _: () = unsafe { msg_send![obj, setVolume: initial] };
        if stop.load(Ordering::Acquire) {
            return Ok(End::StoppedBeforePlay);
        }
        if let Some(uid) = pinned_uid
            && !pinned_route_verified(obj, uid)
        {
            return Err("BGM出力が確認できないため再生を開始しません。".to_owned());
        }
        let started: Bool = unsafe { msg_send![obj, play] };
        if !started.as_bool() {
            return Err("BGMを開始できません。出力先を確認してください。".to_owned());
        }
        loop {
            // Stop takes priority over media/route polling and the normal release fade.
            if stop.load(Ordering::Acquire) {
                return Ok(End::ReleasedAfterStop);
            }
            if let Some(uid) = pinned_uid
                && !pinned_route_verified(obj, uid)
            {
                return Err(
                    "指定したBGM出力との接続が切れたため停止しました。自動で再送しません。"
                        .to_owned(),
                );
            }
            let playing: Bool = unsafe { msg_send![obj, isPlaying] };
            if !playing.as_bool() {
                return Ok(End::Completed);
            }
            if stop.load(Ordering::Acquire) {
                return Ok(End::ReleasedAfterStop);
            }
            let media_seconds: f64 = unsafe { msg_send![obj, currentTime] };
            media_clock.observe_seconds(media_seconds);
            let now = clock.elapsed();
            match ducking.update(is_speaking(), stop.load(Ordering::Acquire), now) {
                Change::Stop => return Ok(End::ReleasedAfterStop),
                Change::Hold => {}
                Change::Fade { level, seconds } => {
                    let _: () = unsafe { msg_send![obj, setVolume: level, fadeDuration: seconds] };
                }
            }
            gain.store(ducking.nominal_gain(now).to_bits(), Ordering::Release);
            thread::sleep(Duration::from_millis(20));
        }
    })
}
