//! Private, opt-in recording of the dedicated Bevy avatar render target.
mod capacity;
mod encoding;
use encoding::{Matte, Options, Quality};
mod partial_diagnostics;
use capacity::{Admission, Space};
use std::collections::VecDeque;
use std::{
    fs::{self, OpenOptions},
    io::BufWriter,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use bevy::{
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured},
    window::WindowCloseRequested,
};

use crate::{
    AvatarOutputCamera, AvatarOutputPreviewState, DetachedDebuggerWindow,
    DetachedDebuggerWindowState, config_path, rust_mjpeg_avi::{FrameWriteError, MjpegAvi},
};

const WIDTH: u16 = 1280;
const HEIGHT: u16 = 720;
const FPS: u32 = 5;
const INTERVAL: Duration = Duration::from_millis(200);
const MAX_DURATION: Duration = Duration::from_secs(30);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(3);
const UPDATE_GAP_LIMIT: Duration = Duration::from_secs(3);
const SPACE_READ_INTERVAL: Duration = Duration::from_secs(1);
const QUEUE_CAPACITY: usize = 2;
const LATENCY_CAPACITY: usize = 32;

struct Frame {
    slot: u32,
    image: Image,
}

const MAX_SLOTS: u32 = FPS * MAX_DURATION.as_secs() as u32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StopReason {
    Manual,
    WindowClosed,
    TimeLimit,
    CaptureTimeout,
    InterruptedCadence,
    DiskFloor,
    WriterFailure,
    WriterDisconnected,
    LinkUnsupported,
    NameCollision,
    FrameDimensions,
    SlotLimit,
}

