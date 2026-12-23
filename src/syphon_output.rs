//! Optional macOS Syphon output. The feature is disabled by default.
//!
//! The sender appends Syphon's Metal commands to a Bevy-owned command buffer
//! after camera rendering. Bevy remains responsible for finishing and
//! submitting that buffer; this module never polls or waits for the GPU.

mod health;
#[cfg(test)]
mod acceptance;

use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use bevy::{
    camera::RenderTarget,
    core_pipeline::schedule::camera_driver,
    ecs::schedule::IntoScheduleConfigs,
    prelude::*,
    render::{
        RenderApp,
        extract_resource::{ExtractResource, ExtractResourcePlugin},
        render_asset::RenderAssets,
        render_resource::{TextureFormat, TextureUsages},
        renderer::{RenderContext, RenderDevice, RenderGraph},
        texture::GpuImage,
    },
};
use block2::RcBlock;
use objc2::{
    msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyClass, AnyObject, ProtocolObject},
    sel,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSBundle, NSString};
use objc2_metal::{MTLCommandBuffer, MTLCommandBufferStatus, MTLDevice, MTLTexture};
use std::time::{Duration, Instant};

use crate::{AvatarMainCamera, AvatarViewMode, cast_stage::Stage};

const OUTPUT_WIDTH: u32 = 1280;
const OUTPUT_HEIGHT: u32 = 720;
pub(crate) const SERVER_NAME: &str = "AIVTuber Avatar";

// Only isolated QA builds get a distinct endpoint. Existing dev/public OBS
// configurations retain the original legacy server name.
fn server_name_for_namespace(namespace: Option<&str>) -> String {
    match namespace.filter(|v| v.starts_with("qa-") && v.len() <= 32
        && v.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')) {
        Some(qa) => format!("{SERVER_NAME} ({qa})"),
        None => SERVER_NAME.to_owned(),
    }
}

pub(crate) fn server_name() -> String {
    server_name_for_namespace(crate::settings_storage::instance_namespace())
}

#[test]
fn qa_syphon_sender_name_is_distinct_and_production_legacy_name_is_preserved() {
    assert_eq!(server_name_for_namespace(None), SERVER_NAME);
    assert_eq!(server_name_for_namespace(Some("dev")), SERVER_NAME);
    assert_eq!(server_name_for_namespace(Some("qa-abcdef0")), format!("{SERVER_NAME} (qa-abcdef0)"));
    assert_eq!(server_name_for_namespace(Some("qa-bad name")), SERVER_NAME);
}


#[derive(Clone, Debug, Default)]
struct SyphonStatus {
    message: String,
    has_clients: bool,
    registered_at: Option<Instant>,
}

#[derive(Default)]
struct FrameCounters {
    registered: AtomicU64,
    completed: AtomicU64,
    failed: AtomicU64,
}

impl FrameCounters {
    fn finish(&self, success: bool) {
        let counter = if success { &self.completed } else { &self.failed };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

// Non-zero monotonic tick avoids wall-clock jumps across the two worlds.
fn now_tick() -> u64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    (ORIGIN.get_or_init(Instant::now).elapsed().as_millis() as u64).saturating_add(1)
}

#[derive(Resource, Clone, ExtractResource)]
pub(crate) struct SyphonOutputControl {
    enabled: bool,
    generation: u64,
    fence: Arc<Mutex<health::PublicationFence>>,
    whole_cast_framing: bool,
    prepared_framing: Option<u64>,
    camera_active: bool,
    target: Option<Handle<Image>>,
    status: Arc<Mutex<SyphonStatus>>,
    in_flight: Arc<AtomicBool>,
    counters: Arc<FrameCounters>,
    init_failed: Arc<AtomicBool>,
    retry_requested: Arc<AtomicBool>,
}

impl Default for SyphonOutputControl {
    fn default() -> Self {
        Self {
            enabled: false,
            generation: 0,
            fence: Arc::default(),
            whole_cast_framing: false,
            prepared_framing: None,
            camera_active: false,
            target: None,
            status: Arc::new(Mutex::new(SyphonStatus {
                message: "停止中".to_owned(),
                has_clients: false,
                registered_at: None,
                ..SyphonStatus::default()
            })),
            in_flight: Arc::new(AtomicBool::new(false)),
            counters: Arc::default(),
            init_failed: Arc::default(),
            retry_requested: Arc::default(),
        }
    }
}

impl SyphonOutputControl {
    pub(crate) fn enabled(&self) -> bool { self.enabled }

