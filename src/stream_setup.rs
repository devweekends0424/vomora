//! The detached setup page selects controls and paints guides without capture authority.
use super::{UiLanguage, egui};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum VideoOutputPage {
    #[default]
    ObsWindow,
    RustVideo,
}

impl VideoOutputPage {
    pub(super) fn label(self, language: UiLanguage) -> &'static str {
        match self {
            Self::ObsWindow => language.text("OBS：ウィンドウ取り込み", "OBS: Window capture"),
            Self::RustVideo => language.text("Rust：アバター映像", "Rust: Avatar video"),
        }
    }
}

pub(super) fn page_choices(
    ui: &mut egui::Ui,
    page: &mut VideoOutputPage,
    language: UiLanguage,
) -> [egui::Response; 2] {
    [VideoOutputPage::ObsWindow, VideoOutputPage::RustVideo]
        .map(|choice| ui.selectable_value(page, choice, choice.label(language)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ObsSafeArea {
    Landscape,
    Portrait,
    Cinema,
}

impl ObsSafeArea {
    fn ratio(self) -> [u32; 2] {
        match self {
            Self::Landscape => [16, 9],
            Self::Portrait => [9, 16],
            Self::Cinema => [235, 100],
        }
    }
}

/// These shapes belong only to the detached egui painter. The caller passes
/// dimensions, not a mutable Bevy image or any recording/stream target.
pub(super) fn draw_local_guide(
    painter: &egui::Painter,
    rect: egui::Rect,
    source: [u32; 2],
    guide: ObsSafeArea,
) {
    let Some((size, before, _)) = super::output_framing::centered_crop(source, guide.ratio())
    else {
        return;
    };
    let scale = rect.size() / egui::vec2(source[0] as f32, source[1] as f32);
    let min = rect.min + egui::vec2(before[0] as f32, before[1] as f32) * scale;
    let crop = egui::Rect::from_min_size(min, egui::vec2(size[0] as f32, size[1] as f32) * scale);
    let safe = egui::Rect::from_center_size(crop.center(), crop.size() * 0.8);
    for (outline, color) in [
        (crop, egui::Color32::LIGHT_BLUE),
        (safe, egui::Color32::YELLOW),
    ] {
        painter.rect_stroke(
            outline,
            0.0,
            egui::Stroke::new(3.0, egui::Color32::BLACK),
            egui::StrokeKind::Inside,
        );
        painter.rect_stroke(
            outline,
            0.0,
            egui::Stroke::new(1.0, color),
            egui::StrokeKind::Inside,
        );
    }
}

pub(super) fn crop_description(
    source: [u32; 2],
    guide: ObsSafeArea,
    language: UiLanguage,
) -> Option<String> {
    let ([w, h], [left, top], [right, bottom]) =
        super::output_framing::centered_crop(source, guide.ratio())?;
    Some(match language {
        UiLanguage::Japanese => format!(
            "切り抜き後 {w}×{h} px。左 {left}／右 {right}／上 {top}／下 {bottom} pxを削ります。余白の追加ではありません（出力に未適用）。"
        ),
        UiLanguage::English => format!(
            "Crop: {w}×{h} px. Removes {left} left / {right} right / {top} top / {bottom} bottom px. No padding is added (not applied to output)."
        ),
    })
}

#[cfg(any(test, not(all(target_os = "macos", feature = "syphon"))))]
pub(super) fn standard_build_steps(language: UiLanguage) -> [&'static str; 3] {
    [
        language.text(
            "標準版のローカルVRM表示にSyphonは不要です。Syphon送信は対応Macビルドと別途用意したFrameworkが必要です。",
            "Local VRM display does not require Syphon. Syphon output needs an optional compatible build and a separately prepared framework.",
        ),
        language.text(
            "代わりに「OBS：ウィンドウ取り込み」を選び、映像専用ビューを固定します。OBSで本体のウィンドウを選び、非公開プレビューで確認してください。",
            "Instead, select OBS: Window capture and lock the video-only view. In OBS, choose the main app window and check it in a private preview.",
        ),
        language.text(
            "OBSを使わない場合は、Rustのローカルプレビューまたはアプリ内録画を選べます。方式の選択だけでは録画を開始しません。",
            "Without OBS, use the Rust local preview or in-app recording. Selecting a mode does not start recording.",
        ),
    ]
}

#[cfg(any(test, all(target_os = "macos", feature = "syphon")))]
pub(super) fn save_startup_choice(
    current: &mut bool,
    failed: &mut bool,
    requested: bool,
    persist: impl FnOnce(bool) -> Result<(), String>,
) {
    if persist(requested).is_ok() {
        *current = requested;
        *failed = false;
    } else {
        *failed = true;
    }
}

#[cfg(any(test, all(target_os = "macos", feature = "syphon")))]
pub(super) fn startup_save_error(failed: bool, language: UiLanguage) -> Option<&'static str> {
    failed.then(|| {
        language.text(
            "起動時のSyphon設定を保存できませんでした。前の設定を維持しています。",
            "Could not save Syphon startup preference. The previous setting was kept.",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn v0732_standard_display_guidance_has_no_framework_or_recording_requirement() {
        let alternate = standard_build_steps(UiLanguage::English);
        assert!(alternate[0].starts_with("Local VRM display does not require Syphon"));
        assert!(alternate[1].contains("private preview"));
        assert!(alternate[2].contains("does not start recording"));
        let defaults = super::super::AppSettings::default();
        assert!(!defaults.syphon_enabled_on_start);
    }

    #[test]
    fn v0520_portrait_guides_exist_only_as_detached_paint_shapes() {
        use bevy::{prelude::*, render::render_resource::TextureFormat};
        let image = Image::new_target_texture(1280, 720, TextureFormat::Bgra8UnormSrgb, None);
        let recording_before = image.data.clone();
        assert!(
            recording_before
                .as_ref()
                .is_some_and(|bytes| !bytes.is_empty())
        );
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let ctx = egui::Context::default();
        let result = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(rect),
                ..Default::default()
            },
            |ui| {
                draw_local_guide(ui.painter(), rect, [1280, 720], ObsSafeArea::Portrait);
            },
        );
        let crop = result
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(shape) if shape.stroke.color == egui::Color32::LIGHT_BLUE => {
                    Some(shape.rect)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(crop.min, egui::pos2(437.0, 0.0));
        assert_eq!(crop.size(), egui::vec2(405.0, 720.0));
        assert_eq!(image.data, recording_before);
    }

    #[test]
    fn v0529_physical_monitor_change_preserves_synthetic_markers_in_portrait_safe_area() {
        use egui::{Pos2, RawInput, Rect, vec2};
        // Both monitors display the same 16:9 logical region but have
        // different backing sizes, screen origins and DPI scales.
        for (left, top, pixels, scale) in [
            (0.0, 0.0, [1280, 720], 1.0_f32),
            (80.0, 32.0, [2560, 1440], 2.0_f32),
        ] {
            let rect = Rect::from_min_size(
                Pos2::new(left, top),
                vec2(pixels[0] as f32 / scale, pixels[1] as f32 / scale),
            );
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(scale);
            let result = ctx.run_ui(
                RawInput {
                    screen_rect: Some(rect),
                    ..Default::default()
                },
                |ui| {
                    draw_local_guide(ui.painter(), rect, pixels, ObsSafeArea::Portrait);
                },
            );
            let safe = result
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(shape) if shape.stroke.color == egui::Color32::YELLOW => {
                        Some(shape.rect)
                    }
                    _ => None,
                })
                .unwrap();
            // Independently derived logical bounds are about x=478..802
            // and y=72..648. Odd-pixel centering may differ by <= 0.5 point.
            assert!((safe.min.x - left - 478.0).abs() <= 0.5);
            assert!((safe.max.y - top - 648.0).abs() <= 0.5);
            assert!(safe.contains(Pos2::new(left + 640.0, top + 180.0))); // face reference
            assert!(safe.contains(Pos2::new(left + 640.0, top + 642.0))); // bottom reference
            assert!(!safe.contains(Pos2::new(left + 640.0, top + 650.0))); // negative control
        }
    }

    #[test]
    fn v0521_cinema_crop_cuts_top_and_bottom_and_reports_odd_remainder() {
        use super::super::output_framing::centered_crop;
        assert_eq!(
            centered_crop([1920, 1080], [235, 100]),
            Some(([1920, 817], [0, 131], [0, 132]))
        );
        assert_eq!(
            centered_crop([2560, 720], [235, 100]),
            Some(([1692, 720], [434, 0], [434, 0]))
        );
        assert_eq!(centered_crop([0, 1080], [235, 100]), None);
        assert_eq!(centered_crop([1920, 1080], [0, 100]), None);
        let text =
            crop_description([1920, 1080], ObsSafeArea::Cinema, UiLanguage::English).unwrap();
        assert!(text.contains("0 left / 0 right / 131 top / 132 bottom"));
        assert!(text.contains("No padding"));
    }

    #[test]
    fn v0522_standard_build_explains_local_alternatives_in_english() {
        let text = standard_build_steps(UiLanguage::English).join(" ");
        assert!(
            text.is_ascii()
                && text.contains("private preview")
                && text.contains("Rust local preview")
        );
        assert!(text.contains("does not start recording"));
        assert!(!text.contains("Mac"));
        let text = standard_build_steps(UiLanguage::Japanese).join(" ");
        assert!(text.contains("非公開プレビュー") && text.contains("録画を開始しません"));
    }

    #[test]
    fn v0523_all_page_choices_allow_no_start_command() {
        let ctx = egui::Context::default();
        let screen_rect = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(500.0, 240.0),
        ));
        let mut choice = VideoOutputPage::default();
        let preview_starts = Cell::new(0);
        let recording_starts = Cell::new(0);
        let sender_starts = Cell::new(0);
        let mut areas = None;
        let mut frame = |events| {
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect,
                    events,
                    ..Default::default()
                },
                |ui| {
                    // Exact setup widget; explicit actions are separate and never
                    // called just because the displayed route changed.
                    areas = Some(
                        page_choices(ui, &mut choice, UiLanguage::English).map(|r| r.rect.center()),
                    );
                    for (name, starts) in [
                        ("Explicit preview", &preview_starts),
                        ("Explicit record", &recording_starts),
                        ("Explicit sender start", &sender_starts),
                    ] {
                        if ui.button(name).clicked() {
                            starts.set(starts.get() + 1);
                        }
                    }
                },
            );
            (areas.unwrap(), choice)
        };
        let (center, _) = frame(vec![]);
        for _ in 0..2 {
            frame(vec![]);
        }
        let click = |position| {
            let button = |pressed| egui::Event::PointerButton {
                pos: position,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            };
            vec![
                egui::Event::PointerMoved(position),
                button(true),
                button(false),
            ]
        };
        assert_eq!(frame(click(center[1])).1, VideoOutputPage::RustVideo);
        assert_eq!(frame(click(center[0])).1, VideoOutputPage::ObsWindow);
        assert_eq!(
            [
                preview_starts.get(),
                recording_starts.get(),
                sender_starts.get()
            ],
            [0, 0, 0]
        );
    }

    #[test]
    fn v0524_denied_startup_write_keeps_editor_and_next_launch_values() {
        use super::super::{AppSettings, write_settings_atomically};
        let path = std::env::temp_dir().join(format!(
            "vomora-v0524-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _cleanup = Cleanup(path.clone());
        let previous = br#"{"syphon_enabled_on_start":false,"untouched":"synthetic"}"#;
        write_settings_atomically(&path, previous).unwrap();
        let mut current = false;
        let mut failed = false;
        save_startup_choice(&mut current, &mut failed, true, |enabled| {
            AppSettings::save_syphon_startup_to_path(&path, enabled, |target, candidate| {
                assert_eq!(target, path);
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(candidate).unwrap()["syphon_enabled_on_start"],
                    true
                );
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).to_string())
            })
        });
        assert!(!current && failed);
        assert_eq!(std::fs::read(&path).unwrap(), previous);
        let reload =
            || serde_json::from_slice::<AppSettings>(&std::fs::read(&path).unwrap()).unwrap();
        assert!(!reload().syphon_enabled_on_start);
        assert!(
            startup_save_error(failed, UiLanguage::English)
                .unwrap()
                .contains("previous setting was kept")
        );
        save_startup_choice(&mut current, &mut failed, true, |enabled| {
            AppSettings::save_syphon_startup_to_path(&path, enabled, write_settings_atomically)
        });
        assert!(
            current
                && reload().syphon_enabled_on_start
                && startup_save_error(failed, UiLanguage::English).is_none()
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap()["untouched"],
            "synthetic"
        );
    }
}
