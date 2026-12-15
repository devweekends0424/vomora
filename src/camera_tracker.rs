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
    inbox.latest_status = Some("invalid_helper_output");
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
    ArmTracking {
        arms: Option<CameraArmPose>,
    },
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
}

#[derive(Default)]
struct CameraTrackerInbox {
    latest_status: Option<&'static str>,
    latest_sample_update: Option<Option<CameraTrackingSample>>,
    latest_arm_update: Option<Option<(Instant, CameraArmPose)>>,
}

#[derive(Resource)]
pub(crate) struct CameraTrackingRuntime {
    child: Mutex<Option<Child>>,
    stdin: Mutex<Option<ChildStdin>>,
    inbox: Arc<Mutex<CameraTrackerInbox>>,
    pub(crate) status: String,
    sample: Option<CameraTrackingSample>,
    arm_pose: Option<(Instant, CameraArmPose)>,
    pub(crate) arm_neutral_baseline: Option<[f32; 4]>,
    stop_requested: bool,
    stop_deadline: Option<Instant>,
    reported_failure: bool,
}

impl Default for CameraTrackingRuntime {
    fn default() -> Self {
        Self {
            child: Mutex::new(None),
            stdin: Mutex::new(None),
            inbox: Arc::new(Mutex::new(CameraTrackerInbox::default())),
            status: "Webカメラ追跡停止".to_owned(),
            sample: None,
            arm_pose: None,
            arm_neutral_baseline: None,
            stop_requested: false,
            stop_deadline: None,
            reported_failure: false,
        }
    }
}

impl CameraTrackingRuntime {
    pub(crate) fn start(&mut self, selected_device_id: Option<&str>, arm_tracking_enabled: bool) {
        if self.is_running() {
            self.status = "Webカメラ追跡はすでに実行中です".to_owned();
            return;
        }
        self.sample = None;
        self.arm_pose = None;
        self.arm_neutral_baseline = None;
        // Keep the previous helper's output fenced off while its reader drains
        // buffered lines and while the replacement helper is being spawned.
        self.stop_requested = true;
        let Some(path) = camera_helper_executable() else {
            self.status = "このビルドではmacOSカメラヘルパーを利用できません".to_owned();
            return;
        };
        let mut command = Command::new(path);
        if let Some(device_id) = selected_device_id {
            command.arg("--device-id").arg(device_id);
        }
        if arm_tracking_enabled {
            command.arg("--arm-cues");
        }
        let mut child = match command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                self.status = format!("Webカメラヘルパーを起動できません: {:?}", error.kind());
                return;
            }
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = crate::terminate_and_confirm(&mut child);
            self.status = "Webカメラヘルパーの出力を開けません".to_owned();
            return;
        };
        let inbox = Arc::new(Mutex::new(CameraTrackerInbox::default()));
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
                    CameraTrackerMessage::Status { status } => (
                        Some(match status.as_str() {
                            "authorizing" => "authorizing",
                            "running" => "running",
                            "permission_denied" => "permission_denied",
                            "camera_unavailable" => "camera_unavailable",
                            "selected_camera_unavailable" => "selected_camera_unavailable",
                            "capture_configuration_failed" => "capture_configuration_failed",
                            "vision_failed" => "vision_failed",
                            "stopped" => "stopped",
                            _ => "invalid_helper_status",
                        }),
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
                    CameraTrackerMessage::ArmTracking { arms } => {
                        let update = arms
                            .and_then(CameraArmPose::bounded)
                            .map(|arms| (Instant::now(), arms));
                        (None, None, Some(update))
                    }
                };
                let Ok(mut inbox) = reader_inbox.lock() else {
                    break;
                };
                if let Some(status) = status_update {
                    inbox.latest_status = Some(status);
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
            return;
        };
        let Ok(mut stdin_slot) = self.stdin.lock() else {
            let _ = crate::terminate_and_confirm(&mut child);
            self.status = "Webカメラ停止制御を初期化できません".to_owned();
            return;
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
            return;
        };
        *child_slot = Some(child);
        drop(child_slot);
        self.inbox = inbox;
        self.stop_requested = false;
        self.stop_deadline = None;
        self.reported_failure = false;
        self.status = "Webカメラ起動要求済み · macOSの許可を待っています".to_owned();
    }

    pub(crate) fn request_stop(&mut self) {
        // Stop accepting both cached and already-buffered helper output as soon
        // as the user requests shutdown, even if the IPC write itself fails.
        self.stop_requested = true;
        self.stop_deadline.get_or_insert_with(|| Instant::now() + Duration::from_millis(500));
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
        child
            .as_mut()
            .is_some_and(|child| child.try_wait().map_or(true, |status| status.is_none()))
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
        .arg("--list-devices-json")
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

fn finish_camera_status(runtime: &mut CameraTrackingRuntime, success: bool) {
    runtime.stop_deadline = None;
    if !success {
        runtime.status = if runtime.stop_requested {
            "Webカメラ追跡停止（強制終了）"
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

pub(crate) fn poll_camera_tracking(mut runtime: ResMut<CameraTrackingRuntime>) {
    let (status_update, sample_update, arm_update) = runtime
        .inbox
        .lock()
        .map(|mut inbox| {
            (
                inbox.latest_status.take(),
                inbox.latest_sample_update.take(),
                inbox.latest_arm_update.take(),
            )
        })
        .unwrap_or((None, None, None));
    if let Some(status) =
        status_update.filter(|status| !runtime.stop_requested || *status == "stopped")
    {
        runtime.reported_failure = !matches!(status, "authorizing" | "running" | "stopped");
        runtime.status = match status {
            "authorizing" => "Webカメラの許可を確認中…".to_owned(),
            "running" => "Webカメラ顔追跡中（映像は保存・送信しません）".to_owned(),
            "permission_denied" => "カメラへのアクセスが拒否されました".to_owned(),
            "camera_unavailable" => "利用できるカメラがありません".to_owned(),
            "selected_camera_unavailable" => {
                "選択したカメラが見つかりません。機器一覧を更新してください".to_owned()
            }
            "capture_configuration_failed" => "カメラを開始できませんでした".to_owned(),
            "vision_failed" => "顔ランドマークを解析できませんでした".to_owned(),
            "stopped" => "Webカメラ追跡停止".to_owned(),
            _ => "カメラヘルパーから不正な状態通知を受信しました".to_owned(),
        };
    }
    if let Some(sample_update) = sample_update.filter(|_| !runtime.stop_requested) {
        // Preserve the helper-reader timestamp so delayed buffered output is
        // rejected by fresh_sample instead of being revived on the UI thread.
        runtime.sample = sample_update;
    }
    if let Some(arm_update) = arm_update.filter(|_| !runtime.stop_requested) {
        runtime.arm_pose = arm_update;
    }
    if runtime.stop_requested && runtime.stop_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        // Never wait on the render thread. Poll the actual exit on subsequent frames.
        runtime.stop_deadline = None;
        let forced = runtime.child.lock().ok().and_then(|mut slot| {
            slot.as_mut().and_then(|child| match child.try_wait() {
                Ok(Some(_)) => None,
                _ => Some(child.kill().is_ok()),
            })
        });
        if let Some(killed) = forced {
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
            finish_camera_status(&mut runtime, status.success());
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