impl StopReason {
    fn label(self) -> &'static str {
        match self {
            Self::Manual => "手動停止",
            Self::WindowClosed => "診断ウィンドウを閉じた",
            Self::TimeLimit => "録画の時間上限",
            Self::CaptureTimeout => "映像取得の応答待ちが上限に到達",
            Self::InterruptedCadence => "長い更新中断（スリープなど）",
            Self::DiskFloor => "保存先の空き容量不足",
            Self::WriterFailure => "録画処理エラー",
            Self::WriterDisconnected => "保存ワーカーの通信終了",
            Self::LinkUnsupported => "保存先がハードリンクに非対応",
            Self::NameCollision => "完成ファイル名が重複",
            Self::FrameDimensions => "録画の映像サイズが規格外",
            Self::SlotLimit => "録画フレームの上限を超過",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Stop {
    reason: StopReason,
    elapsed: Duration,
}

#[derive(Default, Clone, Copy, Debug, Eq, PartialEq)]
struct SlotStats {
    missed: u32,
    queue_full: u32,
    pressure_skipped: u32,
    accepted: u32,
}

impl SlotStats {
    fn total(self) -> u32 {
        self.missed + self.queue_full + self.pressure_skipped + self.accepted
    }
    fn lost(self) -> u32 {
        self.missed + self.queue_full + self.pressure_skipped
    }
    fn label(self) -> String {
        let total = self.total();
        let rate = if total == 0 {
            "未計測".to_owned()
        } else {
            format!("{:.1}%", f64::from(self.lost()) * 100.0 / f64::from(total))
        };
        format!(
            "欠落 {}/{} 枠 ({rate}) · 未取得 {} / 待ち行列満杯 {} / 満杯を見て取得省略 {}",
            self.lost(),
            total,
            self.missed,
            self.queue_full,
            self.pressure_skipped,
        )
    }
}

#[derive(Clone, Default)]
struct MediaSlots {
    first: Option<u32>,
    last: Option<u32>,
    stale_frames: u32,
    sampled_frames: u32,
    filled_slots: u32,
}

impl MediaSlots {
    /// No leading/trailing padding. Interior missing slots use the previous
    /// compressed frame; counts and frame rate are independent of wall-clock stops.
    fn register(&mut self, slot: u32) -> Result<Option<u32>, WriterError> {
        if slot >= MAX_SLOTS {
            return Err(WriterError {
                reason: StopReason::SlotLimit,
                text: "録画フレームの上限を超えました。完成ファイルは作成しません。".into(),
            });
        }
        if self.last.is_some_and(|previous| slot <= previous) {
            self.stale_frames = self.stale_frames.saturating_add(1);
            return Ok(None);
        }
        let fill = self.last.map_or(0, |previous| slot - previous - 1);
        self.first.get_or_insert(slot);
        self.last = Some(slot);
        self.sampled_frames += 1;
        self.filled_slots += fill;
        Ok(Some(fill))
    }

    fn require_frames(&self) -> Result<(), WriterError> {
        if self.first.is_none() {
            return Err("映像が届かなかったため、録画ファイルは作成しませんでした。".into());
        }
        Ok(())
    }

    fn lengths(&self, elapsed: Duration) -> Option<MediaLengths> {
        let first = self.first?;
        let last = self.last?;
        Some(MediaLengths {
            sampled_frames: self.sampled_frames,
            filled_slots: self.filled_slots,
            first_offset: INTERVAL * first,
            encoded: INTERVAL * (last - first + 1),
            // A fixed-rate final frame covers its whole 200 ms slot.
            unrecorded_tail: elapsed.saturating_sub(INTERVAL * (last + 1)),
        })
    }
}

struct MediaLengths {
    sampled_frames: u32,
    filled_slots: u32,
    first_offset: Duration,
    encoded: Duration,
    unrecorded_tail: Duration,
}

#[derive(Debug)]
struct WriterError {
    reason: StopReason,
    text: String,
}

impl From<&str> for WriterError {
    fn from(text: &str) -> Self {
        Self {
            reason: StopReason::WriterFailure,
            text: text.to_owned(),
        }
    }
}

impl MediaLengths {
    fn frame_label(&self) -> String {
        format!("取得フレーム {} · 欠番を補間 {}（直前の映像）", self.sampled_frames, self.filled_slots)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SaveTiming {
    avi_finish: Duration,
    disk_sync: Duration,
    final_space_check: Duration,
    publish: Duration,
}

impl SaveTiming {
    fn label(self) -> String {
        let ms = |value: Duration| value.as_secs_f64() * 1000.0;
        format!(
            "保存: AVI確定 {:.1} ms · ディスク同期 {:.1} ms · 最終空き確認 {:.1} ms · 完成名反映 {:.1} ms",
            ms(self.avi_finish),
            ms(self.disk_sync),
            ms(self.final_space_check),
            ms(self.publish),
        )
    }
}

struct SavedRecording {
    name: String,
    slots: MediaSlots,
    timing: SaveTiming,
}

type WriterResult = Result<SavedRecording, WriterError>;

#[derive(Default)]
struct CaptureLatency(VecDeque<Duration>);

impl CaptureLatency {
    fn add(&mut self, request: Instant, received: Instant) {
        let Some(elapsed) = received.checked_duration_since(request) else {
            return;
        };
        if self.0.len() == LATENCY_CAPACITY {
            self.0.pop_front();
        }
        self.0.push_back(elapsed);
    }

    fn sample(&self) -> Option<(usize, f64, f64, f64)> {
        let mut values: Vec<_> = self.0.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
        values.sort_by(f64::total_cmp);
        let n = values.len();
        (n > 0).then(|| {
            (
                n,
                values[0],
                (values[(n - 1) / 2] + values[n / 2]) / 2.0,
                values[n - 1],
            )
        })
    }

    fn text(&self) -> Option<String> {
        self.sample().map(|(n,min,median,max)| format!(
            "映像取得要求→結果（圧縮前・直近{n}件） 最短 {min:.1} / 中央 {median:.1} / 最長 {max:.1} ms"))
    }
}

struct Session {
    id: u64,
    owner: Option<Entity>,
    last_update: Instant,
    sender: Option<mpsc::SyncSender<Frame>>,
    done: Mutex<mpsc::Receiver<WriterResult>>,
    started: Instant,
    next: Instant,
    pending: Option<(Entity, u32, Instant)>,
    stats: SlotStats,
    queued: Arc<AtomicUsize>,
    capture_latency: CaptureLatency,
    next_slot: u32,
    stop: Option<Stop>,
    available: Arc<AtomicU64>,
}

impl Session {
    fn new(
        sender: mpsc::SyncSender<Frame>,
        done: mpsc::Receiver<WriterResult>,
        now: Instant,
        available: Arc<AtomicU64>,
    ) -> Self {
        static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            owner: None,
            last_update: now,
            sender: Some(sender),
            done: Mutex::new(done),
            started: now,
            next: now,
            pending: None,
            stats: SlotStats::default(),
            queued: Arc::default(),
            capture_latency: CaptureLatency::default(),
            next_slot: 0,
            stop: None,
            available,
        }
    }

    fn request_stop(&mut self, reason: StopReason, now: Instant) {
        if self.stop.is_some() {
            return;
        }
        self.sender.take();
        let elapsed = now.saturating_duration_since(self.started);
        self.stop = Some(Stop { reason, elapsed });
        let bounded_elapsed = elapsed.min(MAX_DURATION);
        let due = bounded_elapsed.as_nanos().div_ceil(INTERVAL.as_nanos()) as u32;
        self.stats.missed += due.saturating_sub(self.next_slot);
        self.next_slot = self.next_slot.max(due);
    }

    fn remaining(&self, now: Instant) -> Duration {
        if self.stop.is_some() {
            return Duration::ZERO;
        }
        let observed = now.max(self.last_update);
        MAX_DURATION.saturating_sub(observed.saturating_duration_since(self.started))
    }

    fn stop_if_interrupted(&mut self, window_open: bool, now: Instant) {
        if !window_open {
            self.request_stop(
                StopReason::WindowClosed,
                now.min(self.last_update + UPDATE_GAP_LIMIT),
            );
        } else if Space::decode(self.available.load(Ordering::Acquire)).admission()
            == Admission::Stop
        {
            self.request_stop(StopReason::DiskFloor, now);
        } else if now.saturating_duration_since(self.last_update) >= UPDATE_GAP_LIMIT {
            // Account only through the last render-loop tick, not the unobserved gap.
            self.request_stop(StopReason::InterruptedCadence, self.last_update);
        } else if self.remaining(now).is_zero() && self.stop.is_none() {
            self.request_stop(StopReason::TimeLimit, self.started + MAX_DURATION);
        }
    }

    fn advance_environment(&mut self, window_open: bool, now: Instant) {
        self.stop_if_interrupted(window_open, now);
        if self.stop.is_none() {
            self.last_update = self.last_update.max(now);
        }
    }

    fn accept_capture(
        &mut self,
        owner_id: u64,
        entity: Entity,
        slot: u32,
        window_open: bool,
        now: Instant,
        image: impl FnOnce() -> Image,
    ) -> bool {
        if owner_id != self.id
            || !self.pending.is_some_and(|(pending, expected_slot, _)| {
                pending == entity && expected_slot == slot
            })
        {
            return false;
        }
        self.stop_if_interrupted(window_open, now);
        if self.sender.is_none() {
            return false;
        } // Only update retires and counts the pending request.
        let (_, _, requested) = self.pending.take().unwrap();
        self.capture_latency.add(requested, now);
        self.deliver(
            Frame {
                slot,
                image: image(),
            },
            now,
        );
        true
    }

    fn retire_pending(&mut self) -> Option<Entity> {
        self.pending.take().map(|(entity, _, _)| {
            self.stats.missed += 1;
            entity
        })
    }

    fn note_scheduled(&mut self, slot: u32) {
        self.stats.missed += slot.saturating_sub(self.next_slot);
        self.next_slot = slot + 1;
    }

    fn next_capture_slot(&mut self, now: Instant) -> Option<u32> {
        if self.pending.is_some() || self.sender.is_none() || now < self.next {
            return None;
        }
        let slot =
            (now.saturating_duration_since(self.started).as_millis() / INTERVAL.as_millis()) as u32;
        if slot >= MAX_SLOTS {
            return None;
        }
        self.note_scheduled(slot);
        self.next = self.started + INTERVAL * (slot + 1);
        if self.queued.load(Ordering::Acquire) >= QUEUE_CAPACITY {
            self.stats.pressure_skipped += 1;
            return None;
        }
        Some(slot)
    }

    fn deliver(&mut self, frame: Frame, now: Instant) {
        if let Some(sender) = &self.sender {
            // Increment before sending: the worker may consume immediately.
            self.queued.fetch_add(1, Ordering::Release);
            match sender.try_send(frame) {
                Ok(()) => self.stats.accepted += 1,
                Err(mpsc::TrySendError::Full(_)) => {
                    self.queued.fetch_sub(1, Ordering::AcqRel);
                    self.stats.queue_full += 1;
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    self.queued.fetch_sub(1, Ordering::AcqRel);
                    self.stats.missed += 1;
                    self.request_stop(StopReason::WriterDisconnected, now);
                }
            }
        } else {
            self.stats.missed += 1;
        }
    }

    fn take_result(&mut self) -> Option<WriterResult> {
        match self.done.get_mut() {
            Ok(done) => match done.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(WriterError {
                    reason: StopReason::WriterDisconnected,
                    text: "録画結果の通信が終了しました。".into(),
                })),
            },
            Err(_) => Some(Err("録画結果を取得できません。".into())),
        }
    }
}

#[derive(Resource, Default)]
pub(super) struct AvatarRecording {
    session: Option<Session>,
    status: String,
    last_save_timing: Option<SaveTiming>,
    last: Option<(Stop, SlotStats, Option<MediaLengths>, CaptureLatency)>,
    partials: Option<partial_diagnostics::Inventory>,
    partial_scan: Option<Mutex<mpsc::Receiver<Result<partial_diagnostics::Inventory, ()>>>>,
    partial_error: bool,
    options: Options,
    #[cfg(target_os = "macos")]
    partial_selected: Option<String>,
    #[cfg(target_os = "macos")]
    partial_move: Option<Mutex<mpsc::Receiver<Result<(), ()>>>>,
    #[cfg(target_os = "macos")]
    partial_move_status: &'static str,
}

impl AvatarRecording {
    pub(super) fn stage_output_active(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.sender.is_some())
    }