    pub(crate) fn set_enabled(&mut self, value: bool) {
        let Ok(mut fence) = self.fence.lock() else { return; };
        if value != self.enabled {
            self.generation = fence.set_enabled(value, now_tick());
            self.enabled = value;
            if let Ok(mut status) = self.status.lock() {
                status.has_clients = false;
                status.message = if value { "受信アプリの接続待ち" } else { "停止要求済み" }.to_owned();
            }
        }
    }

    pub(crate) fn whole_cast_framing(&self) -> bool { self.whole_cast_framing }

    pub(crate) fn set_whole_cast_framing(&mut self, value: bool) {
        if value != self.whole_cast_framing {
            let Ok(mut fence) = self.fence.lock() else { return; };
            fence.framing_revision = fence.framing_revision.wrapping_add(1);
            self.whole_cast_framing = value;
            self.prepared_framing = None;
        }
    }

    fn framing_ready(&self, fence: &health::PublicationFence) -> bool {
        self.prepared_framing == Some(fence.framing_revision)
    }

    pub(crate) fn stage_output_active(&self) -> bool {
        self.enabled && !self.init_failed.load(Ordering::Acquire)
            && self.status.lock().is_ok_and(|status| status.has_clients)
    }

    pub(crate) fn sender_call_rate(&self) -> Option<u32> {
        if !self.enabled { return None; }
        let fence = self.fence.lock().ok()?;
        if !fence.matches_intent(self.generation, true) || fence.contact().is_none() { return None; }
        fence.diagnostics.sender_rate.completed_rate(crate::output_rate::monotonic_ms())
    }

    pub(crate) fn can_retry(&self) -> bool {
        self.enabled && self.init_failed.load(Ordering::Acquire)
            && !self.retry_requested.load(Ordering::Acquire)
    }

    pub(crate) fn request_retry(&self) {
        if self.can_retry() {
            self.retry_requested.store(true, Ordering::Release);
        }
    }

