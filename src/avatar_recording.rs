//! Private, opt-in recording of the dedicated Bevy avatar render target.
use std::{
    fs::{self, OpenOptions},
    io::BufWriter,
    path::{Path, PathBuf},
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use bevy::{
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured},
};
use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};

use crate::{
    AvatarOutputCamera, AvatarOutputPreviewState, DetachedDebuggerWindowState, config_path,
    rust_mjpeg_avi::MjpegAvi,
};

const WIDTH: u16 = 1280;
const HEIGHT: u16 = 720;
const FPS: u32 = 5;
const INTERVAL: Duration = Duration::from_millis(200);
const MAX_DURATION: Duration = Duration::from_secs(30);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(3);

struct Frame {
    slot: u32,
    image: Image,
}

struct Session {
    sender: Option<mpsc::SyncSender<Frame>>,
    done: Mutex<mpsc::Receiver<Result<String, String>>>,
    started: Instant,
    next: Instant,
    pending: Option<(Entity, u32, Instant)>,
    dropped: u32,
}

#[derive(Resource, Default)]
pub(super) struct AvatarRecording {
    session: Option<Session>,
    status: String,
}

impl AvatarRecording {
    pub(super) fn show_controls(&mut self, ui: &mut bevy_egui::egui::Ui, rust_page: bool) {
        if !rust_page && self.session.is_none() && self.status.is_empty() {
            return;
        }
        match self.session.as_mut() {
            Some(session) if session.sender.is_some() => {
                if ui.button("純Rust録画を停止").clicked() {
                    session.sender.take();
                    self.status = "録画を保存中…".to_owned();
                } else {
                    ui.label(format!(
                        "録画中（無音） · 取りこぼし {} 回",
                        session.dropped
                    ));
                }
            }
            Some(_) => {
                ui.label("録画を保存中…");
            }
            None if rust_page => {
                if ui.button("純Rust録画を開始（無音AVI）").clicked() {
                    self.status = match start() {
                        Ok(session) => {
                            self.session = Some(session);
                            "録画を開始しました。".to_owned()
                        }
                        Err(error) => error,
                    };
                }
                ui.small("アバターだけを録画します。720p・最大30秒。閉じると録画だけ停止します。");
            }
            None => {}
        }
        if !self.status.is_empty() {
            ui.label(&self.status);
        }
    }
}

fn start() -> Result<Session, String> {
    let dir = config_path()
        .and_then(|p| p.parent().map(|parent| parent.join("recordings")))
        .ok_or("録画の保存先がありません。")?;
    let (sender, frames) = mpsc::sync_channel(2);
    let (result, done) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("aivtuber-rust-avatar-recording".to_owned())
        .spawn(move || {
            let _ = result.send(write_recording(&dir, frames));
        })
        .map_err(|_| "録画処理を開始できません。".to_owned())?;
    let now = Instant::now();
    Ok(Session {
        sender: Some(sender),
        done: Mutex::new(done),
        started: now,
        next: now,
        pending: None,
        dropped: 0,
    })
}

