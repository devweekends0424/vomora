//! macOS activity assertion used while the AIVTuber window is unfocused.
//!
//! This prevents App Nap for the requested background rendering/work while
//! still allowing macOS to enter idle system sleep.

#[cfg(target_os = "macos")]
pub(crate) struct BackgroundActivity {
    process_info: objc2::rc::Retained<objc2_foundation::NSProcessInfo>,
    activity:
        objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>,
}

#[cfg(target_os = "macos")]
impl BackgroundActivity {
    pub(crate) fn begin() -> Self {
        use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

        let process_info = NSProcessInfo::processInfo();
        let reason =
            NSString::from_str("AIVTuber background rendering and user-requested local work");
        let activity = process_info.beginActivityWithOptions_reason(
            NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
            &reason,
        );
        Self {
            process_info,
            activity,
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for BackgroundActivity {
    fn drop(&mut self) {
        // SAFETY: this token was returned by beginActivityWithOptions_reason
        // on the same NSProcessInfo instance and is ended exactly once here.
        unsafe {
            self.process_info.endActivity(&self.activity);
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) struct BackgroundActivity;

#[cfg(not(target_os = "macos"))]
impl BackgroundActivity {
    pub(crate) fn begin() -> Self {
        Self
    }
}