    pub(crate) fn status_text(&self) -> String {
        let Ok(mut fence) = self.fence.lock() else { return "Syphonの送信状態を取得できません".to_owned(); };
        let Ok(status) = self.status.lock() else {
            return "Syphonの状態を取得できません".to_owned();
        };
        let mut summary = status.message.clone();
        let now = now_tick();
        fence.diagnostics.observe_stop(now);
        let diagnostics = &fence.diagnostics;
        if let Some((_, true)) = diagnostics.stop {
            summary.push_str(" · 停止要求から3秒経過、処理中の資源は保持");
        }
        if let Some(ms) = diagnostics.last_stop_ms {
            summary.push_str(&format!(
                " · 前回の停止完了 {ms}ms（完了 {}回 / 期限超過 {}回）",
                diagnostics.stop_completions, diagnostics.stop_timeouts
            ));
        }
        if !diagnostics.receiver_events.is_empty() {
            summary.push_str(" · 接続履歴（直近4件）");
            for &(tick, connected) in diagnostics.receiver_events.iter().rev().take(4) {
                let label = if connected { "接続" } else { "切断" };
                summary.push_str(&format!(" {label} {:.1}秒前", now.saturating_sub(tick) as f64 / 1000.0));
            }
        }
        if self.enabled && status.has_clients {
            use health::Submission;
            let frame = &diagnostics.frame;
            let texture = if frame.render_target_ready { "準備済み" } else { "未準備" };
            let sender = match frame.submission {
                Submission::NotAttempted => "未試行",
                Submission::Unavailable => "登録不可",
                Submission::NativeReturned => "登録呼び出しから復帰（受信の確認なし）",
            };
            summary.push_str(&format!(" · 描画先 {texture} / 送信 {sender} / OBS表示 未確認"));
            if let Some(elapsed) = frame.enqueue {
                summary.push_str(&format!(" · 送信呼び出し {:.1}ms", elapsed.as_secs_f64() * 1000.0));
            }
            if let Some((success, elapsed)) = frame.gpu {
                let outcome = if success { "完了" } else { "失敗" };
                summary.push_str(&format!(" · 共有GPU処理 {outcome}（送信呼び出し復帰後 {:.1}ms）",
                    elapsed.as_secs_f64() * 1000.0));
            } else {
                summary.push_str(" · 現フレームのGPU完了は未確認");
            }
        }
        if let Some(window) = diagnostics.skips.back().filter(|window| window.recent(now)) {
            summary.push_str(&format!(" · スキップ集計 {}/秒枠（先頭理由: {}）", window.frames, window.reason));
        }
        let registered = self.counters.registered.load(Ordering::Acquire);
        if registered > 0 {
            let completed = self.counters.completed.load(Ordering::Acquire);
            let failed = self.counters.failed.load(Ordering::Acquire);
            summary.push_str(&format!(" · 起動後のGPU処理　登録 {registered} / 完了 {completed} / 失敗 {failed}"));
        }
        if self.enabled {
            let (contact_tick, epoch) = fence.contact().map_or((None,0),|(tick,epoch)| (Some(tick),epoch));
            let current_age = fence.last_gpu_tick.and_then(|tick| health::current_frame_age(now,contact_tick,epoch,tick,epoch));
            let frame_age = current_age;
            if let Some(age) = current_age {
                summary.push_str(&format!(" · 現接続の最終GPU完了 {:.1}秒前（OBS表示は未確認）", age.as_secs_f64()));
            }
            if let Some(delay) = fence.first_gpu_ms {
                summary.push_str(&format!(" · 接続から初回GPU完了 {delay}ms · 現接続完了 {}件",fence.current_gpu_successes));
            }
            let contact_age = contact_tick.map_or(Duration::ZERO,|tick| Duration::from_millis(now.saturating_sub(tick)));
            use health::Freshness;
            match health::freshness(status.has_clients, contact_age, current_age) {
                Freshness::Disconnected if frame_age.is_some() => summary.push_str(" · 未接続（古い静止画を表示している可能性）"),
                Freshness::AwaitingFrame if epoch > 1 => summary.push_str(" · 再接続、新規フレーム待ち"),
                Freshness::AwaitingFrame => summary.push_str(" · 最初のフレーム待ち"),
                Freshness::Fresh if epoch > 1 && contact_age < health::STALE_AFTER => summary.push_str(" · 再接続後の新規処理を確認"),
                Freshness::Stale => summary.push_str(" · 3秒以上の新規フレーム停止（静止画の可能性）"),
                _ => {}
            }
        }
        if self.in_flight.load(Ordering::Acquire)
            && status.registered_at.is_some_and(|since| since.elapsed() >= Duration::from_secs(3))
        {
            summary.push_str(" · GPU完了待ちが3秒以上続いています。処理中の資源を保持しています。");
        }
        summary
    }
}

#[derive(Component)]
pub(crate) struct SyphonOutputCamera;

pub(crate) struct SyphonOutputPlugin;

impl Plugin for SyphonOutputPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SyphonOutputControl>()
            .add_plugins(ExtractResourcePlugin::<SyphonOutputControl>::default())
            .add_systems(
                Startup,
                setup_syphon_output_camera.after(crate::setup_scene),
            )
            .add_systems(Update, sync_syphon_output_camera.after(crate::update_avatar_camera));

        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app.insert_resource(SyphonServerState::default());
            render_app.add_systems(RenderGraph, publish_syphon_frame.after(camera_driver));
        }
    }
}

fn setup_syphon_output_camera(
    mut commands: Commands,
    mut images: ResMut<Assets<Image>>,
    main_camera: Single<(&Transform, &Projection), With<AvatarMainCamera>>,
    first_person_layers: Res<crate::FirstPersonLayers>,
    mut control: ResMut<SyphonOutputControl>,
) {
    let (main_transform, main_projection) = main_camera.into_inner();
    let mut target = Image::new_target_texture(
        OUTPUT_WIDTH,
        OUTPUT_HEIGHT,
        TextureFormat::Bgra8UnormSrgb,
        None,
    );
    target.texture_descriptor.usage |= TextureUsages::COPY_SRC;
    let target = images.add(target);
    control.target = Some(target.clone());
    commands.spawn((
        Camera3d::default(),
        Camera {
            is_active: false,
            clear_color: ClearColorConfig::Custom(Color::NONE),
            output_mode: crate::stage_output_clear_mode(Color::NONE),
            ..default()
        },
        RenderTarget::Image(target.into()),
        crate::program_avatar_output_layers(first_person_layers.third_person_only),
        SyphonOutputCamera,
        main_transform.clone(),
        main_projection.clone(),
    ));
}

#[derive(Default)]
struct FramingBlend {
    mode: Option<bool>,
    active: bool,
}