    pub(super) fn status_ja_en(&self) -> (&'static str, &'static str) {
        match &self.session {
            Some(session) if session.sender.is_some() => ("録画中（無音）", "Recording (silent)"),
            Some(_) => ("録画を保存中", "Finalizing recording"),
            None => ("録画していない", "Not recording"),
        }
    }

    fn try_start_with(&mut self, launch: impl FnOnce() -> Result<Session, String>) -> bool {
        if self.session.is_some() || self.partial_move_pending() {
            return false;
        }
        #[cfg(target_os = "macos")]
        {
            self.partial_selected = None;
        }
        self.status = match launch() {
            Ok(session) => {
                self.session = Some(session);
                "録画を開始しました。".to_owned()
            }
            Err(error) => error,
        };
        true
    }

    fn record_terminal(&mut self, mut session: Session, result: WriterResult, now: Instant) {
        let reason = result
            .as_ref()
            .err()
            .map_or(StopReason::WriterFailure, |e| e.reason);
        session.request_stop(reason, now);
        session.retire_pending();
        let mut stop = session.stop.expect("terminal has a stop reason");
        // Saving can fail after a manual stop. Preserve elapsed time, but show
        // the rejected frame contract as the terminal reason.
        if matches!(reason, StopReason::FrameDimensions | StopReason::SlotLimit) {
            stop.reason = reason;
        }
        let mut lengths = None;
        self.last_save_timing = None;
        self.status = match result {
            Ok(saved) => {
                lengths = saved.slots.lengths(stop.elapsed);
                self.last_save_timing = Some(saved.timing);
                let stale = saved.slots.stale_frames;
                if stale == 0 {
                    format!("録画を保存しました: recordings/{}", saved.name)
                } else {
                    format!("録画を保存しました: recordings/{} · 重複・順序外を除外 {stale}件", saved.name)
                }
            }
            Err(error) => error.text,
        };
        self.last = Some((stop, session.stats, lengths, session.capture_latency));
    }

    fn partial_move_pending(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.partial_move.is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    #[cfg(target_os = "macos")]
    fn poll_partial_move(&mut self) {
        if let Some(task) = self.partial_move.as_mut() {
            let result = task
                .get_mut()
                .map_or(Err(mpsc::TryRecvError::Disconnected), |rx| rx.try_recv());
            match result {
                Err(mpsc::TryRecvError::Empty) => return,
                Ok(Ok(())) => {
                    self.partial_move_status =
                        "選んだ部分ファイルを partial-quarantine へ退避しました。"
                }
                _ => {
                    self.partial_move_status =
                        "退避できません。使用中・所有不明・名前衝突などを確認してください。"
                }
            }
            self.partial_move = None;
            self.partials = None; // Refresh before any subsequent selection.
        }
    }

    #[cfg(target_os = "macos")]
    fn request_partial_move(&mut self, name: String) {
        if self.session.is_some() || self.partial_move.is_some() {
            return;
        }
        self.partial_move_status = "部分ファイルを確認中…";
        if let Some(dir) = recording_directory() {
            let (tx, rx) = mpsc::sync_channel(1);
            if thread::Builder::new()
                .name("vomora-recording-quarantine".into())
                .spawn(move || {
                    let _ = tx
                        .send(partial_diagnostics::quarantine(&dir, &name, false).map_err(|_| ()));
                })
                .is_ok()
            {
                self.partial_move = Some(Mutex::new(rx));
                return;
            }
        }
        self.partial_move_status = "部分ファイルを退避できませんでした。";
    }

    fn partial_controls(&mut self, ui: &mut bevy_egui::egui::Ui) {
        #[cfg(target_os = "macos")]
        self.poll_partial_move();
        if let Some(scan) = self.partial_scan.as_mut() {
            let result = scan
                .get_mut()
                .map_or(Err(mpsc::TryRecvError::Disconnected), |rx| rx.try_recv());
            match result {
                Ok(Ok(inventory)) => {
                    self.partials = Some(inventory);
                    self.partial_scan = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                _ => {
                    self.partial_error = true;
                    self.partial_scan = None;
                }
            }
        }
        if ui
            .add_enabled(
                self.partial_scan.is_none()
                    && self.session.is_none()
                    && !self.partial_move_pending(),
                bevy_egui::egui::Button::new("録画の部分ファイルを一覧（読み取り専用）"),
            )
            .clicked()
        {
            self.partial_error = false;
            self.partials = None;
            #[cfg(target_os = "macos")]
            {
                self.partial_selected = None;
                self.partial_move_status = "";
            }
            if let Some(dir) = recording_directory() {
                let (tx, rx) = mpsc::sync_channel(1);
                match thread::Builder::new()
                    .name("vomora-recording-partial-inventory".into())
                    .spawn(move || {
                        let _ = tx.send(partial_diagnostics::inspect(&dir).map_err(|_| ()));
                    }) {
                    Ok(_) => self.partial_scan = Some(Mutex::new(rx)),
                    Err(_) => self.partial_error = true,
                }
            } else {
                self.partial_error = true;
            }
        }
        if self.partial_error {
            ui.small("部分ファイルの一覧を取得できません。");
        }
        if let Some(inventory) = &self.partials {
            ui.small(format!(
                "診断時点の部分ファイル {} 件{}",
                inventory.names.len(),
                if inventory.capped {
                    "（上限まで）"
                } else {
                    ""
                }
            ));
            for name in &inventory.names {
                #[cfg(target_os = "macos")]
                ui.horizontal_wrapped(|ui| {
                    ui.small(name);
                    if ui
                        .add_enabled(
                            self.session.is_none() && self.partial_move.is_none(),
                            bevy_egui::egui::Button::new("個別退避"),
                        )
                        .clicked()
                    {
                        self.partial_selected = Some(name.clone());
                    }
                });
                #[cfg(not(target_os = "macos"))]
                ui.small(name);
            }
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(name) = self.partial_selected.clone() {
                ui.group(|ui| {
                    ui.label(format!("この1件だけを退避しますか？ {name}"));
                    ui.small("所有を確認できる未使用の部分ファイルだけが対象です。既存ファイルは上書きしません。");
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("取り消し").clicked() { self.partial_selected = None; }
                        if ui.add_enabled(self.session.is_none() && self.partial_move.is_none(),
                            bevy_egui::egui::Button::new("確認して退避")).clicked()
                        {
                            self.partial_selected = None;
                            self.request_partial_move(name);
                        }
                    });
                });
            }
            if !self.partial_move_status.is_empty() {
                ui.small(self.partial_move_status);
            }
        }
    }

