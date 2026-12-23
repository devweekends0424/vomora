//! Camera helper process, bounded IPC, and short-lived tracking state.
//!
//! This module owns process/session lifecycle only; camera capture remains opt-in
//! at the existing UI action, and samples expire through the existing freshness gate.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bevy::prelude::*;
use serde::Deserialize;

use crate::camera_pose::CameraArmPose;

pub(crate) const CAMERA_TRACKING_MAX_AGE_SECONDS: f64 = 0.5;
const CAMERA_STOP_GRACE: Duration = Duration::from_millis(1_250);
const MAX_CAMERA_HELPER_LINE_BYTES: usize = 4096;

enum CameraHelperLine {
    Valid(Vec<u8>),
    TooLong,
}

/// Read one newline-delimited helper message without allocating beyond its
/// protocol limit. Oversized lines are drained through the next newline so a
/// later valid status/sample can still be consumed.
fn read_camera_helper_line(
    reader: &mut impl std::io::BufRead,
) -> std::io::Result<Option<CameraHelperLine>> {
    let mut line = Vec::with_capacity(MAX_CAMERA_HELPER_LINE_BYTES);
    let mut oversized = false;
    let mut read_any = false;

    loop {
        let (consumed, complete) = {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                if !read_any {
                    return Ok(None);
                }
                return Ok(Some(if oversized {
                    CameraHelperLine::TooLong
                } else {
                    CameraHelperLine::Valid(line)
                }));
            }

            read_any = true;
            let newline = available.iter().position(|byte| *byte == b'\n');
            let consumed = newline.map_or(available.len(), |index| index + 1);
            let content_len = newline.map_or(consumed, |_| consumed - 1);
            if !oversized {
                let remaining = MAX_CAMERA_HELPER_LINE_BYTES.saturating_sub(line.len());
                if content_len > remaining {
                    oversized = true;
                    line.clear();
                } else {
                    line.extend_from_slice(&available[..content_len]);
                }
            }
            (consumed, newline.is_some())
        };

        reader.consume(consumed);
        if complete {
            if oversized {
                return Ok(Some(CameraHelperLine::TooLong));
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(CameraHelperLine::Valid(line)));
        }
    }
}

fn mark_invalid_helper_output(inbox: &Mutex<CameraTrackerInbox>) -> bool {
    let Ok(mut inbox) = inbox.lock() else {
        return false;
    };
    inbox.record_status("invalid_helper_output");
    true
}

#[derive(Clone, Copy)]
pub(crate) struct CameraTrackingSample {
    pub(crate) received_at: Instant,
    pub(crate) yaw_radians: f32,
    pub(crate) pitch_radians: f32,
    pub(crate) roll_radians: f32,
    pub(crate) mouth_open: f32,
    pub(crate) blink: f32,
    pub(crate) smile_cue: f32,
}