impl FramingBlend {
    fn sample(&mut self, independent: bool, current: Transform, desired: Transform,
        cut: bool, dt: f32, turn_rate: u16) -> Transform
    {
        if self.mode.replace(independent).is_some_and(|old| old != independent) {
            self.active = true;
        }
        if cut || !self.active {
            self.active = false;
            return desired;
        }
        let next = step_output_transition(current, desired, dt, turn_rate);
        self.active = next != desired;
        next
    }
}

/// Cap positional speed separately from the operator's angular speed setting.
/// No final clamp/snap to the desired transform while the transition is active.
const MAX_HANDOFF_METRES_PER_SEC: f32 = 3.0;

fn step_output_transition(current: Transform, desired: Transform, dt: f32, turn_rate: u16) -> Transform {
    let mut next = crate::stage_framing::camera_step(current, desired, false, dt, turn_rate);
    let translation_cap = MAX_HANDOFF_METRES_PER_SEC * dt.clamp(0.0, 0.1);
    if !translation_cap.is_finite() { return current; }
    let travel = next.translation - current.translation;
    if travel.length_squared() > translation_cap * translation_cap {
        next.translation = current.translation + travel.normalize_or_zero() * translation_cap;
    }
    if !crate::stage_framing::camera_pose_changed(next, desired)
        && current.translation.distance(desired.translation) <= translation_cap
        && current.rotation.angle_between(desired.rotation)
            <= f32::from(turn_rate.clamp(30, 360)).to_radians() * dt.clamp(0.0, 0.1)
    {
        return desired;
    }
    next
}

fn sync_syphon_output_camera(
    main_camera: Single<(&Camera, &Transform, &Projection), (With<AvatarMainCamera>, Without<SyphonOutputCamera>)>,
    output_camera: Single<(&mut Camera, &mut Transform, &mut Projection), (With<SyphonOutputCamera>, Without<AvatarMainCamera>)>,
    stage: Res<Stage>,
    view: Res<AvatarViewMode>,
    time: Res<Time>,
    mut blend: Local<FramingBlend>,
    mut control: ResMut<SyphonOutputControl>,
) {
    let (stage_camera, main_transform, main_projection) = main_camera.into_inner();
    let (mut output_camera, mut output_transform, mut output_projection) =
        output_camera.into_inner();
    // First-person mode hides partner models globally; leave its existing
    // behavior intact rather than claiming the output can see hidden models.
    let independent = control.whole_cast_framing && !view.first_person;
    let desired = if independent {
        output_camera.viewport = None;
        let lens = PerspectiveProjection {
            aspect_ratio: OUTPUT_WIDTH as f32 / OUTPUT_HEIGHT as f32,
            ..default()
        };
        let bounds = stage.layout.bounds(stage.extras_in_view(&view));
        let desired = crate::wide_cast_camera_for_bounds(bounds, lens.aspect_ratio, lens.fov);
        *output_projection = Projection::Perspective(lens);
        desired
    } else {
        output_camera.viewport = crate::stage_matched_viewport(stage_camera, UVec2::new(OUTPUT_WIDTH, OUTPUT_HEIGHT));
        *output_projection = main_projection.clone();
        *main_transform
    };
    let cut = view.first_person || stage.reduce_camera_motion || (!independent
        && stage.comparison_shot().unwrap_or(stage.camera_shot) == crate::cast_stage::CameraShot::FollowInstant);
    let revision = control.fence.lock().ok().map(|fence| fence.framing_revision);
    control.prepared_framing = revision;
    let (has_clients, in_flight) = control
        .status
        .lock()
        .map(|status| {
            (
                status.has_clients,
                control.in_flight.load(Ordering::Acquire),
            )
        })
        .unwrap_or((false, true));
    control.camera_active = control.enabled && has_clients && !in_flight && revision.is_some();
    if control.camera_active {
        *output_transform = blend.sample(independent, *output_transform, desired, cut, time.delta_secs(), stage.camera_turn_rate());
    }
    output_camera.is_active = control.camera_active;
}

#[derive(Resource, Default)]
struct SyphonServerState {
    generation: Option<u64>,
    attempted: bool,
    draining: bool,
    server: Option<SyphonMetalServer>,
}