    pub(super) fn show_controls(
        &mut self,
        ui: &mut bevy_egui::egui::Ui,
        rust_page: bool,
        cpu_percent: Option<f32>,
        debugger_window: Option<Entity>,
    ) {
        if !rust_page && self.session.is_none() && self.status.is_empty() {
            return;
        }
        match self.session.as_mut() {
            Some(session) if session.sender.is_some() => {
                if ui.button("純Rust録画を停止").clicked() {
                    session.request_stop(StopReason::Manual, Instant::now());
                    self.status = "録画を保存中…".to_owned();
                } else {
                    ui.label(format!("録画中（無音） · {}", session.stats.label(),));
                    ui.small(format!(
                        "録画の残り {:.1} 秒",
                        session.remaining(Instant::now()).as_secs_f64()
                    ));
                    if let Some(text) = session.capture_latency.text() {
                        ui.small(text);
                    }
                    let available = Space::decode(session.available.load(Ordering::Acquire));
                    let space = available.label();
                    if available.admission() == Admission::Warn {
                        ui.small("録画先の空きが少なくなっています（16 MiB未満で停止）。");
                    }
                    let cpu = cpu_percent
                        .filter(|cpu| cpu.is_finite())
                        .map_or_else(|| "未確認".to_owned(), |cpu| format!("{cpu:.1}%"));
                    ui.small(format!(
                        "録画先空き {space} · アプリCPU {cpu}（1論理CPU=100%）"
                    ));
                }
            }
            Some(session) => {
                ui.label("録画を保存中…");
                if let Some(stop) = session.stop {
                    ui.small(format!("停止理由: {}", stop.reason.label()));
                }
            }
            None if rust_page => {
                ui.horizontal_wrapped(|ui| {
                    ui.label("JPEG画質");
                    for choice in Quality::ALL {
                        ui.selectable_value(&mut self.options.quality, choice, choice.label());
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("透過部分の背景");
                    for choice in Matte::ALL {
                        ui.selectable_value(&mut self.options.matte, choice, choice.label());
                    }
                });
                if ui
                    .add_enabled(
                        debugger_window.is_some() && !self.partial_move_pending(),
                        bevy_egui::egui::Button::new("純Rust録画を開始（無音AVI）"),
                    )
                    .clicked()
                    && let Some(owner) = debugger_window
                {
                    let options = self.options;
                    self.try_start_with(|| {
                        let mut session = start(options)?;
                        session.owner = Some(owner);
                        Ok(session)
                    });
                }
                ui.small("アバターだけを録画します。720p・最大30秒。閉じると録画だけ停止します。");
            }
            None => {}
        }
        if !self.status.is_empty() {
            ui.label(&self.status);
        }
        if rust_page {
            self.partial_controls(ui);
        }
        if let Some(timing) = self.last_save_timing {
            ui.small(timing.label());
        }
        if let Some((stop, stats, lengths, capture_latency)) = &self.last {
            if let Some(text) = capture_latency.text() {
                ui.small(text);
            }
            ui.small(format!(
                "前回の停止理由: {} · {}",
                stop.reason.label(),
                stats.label()
            ));
            if let Some(lengths) = lengths {
                ui.small(lengths.frame_label());
                ui.small(format!(
                    "開始から初回映像 {:.1}秒 · 保存した映像 {:.1}秒 · 録画操作の経過 {:.1}秒 · 末尾未収録 {:.1}秒",
                    lengths.first_offset.as_secs_f64(), lengths.encoded.as_secs_f64(),
                    stop.elapsed.as_secs_f64(), lengths.unrecorded_tail.as_secs_f64(),
                ));
            }
        }
    }
}

fn recording_directory() -> Option<PathBuf> {
    config_path().and_then(|path| path.parent().map(|parent| parent.join("recordings")))
}

fn start(options: Options) -> Result<Session, String> {
    let dir = recording_directory().ok_or("録画の保存先がありません。")?;
    let (sender, frames) = mpsc::sync_channel(QUEUE_CAPACITY);
    let (result, done) = mpsc::sync_channel(1);
    let available = Arc::new(AtomicU64::new(capacity::WAITING));
    let session = Session::new(sender, done, Instant::now(), available);
    let worker_available = Arc::clone(&session.available);
    let queued = Arc::clone(&session.queued);
    thread::Builder::new()
        .name("aivtuber-rust-avatar-recording".to_owned())
        .spawn(move || {
            let _ = result.send(write_recording(
                &dir,
                frames,
                &worker_available,
                &queued,
                options,
            ));
        })
        .map_err(|_| "録画処理を開始できません。".to_owned())?;
    Ok(session)
}

fn apply_space_sample(sample: Space, indicator: &AtomicU64) -> Result<(), WriterError> {
    indicator.store(sample.encode(), Ordering::Release);
    if sample.admission() == Admission::Stop {
        return Err(WriterError {
            reason: StopReason::DiskFloor,
            text: "録画先の空き容量が16 MiB未満です。完成ファイルは作成しません。".to_owned(),
        });
    }
    Ok(())
}

fn check_space(dir: &Path, indicator: &AtomicU64) -> Result<(), WriterError> {
    apply_space_sample(Space::from_query(available_space(dir)), indicator)
}

#[cfg(unix)]
fn available_space(path: &Path) -> Option<u64> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut info = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the NUL-terminated path and the writable result pointer live
    // throughout the call. Only consume the structure on successful return.
    let info = unsafe {
        if libc::statvfs(path.as_ptr(), info.as_mut_ptr()) != 0 {
            return None;
        }
        info.assume_init()
    };
    Some((info.f_bavail as u64).saturating_mul(info.f_frsize as u64))
}

#[cfg(not(unix))]
fn available_space(_path: &Path) -> Option<u64> {
    None
}

fn check_frame_dimensions((width, height): (u32, u32)) -> Result<(), WriterError> {
    if (width, height) != (u32::from(WIDTH), u32::from(HEIGHT)) {
        return Err(WriterError {
            reason: StopReason::FrameDimensions,
            text: format!(
                "録画の映像サイズが規格外です（受信 {width}×{height}、必要 {WIDTH}×{HEIGHT}）。完成ファイルは作成しません。"
            ),
        });
    }
    Ok(())
}