impl CameraTrackingSample {
    fn is_fresh(self) -> bool {
        self.received_at.elapsed().as_secs_f64() <= CAMERA_TRACKING_MAX_AGE_SECONDS
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum CameraTrackerMessage {
    Status {
        status: String,
    },
    Tracking {
        detected: bool,
        yaw: Option<f64>,
        pitch: Option<f64>,
        roll: Option<f64>,
        mouth_open: Option<f64>,
        blink: Option<f64>,
        smile_cue: Option<f64>,
    },
    CaptureMode { resolution: CameraResolution, fallback: bool },
    FrameMeter { analyzed: u8, accepted: u8 },
    ArmTracking {
        arms: Option<CameraArmPose>,
        association: Option<CameraArmAssociation>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CameraArmAssociation { Matched, Unmatched, NoFace, NoBody, Ambiguous }

fn associated_arms(arms: Option<CameraArmPose>, association: Option<CameraArmAssociation>)
    -> Option<CameraArmPose>
{
    (association == Some(CameraArmAssociation::Matched))
        .then(|| arms.and_then(CameraArmPose::bounded)).flatten()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CameraDeviceInventory {
    devices: Vec<CameraDeviceChoice>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CameraDeviceChoice {
    pub(crate) id: String,
    pub(crate) label: String,
    #[serde(default)]
    kind: CameraDeviceKind,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CameraDeviceKind { BuiltIn, External, #[default] Unknown }

pub(crate) fn camera_inventory_label(devices: &[CameraDeviceChoice], index: usize, japanese: bool) -> String {
    let device = &devices[index];
    let kind = match (device.kind, japanese) {
        (CameraDeviceKind::BuiltIn, true) => "内蔵",
        (CameraDeviceKind::External, true) => "外部",
        (CameraDeviceKind::Unknown, true) => "種類不明",
        (CameraDeviceKind::BuiltIn, false) => "Built-in",
        (CameraDeviceKind::External, false) => "External",
        (CameraDeviceKind::Unknown, false) => "Unknown type",
    };
    let safe = |entry: &CameraDeviceChoice| {
        let mut name = entry.label.clone();
        for device in devices {
            if !device.id.is_empty() && name.contains(&device.id) {
                name = name.replace(&device.id, if japanese { "カメラ" } else { "Camera" });
            }
        }
        name
    };
    let name = safe(device);
    let duplicate = |entry: &&CameraDeviceChoice| entry.kind == device.kind && safe(entry) == name;
    if devices.iter().filter(duplicate).count() > 1 {
        let ordinal = devices[..=index].iter().filter(duplicate).count();
        format!("{name} · {kind} #{ordinal}")
    } else { format!("{name} · {kind}") }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CameraResolution {
    #[default]
    Auto,
    Hd720,
    Vga,
}

impl CameraResolution {
    pub(crate) fn label(self, japanese: bool) -> &'static str {
        match self {
            Self::Auto if japanese => "自動（最大720p）",
            Self::Auto => "Auto (up to 720p)",
            Self::Hd720 => "1280 × 720",
            Self::Vga => "640 × 480",
        }
    }

    fn argument(self) -> &'static str {
        match self { Self::Auto => "auto", Self::Hd720 => "hd720", Self::Vga => "vga" }
    }
}

#[derive(Clone, Copy)]
struct ArmReading {
    at: Instant,
    pose: Option<CameraArmPose>,
    association: Option<CameraArmAssociation>,
}

#[derive(Clone, Copy)]
struct CaptureMode { resolution: CameraResolution, fallback: bool }

#[derive(Clone, Copy)]
struct FrameMeter { analyzed: u8, accepted: u8 }
impl FrameMeter {
    fn percent(self) -> Option<u16> {
        (self.analyzed > 0 && self.analyzed <= 100 && self.accepted <= self.analyzed)
            .then(|| (u16::from(self.accepted) * 100 + u16::from(self.analyzed) / 2) / u16::from(self.analyzed))
    }
}

#[derive(Default)]
struct CameraTrackerInbox {
    generation: u64,
    latest_status: Option<&'static str>,
    disconnect_seen: bool,
    suspend_seen: bool,
    latest_sample_update: Option<Option<CameraTrackingSample>>,
    latest_arm_update: Option<ArmReading>,
    capture_mode: Option<CaptureMode>,
    frame_meter: Option<(Instant, FrameMeter)>,
}

impl CameraTrackerInbox {
    fn for_session(generation: u64) -> Self {
        Self { generation, ..Self::default() }
    }

    fn drain_for(&mut self, generation: u64) -> (
        Option<&'static str>, bool, Option<Option<CameraTrackingSample>>,
        Option<ArmReading>, Option<CaptureMode>, Option<(Instant, FrameMeter)>, bool,
    ) {
        if generation != self.generation { return (None, false, None, None, None, None, false); }
        (self.latest_status.take(), self.disconnect_seen,
         self.latest_sample_update.take(), self.latest_arm_update.take(), self.capture_mode.take(), self.frame_meter.take(), self.suspend_seen)
    }

    fn record_status(&mut self, status: &'static str) {
        // A delayed Vision output must not replace the terminal disconnect
        // before the application has had a chance to consume it.
        self.suspend_seen |= status == "system_suspended";
        if self.suspend_seen && status != "system_suspended" { return; }
        self.disconnect_seen |= status == "camera_disconnected";
        if self.disconnect_seen && !matches!(status, "camera_disconnected" | "stopped") {
            return;
        }
        self.latest_status = Some(status);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CameraStartAvailability {
    Ready,
    HelperUnavailable,
    InventoryPending,
    NoCamera,
    SelectedMissing,
}

pub(crate) fn camera_start_availability(
    helper: bool, devices: Option<&[CameraDeviceChoice]>, selected: Option<&str>,
) -> CameraStartAvailability {
    use CameraStartAvailability::*;
    if !helper { return HelperUnavailable; }
    let Some(devices) = devices else { return InventoryPending; };
    if let Some(id) = selected {
        return if !id.is_empty() && devices.iter().any(|device| device.id == id) { Ready } else { SelectedMissing };
    }
    if devices.is_empty() { NoCamera } else { Ready }
}

impl CameraStartAvailability {
    pub(crate) fn hint(self, language: crate::UiLanguage) -> Option<&'static str> {
        let tr = |ja, en| language.text(ja, en);
        Some(match self {
            Self::Ready => return None,
            Self::HelperUnavailable => tr("カメラ補助機能が同梱されていません。", "This build does not include the camera helper."),
            Self::InventoryPending => tr("カメラ一覧の確認が必要です。", "Check the camera list before starting."),
            Self::NoCamera => tr("接続されたカメラが見つかりません。", "No connected cameras found."),
            Self::SelectedMissing => tr("保存したカメラが未接続です。別のカメラは起動しません。",
                "The saved camera is disconnected. A different camera will not start."),
        })
    }
}

#[derive(Default)]
struct CameraLaunchGate(bool);

impl CameraLaunchGate {
    fn reserve(&mut self) -> bool {
        if self.0 { return false; }
        self.0 = true;
        true
    }

    fn release(&mut self) { self.0 = false; }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CameraTrackingSide {
    #[default]
    Auto,
    Left,
    Right,
}

impl CameraTrackingSide {
    pub(crate) fn label(self, language: crate::UiLanguage) -> &'static str {
        match (self, language == crate::UiLanguage::Japanese) {
            (Self::Auto, true) => "自動",
            (Self::Left, true) => "画面の左",
            (Self::Right, true) => "画面の右",
            (Self::Auto, false) => "Auto",
            (Self::Left, false) => "Image left",
            (Self::Right, false) => "Image right",
        }
    }

    fn argument(self) -> Option<&'static str> {
        match self { Self::Auto => None, Self::Left => Some("left"), Self::Right => Some("right") }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CameraTrackingMode { #[default] FaceOnly, FaceAndArms }
impl CameraTrackingMode {
    pub(crate) fn from_arms(arms: bool) -> Self {
        if arms { Self::FaceAndArms } else { Self::FaceOnly }
    }
    pub(crate) fn label(self, japanese: bool) -> &'static str {
        match (self, japanese) {
            (Self::FaceOnly, true) => "顔のみ",
            (Self::FaceAndArms, true) => "顔＋腕",
            (Self::FaceOnly, false) => "Face only",
            (Self::FaceAndArms, false) => "Face and arms",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum HeadTrackingDirective {
    Follow(CameraTrackingSample),
    Hold,
    Return,
    Neutral,
}

enum CameraHelperRequest<'a> {
    Inventory,
    Capture { selected: Option<&'a str>, arms: bool, orientation: u16, side: CameraTrackingSide, resolution: CameraResolution },
}

impl CameraHelperRequest<'_> {
    fn args(self) -> Vec<String> {
        match self {
            Self::Inventory => vec!["--list-devices-json".to_owned()],
            Self::Capture { selected, arms, orientation, side, resolution } => {
                let mut args = Vec::new();
                if let Some(id) = selected {
                    args.extend(["--device-id".to_owned(), id.to_owned()]);
                }
                if CameraTrackingMode::from_arms(arms) == CameraTrackingMode::FaceAndArms {
                    args.push("--arm-cues".to_owned());
                }
                if matches!(orientation, 90 | 180 | 270) {
                    args.extend(["--rotation".to_owned(), orientation.to_string()]);
                }
                if let Some(side) = side.argument() {
                    args.extend(["--tracking-side".to_owned(), side.to_owned()]);
                }
                if resolution != CameraResolution::Auto {
                    args.extend(["--resolution".to_owned(), resolution.argument().to_owned()]);
                }
                args
            }
        }
    }
}

const CAMERA_PERMISSION_SETTINGS: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Camera";

#[derive(Resource)]
pub(crate) struct CameraTrackingRuntime {
    child: Mutex<Option<Child>>,
    stdin: Mutex<Option<ChildStdin>>,
    inbox: Arc<Mutex<CameraTrackerInbox>>,
    generation: u64,
    force_sent: bool,
    pub(crate) status: String,
    sample: Option<CameraTrackingSample>,
    last_face_at: Option<Instant>,
    missing_face_since: Option<Instant>,
    session_mode: CameraTrackingMode,
    arm_pose: Option<(Instant, CameraArmPose)>,
    arm_reading: Option<ArmReading>,
    capture_mode: Option<CaptureMode>,
    frame_meter: Option<(Instant, FrameMeter)>,
    pub(crate) arm_neutral_baseline: Option<[f32; 4]>,
    stop_requested: bool,
    stop_deadline: Option<Instant>,
    reported_failure: bool,
    camera_disconnected: bool,
    suspended_session: bool,
    switch_pending: bool,
    session_was_running: bool,
    launch_gate: CameraLaunchGate,
    last_helper_status: Option<&'static str>,
}

impl Default for CameraTrackingRuntime {
    fn default() -> Self {
        Self {
            child: Mutex::new(None),
            stdin: Mutex::new(None),
            inbox: Arc::new(Mutex::new(CameraTrackerInbox::default())),
            generation: 0,
            force_sent: false,
            status: "Webカメラ追跡停止".to_owned(),
            sample: None,
            last_face_at: None,
            missing_face_since: None,
            session_mode: CameraTrackingMode::default(),
            arm_pose: None,
            arm_reading: None,
            capture_mode: None,
            frame_meter: None,
            arm_neutral_baseline: None,
            stop_requested: false,
            stop_deadline: None,
            reported_failure: false,
            camera_disconnected: false,
            suspended_session: false,
            switch_pending: false,
            session_was_running: false,
            launch_gate: CameraLaunchGate::default(),
            last_helper_status: None,
        }
    }
}

impl CameraTrackingRuntime {
    pub(crate) fn start(&mut self, selected_device_id: Option<&str>, arm_tracking_enabled: bool,
        devices: Option<&[CameraDeviceChoice]>, orientation: u16, side: CameraTrackingSide, resolution: CameraResolution) {
        let helper = camera_helper_executable();
        let ready = camera_start_availability(helper.is_some(), devices, selected_device_id);
        if let Some(hint) = ready.hint(crate::UiLanguage::Japanese) {
            self.status = hint.to_owned();
            return;
        }
        let Some(path) = helper else { return; };
        if !self.reserve_source_slot() { return; }
        if !self.start_reserved(path, selected_device_id, arm_tracking_enabled, orientation, side, resolution) {
            self.launch_gate.release();
        }
    }

    fn reserve_source_slot(&mut self) -> bool {
        let owned_child = self.child.lock().map_or(true, |slot| slot.is_some());
        !owned_child && self.launch_gate.reserve()
    }

    pub(crate) fn tracking_mode(&self, requested: bool) -> CameraTrackingMode {
        if self.launch_gate.0 { self.session_mode } else { CameraTrackingMode::from_arms(requested) }
    }

    pub(crate) fn stop_from_operator(&mut self, requested: bool) -> bool {
        if !requested || self.stop_requested || !self.is_running() { return false; }
        self.request_stop();
        true
    }

    pub(crate) fn stage_camera_indicator(&self) -> Option<&'static str> {
        if self.capture_mode.is_none() || self.camera_disconnected || self.suspended_session {
            return None;
        }
        Some(if self.stop_requested { "camera_stopping" } else { "camera_active" })
    }

    pub(crate) fn stop_for_source_change(&mut self) {
        if self.is_running() {
            self.switch_pending = true;
            self.request_stop();
        }
    }

    fn invalidate_for_suspend(&mut self, settings: &mut crate::AppSettings) {
        if self.suspended_session { return; }
        self.suspended_session = true;
        self.request_stop();
        self.arm_reading = None;
        self.capture_mode = None;
        self.frame_meter = None;
        crate::clear_camera_face_calibration(settings);
        self.status = "Macの休止でカメラを停止しています。復帰後は手動で開始してください。".into();
    }

    pub(crate) fn permission_is_pending(&self) -> bool {
        self.launch_gate.0 && !self.stop_requested && !self.camera_disconnected
            && !self.suspended_session && self.last_helper_status == Some("authorizing")
    }

    pub(crate) fn permission_settings_link(&self) -> Option<&'static str> {
        (self.last_helper_status == Some("permission_denied") && !self.camera_disconnected).then_some(CAMERA_PERMISSION_SETTINGS)
    }

    fn start_reserved(&mut self, path: PathBuf, selected_device_id: Option<&str>, arm_tracking_enabled: bool, orientation: u16, side: CameraTrackingSide, resolution: CameraResolution) -> bool {
        // An exited helper is not yet drained until the polling system has
        // consumed any pending loss-of-camera signal and retired its inbox.
        if self.child.lock().map_or(true, |slot| slot.is_some()) {
            self.status = "前のWebカメラセッションの終了確認後、追跡を開始してください".to_owned();
            return false;
        }
        let generation = self.begin_generation();
        self.arm_pose = None;
        self.arm_neutral_baseline = None;
        // Keep the previous helper's output fenced off while its reader drains
        // buffered lines and while the replacement helper is being spawned.
        self.stop_requested = true;
        let mut command = Command::new(path);
        command.args(CameraHelperRequest::Capture { selected:selected_device_id, arms:arm_tracking_enabled, orientation, side, resolution }.args());
        let mut child = match command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                self.status = camera_launch_failure(error.kind(), true).to_owned();
                return false;
            }
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = crate::terminate_and_confirm(&mut child);
            self.status = "Webカメラヘルパーの出力を開けません".to_owned();
            return false;
        };
        let inbox = Arc::new(Mutex::new(CameraTrackerInbox::for_session(generation)));
        let reader_inbox = inbox.clone();
        thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stdout);
            loop {
                let line = match read_camera_helper_line(&mut reader) {
                    Ok(Some(CameraHelperLine::Valid(line))) => line,
                    Ok(Some(CameraHelperLine::TooLong)) => {
                        if !mark_invalid_helper_output(&reader_inbox) {
                            break;
                        }
                        continue;
                    }
                    Ok(None) | Err(_) => break,
                };
                let Ok(message) = serde_json::from_slice::<CameraTrackerMessage>(&line) else {
                    if !mark_invalid_helper_output(&reader_inbox) {
                        break;
                    }
                    continue;
                };
                let (status_update, face_update, arm_update) = match message {
                    CameraTrackerMessage::CaptureMode { resolution, fallback } => {
                        if resolution != CameraResolution::Auto {
                            let Ok(mut inbox) = reader_inbox.lock() else { break; };
                            inbox.capture_mode = Some(CaptureMode { resolution, fallback });
                        }
                        continue;
                    }
                    CameraTrackerMessage::FrameMeter { analyzed, accepted } => {
                        let meter = FrameMeter { analyzed, accepted };
                        if meter.percent().is_some() {
                            let Ok(mut inbox) = reader_inbox.lock() else { break; };
                            inbox.frame_meter = Some((Instant::now(), meter));
                        }
                        continue;
                    }
                    CameraTrackerMessage::Status { status } => (
                        Some(canonical_camera_status(&status)),
                        None,
                        None,
                    ),
                    CameraTrackerMessage::Tracking {
                        detected,
                        yaw,
                        pitch,
                        roll,
                        mouth_open,
                        blink,
                        smile_cue,
                    } => {
                        let sample = (|| {
                            if !detected {
                                return None;
                            }
                            let bounded_angle = |value: Option<f64>| -> Option<f32> {
                                let value = value?;
                                value.is_finite().then_some(value.clamp(-1.2, 1.2) as f32)
                            };
                            let bounded_weight = |value: Option<f64>| -> Option<f32> {
                                let value = value?;
                                value.is_finite().then_some(value.clamp(0.0, 1.0) as f32)
                            };
                            Some(CameraTrackingSample {
                                received_at: Instant::now(),
                                yaw_radians: bounded_angle(yaw)?,
                                pitch_radians: bounded_angle(pitch)?,
                                roll_radians: bounded_angle(roll)?,
                                mouth_open: bounded_weight(mouth_open)?,
                                blink: bounded_weight(blink)?,
                                smile_cue: bounded_weight(smile_cue).unwrap_or(0.0),
                            })
                        })();
                        (None, Some(sample), None)
                    }
                    CameraTrackerMessage::ArmTracking { arms, association } => {
                        let update = ArmReading {
                            at: Instant::now(),
                            pose: associated_arms(arms, association),
                            association,
                        };
                        (None, None, Some(update))
                    }
                };
                let Ok(mut inbox) = reader_inbox.lock() else {
                    break;
                };
                if let Some(status) = status_update {
                    inbox.record_status(status);
                }
                if let Some(sample) = face_update {
                    inbox.latest_sample_update = Some(sample);
                }
                if let Some(arms) = arm_update {
                    inbox.latest_arm_update = Some(arms);
                }
            }
        });
        let Some(child_stdin) = child.stdin.take() else {
            let _ = crate::terminate_and_confirm(&mut child);
            self.status = "Webカメラヘルパーの入力を開けません".to_owned();
            return false;
        };
        let Ok(mut stdin_slot) = self.stdin.lock() else {
            let _ = crate::terminate_and_confirm(&mut child);
            self.status = "Webカメラ停止制御を初期化できません".to_owned();
            return false;
        };
        *stdin_slot = Some(child_stdin);
        drop(stdin_slot);
        // Replace the inbox only after the reader owns its shared state.
        let Ok(mut child_slot) = self.child.lock() else {
            if let Ok(mut stdin_slot) = self.stdin.lock() {
                *stdin_slot = None;
            }
            let _ = crate::terminate_and_confirm(&mut child);
            self.status = "Webカメラヘルパーの状態を保持できません".to_owned();
            return false;
        };
        *child_slot = Some(child);
        drop(child_slot);
        self.inbox = inbox;
        self.session_mode = CameraTrackingMode::from_arms(arm_tracking_enabled);
        self.stop_requested = false;
        self.stop_deadline = None;
        self.reported_failure = false;
        self.camera_disconnected = false;
        self.session_was_running = false;
        self.last_helper_status = Some("authorizing");
        self.status = "Webカメラ起動要求済み · macOSの許可を待っています".to_owned();
        true
    }

    fn begin_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.sample = None;
        self.arm_pose = None;
        self.force_sent = false;
        self.last_face_at = None;
        self.missing_face_since = None;
        self.suspended_session = false;
        self.switch_pending = false;
        self.arm_reading = None;
        self.capture_mode = None;
        self.frame_meter = None;
        self.generation
    }

    pub(crate) fn request_stop(&mut self) {
        // Stop accepting both cached and already-buffered helper output as soon
        // as the user requests shutdown, even if the IPC write itself fails.
        self.stop_requested = true;
        self.stop_deadline.get_or_insert_with(|| Instant::now() + CAMERA_STOP_GRACE);
        self.sample = None;
        self.arm_pose = None;
        self.arm_neutral_baseline = None;
        let Ok(mut stdin) = self.stdin.lock() else {
            self.status = "Webカメラ停止要求に失敗しました".to_owned();
            return;
        };
        let Some(mut stdin) = stdin.take() else {
            self.status = if self.is_running() {
                "Webカメラの終了を確認中…"
            } else {
                "Webカメラ追跡は停止しています"
            }.to_owned();
            return;
        };
        if stdin
            .write_all(b"stop\n")
            .and_then(|_| stdin.flush())
            .is_ok()
        {
            self.status = "Webカメラを停止中…".to_owned();
        } else {
            self.status = "Webカメラ停止要求に失敗しました".to_owned();
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        let Ok(mut child) = self.child.lock() else {
            // A poisoned lifecycle lock is unknown; fail closed to prevent a
            // second helper from being spawned beside an unobservable child.
            return true;
        };
        self.launch_gate.0 || child
            .as_mut()
            .is_some_and(|child| child.try_wait().map_or(true, |status| status.is_none()))
    }

    fn accept_face_sample(&mut self, sample: Option<CameraTrackingSample>, now: Instant) {
        self.sample = sample.filter(|sample| {
            now.saturating_duration_since(sample.received_at).as_secs_f64()
                <= CAMERA_TRACKING_MAX_AGE_SECONDS
        });
        if let Some(sample) = self.sample {
            self.last_face_at = Some(sample.received_at);
            self.missing_face_since = None;
        } else if self.last_face_at.is_some() {
            self.missing_face_since.get_or_insert(now);
        }
    }

    pub(crate) fn head_directive(&self, now: Instant) -> HeadTrackingDirective {
        use HeadTrackingDirective::*;
        if !self.accepts_telemetry() { return Return; }
        if let Some(sample) = self.sample.filter(|sample| {
            now.saturating_duration_since(sample.received_at).as_secs_f64() <= CAMERA_TRACKING_MAX_AGE_SECONDS
        }) {
            return Follow(sample);
        }
        let Some(last) = self.last_face_at else { return Return; };
        let loss = self.missing_face_since.unwrap_or(last);
        let elapsed = now.saturating_duration_since(loss);
        if elapsed <= Duration::from_millis(100) && now.saturating_duration_since(last) <= Duration::from_millis(500) {
            Hold
        } else if elapsed >= Duration::from_secs(1) || now.saturating_duration_since(last) >= Duration::from_millis(1_100) {
            Neutral
        } else {
            Return
        }
    }

    fn accepts_telemetry(&self) -> bool {
        !self.stop_requested && !self.camera_disconnected
    }

    fn accept_arm_reading(&mut self, reading: ArmReading) {
        self.arm_pose = reading.pose.map(|pose| (reading.at, pose));
        self.arm_reading = Some(reading);
    }

    pub(crate) fn arm_tracking_hint(&self, now: Instant, japanese: bool) -> &'static str {
        let reading = self.arm_reading.filter(|r| self.accepts_telemetry()
            && now.saturating_duration_since(r.at).as_secs_f64() <= CAMERA_TRACKING_MAX_AGE_SECONDS);
        match (reading.map(|r| (r.association, r.pose.is_some())), japanese) {
            (Some((Some(CameraArmAssociation::Matched), true)), true) => "腕: 入力あり",
            (Some((Some(CameraArmAssociation::Matched), true)), false) => "Arms: input detected",
            (Some((Some(CameraArmAssociation::Matched), false)), true) => "腕: 有効な関節が見えていません",
            (Some((Some(CameraArmAssociation::Matched), false)), false) => "Arms: no usable joints",
            (Some((Some(CameraArmAssociation::NoBody), _)), true) => "腕: 体が見えていません",
            (Some((Some(CameraArmAssociation::NoBody), _)), false) => "Arms: body not visible",
            (Some((Some(CameraArmAssociation::Ambiguous), _)), true) => "腕: 複数人のため保留",
            (Some((Some(CameraArmAssociation::Ambiguous), _)), false) => "Arms: multiple people; paused",
            (Some((Some(CameraArmAssociation::Unmatched), _)), true) => "腕: 顔と体の対応を確認できません",
            (Some((Some(CameraArmAssociation::Unmatched), _)), false) => "Arms: body could not be matched to the face",
            (Some((Some(CameraArmAssociation::NoFace), _)), true) => "腕: 対応する顔を待っています",
            (Some((Some(CameraArmAssociation::NoFace), _)), false) => "Arms: waiting for the associated face",
            (_, true) => "腕: 新しい入力を待っています",
            (_, false) => "Arms: waiting for fresh input",
        }
    }

    pub(crate) fn capture_mode_hint(&self, japanese: bool) -> Option<String> {
        let mode = self.capture_mode.filter(|_| self.accepts_telemetry())?;
        let label = mode.resolution.label(japanese);
        Some(match (mode.fallback, japanese) {
            (true, true) => format!("指定の解像度は非対応。代替プリセット: {label}"),
            (true, false) => format!("Requested resolution unsupported. Fallback preset: {label}"),
            (false, true) => format!("撮影プリセット: {label}"),
            (false, false) => format!("Capture preset: {label}"),
        })
    }

    pub(crate) fn frame_meter_hint(&self, now: Instant, japanese: bool) -> Option<String> {
        let (_, meter) = self.frame_meter.filter(|(at, _)| self.accepts_telemetry()
            && now.saturating_duration_since(*at) < Duration::from_secs(2))?;
        let percent = meter.percent()?;
        Some(if japanese {
            format!("顔の受理率: {percent}%（解析した直近{}枚）", meter.analyzed)
        } else { format!("Face acceptance: {percent}% (last {} analyzed frames)", meter.analyzed) })
    }

    pub(crate) fn visible_status(&self, now: Instant) -> &str {
        if self.permission_is_pending() {
            return "カメラの権限を確認中… macOSで許可または拒否を選んでください";
        }
        if !self.stop_requested && !self.camera_disconnected
            && self.last_face_at.is_some_and(|last| now.saturating_duration_since(last) >= Duration::from_secs(2))
        {
            return match self.last_helper_status {
                Some("scene_too_dark") => "カメラ追跡を見失いました（映像が暗すぎます）",
                Some("vision_failed") => "カメラ追跡を見失いました（顔ランドマークの解析に失敗）",
                _ => "カメラ追跡を見失いました",
            };
        }
        &self.status
    }

    pub(crate) fn fresh_sample(&self) -> Option<CameraTrackingSample> {
        self.sample.filter(|sample| sample.is_fresh())
    }

    pub(crate) fn fresh_arm_pose(&self) -> Option<CameraArmPose> {
        self.arm_pose
            .filter(|(received_at, _)| {
                received_at.elapsed().as_secs_f64() <= CAMERA_TRACKING_MAX_AGE_SECONDS
            })
            .map(|(_, pose)| pose)
    }
}

impl Drop for CameraTrackingRuntime {
    fn drop(&mut self) {
        if let Ok(mut stdin) = self.stdin.lock()
            && let Some(stdin) = stdin.as_mut()
        {
            let _ = stdin.write_all(b"stop\n");
            let _ = stdin.flush();
        }
        if let Ok(mut child) = self.child.lock()
            && let Some(child) = child.as_mut()
        {
            let deadline = Instant::now() + Duration::from_millis(250);
            while Instant::now() < deadline {
                if child.try_wait().ok().flatten().is_some() {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            let _ = crate::terminate_and_confirm(child);
        }
    }
}

#[cfg(all(target_os = "macos", feature = "macos-camera"))]
pub(crate) fn camera_helper_executable() -> Option<PathBuf> {
    if let Ok(executable) = std::env::current_exe()
        && let Some(sibling) = executable
            .parent()
            .map(|parent| parent.join("aivtuber-camera-tracker"))
        && sibling.is_file()
    {
        return Some(sibling);
    }
    let build_output = option_env!("AIVTUBER_CAMERA_HELPER_PATH")?;
    let path = PathBuf::from(build_output);
    path.is_file().then_some(path)
}

#[cfg(not(all(target_os = "macos", feature = "macos-camera")))]
pub(crate) fn camera_helper_executable() -> Option<PathBuf> {
    None
}

pub(crate) fn enumerate_camera_devices() -> Result<Vec<CameraDeviceChoice>, String> {
    const MAX_INVENTORY_BYTES: usize = 64 * 1024;
    const HELPER_TIMEOUT: Duration = Duration::from_secs(3);

    let path = camera_helper_executable()
        .ok_or_else(|| "このビルドではmacOSカメラヘルパーを利用できません".to_owned())?;
    let mut child = Command::new(path)
        .args(CameraHelperRequest::Inventory.args())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "カメラ機器一覧を取得できません".to_owned())?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("カメラ機器一覧の出力を開けません".to_owned());
    };
    let stdout_reader = thread::spawn(move || {
        let mut captured = Vec::with_capacity(MAX_INVENTORY_BYTES);
        let mut overflow = false;
        let mut buffer = [0_u8; 4096];
        loop {
            match stdout.read(&mut buffer) {
                Ok(0) => return Ok((captured, overflow)),
                Ok(read) => {
                    let remaining = MAX_INVENTORY_BYTES.saturating_sub(captured.len());
                    let retained = read.min(remaining);
                    captured.extend_from_slice(&buffer[..retained]);
                    overflow |= retained < read;
                }
                Err(_) => return Err(()),
            }
        }
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < HELPER_TIMEOUT => {
                thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                return Err("カメラ機器一覧の取得が3秒以内に終了しませんでした".to_owned());
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                return Err("カメラ機器一覧のプロセス状態を確認できません".to_owned());
            }
        }
    };
    let (stdout, overflow) = stdout_reader
        .join()
        .map_err(|_| "カメラ機器一覧の出力処理に失敗しました".to_owned())?
        .map_err(|_| "カメラ機器一覧の出力を読み取れません".to_owned())?;
    if overflow {
        return Err("カメラ機器一覧の応答サイズが64 KiBの上限を超えています".to_owned());
    }
    if !status.success() {
        return Err("カメラ機器一覧の取得に失敗しました".to_owned());
    }
    let inventory: CameraDeviceInventory = serde_json::from_slice(&stdout)
        .map_err(|_| "カメラ機器一覧の応答形式が不正です".to_owned())?;
    let mut devices = inventory
        .devices
        .into_iter()
        .filter(|device| {
            !device.id.is_empty()
                && device.id.len() <= 256
                && !device.id.chars().any(char::is_control)
                && !device.label.is_empty()
                && device.label.len() <= 128
                && !device.label.chars().any(char::is_control)
        })
        .take(64)
        .collect::<Vec<_>>();
    devices.sort_by(|left, right| {
        left.label
            .cmp(&right.label)
            .then_with(|| left.id.cmp(&right.id))
    });
    devices.dedup_by(|left, right| left.id == right.id);
    Ok(devices)
}

fn camera_launch_failure(kind: std::io::ErrorKind, japanese: bool) -> &'static str {
    use std::io::ErrorKind::*;
    match (kind, japanese) {
        (NotFound, true) => "カメラ補助機能が見つかりません。完全版のアプリを入れ直してください。",
        (NotFound, false) => "Camera helper missing. Reinstall the full application.",
        (PermissionDenied, true) => "カメラ補助機能を実行できません。配布元の正規アプリを入れ直してください。",
        (PermissionDenied, false) => "Camera helper cannot run. Reinstall the application from its verified distribution.",
        (_, true) => "カメラ補助機能を起動できません。アプリを再起動し、続く場合は診断を確認してください。",
        (_, false) => "Camera helper failed to launch. Restart the app and check diagnostics if it persists.",
    }
}

fn canonical_camera_status(status: &str) -> &'static str {
    match status {
        "authorizing" => "authorizing",
        "running" => "running",
        "permission_denied" => "permission_denied",
        "camera_unavailable" => "camera_unavailable",
        "selected_camera_unavailable" => "selected_camera_unavailable",
        "camera_disconnected" => "camera_disconnected",
        "capture_configuration_failed" => "capture_configuration_failed",
        "resolution_unsupported" => "resolution_unsupported",
        "vision_failed" => "vision_failed",
        "scene_too_dark" => "scene_too_dark",
        "face_not_detected" => "face_not_detected",
        "stopped" => "stopped",
        "system_suspended" => "system_suspended",
        _ => "invalid_helper_status",
    }
}

fn apply_camera_status(runtime: &mut CameraTrackingRuntime, status: &'static str) {
    if runtime.camera_disconnected {
        return;
    }
    runtime.last_helper_status = Some(status);
    runtime.session_was_running |= matches!(status, "running" | "scene_too_dark" | "face_not_detected");
    runtime.reported_failure = !matches!(status, "authorizing" | "running" | "scene_too_dark" | "face_not_detected" | "stopped");
    runtime.status = match status {
        "authorizing" => "Webカメラの許可を確認中…",
        "running" => "Webカメラ顔追跡中（映像は保存・送信しません）",
        "permission_denied" => "カメラへのアクセスが拒否されました",
        "camera_unavailable" => "利用できるカメラがありません",
        "selected_camera_unavailable" => "選択したカメラが見つかりません。機器一覧を更新してください",
        "camera_disconnected" => "カメラの接続が切れました。顔と腕の基準を解除しました。再接続後、停止・開始して再校正してください",
        "capture_configuration_failed" => "カメラを開始できませんでした",
        "resolution_unsupported" => "このカメラは720pと640×480の撮影プリセットに対応していません",
        "vision_failed" => "顔ランドマークを解析できませんでした",
        "scene_too_dark" => "カメラ映像が暗すぎます。顔に照明を当ててください",
        "face_not_detected" => "追跡できる顔がありません",
        "stopped" => "Webカメラ追跡停止",
        _ => "カメラヘルパーから不正な状態通知を受信しました",
    }.to_owned();
    if status == "camera_disconnected" {
        runtime.camera_disconnected = true;
        runtime.sample = None;
        runtime.arm_pose = None;
        runtime.arm_neutral_baseline = None;
    }
}

fn apply_camera_inbox_status(
    runtime: &mut CameraTrackingRuntime,
    settings: &mut crate::AppSettings,
    status_update: Option<&'static str>,
    disconnect_seen: bool,
) {
    if disconnect_seen && !runtime.camera_disconnected {
        apply_camera_status(runtime, "camera_disconnected");
        crate::clear_camera_face_calibration(settings);
    }
    if let Some(status) =
        status_update.filter(|status| !runtime.stop_requested && *status != "stopped")
    {
        apply_camera_status(runtime, status);
    }
}

fn finish_camera_status(runtime: &mut CameraTrackingRuntime, success: bool) {
    runtime.stop_deadline = None;
    runtime.capture_mode = None;
    runtime.frame_meter = None;
    runtime.arm_reading = None;
    if runtime.suspended_session {
        runtime.status = "カメラ停止済み。休止からの復帰後は手動で開始してください。".into();
        return;
    }
    if runtime.switch_pending {
        runtime.switch_pending = false;
        runtime.status = "前のカメラの終了を確認しました。新しいカメラを開始できます。".into();
        return;
    }
    if !success {
        runtime.status = if runtime.force_sent {
            "Webカメラ追跡停止（強制終了）"
        } else if runtime.stop_requested {
            "Webカメラ追跡停止（異常終了）"
        } else {
            "Webカメラヘルパーが異常終了しました"
        }.to_owned();
    } else if !runtime.reported_failure || runtime.stop_requested {
        runtime.status = "Webカメラ追跡停止".to_owned();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denied_absent_running_and_disconnected_have_distinct_statuses() {
        let mut runtime = CameraTrackingRuntime::default();
        let mut messages = std::collections::HashSet::new();
        for status in ["permission_denied", "camera_unavailable", "running", "camera_disconnected"] {
            assert_eq!(canonical_camera_status(status), status);
            apply_camera_status(&mut runtime, canonical_camera_status(status));
            assert!(messages.insert(runtime.status.clone()));
        }
        apply_camera_status(&mut runtime, "vision_failed");
        let mut inbox = CameraTrackerInbox::default();
        inbox.record_status("camera_disconnected");
        inbox.record_status("vision_failed");
        assert_eq!(inbox.latest_status, Some("camera_disconnected"));
        inbox.record_status("stopped");
        assert_eq!(inbox.latest_status, Some("stopped"));
        assert!(inbox.disconnect_seen);
        inbox.record_status("running");
        assert_eq!(inbox.latest_status, Some("stopped"));
        assert!(runtime.camera_disconnected && runtime.reported_failure);
        assert!(runtime.sample.is_none() && runtime.arm_pose.is_none());
        finish_camera_status(&mut runtime, true);
        assert!(runtime.status.contains("切れました"));
    }

    #[test]
    fn disconnect_beats_stopped_and_reconnect_never_reuses_the_same_device_baseline() {
        let mut runtime = CameraTrackingRuntime::default();
        let mut settings = crate::AppSettings {
            camera_device_id: Some("fixture-a".into()),
            camera_face_neutral_device_id: Some("fixture-a".into()),
            camera_face_neutral_calibrated: true,
            camera_mouth_neutral_baseline: 0.25,
            camera_blink_neutral_baseline: 0.5,
            camera_smile_neutral_baseline: 0.75,
            ..Default::default()
        };
        let saved = settings.clone();
        let mut inbox = CameraTrackerInbox::default();
        inbox.record_status("running");
        apply_camera_inbox_status(&mut runtime, &mut settings, inbox.latest_status.take(), inbox.disconnect_seen);
        assert!(runtime.session_was_running && settings.camera_face_neutral_calibrated);
        runtime.arm_neutral_baseline = Some([0.5; 4]);
        inbox.record_status("camera_disconnected");
        inbox.record_status("stopped");
        apply_camera_inbox_status(&mut runtime, &mut settings, inbox.latest_status.take(), inbox.disconnect_seen);
        assert!(runtime.camera_disconnected && runtime.arm_neutral_baseline.is_none());
        assert!(!settings.camera_face_neutral_calibrated);
        assert!(settings.camera_face_neutral_device_id.is_none());
        assert_eq!(settings.camera_device_id, saved.camera_device_id);
        assert_eq!([settings.camera_mouth_neutral_baseline, settings.camera_blink_neutral_baseline,
                   settings.camera_smile_neutral_baseline], [0.0; 3]);
        let mut replacement = CameraTrackingRuntime::default();
        apply_camera_inbox_status(&mut replacement, &mut settings, Some("running"), false);
        assert!(!settings.camera_face_neutral_calibrated);
        let mut clean_stop_settings = saved;
        replacement.stop_requested = true;
        apply_camera_inbox_status(&mut replacement, &mut clean_stop_settings, Some("stopped"), false);
        assert!(clean_stop_settings.camera_face_neutral_calibrated);
    }

    #[test]
    fn stop_deadline_is_sticky_and_exit_clears_running_label() {
        let mut runtime = CameraTrackingRuntime::default();
        runtime.request_stop();
        let deadline = runtime.stop_deadline.unwrap();
        runtime.request_stop();
        assert_eq!(runtime.stop_deadline, Some(deadline));
        runtime.status = "追跡中".into();
        finish_camera_status(&mut runtime, true);
        assert!(runtime.stop_deadline.is_none());
        assert_eq!(runtime.status, "Webカメラ追跡停止");
        runtime.stop_requested = false;
        runtime.reported_failure = true;
        runtime.status = "許可なし".into();
        finish_camera_status(&mut runtime, true);
        assert_eq!(runtime.status, "許可なし");
    }
}

fn force_due(deadline: Option<Instant>, now: Instant) -> bool {
    deadline.is_some_and(|deadline| now >= deadline)
}

fn force_owned<T, S>(
    child: Option<&mut T>,
    exit: impl FnOnce(&mut T) -> std::io::Result<Option<S>>,
    kill: impl FnOnce(&mut T) -> std::io::Result<()>,
) -> Option<bool> {
    let child = child?;
    if matches!(exit(child), Ok(Some(_))) { return None; }
    Some(kill(child).is_ok())
}

pub(crate) fn poll_camera_tracking(
    mut runtime: ResMut<CameraTrackingRuntime>,
    mut settings: ResMut<crate::AppSettings>,
) {
    let (status_update, disconnect_seen, sample_update, arm_update, mode, meter, suspended) = runtime
        .inbox
        .lock()
        .map(|mut inbox| inbox.drain_for(runtime.generation))
        .unwrap_or((None, false, None, None, None, None, false));
    if suspended { runtime.invalidate_for_suspend(&mut settings); }
    apply_camera_inbox_status(&mut runtime, &mut settings, status_update, disconnect_seen && !suspended);
    if let Some(sample_update) = sample_update.filter(|_| !runtime.stop_requested && !runtime.camera_disconnected) {
        // Preserve the helper-reader timestamp so delayed buffered output is
        // rejected by fresh_sample instead of being revived on the UI thread.
        runtime.accept_face_sample(sample_update, Instant::now());
    }
    if runtime.accepts_telemetry() {
        if let Some(reading) = arm_update { runtime.accept_arm_reading(reading); }
        if let Some(mode) = mode { runtime.capture_mode = Some(mode); }
        if let Some(meter) = meter { runtime.frame_meter = Some(meter); }
    }
    if force_due(runtime.stop_deadline, Instant::now()) {
        // Only this owned handle is eligible; any result still requires exit confirmation.
        runtime.stop_deadline = None;
        let forced = runtime.child.lock().ok().and_then(|mut slot| {
            force_owned(slot.as_mut(), Child::try_wait, Child::kill)
        });
        if let Some(killed) = forced {
            runtime.force_sent |= killed;
            runtime.status = if killed {
                "Webカメラの終了を確認中…"
            } else {
                "Webカメラの停止を確認できません。停止を再度要求してください"
            }.to_owned();
        }
    }
    let (exit, lifecycle_unknown) = match runtime.child.lock() {
        Ok(mut child) => (child.as_mut().map(|child| child.try_wait()), false),
        Err(_) => (None, true),
    };
    if lifecycle_unknown {
        runtime.status = "Webカメラヘルパーの状態を確認できません".to_owned();
        runtime.stop_requested = true;
        runtime.sample = None;
        runtime.arm_pose = None;
        runtime.arm_neutral_baseline = None;
    }
    match exit {
        Some(Ok(Some(status))) => {
            if runtime.session_was_running && !runtime.stop_requested {
                crate::clear_camera_face_calibration(&mut settings);
            }
            finish_camera_status(&mut runtime, status.success());
            runtime.launch_gate.release();
            if let Ok(mut child) = runtime.child.lock() {
                *child = None;
            }
            if let Ok(mut stdin) = runtime.stdin.lock() {
                *stdin = None;
            }
            runtime.sample = None;
            runtime.arm_pose = None;
            runtime.arm_neutral_baseline = None;
            runtime.stop_requested = true;
        }
        Some(Err(_)) => {
            if !runtime.stop_requested {
                runtime.request_stop();
            }
            runtime.status = "Webカメラヘルパーの状態を確認できません".to_owned();
            runtime.stop_requested = true;
            runtime.sample = None;
            runtime.arm_pose = None;
            runtime.arm_neutral_baseline = None;
        }
        _ => {}
    }
    if runtime.sample.is_some_and(|sample| !sample.is_fresh()) {
        runtime.sample = None;
    }
    if runtime.arm_pose.is_some_and(|(received_at, _)| {
        received_at.elapsed().as_secs_f64() > CAMERA_TRACKING_MAX_AGE_SECONDS
    }) {
        runtime.arm_pose = None;
    }
}

#[test]
fn v0435_permission_link_only_after_explicit_denial_not_disconnect() {
    let mut runtime = CameraTrackingRuntime::default();
    assert!(runtime.permission_settings_link().is_none());
    apply_camera_status(&mut runtime,"permission_denied");
    assert_eq!(runtime.permission_settings_link(), Some(CAMERA_PERMISSION_SETTINGS));
    finish_camera_status(&mut runtime,true);
    assert!(runtime.permission_settings_link().is_some());
    apply_camera_status(&mut runtime,"camera_disconnected");
    assert!(runtime.permission_settings_link().is_none());
}

#[test]
fn v0436_permission_pending_reserves_exactly_one_launch_for_ten_presses() {
    let mut gate = CameraLaunchGate::default();
    let mut spawned = 0;
    for _ in 0..10 { if gate.reserve() { spawned += 1; } }
    assert_eq!(spawned,1);
    gate.release();
    assert!(gate.reserve());
    assert!(!gate.reserve());
}

#[test]
fn v0437_inventory_and_explicit_capture_are_separate_helper_modes() {
    let mut captures = 0;
    let mut mock = |request: CameraHelperRequest| {
        let args = request.args();
        if args != ["--list-devices-json"] { captures += 1; }
        (args,captures)
    };
    assert_eq!(mock(CameraHelperRequest::Inventory), (vec!["--list-devices-json".to_owned()],0));
    let (args, n) = mock(CameraHelperRequest::Capture { selected:Some("fixture-A"),arms:false, orientation:0, side:CameraTrackingSide::Auto, resolution:CameraResolution::Auto });
    assert_eq!(args, ["--device-id","fixture-A"]);
    assert_eq!(n,1);
}

#[test]
fn v0438_disconnected_saved_camera_never_falls_back_to_built_in() {
    let inventory = [CameraDeviceChoice { id:"BuiltIn-B".into(),label:"Built in".into(),kind:CameraDeviceKind::BuiltIn }];
    let mut starts = Vec::new();
    for saved in [Some("USB-A"), Some("usb-a"), Some(""), Some("BuiltIn-B")] {
        let decision = camera_start_availability(true,Some(&inventory),saved);
        if decision == CameraStartAvailability::Ready {
            starts.push(CameraHelperRequest::Capture { selected:saved,arms:false, orientation:0, side:CameraTrackingSide::Auto, resolution:CameraResolution::Auto }.args());
        }
    }
    assert_eq!(starts, [vec!["--device-id".to_owned(),"BuiltIn-B".to_owned()]]);
    assert_eq!(camera_start_availability(true,None,Some("USB-A")), CameraStartAvailability::InventoryPending);
}

#[test]
fn v0439_missing_helper_is_not_reported_as_empty_camera_inventory() {
    use crate::UiLanguage;
    let absent = camera_start_availability(false,Some(&[]),None);
    let empty = camera_start_availability(true,Some(&[]),None);
    assert_eq!((absent,empty),(CameraStartAvailability::HelperUnavailable,CameraStartAvailability::NoCamera));
    assert!(absent.hint(UiLanguage::English).unwrap().contains("helper"));
    assert!(empty.hint(UiLanguage::English).unwrap().contains("No connected cameras"));
}


#[test]
fn v0440_retired_generation_cannot_supply_fresh_ninety_degree_motion() {
    let mut runtime = CameraTrackingRuntime::default();
    let mut old = CameraTrackerInbox::for_session(runtime.begin_generation());
    let sample = CameraTrackingSample {
        received_at: Instant::now(), yaw_radians: std::f32::consts::FRAC_PI_2,
        pitch_radians: 0.0, roll_radians: 0.0, mouth_open: 0.0, blink: 0.0, smile_cue: 0.0,
    };
    runtime.sample = Some(sample);
    let generation = runtime.begin_generation();
    let mut incoming = CameraTrackerInbox::for_session(generation);
    old.latest_sample_update = Some(Some(sample));
    assert!(runtime.fresh_sample().is_none());
    assert!(old.drain_for(generation).2.is_none());
    assert!(incoming.drain_for(generation).2.is_none());
    incoming.latest_sample_update = Some(Some(CameraTrackingSample { yaw_radians: 0.0, ..sample }));
    assert_eq!(incoming.drain_for(generation).2.flatten().unwrap().yaw_radians, 0.0);
}

#[test]
fn v0441_helper_stopped_line_does_not_confirm_one_second_delayed_exit() {
    let mut runtime = CameraTrackingRuntime::default();
    let mut settings = crate::AppSettings::default();
    let start = Instant::now();
    runtime.stop_requested = true;
    runtime.stop_deadline = Some(start + CAMERA_STOP_GRACE);
    runtime.status = "Webカメラを停止中…".into();
    for millis in [0, 500, 999] {
        apply_camera_inbox_status(&mut runtime, &mut settings, Some("stopped"), false);
        assert!(runtime.status.contains("停止中"));
        assert!(!force_due(runtime.stop_deadline, start + Duration::from_millis(millis)));
    }
    assert!(!force_due(runtime.stop_deadline, start + Duration::from_secs(1)));
    finish_camera_status(&mut runtime, true); // injected exit at 1 s
    assert_eq!(runtime.status, "Webカメラ追跡停止");
}

#[test]
fn v0442_force_only_touches_owned_child_and_waits_for_exit() {
    #[derive(Default)]
    struct MockChild { exited: bool, kills: u32 }
    let (mut tracked, other) = (MockChild::default(), MockChild::default());
    let poll = |child: &mut MockChild| Ok(child.exited.then_some(()));
    let kill = |child: &mut MockChild| { child.kills += 1; Ok(()) };
    assert_eq!(force_owned(Some(&mut tracked), poll, kill), Some(true));
    assert!(!tracked.exited && !other.exited);
    assert_eq!((tracked.kills, other.kills), (1, 0));
    tracked.exited = true;
    assert_eq!(force_owned(Some(&mut tracked), poll, kill), None);
    assert_eq!(tracked.kills, 1);
}

#[test]
fn v0443_dark_no_face_and_disconnect_remain_distinct() {
    let mut runtime = CameraTrackingRuntime::default();
    apply_camera_status(&mut runtime, canonical_camera_status("scene_too_dark"));
    assert!(runtime.status.contains("暗すぎ"));
    apply_camera_status(&mut runtime, canonical_camera_status("face_not_detected"));
    assert!(runtime.status.contains("顔がありません"));
    apply_camera_status(&mut runtime, "camera_disconnected");
    apply_camera_status(&mut runtime, "scene_too_dark");
    assert!(runtime.status.contains("切れました"));
}

#[test]
fn v0444_rotation_belongs_only_to_capture_and_defaults_to_upright() {
    assert_eq!(CameraHelperRequest::Inventory.args(), ["--list-devices-json"]);
    for angle in [0, 90, 180, 270, 99] {
        let args = CameraHelperRequest::Capture { selected:None, arms:true, orientation:angle, side:CameraTrackingSide::Auto, resolution:CameraResolution::Auto }.args();
        if matches!(angle, 90 | 180 | 270) {
            assert_eq!(args, ["--arm-cues".to_owned(), "--rotation".into(), angle.to_string()]);
        } else {
            assert_eq!(args, ["--arm-cues"]);
        }
    }
}


#[test]
fn v0447_capture_passes_only_the_selected_image_side() {
    let args = CameraHelperRequest::Capture {
        selected: Some("fixture"), arms: false, orientation: 90, side: CameraTrackingSide::Right, resolution: CameraResolution::Auto,
    }.args();
    assert_eq!(args, ["--device-id", "fixture", "--rotation", "90", "--tracking-side", "right"]);
    assert_eq!(CameraHelperRequest::Inventory.args(), ["--list-devices-json"]);
}

#[test]
fn v0448_lost_after_two_seconds_without_new_sample_then_recovers() {
    let mut runtime = CameraTrackingRuntime::default();
    let start = Instant::now();
    let sample = CameraTrackingSample {
        received_at: start, yaw_radians: 0.0, pitch_radians: 0.0, roll_radians: 0.0,
        mouth_open: 0.0, blink: 0.0, smile_cue: 0.0,
    };
    apply_camera_status(&mut runtime, "running");
    runtime.accept_face_sample(Some(sample), start);
    runtime.accept_face_sample(None, start + Duration::from_millis(250));
    assert!(!runtime.visible_status(start + Duration::from_millis(1999)).contains("見失"));
    let later = start + Duration::from_secs(2);
    assert!(runtime.visible_status(later).contains("見失"));
    runtime.accept_face_sample(Some(sample), later); // stale sample cannot reset the clock
    assert!(runtime.visible_status(later).contains("見失"));
    runtime.accept_face_sample(Some(CameraTrackingSample {received_at:later, ..sample}), later);
    assert!(runtime.visible_status(later).contains("追跡中"));
    apply_camera_status(&mut runtime, "camera_disconnected");
    assert!(runtime.visible_status(later + Duration::from_secs(3)).contains("切れました"));
}


#[test]
fn v0454_unmatched_body_clears_arms_but_not_the_current_face() {
    let mut runtime = CameraTrackingRuntime::default();
    let now = Instant::now();
    runtime.accept_face_sample(Some(CameraTrackingSample {
        received_at: now, yaw_radians: 0.4, pitch_radians: 0.0, roll_radians: 0.0,
        mouth_open: 0.0, blink: 0.0, smile_cue: 0.0,
    }), now);
    let packet = |association: &str| {
        let mut message = serde_json::json!({"type":"arm_tracking","arms":{"left":{
            "shoulder":{"x":0.2,"y":0.5,"confidence":0.9},
            "elbow":{"x":0.35,"y":0.5,"confidence":0.9},
            "wrist":{"x":0.5,"y":0.5,"confidence":0.9}
        }}});
        if !association.is_empty() { message["association"] = association.into(); }
        let CameraTrackerMessage::ArmTracking {arms, association} = serde_json::from_value(message).unwrap()
        else { panic!("arm packet expected"); };
        associated_arms(arms, association).map(|pose| (now, pose))
    };
    runtime.arm_pose = packet("matched");
    assert!(runtime.fresh_arm_pose().is_some());
    for reason in ["unmatched", "ambiguous", "no_body", "no_face", ""] {
        runtime.arm_pose = packet(reason);
        assert!(runtime.fresh_arm_pose().is_none());
        assert_eq!(runtime.fresh_sample().unwrap().yaw_radians, 0.4);
    }
}


#[test]
fn v0455_face_can_remain_active_when_arms_report_no_body() {
    let now = Instant::now();
    let mut runtime = CameraTrackingRuntime::default();
    apply_camera_status(&mut runtime, "running");
    runtime.accept_arm_reading(ArmReading {at:now, pose:None, association:Some(CameraArmAssociation::NoBody)});
    assert!(runtime.visible_status(now).contains("顔追跡中"));
    assert_eq!(runtime.arm_tracking_hint(now,true), "腕: 体が見えていません");
    assert!(runtime.arm_tracking_hint(now + Duration::from_secs(1),true).contains("待って"));
    runtime.begin_generation();
    assert!(runtime.arm_tracking_hint(now,true).contains("待って"));
}

#[test]
fn v0456_explicit_resolution_and_fallback_are_bounded_and_visible() {
    let args = CameraHelperRequest::Capture {selected:None, arms:false, orientation:0,
        side:CameraTrackingSide::Auto, resolution:CameraResolution::Hd720}.args();
    assert_eq!(args, ["--resolution", "hd720"]);
    let mut runtime = CameraTrackingRuntime::default();
    runtime.capture_mode = Some(CaptureMode {resolution:CameraResolution::Vga, fallback:true});
    assert!(runtime.capture_mode_hint(true).unwrap().contains("代替プリセット: 640 × 480"));
    assert!(serde_json::from_str::<CameraTrackerMessage>(
        r#"{"type":"capture_mode","resolution":"4k","fallback":false}"#).is_err());
    runtime.begin_generation();
    assert!(runtime.capture_mode_hint(true).is_none());
}

#[test]
fn v0458_frame_meter_checks_denominator_and_resets_with_generation() {
    let now = Instant::now();
    let mut runtime = CameraTrackingRuntime::default();
    runtime.frame_meter = Some((now, FrameMeter {analyzed:100, accepted:75}));
    assert!(runtime.frame_meter_hint(now,true).unwrap().contains("75%"));
    assert!(runtime.frame_meter_hint(now + Duration::from_secs(2),true).is_none());
    assert!(FrameMeter {analyzed:0, accepted:0}.percent().is_none());
    assert!(FrameMeter {analyzed:10, accepted:11}.percent().is_none());
    runtime.begin_generation();
    assert!(runtime.frame_meter_hint(now,true).is_none());
}

#[test]
fn v0459_launch_error_has_three_distinct_recovery_paths() {
    use std::io::ErrorKind::*;
    for japanese in [true, false] {
        let labels = [NotFound, PermissionDenied, Other].map(|error| camera_launch_failure(error,japanese));
        assert_ne!(labels[0],labels[1]);
        assert_ne!(labels[1],labels[2]);
        assert_ne!(labels[0],labels[2]);
        assert!(labels[2].contains(if japanese { "再起動" } else { "Restart" }));
    }
}


#[test]
fn v0460_same_camera_name_distinguished_by_type_and_ordinal_without_ids() {
    let devices: Vec<CameraDeviceChoice> = serde_json::from_str(r#"[
        {"id":"fixture-private-b","label":"Camera","kind":"built_in"},
        {"id":"fixture-private-x","label":"Camera","kind":"external"},
        {"id":"fixture-private-y","label":"Camera","kind":"external"},
        {"id":"fixture-private-z","label":"Camera fixture-private-z"}]"#).unwrap();
    let labels: Vec<_> = (0..devices.len()).map(|i| camera_inventory_label(&devices,i,true)).collect();
    assert_eq!(&labels[..3], ["Camera · 内蔵","Camera · 外部 #1","Camera · 外部 #2"]);
    assert!(labels.iter().all(|label| !label.contains("fixture-private")));
}

#[test]
fn v0461_same_uid_after_disconnect_retains_choice_not_calibration() {
    let mut runtime = CameraTrackingRuntime::default();
    let mut settings = crate::AppSettings {
        camera_device_id: Some("same-uid".into()),
        camera_face_neutral_device_id: Some("same-uid".into()),
        camera_face_neutral_calibrated: true,
        ..Default::default()
    };
    runtime.arm_neutral_baseline = Some([0.2; 4]);
    apply_camera_inbox_status(&mut runtime, &mut settings, Some("camera_disconnected"), true);
    finish_camera_status(&mut runtime, true);
    runtime.begin_generation();
    assert_eq!(settings.camera_device_id.as_deref(), Some("same-uid"));
    assert!(runtime.arm_neutral_baseline.is_none());
    assert!(!settings.camera_face_neutral_calibrated);
    assert!(settings.camera_face_neutral_device_id.is_none());
}

#[test]
fn v0462_suspend_fences_pending_telemetry_and_only_explicit_start_reserves_slot() {
    let mut runtime = CameraTrackingRuntime::default();
    let mut settings = crate::AppSettings::default();
    assert!(runtime.reserve_source_slot());
    runtime.capture_mode = Some(CaptureMode {resolution:CameraResolution::Vga,fallback:false});
    let mut inbox = CameraTrackerInbox::for_session(runtime.generation);
    for status in ["system_suspended", "running", "stopped"] { inbox.record_status(status); }
    let result = inbox.drain_for(runtime.generation);
    assert!(result.6 && result.0 == Some("system_suspended"));
    runtime.invalidate_for_suspend(&mut settings);
    assert!(!runtime.accepts_telemetry() && runtime.stage_camera_indicator().is_none());
    assert!(!runtime.reserve_source_slot());
    finish_camera_status(&mut runtime, true);
    runtime.launch_gate.release();
    assert!(!runtime.is_running() && runtime.status.contains("手動"));
    // A wake notification does not reserve. Only a new operator action can.
    assert!(!runtime.launch_gate.0);
    assert!(runtime.reserve_source_slot());
}

#[test]
fn v0463_indicator_tracks_capture_not_settings_or_pending_permission() {
    let mut runtime = CameraTrackingRuntime::default();
    assert!(runtime.reserve_source_slot());
    assert!(runtime.stage_camera_indicator().is_none());
    runtime.capture_mode = Some(CaptureMode {resolution:CameraResolution::Vga,fallback:false});
    assert_eq!(runtime.stage_camera_indicator(), Some("camera_active"));
    runtime.request_stop();
    assert_eq!(runtime.stage_camera_indicator(), Some("camera_stopping"));
    finish_camera_status(&mut runtime,true);
    assert!(runtime.stage_camera_indicator().is_none());
}

#[test]
fn v0464_select_b_does_not_reserve_before_a_has_confirmed_exit() {
    let mut runtime = CameraTrackingRuntime::default();
    assert!(runtime.reserve_source_slot()); // camera A owns the only slot
    runtime.stop_for_source_change();
    for _ in 0..10 { assert!(!runtime.reserve_source_slot()); } // ten frames before A's exit
    finish_camera_status(&mut runtime, true);
    runtime.launch_gate.release();
    assert!(runtime.status.contains("終了を確認"));
    assert!(runtime.reserve_source_slot()); // operator explicitly starts camera B
    assert!(!runtime.reserve_source_slot());
}


#[test]
fn v0465_face_only_never_requests_an_arm_analysis() {
    let request = |arms| CameraHelperRequest::Capture {selected:None, arms, orientation:0,
        side:CameraTrackingSide::Auto, resolution:CameraResolution::Auto}.args();
    assert!(request(false).is_empty());
    assert_eq!(request(true), ["--arm-cues"]);
    let runtime = CameraTrackingRuntime::default();
    assert_eq!(runtime.tracking_mode(false).label(true),"顔のみ");
    assert_eq!(runtime.tracking_mode(true).label(true),"顔＋腕");
}

#[test]
fn v0466_keyboard_stop_uses_operator_path_only_when_requested_once() {
    let mut runtime = CameraTrackingRuntime::default();
    assert!(!runtime.stop_from_operator(true));
    assert!(runtime.reserve_source_slot());
    runtime.capture_mode = Some(CaptureMode {resolution:CameraResolution::Vga,fallback:false});
    assert!(!runtime.stop_from_operator(false));
    assert!(runtime.stop_from_operator(true));
    assert_eq!(runtime.stage_camera_indicator(), Some("camera_stopping"));
    assert!(!runtime.stop_from_operator(true));
    finish_camera_status(&mut runtime,true);
    assert!(runtime.stage_camera_indicator().is_none());
}

#[test]
fn v0467_holds_short_loss_then_returns_and_sets_neutral_without_new_samples() {
    use HeadTrackingDirective::*;
    let mut runtime = CameraTrackingRuntime::default();
    let at = Instant::now();
    let sample = CameraTrackingSample {
        received_at:at,yaw_radians:0.6,pitch_radians:0.0,roll_radians:0.0,
        mouth_open:0.0,blink:0.0,smile_cue:0.0,
    };
    runtime.accept_face_sample(Some(sample), at);
    assert!(matches!(runtime.head_directive(at), Follow(_)));
    let loss = at + Duration::from_millis(60);
    runtime.accept_face_sample(None, loss);
    assert!(matches!(runtime.head_directive(loss + Duration::from_millis(100)), Hold));
    assert!(matches!(runtime.head_directive(loss + Duration::from_millis(101)), Return));
    assert!(matches!(runtime.head_directive(loss + Duration::from_secs(1)), Neutral));
    runtime.request_stop();
    assert!(matches!(runtime.head_directive(loss + Duration::from_millis(60)), Return));
}


#[test]
fn v0474_pending_permission_after_five_seconds_is_not_unavailable_or_denied() {
    let mut runtime = CameraTrackingRuntime::default();
    let now = Instant::now();
    assert!(runtime.reserve_source_slot());
    apply_camera_status(&mut runtime, "authorizing");
    let label = runtime.visible_status(now + Duration::from_secs(5));
    assert!(label.contains("権限を確認中"));
    assert!(!label.contains("利用でき") && !label.contains("拒否され"));
    assert!(runtime.permission_settings_link().is_none());
    assert!(!runtime.reserve_source_slot());
    apply_camera_status(&mut runtime, "permission_denied");
    assert!(!runtime.permission_is_pending());
    assert!(runtime.permission_settings_link().is_some());
    assert_ne!(runtime.visible_status(now),camera_launch_failure(std::io::ErrorKind::NotFound,true));

    let mut cancelled = CameraTrackingRuntime::default();
    assert!(cancelled.reserve_source_slot());
    apply_camera_status(&mut cancelled, "authorizing");
    assert!(cancelled.stop_from_operator(true));
    assert!(!cancelled.stop_from_operator(true));
    let mut settings = crate::AppSettings::default();
    apply_camera_inbox_status(&mut cancelled, &mut settings, Some("authorizing"), false);
    assert!(!cancelled.permission_is_pending());
}
