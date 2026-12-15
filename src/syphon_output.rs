//! Optional macOS Syphon output. The feature is disabled by default.
//!
//! The sender appends Syphon's Metal commands to a Bevy-owned command buffer
//! after camera rendering. Bevy remains responsible for finishing and
//! submitting that buffer; this module never polls or waits for the GPU.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use bevy::{
    camera::{RenderTarget, visibility::RenderLayers},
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

use crate::AvatarMainCamera;

const OUTPUT_WIDTH: u32 = 1280;
const OUTPUT_HEIGHT: u32 = 720;
pub(crate) const SERVER_NAME: &str = "AIVTuber Avatar";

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

#[derive(Resource, Clone, ExtractResource)]
pub(crate) struct SyphonOutputControl {
    pub(crate) enabled: bool,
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
            camera_active: false,
            target: None,
            status: Arc::new(Mutex::new(SyphonStatus {
                message: "停止中".to_owned(),
                has_clients: false,
                registered_at: None,
            })),
            in_flight: Arc::new(AtomicBool::new(false)),
            counters: Arc::default(),
            init_failed: Arc::default(),
            retry_requested: Arc::default(),
        }
    }
}

impl SyphonOutputControl {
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
        let Ok(status) = self.status.lock() else {
            return "Syphonの状態を取得できません".to_owned();
        };
        let mut summary = status.message.clone();
        let registered = self.counters.registered.load(Ordering::Acquire);
        if registered > 0 {
            let completed = self.counters.completed.load(Ordering::Acquire);
            let failed = self.counters.failed.load(Ordering::Acquire);
            summary.push_str(&format!(" · 起動後のGPU処理　登録 {registered} / 完了 {completed} / 失敗 {failed}"));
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
            ..default()
        },
        RenderTarget::Image(target.into()),
        RenderLayers::default().with(first_person_layers.third_person_only),
        SyphonOutputCamera,
        main_transform.clone(),
        main_projection.clone(),
    ));
}

fn sync_syphon_output_camera(
    main_camera: Single<(&Transform, &Projection), (With<AvatarMainCamera>, Without<SyphonOutputCamera>)>,
    output_camera: Single<(&mut Camera, &mut Transform, &mut Projection), (With<SyphonOutputCamera>, Without<AvatarMainCamera>)>,
    mut control: ResMut<SyphonOutputControl>,
) {
    let (main_transform, main_projection) = main_camera.into_inner();
    let (mut output_camera, mut output_transform, mut output_projection) =
        output_camera.into_inner();
    *output_transform = main_transform.clone();
    *output_projection = main_projection.clone();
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
    control.camera_active = control.enabled && has_clients && !in_flight;
    output_camera.is_active = control.camera_active;
}

#[derive(Resource, Default)]
struct SyphonServerState {
    attempted: bool,
    server: Option<SyphonMetalServer>,
}

fn publish_syphon_frame(
    control: Res<SyphonOutputControl>,
    images: Res<RenderAssets<GpuImage>>,
    render_device: Res<RenderDevice>,
    mut render_context: RenderContext,
    mut state: ResMut<SyphonServerState>,
) {
    if !control.enabled {
        // Keep the server alive while a command buffer that references it is
        // pending. The next frame after its completion performs this teardown.
        if control.in_flight.load(Ordering::Acquire) {
            set_status(&control, "停止中 · GPU処理の完了待ち", false);
        } else {
            state.server.take();
            state.attempted = false;
            control.init_failed.store(false, Ordering::Release);
            control.retry_requested.store(false, Ordering::Release);
            set_status(&control, "停止済み", false);
        }
        return;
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
                control.init_failed.store(true, Ordering::Release);
                set_status(&control, &format!("開始失敗: {error}"), false);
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
        return;
    }
    if control.in_flight.load(Ordering::Acquire) {
        return;
    }
    // Carry the decision from the camera update into this extracted frame.
    // The previous GPU submission may finish after that decision, but doing
    // so does not cause the disabled camera to render a new output texture.
    if !control.camera_active {
        set_status(&control, "配信用カメラの描画待ち", true);
        return;
    }
    let Some(target) = control.target.as_ref() else {
        set_status(&control, "出力textureが未準備", true);
        return;
    };
    let Some(image) = images.get(target) else {
        set_status(&control, "出力textureをGPUへ準備中", true);
        return;
    };
    if image.texture_descriptor.format != TextureFormat::Bgra8UnormSrgb {
        set_status(&control, "出力texture形式が一致しません", true);
        return;
    }

    if control
        .in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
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
        return;
    };

    let in_flight = Arc::clone(&control.in_flight);
    let counters = Arc::clone(&control.counters);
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
            let completion = RcBlock::new(
                move |completed: std::ptr::NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                    // Metal supplies this live buffer for the duration of the callback.
                    counters.finish(completed.as_ref().status() == MTLCommandBufferStatus::Completed);
                    in_flight.store(false, Ordering::Release);
                },
            );
            // SAFETY: Metal copies completion blocks when registered. The
            // closure captures only shared atomics and is thread-safe.
            command_buffer.addCompletedHandler(RcBlock::as_ptr(&completion));
            server.publish(
                source.raw_handle(),
                command_buffer,
                OUTPUT_WIDTH,
                OUTPUT_HEIGHT,
            );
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
        set_status(&control, "Metal command bufferを取得できません", true);
    }
}