fn write_recording(
    dir: &Path,
    frames: mpsc::Receiver<Frame>,
    available: &AtomicU64,
    queued: &AtomicUsize,
    options: Options,
) -> WriterResult {
    fs::create_dir_all(dir).map_err(|_| "録画フォルダーを作成できません。")?;
    if !fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.file_type().is_dir()) {
        return Err("録画保存先は通常のフォルダーではありません。".into());
    }
    check_space(dir, available)?;
    let mut checked_at = Instant::now();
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
    let partial = PartialFile {
        #[cfg(target_os = "macos")]
        owner: partial_diagnostics::protect_active(&file, &partial).ok(),
        path: partial,
    };

    let mut avi = MjpegAvi::start(BufWriter::new(file), WIDTH, HEIGHT, FPS)
        .map_err(|_| "AVIの書き込みを開始できません。")?;
    let mut previous = Vec::new();
    let mut jpeg = Vec::new();
    let mut rgb = Vec::with_capacity(WIDTH as usize * HEIGHT as usize * 3);
    let mut slots = MediaSlots::default();
    for frame in frames {
        queued.fetch_sub(1, Ordering::AcqRel);
        if checked_at.elapsed() >= SPACE_READ_INTERVAL {
            check_space(dir, available)?;
            checked_at = Instant::now();
        }
        let Some(fill) = slots.register(frame.slot)? else {
            continue;
        };
        let size = frame.image.size();
        check_frame_dimensions((size.x, size.y))?;
        let rgba = frame
            .image
            .try_into_dynamic()
            .map_err(|_| "アバター映像の画素形式を読み取れません。")?
            .into_rgba8();
        check_frame_dimensions(rgba.dimensions())?;
        rgb.clear();
        for pixel in rgba.as_raw().chunks_exact(4) {
            rgb.extend(
                options
                    .matte
                    .composite([pixel[0], pixel[1], pixel[2], pixel[3]]),
            );
        }
        encoding::jpeg(
            &mut jpeg,
            &rgb,
            u32::from(WIDTH),
            u32::from(HEIGHT),
            options.quality,
        )
        .map_err(|_| "純RustのJPEG圧縮に失敗しました。")?;
        // Preserve elapsed time between sampled frames. Reuse the preceding
        // compressed frame for missed slots, without scheduling extra GPU work.
        for _ in 0..fill {
            avi.write_jpeg(&previous)
                .map_err(frame_write_error)?;
        }
        avi.write_jpeg(&jpeg)
            .map_err(frame_write_error)?;
        std::mem::swap(&mut jpeg, &mut previous);
    }
    slots.require_frames()?;
    check_space(dir, available)?;
    let clock = Instant::now();
    let timing = finalize_steps(
        || clock.elapsed(),
        || avi.finish().map_err(|_| "AVIを保存できません。".into()),
        |out| out.get_ref().sync_all().map_err(|_| "録画をディスクに確定できません。".into()),
        || check_space(dir, available),
        || publish_final_with(&partial.path, &final_path, |a, b| fs::hard_link(a, b)),
    )?;
    Ok(SavedRecording { name, slots, timing })
}

fn finalize_steps<T>(
    now: impl Fn() -> Duration,
    finish: impl FnOnce() -> Result<T, WriterError>,
    sync: impl FnOnce(&T) -> Result<(), WriterError>,
    final_space_check: impl FnOnce() -> Result<(), WriterError>,
    publish: impl FnOnce() -> Result<(), WriterError>,
) -> Result<SaveTiming, WriterError> {
    let begin = now();
    let out = finish()?;
    let avi_finish = now().saturating_sub(begin);
    let begin = now();
    sync(&out)?;
    let disk_sync = now().saturating_sub(begin);
    let begin = now();
    final_space_check()?;
    let final_space_check = now().saturating_sub(begin);
    let begin = now();
    publish()?;
    let publish = now().saturating_sub(begin);
    Ok(SaveTiming { avi_finish, disk_sync, final_space_check, publish })
}

fn frame_write_error(error: FrameWriteError) -> WriterError {
    match error {
        FrameWriteError::InvalidJpeg => "生成したJPEGのヘッダーを確認できません。".into(),
        FrameWriteError::WrongDimensions { actual, expected } => WriterError {
            reason: StopReason::FrameDimensions,
            text: format!(
                "AVIの映像サイズが規格外です（受信 {}×{}、必要 {}×{}）。完成ファイルは作成しません。",
                actual.0, actual.1, expected.0, expected.1
            ),
        },
        FrameWriteError::Limit => "AVIの容量またはフレーム上限に到達しました。完成ファイルは作成しません。".into(),
        FrameWriteError::Io(cause) => WriterError {
            reason: StopReason::WriterFailure,
            text: format!("録画の書き込みに失敗しました（{}）。完成ファイルは作成しません。", cause.kind()),
        },
        FrameWriteError::Closed => "録画の書き込みは停止済みです。".into(),
    }
}

fn publish_final_with(
    partial: &Path,
    destination: &Path,
    link: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), WriterError> {
    use std::io::ErrorKind;
    link(partial, destination).map_err(|error| match error.kind() {
        ErrorKind::AlreadyExists => WriterError {
            reason: StopReason::NameCollision,
            text: "同じ名前の完成ファイルがあるため、上書きせずに保存を中止しました。".into(),
        },
        ErrorKind::Unsupported | ErrorKind::CrossesDevices => WriterError {
            reason: StopReason::LinkUnsupported,
            text: "保存先でハードリンクを作れません。完成ファイルは未公開です。対応するローカル保存先を使用してください。".into(),
        },
        _ => "新しい録画ファイル名を確定できません。".into(),
    })
}

struct PartialFile {
    path: PathBuf,
    #[cfg(target_os = "macos")]
    owner: Option<(fs::File, PathBuf)>,
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        if fs::remove_file(&self.path).is_ok() {
            #[cfg(target_os = "macos")]
            if let Some((_, marker)) = &self.owner {
                let _ = fs::remove_file(marker);
            }
        }
    }
}

fn window_open(
    owner: Option<Entity>,
    debugger: &DetachedDebuggerWindowState,
    windows: &Query<(), With<DetachedDebuggerWindow>>,
    mut closes: impl Iterator<Item = Entity>,
) -> bool {
    owner.is_some_and(|window| {
        debugger.window == Some(window)
            && !debugger.close_requested
            && windows.contains(window)
            && !closes.any(|closing| closing == window)
    })
}

fn uses_output_camera(preview_visible: bool, recording_active: bool) -> bool {
    preview_visible || recording_active
}

fn program_screenshot(preview: &AvatarOutputPreviewState) -> Screenshot {
    Screenshot::image(preview.texture.clone())
}