fn publish_syphon_frame(
    control: Res<SyphonOutputControl>,
    images: Res<RenderAssets<GpuImage>>,
    render_device: Res<RenderDevice>,
    mut render_context: RenderContext,
    mut state: ResMut<SyphonServerState>,
) {
    use health::{FrameStages, PublishAction, Submission, publish_action};
    // A stale extracted frame is never authoritative. Even if Stop and Start
    // were both pressed between render updates, the generation changed.
    let stop_pending = {
        let Ok(fence) = control.fence.lock() else { return; };
        if !fence.matches_intent(control.generation, control.enabled) { return; }
        fence.diagnostics.stop.is_some()
    };
    if state.generation != Some(control.generation) {
        if state.generation.is_some() || stop_pending { state.draining = true; }
        state.generation = Some(control.generation);
    }
    let action = publish_action(
        control.enabled, control.in_flight.load(Ordering::Acquire), &mut state.draining,
    );
    match action {
        PublishAction::Drain { resume } => {
            set_status(&control, if resume {
                "停止中 · GPU完了後に送信を再開"
            } else {
                "停止中 · GPU処理の完了待ち"
            }, false);
            return;
        }
        PublishAction::Stop | PublishAction::Restart => {
            // The command buffer callback has retired. A queued resume must
            // initialize a new server and connection epoch after teardown.
            state.server.take();
            state.attempted = false;
            // Don't hold the shared mutex across native teardown or finish
            // a later request using a stale extracted generation.
            let Ok(mut fence) = control.fence.lock() else { return; };
            if !fence.matches_intent(control.generation, control.enabled) { return; }
            fence.diagnostics.finish_stop(now_tick());
            control.init_failed.store(false, Ordering::Release);
            control.retry_requested.store(false, Ordering::Release);
            drop(fence);
            set_status(&control, "停止済み", false);
            if action == PublishAction::Stop {
                return;
            }
        }
        PublishAction::Continue => {}
    }

    if control.retry_requested.swap(false, Ordering::AcqRel) && state.server.is_none() {
        state.attempted = false;
    }
    if !state.attempted {
        state.attempted = true;
        control.init_failed.store(false, Ordering::Release);
        match SyphonMetalServer::new(render_device.wgpu_device()) {
            Ok(server) => state.server = Some(server),
            Err(error) => {
                set_start_failure(&control, error);
                return;
            }
        }
    }

    let Some(server) = state.server.as_ref() else {
        return;
    };
    let has_clients = server.has_clients();
    if !has_clients {
        set_status(&control, "受信アプリの接続待ち", false);
        record_skip(&control, "未接続");
        return;
    }
    let ticket = control.fence.lock().ok().and_then(|mut fence|
        fence.observe_receiver(control.generation,true,now_tick()));
    let Some(ticket) = ticket else { return; };
    set_status(&control,"受信アプリ接続あり · 新規フレーム準備中",true);
    if control.in_flight.load(Ordering::Acquire) {
        record_skip(&control, "GPU処理中");
        return;
    }
    if let Ok(mut fence) = control.fence.lock() {
        if !fence.may_publish(ticket) { return; }
        fence.diagnostics.frame = FrameStages::default();
    } else {
        return;
    }
    // Carry the decision from the camera update into this extracted frame.
    // The previous GPU submission may finish after that decision, but doing
    // so does not cause the disabled camera to render a new output texture.
    if !control.camera_active
        || !control.fence.lock().is_ok_and(|fence| control.framing_ready(&fence))
    {
        set_status(&control, "配信用カメラの描画待ち", true);
        record_skip(&control, "配信用カメラの描画待ち");
        return;
    }
    let Some(target) = control.target.as_ref() else {
        set_status(&control, "出力textureが未準備", true);
        record_skip(&control, "出力textureが未準備");
        return;
    };
    let Some(image) = images.get(target) else {
        set_status(&control, "出力textureをGPUへ準備中", true);
        record_skip(&control, "出力textureをGPUへ準備中");
        return;
    };
    if image.texture_descriptor.format != TextureFormat::Bgra8UnormSrgb {
        set_status(&control, "出力texture形式が一致しません", true);
        record_skip(&control, "出力texture形式が一致しません");
        return;
    }

    if control
        .in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        record_skip(&control, "GPU処理中");
        return;
    }
    if let Ok(mut fence) = control.fence.lock() {
        if fence.may_publish(ticket) {
            fence.diagnostics.frame.render_target_ready = true;
        }
    }

    // SAFETY: the GPU texture is owned by Bevy's RenderAssets and the guard is
    // held through the native call. The render system runs after camera_driver,
    // so the camera's writes precede this publish encoder on Bevy's queue.
    // SAFETY: Metal is selected explicitly below; no wgpu API is called while
    // the raw command encoder callback is active. We do not finish, submit, or
    // destroy its Metal command buffer; Bevy owns all three operations.
    let source = unsafe { image.texture.as_hal::<wgpu::hal::api::Metal>() };
    let Some(source) = source else {
        control.in_flight.store(false, Ordering::Release);
        set_status(&control, "Metal backendではありません", true);
        record_submit_unavailable(&control, ticket, "Metal backendなし");
        return;
    };

    let in_flight = Arc::clone(&control.in_flight);
    let counters = Arc::clone(&control.counters);
    let shared_fence = Arc::clone(&control.fence);
    let mut published = false;
    let encoder = render_context.command_encoder();
    unsafe {
        encoder.as_hal_mut::<wgpu::hal::api::Metal, _, _>(|hal_encoder| {
            let Some(hal_encoder) = hal_encoder else {
                return;
            };
            let Some(command_buffer) = hal_encoder.raw_command_buffer() else {
                return;
            };
            let Ok(mut fence) = control.fence.lock() else { return; };
            if !fence.may_publish(ticket) || !control.framing_ready(&fence) { return; }
            // The lock serializes accepting a stop with the short native
            // enqueue. It never waits for the GPU and in-flight frames do
            // not certify a disconnected or superseded session.
            let enqueue_started = Instant::now();
            server.publish(source.raw_handle(),command_buffer,OUTPUT_WIDTH,OUTPUT_HEIGHT);
            let enqueue_returned = Instant::now();
            fence.diagnostics.sender_rate.note(crate::output_rate::monotonic_ms());
            fence.diagnostics.frame.submit(
                Submission::NativeReturned,
                Some(enqueue_returned.duration_since(enqueue_started)),
            );
            let completion = RcBlock::new(
                move |completed: std::ptr::NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                    let elapsed = enqueue_returned.elapsed();
                    let success = completed.as_ref().status() == MTLCommandBufferStatus::Completed;
                    counters.finish(success);
                    if let Ok(mut gate) = shared_fence.lock() {
                        if gate.may_publish(ticket) {
                            gate.diagnostics.frame.complete_gpu(success, elapsed);
                            gate.completed(ticket,success,now_tick());
                        }
                    }
                    in_flight.store(false, Ordering::Release);
                },
            );
            command_buffer.addCompletedHandler(RcBlock::as_ptr(&completion));
            // Release the gate before Bevy can submit the command buffer.
            drop(fence);
            published = true;
        });
    }
    if published {
        control.counters.registered.fetch_add(1, Ordering::Release);
        if let Ok(mut status) = control.status.lock() {
            status.registered_at = Some(Instant::now());
        }
        set_status(&control, "受信アプリ接続あり · 送信処理を登録", true);
    } else {
        control.in_flight.store(false, Ordering::Release);
        set_status(&control, "送信処理を登録できません", true);
        record_submit_unavailable(&control, ticket, "送信処理の登録不可");
    }
}