fn set_status(control: &SyphonOutputControl, message: &str, has_clients: bool) {
    if let Ok(mut status) = control.status.lock() {
        status.message.clear();
        status.message.push_str(message);
        status.has_clients = has_clients;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_only_follows_failed_initialization_and_coalesces_clicks() {
        let mut control = SyphonOutputControl { enabled: true, ..Default::default() };
        control.request_retry();
        assert!(!control.retry_requested.load(Ordering::Acquire));
        control.init_failed.store(true, Ordering::Release);
        assert!(control.can_retry());
        control.request_retry();
        assert!(!control.can_retry());
        assert!(control.retry_requested.swap(false, Ordering::AcqRel));
        control.enabled = false;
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
    fn syphon_camera_sync_is_disjoint_and_copies_the_current_transform() {
        let mut app = App::new();
        let control = SyphonOutputControl { enabled: true, ..Default::default() };
        set_status(&control, "fixture", true);
        app.insert_resource(control).add_systems(Update, sync_syphon_output_camera);
        let transform = Transform::from_xyz(1.0, 2.0, 3.0);
        app.world_mut().spawn((AvatarMainCamera, transform, Projection::default()));
        let output = app.world_mut().spawn((SyphonOutputCamera, Camera::default(), Transform::default(), Projection::default())).id();
        app.update();
        assert_eq!(app.world().get::<Transform>(output).unwrap().translation, transform.translation);
        assert!(app.world().get::<Camera>(output).unwrap().is_active);
        app.world().resource::<SyphonOutputControl>().in_flight.store(true, Ordering::Release);
        app.update();
        assert!(!app.world().get::<Camera>(output).unwrap().is_active);
    }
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
    fn new(device: &wgpu::Device) -> Result<Self, String> {
        let framework_path = syphon_framework_path()?;
        let bundle_path = NSString::from_str(&framework_path.to_string_lossy());
        let bundle = NSBundle::bundleWithPath(&bundle_path)
            .ok_or_else(|| "Syphon.frameworkがbundle内にありません".to_owned())?;
        // SAFETY: the framework path is the app's fixed nested Frameworks path;
        // the NSBundle is retained while loading and resolving its registered class.
        if !unsafe { bundle.load() } {
            return Err("Syphon.frameworkをロードできません".to_owned());
        }
        let class = AnyClass::get(c"SyphonMetalServer")
            .ok_or_else(|| "SyphonMetalServer classがありません".to_owned())?;
        for selector in [
            sel!(initWithName:device:options:),
            sel!(hasClients),
            sel!(publishFrameTexture:onCommandBuffer:imageRegion:flipped:),
            sel!(stop),
        ] {
            if class.instance_method(selector).is_none() {
                return Err(format!("Syphon Metal APIが利用できません: {selector}"));
            }
        }
        // SAFETY: wgpu exposes its Metal HAL device under this backend guard;
        // the guard remains alive through server initialization.
        let device_hal = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }
            .ok_or_else(|| "Metal backendではありません".to_owned())?;
        let metal_device: &ProtocolObject<dyn MTLDevice> = device_hal.raw_device();
        let name = NSString::from_str(SERVER_NAME);
        // SAFETY: selector and argument ABI match the public SyphonMetalServer
        // header; the returned init-family object is retained by objc2.
        let allocated: Allocated<AnyObject> = unsafe { msg_send![class, alloc] };
        let object: Option<Retained<AnyObject>> = unsafe {
            msg_send![allocated, initWithName: &*name, device: metal_device, options: std::ptr::null::<AnyObject>()]
        };
        let object = object.ok_or_else(|| "SyphonMetalServerの初期化に失敗".to_owned())?;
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
                flipped: false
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

fn syphon_framework_path() -> Result<std::path::PathBuf, String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let contents = executable
        .parent()
        .and_then(std::path::Path::parent)
        .ok_or_else(|| "app bundle pathを特定できません".to_owned())?;
    let framework = contents.join("Frameworks/Syphon.framework");
    if framework.is_dir() {
        Ok(framework)
    } else {
        Err("Contents/Frameworks/Syphon.frameworkが見つかりません".to_owned())
    }
}