pub(super) fn update(
    mut commands: Commands,
    mut recording: ResMut<AvatarRecording>,
    preview: Res<AvatarOutputPreviewState>,
    debugger: Res<DetachedDebuggerWindowState>,
    windows: Query<(), With<DetachedDebuggerWindow>>,
    mut close_requests: MessageReader<WindowCloseRequested>,
    mut camera: Single<&mut Camera, With<AvatarOutputCamera>>,
) {
    let closed: Vec<_> = close_requests.read().map(|event| event.window).collect();
    let preview_visible = preview.rendering
        && window_open(debugger.window, &debugger, &windows, closed.iter().copied());
    let Some(session) = recording.session.as_mut() else {
        camera.is_active = uses_output_camera(preview_visible, false);
        return;
    };
    let now = Instant::now();
    let open = window_open(session.owner, &debugger, &windows, closed.into_iter());
    session.advance_environment(open, now);
    if let Some(result) = session.take_result() {
        let mut session = recording.session.take().unwrap();
        if let Some(entity) = session.retire_pending() {
            commands.entity(entity).try_despawn();
        }
        recording.record_terminal(session, result, now);
        camera.is_active = uses_output_camera(preview_visible, false);
        return;
    }
    if let Some((_, _, since)) = session.pending {
        if now.saturating_duration_since(since) >= CAPTURE_TIMEOUT {
            session.request_stop(StopReason::CaptureTimeout, now);
        }
    }
    if session.sender.is_none() {
        if let Some(entity) = session.retire_pending() {
            commands.entity(entity).try_despawn();
        }
        camera.is_active = uses_output_camera(preview_visible, false);
        return;
    }
    if let Some(slot) = session.next_capture_slot(now) {
        let owner_id = session.id;
        let entity = commands
            .spawn(program_screenshot(&preview))
            .observe(
                move |event: On<ScreenshotCaptured>,
                      mut recording: ResMut<AvatarRecording>,
                      debugger: Res<DetachedDebuggerWindowState>,
                      windows: Query<(), With<DetachedDebuggerWindow>>,
                      mut closes: MessageReader<WindowCloseRequested>| {
                    let Some(session) = recording.session.as_mut() else {
                        return;
                    };
                    let open = window_open(
                        session.owner,
                        &debugger,
                        &windows,
                        closes.read().map(|event| event.window),
                    );
                    session.accept_capture(
                        owner_id,
                        event.entity,
                        slot,
                        open,
                        Instant::now(),
                        || event.image.clone(),
                    );
                },
            )
            .id();
        session.pending = Some((entity, slot, now));
    }
    camera.is_active = uses_output_camera(preview_visible, true);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(
        now: Instant,
        queue: usize,
    ) -> (
        Session,
        mpsc::Receiver<Frame>,
        mpsc::SyncSender<WriterResult>,
    ) {
        let (sender, frames) = mpsc::sync_channel(queue);
        let (result, done) = mpsc::sync_channel(1);
        (
            Session::new(
                sender,
                done,
                now,
                Arc::new(AtomicU64::new(capacity::WAITING)),
            ),
            frames,
            result,
        )
    }

    fn saved() -> SavedRecording {
        let mut slots = MediaSlots::default();
        slots.register(0).unwrap();
        SavedRecording {
            name: "same-candidate.avi".into(),
            slots,
            timing: SaveTiming::default(),
        }
    }

    #[test]
    fn v0555_stop_reason_survives_terminal_result_even_with_same_file_name() {
        let now = Instant::now();
        let mut labels = std::collections::BTreeSet::new();
        let mut recorder = AvatarRecording::default();
        for reason in [
            StopReason::Manual,
            StopReason::WindowClosed,
            StopReason::TimeLimit,
            StopReason::CaptureTimeout,
        ] {
            let (mut session, _, _) = fixture(now, 1);
            session.request_stop(reason, now + Duration::from_millis(400));
            session.request_stop(StopReason::WriterDisconnected, now + Duration::from_secs(1));
            recorder.record_terminal(session, Ok(saved()), now + Duration::from_secs(1));
            assert!(recorder.status.ends_with("same-candidate.avi"));
            assert!(labels.insert(recorder.last.as_ref().unwrap().0.reason.label()));
        }
        for reason in [
            StopReason::DiskFloor,
            StopReason::WriterFailure,
            StopReason::WriterDisconnected,
        ] {
            let (session, _, _) = fixture(now, 1);
            recorder.record_terminal(
                session,
                Err(WriterError {
                    reason,
                    text: "fixture error".into(),
                }),
                now,
            );
            assert_eq!(recorder.status, "fixture error");
            assert!(labels.insert(recorder.last.as_ref().unwrap().0.reason.label()));
        }
        assert_eq!(labels.len(), 7);
    }

    #[test]
    fn v0556_two_missed_and_one_queue_full_are_disjoint_in_four_settled_slots() {
        let now = Instant::now();
        let (mut session, _frames, _result) = fixture(now, 1);
        assert!(session.stats.label().contains("未計測"));
        session.note_scheduled(2);
        session.deliver(
            Frame {
                slot: 2,
                image: Image::default(),
            },
            now,
        );
        session.note_scheduled(3);
        session.deliver(
            Frame {
                slot: 3,
                image: Image::default(),
            },
            now,
        );
        session.request_stop(StopReason::Manual, now + INTERVAL * 4);
        assert_eq!(
            session.stats,
            SlotStats {
                missed: 2,
                queue_full: 1,
                pressure_skipped: 0,
                accepted: 1
            }
        );
        assert_eq!((session.stats.lost(), session.stats.total()), (3, 4));
        assert!(session.stats.label().contains("75.0%"));
    }

    #[test]
    fn v0557_three_leading_missing_slots_do_not_inflate_media_duration() {
        let mut timeline = MediaSlots::default();
        assert_eq!(timeline.register(3).unwrap(), Some(0));
        assert_eq!(timeline.register(5).unwrap(), Some(1));
        let lengths = timeline.lengths(Duration::from_millis(1300)).unwrap();
        assert_eq!(lengths.first_offset, Duration::from_millis(600));
        assert_eq!(lengths.encoded, Duration::from_millis(600));
        assert_eq!(lengths.unrecorded_tail, Duration::from_millis(100));
    }

    #[test]
    fn v0558_terminal_tail_is_not_padded_and_slots_are_bounded() {
        let mut slots = MediaSlots::default();
        assert_eq!(slots.register(3).unwrap(), Some(0));
        assert_eq!(slots.register(4).unwrap(), Some(0));
        assert_eq!(slots.register(4).unwrap(), None);
        assert_eq!(slots.register(MAX_SLOTS).unwrap_err().reason, StopReason::SlotLimit);
        let lengths = slots.lengths(Duration::from_millis(1790)).unwrap();
        assert_eq!(lengths.encoded, Duration::from_millis(400));
        assert_eq!(lengths.unrecorded_tail, Duration::from_millis(790));
        assert_eq!(
            slots
                .lengths(Duration::from_millis(950))
                .unwrap()
                .unrecorded_tail,
            Duration::ZERO
        );
        assert!(
            MediaSlots::default()
                .lengths(Duration::from_secs(1))
                .is_none()
        );
    }

    #[test]
    fn v0559_no_new_session_until_the_final_writer_receipt_even_with_repeated_start() {
        let now = Instant::now();
        let (session, _, done) = fixture(now, 1);
        let mut recorder = AvatarRecording::default();
        assert!(recorder.try_start_with(|| Ok(session)));
        recorder
            .session
            .as_mut()
            .unwrap()
            .request_stop(StopReason::Manual, now);
        assert!(!recorder.stage_output_active());
        for step in 0..100 {
            assert!(!recorder.try_start_with(|| panic!("finalization did not gate launch")));
            assert!(recorder.session.as_mut().unwrap().take_result().is_none());
            recorder
                .session
                .as_mut()
                .unwrap()
                .request_stop(StopReason::WindowClosed, now + Duration::from_millis(step));
        }
        assert_eq!(
            recorder.session.as_ref().unwrap().stop.unwrap().reason,
            StopReason::Manual
        );
        done.send(Ok(saved())).unwrap();
        let result = recorder.session.as_mut().unwrap().take_result().unwrap();
        let session = recorder.session.take().unwrap();
        recorder.record_terminal(session, result, now + Duration::from_secs(1));
        assert!(recorder.try_start_with(|| Ok(fixture(now, 1).0)));
    }
    #[test]
    fn v0560_window_close_fences_pending_capture_and_requires_valid_media_to_save() {
        for has_valid in [false, true] {
            let now = Instant::now();
            let (mut session, frames, done) = fixture(now, 1);
            let mut app = App::new();
            let owner = app.world_mut().spawn(DetachedDebuggerWindow).id();
            let output = app
                .world_mut()
                .spawn((
                    AvatarOutputCamera,
                    Camera {
                        is_active: true,
                        ..default()
                    },
                ))
                .id();
            let pending = app.world_mut().spawn_empty().id();
            session.owner = Some(owner);
            session.note_scheduled(0);
            session.pending = Some((pending, 0, now));
            if has_valid {
                assert!(session.accept_capture(session.id, pending, 0, true, now, Image::default));
                assert!(frames.try_recv().is_ok());
                let next = app.world_mut().spawn_empty().id();
                session.note_scheduled(1);
                session.pending = Some((next, 1, now));
            }
            app.add_message::<WindowCloseRequested>()
                .insert_resource(AvatarRecording {
                    session: Some(session),
                    ..default()
                })
                .insert_resource(DetachedDebuggerWindowState {
                    window: Some(owner),
                    ..default()
                })
                .insert_resource(AvatarOutputPreviewState {
                    texture: Handle::default(),
                    texture_id: bevy_egui::egui::TextureId::User(0),
                    rendering: true,
                })
                .add_systems(Update, update);
            app.world_mut()
                .write_message(WindowCloseRequested { window: owner });
            app.update();
            let mut recording = app.world_mut().resource_mut::<AvatarRecording>();
            let session = recording.session.as_mut().unwrap();
            assert_eq!(session.stop.unwrap().reason, StopReason::WindowClosed);
            assert!(session.pending.is_none());
            assert!(
                !session.accept_capture(session.id, pending, 0, false, now, || panic!(
                    "closed clone"
                ))
            );
            assert!(frames.try_recv().is_err());
            let fake_slots = if has_valid {
                saved().slots
            } else {
                MediaSlots::default()
            };
            let result = fake_slots.require_frames().map(|_| SavedRecording {
                name: "fixture.avi".into(),
                slots: fake_slots,
                timing: SaveTiming::default(),
            });
            done.send(result).unwrap();
            drop(recording);
            assert!(!app.world().get::<Camera>(output).unwrap().is_active);
            app.update();
            let recording = app.world().resource::<AvatarRecording>();
            assert_eq!(
                recording.last.as_ref().unwrap().0.reason,
                StopReason::WindowClosed
            );
            assert_eq!(recording.last.as_ref().unwrap().2.is_some(), has_valid);
        }
    }

    #[test]
    fn v0561_sleep_gap_stops_at_last_known_update_without_fabricated_frames() {
        let start = Instant::now();
        let (mut session, frames, _done) = fixture(start, 1);
        session.note_scheduled(0);
        session.deliver(
            Frame {
                slot: 0,
                image: Image::default(),
            },
            start,
        );
        session.advance_environment(true, start + INTERVAL);
        session.advance_environment(true, start + Duration::from_secs(600));
        assert_eq!(session.stop.unwrap().reason, StopReason::InterruptedCadence);
        assert_eq!(session.stop.unwrap().elapsed, INTERVAL);
        assert_eq!(session.next_slot, 1);
        assert_eq!(frames.try_recv().unwrap().slot, 0);
        assert!(frames.try_recv().is_err());
        assert_eq!(
            saved()
                .slots
                .lengths(session.stop.unwrap().elapsed)
                .unwrap()
                .encoded,
            INTERVAL
        );
    }

    #[test]
    fn v0562_recorder_camera_off_when_preview_closed_and_recorder_drains_or_fails() {
        let now = Instant::now();
        let (session, _frames, _done) = fixture(now, 1);
        let mut app = App::new();
        // No debugger window and no physical camera or rendering plugins.
        app.insert_resource(AvatarRecording {
            session: Some(session),
            ..default()
        })
        .init_resource::<DetachedDebuggerWindowState>()
        .insert_resource(AvatarOutputPreviewState {
            texture: Handle::default(),
            texture_id: bevy_egui::egui::TextureId::User(0),
            rendering: false,
        })
        .add_message::<WindowCloseRequested>()
        .add_systems(Update, update);
        let entity = app
            .world_mut()
            .spawn((
                AvatarOutputCamera,
                Camera {
                    is_active: true,
                    ..default()
                },
            ))
            .id();
        app.update();
        assert!(!app.world().get::<Camera>(entity).unwrap().is_active);
        let mut rec = app.world_mut().resource_mut::<AvatarRecording>();
        let mut session = rec.session.take().unwrap();
        session.stop = None;
        rec.record_terminal(session, Err("injected writer failure".into()), now);
        drop(rec);
        app.update();
        assert!(!app.world().get::<Camera>(entity).unwrap().is_active);
        assert!(uses_output_camera(true, false));
        assert!(uses_output_camera(false, true));
        assert!(!uses_output_camera(false, false));
    }

    #[test]
    fn v0563_remaining_uses_monotonic_progress_with_a_saturating_limit() {
        let now = Instant::now();
        let (mut session, _frames, _done) = fixture(now, 1);
        assert_eq!(session.remaining(now), MAX_DURATION);
        for (step, _synthetic_wall_seconds) in [(1, 100), (2, 5), (3, 24_000)] {
            let elapsed = Duration::from_secs(step);
            session.advance_environment(true, now + elapsed);
            assert_eq!(session.remaining(now + elapsed), MAX_DURATION - elapsed);
        }
        assert_eq!(
            session.remaining(now),
            MAX_DURATION - Duration::from_secs(3)
        );
        assert_eq!(session.remaining(now + MAX_DURATION), Duration::ZERO);
        for second in 4..=30 {
            session.advance_environment(true, now + Duration::from_secs(second));
        }
        assert_eq!(session.stop.unwrap().reason, StopReason::TimeLimit);
        assert_eq!(session.remaining(now), Duration::ZERO);
    }

    #[test]
    fn v0564_late_capture_of_old_session_never_consumes_new_pending_ticket() {
        let now = Instant::now();
        let (mut old, _old_frames, _old_done) = fixture(now, 1);
        let (mut new, frames, _done) = fixture(now, 1);
        let entity = World::new().spawn_empty().id();
        let slot = 0;
        old.pending = Some((entity, slot, now));
        new.pending = Some((entity, slot, now)); // Adversarial: even identical entity and slot.
        old.request_stop(StopReason::Manual, now);
        assert!(
            !new.accept_capture(old.id, entity, slot, true, now, || panic!(
                "must not clone stale capture"
            ))
        );
        assert!(new.pending.is_some());
        assert!(frames.try_recv().is_err());
        assert!(new.accept_capture(new.id, entity, slot, true, now, Image::default));
        assert_eq!(frames.try_recv().unwrap().slot, slot);
        assert!(new.pending.is_none());
    }
    #[test]
    fn v0565_full_queue_suppresses_scheduling_then_resumes_at_five_fps() {
        let now = Instant::now();
        let (mut session, frames, _done) = fixture(now, QUEUE_CAPACITY);
        let frame = |slot| Frame {
            slot,
            image: Image::default(),
        };
        assert_eq!(session.next_capture_slot(now), Some(0));
        session.deliver(frame(0), now);
        assert_eq!(session.next_capture_slot(now + INTERVAL), Some(1));
        session.deliver(frame(1), now + INTERVAL);
        for step in 2..=6 {
            assert_eq!(session.next_capture_slot(now + INTERVAL * step), None);
        }
        assert_eq!(session.stats.pressure_skipped, 5);
        assert_eq!(session.stats.queue_full, 0);
        assert_eq!(session.stats.missed, 0);
        assert_eq!(frames.try_recv().unwrap().slot, 0);
        assert_eq!(frames.try_recv().unwrap().slot, 1);
        session.queued.fetch_sub(2, Ordering::AcqRel);
        assert_eq!(session.next_capture_slot(now + INTERVAL * 7), Some(7));
        assert_eq!(
            session.next_capture_slot(now + INTERVAL * 7 + Duration::from_millis(199)),
            None
        );
        assert_eq!(session.next_capture_slot(now + INTERVAL * 8), Some(8));
    }

    #[test]
    fn v0566_capture_latency_uses_callback_time_never_encoder_finish() {
        let now = Instant::now();
        let (mut session, _frames, _done) = fixture(now, 4);
        let entity = World::new().spawn_empty().id();
        for (slot, elapsed) in [(0, 7), (1, 27), (2, 14)] {
            let start = now + INTERVAL * slot;
            session.advance_environment(true, start);
            session.pending = Some((entity, slot, start));
            assert!(session.accept_capture(
                session.id,
                entity,
                slot,
                true,
                start + Duration::from_millis(elapsed),
                Image::default
            ));
        }
        let Some((n, min, median, max)) = session.capture_latency.sample() else {
            panic!("missing samples");
        };
        assert_eq!(n, 3);
        assert!(
            (min - 7.0).abs() < 0.01 && (median - 14.0).abs() < 0.01 && (max - 27.0).abs() < 0.01
        );
        for step in 0..100 {
            session
                .capture_latency
                .add(now, now + Duration::from_millis(step));
        }
        assert_eq!(
            session.capture_latency.sample().unwrap().0,
            LATENCY_CAPACITY
        );
    }

    #[test]
    fn v0567_recording_keeps_budget_at_warning_but_known_low_blocks_capture() {
        let now = Instant::now();
        let (mut session, frames, _done) = fixture(now, QUEUE_CAPACITY);
        let entity = World::new().spawn_empty().id();
        let warning = Space::Measured(32 * 1024 * 1024);
        assert!(apply_space_sample(warning, &session.available).is_ok());
        session.advance_environment(true, now);
        assert!(session.sender.is_some());
        session.pending = Some((entity, 0, now));
        let low = Space::Measured(16 * 1024 * 1024 - 1);
        let result = apply_space_sample(low, &session.available);
        assert!(matches!(
            result,
            Err(WriterError {
                reason: StopReason::DiskFloor,
                ..
            })
        ));
        assert!(
            !session.accept_capture(session.id, entity, 0, true, now, || panic!(
                "blocked before clone"
            ))
        );
        assert!(frames.try_recv().is_err());
        assert_eq!(session.stop.unwrap().reason, StopReason::DiskFloor);
    }
    #[test]
    fn v0571_unsupported_link_is_distinct_and_never_publishes_by_fallback() {
        use std::io::{Error, ErrorKind};
        let input = Path::new("synthetic.avi.partial");
        let output = Path::new("synthetic.avi");
        let calls = std::cell::Cell::new(0);
        let Err(error) = publish_final_with(input, output, |a, b| {
            calls.set(calls.get() + 1);
            assert_eq!((a, b), (input, output));
            Err(Error::from(ErrorKind::Unsupported))
        }) else {
            panic!("unsupported falsely published");
        };
        assert_eq!(error.reason, StopReason::LinkUnsupported);
        assert!(error.text.contains("完成ファイルは未公開"));
        assert_eq!(calls.get(), 1);
        let Err(other) = publish_final_with(input, output, |_, _| {
            Err(Error::from(ErrorKind::PermissionDenied))
        }) else {
            panic!("permission error falsely published");
        };
        assert_eq!(other.reason, StopReason::WriterFailure);
    }

    #[test]
    fn v0572_real_no_clobber_link_preserves_existing_final_marker_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "vomora-finalize-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        let partial = dir.join("avatar-255.avi.partial");
        let final_name = dir.join("avatar-255.avi");
        fs::write(&partial, b"candidate bytes").unwrap();
        fs::write(&final_name, b"original final marker").unwrap();
        let original = fs::read(&final_name).unwrap();
        let Err(error) = publish_final_with(&partial, &final_name, |source, destination| {
            fs::hard_link(source, destination)
        }) else {
            panic!("existing final name was overwritten");
        };
        assert_eq!(error.reason, StopReason::NameCollision);
        // Byte equality implies equality of SHA-256 for the existing file.
        assert_eq!(fs::read(final_name).unwrap(), original);
        assert_eq!(fs::read(partial).unwrap(), b"candidate bytes");
    }
}

#[cfg(test)]
#[path = "avatar_recording/frame_contract_tests.rs"]
mod frame_contract_tests;