fn record_skip(control: &SyphonOutputControl, reason: &'static str) {
    if let Ok(mut fence) = control.fence.lock() {
        if fence.matches_intent(control.generation, control.enabled) {
            fence.diagnostics.skip(now_tick(), reason);
        }
    }
}

fn record_submit_unavailable(
    control: &SyphonOutputControl,
    ticket: health::FrameTicket,
    reason: &'static str,
) {
    if let Ok(mut fence) = control.fence.lock() {
        if fence.may_publish(ticket) {
            fence.diagnostics.frame.submit(health::Submission::Unavailable, None);
            fence.diagnostics.skip(now_tick(), reason);
        }
    }
}

fn set_status(control: &SyphonOutputControl, message: &str, has_clients: bool) {
    let Ok(mut fence) = control.fence.lock() else { return; };
    if !fence.matches_intent(control.generation,control.enabled) { return; }
    if !has_clients { fence.observe_receiver(control.generation,false,now_tick()); }
    if let Ok(mut status) = control.status.lock() {
        status.message = message.to_owned();
        status.has_clients = has_clients;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_only_follows_failed_initialization_and_coalesces_clicks() {
        let mut control = SyphonOutputControl::default();
        control.set_enabled(true);
        control.request_retry();
        assert!(!control.retry_requested.load(Ordering::Acquire));
        control.init_failed.store(true, Ordering::Release);
        assert!(control.can_retry());
        control.request_retry();
        assert!(!control.can_retry());
        assert!(control.retry_requested.swap(false, Ordering::AcqRel));
        control.set_enabled(false);
        assert!(!control.can_retry());
    }

    #[test]
    fn status_distinguishes_registration_success_failure_and_slow_shutdown() {
        let control = SyphonOutputControl::default();
        control.counters.registered.store(3, Ordering::Release);
        control.counters.finish(true);
        control.counters.finish(false);
        control.in_flight.store(true, Ordering::Release);
        control.status.lock().unwrap().registered_at = Some(Instant::now() - Duration::from_secs(4));
        let summary = control.status_text();
        assert!(summary.contains("登録 3 / 完了 1 / 失敗 1"));
        assert!(summary.contains("3秒以上"));
        assert!(control.in_flight.load(Ordering::Acquire));
        control.in_flight.store(false, Ordering::Release);
        assert!(!control.status_text().contains("3秒以上"));
    }

    #[test]
    fn v0507_status_labels_independent_synthetic_frame_stages() {
        let mut control = SyphonOutputControl::default();
        control.set_enabled(true);
        set_status(&control, "fixture", true);
        {
            let mut fence = control.fence.lock().unwrap();
            fence.observe_receiver(control.generation, true, now_tick());
            let frame = &mut fence.diagnostics.frame;
            frame.render_target_ready = true;
            frame.submit(health::Submission::Unavailable, None);
            frame.complete_gpu(true, Duration::from_millis(5));
        }
        let summary = control.status_text();
        assert!(summary.contains("描画先 準備済み"));
        assert!(summary.contains("共有GPU処理 完了"));
        assert!(summary.contains("送信 登録不可"));
        assert!(summary.contains("OBS表示 未確認"));
    }

    #[test]
    fn syphon_camera_sync_is_disjoint_and_copies_the_current_transform() {
        let mut app = App::new();
        let mut control = SyphonOutputControl::default();
        control.set_enabled(true);
        set_status(&control, "fixture", true);
        app.insert_resource(control)
            .init_resource::<Stage>()
            .init_resource::<AvatarViewMode>()
            .init_resource::<Time>()
            .add_systems(Update, sync_syphon_output_camera);
        app.world_mut().resource_mut::<Time>().advance_by(Duration::from_millis(16));
        let transform = Transform::from_xyz(1.0, 2.0, 3.0);
        let main = app.world_mut().spawn((AvatarMainCamera, Camera::default(), transform, Projection::default())).id();
        let output = app.world_mut().spawn((SyphonOutputCamera, Camera::default(), Transform::default(), Projection::default())).id();
        app.update();
        assert_eq!(app.world().get::<Transform>(output).unwrap().translation, transform.translation);
        assert!(app.world().get::<Camera>(output).unwrap().is_active);
        app.world_mut().resource_mut::<SyphonOutputControl>().set_whole_cast_framing(true);
        app.update();
        let Some(Projection::Perspective(lens)) = app.world().get::<Projection>(output) else {
            panic!("whole cast requires a perspective lens");
        };
        assert_eq!(lens.aspect_ratio, OUTPUT_WIDTH as f32 / OUTPUT_HEIGHT as f32);
        assert_ne!(app.world().get::<Transform>(output).unwrap().translation, transform.translation);
        assert_eq!(app.world().get::<Transform>(main).unwrap().translation, transform.translation);
        app.world_mut().resource_mut::<AvatarViewMode>().first_person = true;
        app.update();
        assert_eq!(app.world().get::<Transform>(output).unwrap().translation, transform.translation);
        app.world().resource::<SyphonOutputControl>().in_flight.store(true, Ordering::Release);
        app.update();
        assert!(!app.world().get::<Camera>(output).unwrap().is_active);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StartFailure {
    FrameworkMissing,
    FrameworkLoad,
    MetalApi,
    MetalBackend,
    ServerInit,
}

impl StartFailure {
    fn label(self) -> &'static str {
        match self {
            Self::FrameworkMissing => "Syphonの同梱フレームワークが見つかりません",
            Self::FrameworkLoad => "Syphonフレームワークを読み込めません",
            Self::MetalApi => "SyphonのMetal APIが利用できません",
            Self::MetalBackend => "描画がMetalバックエンドではありません",
            Self::ServerInit => "Syphon送信サーバーを作成できません",
        }
    }
}

fn set_start_failure(control: &SyphonOutputControl, error: StartFailure) {
    control.init_failed.store(true, Ordering::Release);
    set_status(control, &format!("開始失敗: {}", error.label()), false);
}

struct SyphonMetalServer {
    object: Retained<AnyObject>,
}

// SAFETY: Syphon's public Metal API documents server instances as safe to
// access from multiple threads. This private wrapper is only owned by the
// RenderApp and all message sends are made from its render-graph system; the
// wrapper is not exposed to other systems. Bevy's Resource bound requires
// Send + Sync even though this resource is not shared with the main World.
unsafe impl Send for SyphonMetalServer {}
// SAFETY: same invariant as above; this does not expose the ObjC instance.
unsafe impl Sync for SyphonMetalServer {}

impl SyphonMetalServer {
    fn new(device: &wgpu::Device) -> Result<Self, StartFailure> {
        let framework_path = syphon_framework_path()?;
        let bundle_path = NSString::from_str(&framework_path.to_string_lossy());
        let bundle = NSBundle::bundleWithPath(&bundle_path)
            .ok_or(StartFailure::FrameworkMissing)?;
        // SAFETY: the framework path is the app's fixed nested Frameworks path;
        // the NSBundle is retained while loading and resolving its registered class.
        if !unsafe { bundle.load() } {
            return Err(StartFailure::FrameworkLoad);
        }
        let class = AnyClass::get(c"SyphonMetalServer")
            .ok_or(StartFailure::MetalApi)?;
        for selector in [
            sel!(initWithName:device:options:),
            sel!(hasClients),
            sel!(publishFrameTexture:onCommandBuffer:imageRegion:flipped:),
            sel!(stop),
        ] {
            if class.instance_method(selector).is_none() {
                return Err(StartFailure::MetalApi);
            }
        }
        // SAFETY: wgpu exposes its Metal HAL device under this backend guard;
        // the guard remains alive through server initialization.
        let device_hal = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }
            .ok_or(StartFailure::MetalBackend)?;
        let metal_device: &ProtocolObject<dyn MTLDevice> = device_hal.raw_device();
        let name = NSString::from_str(&server_name());
        // SAFETY: selector and argument ABI match the public SyphonMetalServer
        // header; the returned init-family object is retained by objc2.
        let allocated: Allocated<AnyObject> = unsafe { msg_send![class, alloc] };
        let object: Option<Retained<AnyObject>> = unsafe {
            msg_send![allocated, initWithName: &*name, device: metal_device, options: std::ptr::null::<AnyObject>()]
        };
        let object = object.ok_or(StartFailure::ServerInit)?;
        Ok(Self { object })
    }

    fn has_clients(&self) -> bool {
        // SAFETY: this is the documented readonly `hasClients` property.
        unsafe { msg_send![&self.object, hasClients] }
    }

    fn publish(
        &self,
        texture: &ProtocolObject<dyn MTLTexture>,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        width: u32,
        height: u32,
    ) {
        let region = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: f64::from(width),
                height: f64::from(height),
            },
        };
        // SAFETY: source texture, command buffer, dimensions and same-device
        // ownership are validated by the RenderApp caller. Syphon records its
        // GPU work in the supplied buffer and publishes from its completion
        // handler; Bevy remains the only code that finishes/submits the buffer.
        let _: () = unsafe {
            msg_send![&self.object,
                publishFrameTexture: texture,
                onCommandBuffer: command_buffer,
                imageRegion: region,
                // The Bevy/Metal target is top-origin; the local OBS receiver
                // showed all three actors vertically inverted with false.
                flipped: true
            ]
        };
    }
}

impl Drop for SyphonMetalServer {
    fn drop(&mut self) {
        // SAFETY: `stop` is the documented idempotent server shutdown method.
        let _: () = unsafe { msg_send![&self.object, stop] };
    }
}

fn syphon_framework_path() -> Result<std::path::PathBuf, StartFailure> {
    let executable = std::env::current_exe().map_err(|_| StartFailure::FrameworkMissing)?;
    let contents = executable
        .parent()
        .and_then(std::path::Path::parent)
        .ok_or(StartFailure::FrameworkMissing)?;
    let framework = contents.join("Frameworks/Syphon.framework");
    if framework.is_dir() {
        Ok(framework)
    } else {
        Err(StartFailure::FrameworkMissing)
    }
}