fn write_recording(dir: &Path, frames: mpsc::Receiver<Frame>) -> Result<String, String> {
    fs::create_dir_all(dir).map_err(|_| "録画フォルダーを作成できません。")?;
    if !fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.file_type().is_dir()) {
        return Err("録画保存先は通常のフォルダーではありません。".to_owned());
    }
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "録画ファイル名の時刻を取得できません。")?
        .as_nanos();
    let name = format!("avatar-{timestamp}.avi");
    let final_path = dir.join(&name);
    let partial = dir.join(format!("avatar-{timestamp}.avi.partial"));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .map_err(|_| "一時録画ファイルを作成できません。")?;
    let partial = PartialFile(partial);

    let mut avi = MjpegAvi::start(BufWriter::new(file), WIDTH, HEIGHT, FPS)
        .map_err(|_| "AVIの書き込みを開始できません。")?;
    let mut previous = Vec::new();
    let mut jpeg = Vec::new();
    let mut rgb = Vec::with_capacity(WIDTH as usize * HEIGHT as usize * 3);
    let mut next_slot = None;
    for frame in frames {
        let rgba = frame
            .image
            .try_into_dynamic()
            .map_err(|_| "アバター映像の画素形式を読み取れません。")?
            .into_rgba8();
        if rgba.dimensions() != (u32::from(WIDTH), u32::from(HEIGHT)) {
            return Err("録画に指定外の映像サイズが届きました。".to_owned());
        }
        rgb.clear();
        for pixel in rgba.as_raw().chunks_exact(4) {
            let alpha = u16::from(pixel[3]);
            rgb.extend(
                pixel[..3]
                    .iter()
                    .map(|c| ((u16::from(*c) * alpha + 127) / 255) as u8),
            );
        }
        jpeg.clear();
        JpegEncoder::new_with_quality(&mut jpeg, 85)
            .encode(
                &rgb,
                u32::from(WIDTH),
                u32::from(HEIGHT),
                ExtendedColorType::Rgb8,
            )
            .map_err(|_| "純RustのJPEG圧縮に失敗しました。")?;
        // Preserve elapsed time between sampled frames. Reuse the preceding
        // compressed frame for missed slots, without scheduling extra GPU work.
        let slot_start = next_slot.unwrap_or(frame.slot);
        for _ in slot_start..frame.slot {
            avi.write_jpeg(&previous)
                .map_err(|_| "録画の書き込みまたは容量上限で停止しました。")?;
        }
        avi.write_jpeg(&jpeg)
            .map_err(|_| "録画の書き込みまたは容量上限で停止しました。")?;
        next_slot = Some(frame.slot + 1);
        std::mem::swap(&mut jpeg, &mut previous);
    }
    if next_slot.is_none() {
        return Err("映像が届かなかったため、録画ファイルは作成しませんでした。".to_owned());
    }
    let out = avi.finish().map_err(|_| "AVIを保存できません。")?;
    out.get_ref()
        .sync_all()
        .map_err(|_| "録画をディスクに確定できません。")?;
    fs::hard_link(&partial.0, final_path).map_err(|_| "新しい録画ファイル名を確定できません。")?;
    Ok(name)
}

struct PartialFile(PathBuf);

impl Drop for PartialFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) fn update(
    mut commands: Commands,
    mut recording: ResMut<AvatarRecording>,
    preview: Res<AvatarOutputPreviewState>,
    debugger: Res<DetachedDebuggerWindowState>,
    mut camera: Single<&mut Camera, With<AvatarOutputCamera>>,
) {
    let Some(session) = recording.session.as_mut() else {
        camera.is_active = preview.rendering;
        return;
    };
    let completed = match session.done.get_mut() {
        Ok(done) => match done.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err("録画処理が終了しました。".to_owned()))
            }
        },
        Err(_) => Some(Err("録画結果を取得できません。".to_owned())),
    };
    if let Some(result) = completed {
        if let Some((entity, _, _)) = session.pending.take() {
            commands.entity(entity).try_despawn();
        }
        recording.session = None;
        recording.status = match result {
            Ok(name) => format!("録画を保存しました: recordings/{name}"),
            Err(error) => error,
        };
        camera.is_active = preview.rendering;
        return;
    }
    let now = Instant::now();
    if debugger.window.is_none() || now.duration_since(session.started) >= MAX_DURATION {
        session.sender.take();
    }
    if session.sender.is_none() {
        if let Some((entity, _, _)) = session.pending.take() {
            commands.entity(entity).try_despawn();
        }
        camera.is_active = preview.rendering;
        return;
    }
    if let Some((entity, _, since)) = session.pending {
        if now.duration_since(since) >= CAPTURE_TIMEOUT {
            commands.entity(entity).try_despawn();
            session.pending = None;
            session.sender.take();
            recording.status = "アバター映像の取得が止まったため録画を終了します。".to_owned();
            camera.is_active = preview.rendering;
            return;
        }
    } else if now >= session.next {
        let slot = (now.duration_since(session.started).as_millis() / INTERVAL.as_millis()) as u32;
        let entity = commands
            .spawn(Screenshot::image(preview.texture.clone()))
            .observe(captured)
            .id();
        session.pending = Some((entity, slot, now));
        session.next = session.started + INTERVAL * (slot + 1);
    }
    camera.is_active = true;
}

fn captured(event: On<ScreenshotCaptured>, mut recording: ResMut<AvatarRecording>) {
    let Some(session) = recording.session.as_mut() else {
        return;
    };
    let Some((entity, slot, _)) = session.pending else {
        return;
    };
    if entity != event.entity {
        return;
    }
    session.pending = None;
    if let Some(sender) = session.sender.as_ref() {
        match sender.try_send(Frame {
            slot,
            image: event.image.clone(),
        }) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => session.dropped += 1,
            Err(mpsc::TrySendError::Disconnected(_)) => {
                session.sender.take();
            }
        }
    }
}
