//! Synthetic acceptance controls. No framework load, native sender, or capture.
use super::*;

#[test]
fn v0510_initialization_status_is_typed_distinct_and_metadata_free() {
    let mut control = SyphonOutputControl::default();
    control.set_enabled(true);
    let cases = [
        (StartFailure::FrameworkMissing, "同梱フレームワーク"),
        (StartFailure::FrameworkLoad, "読み込めません"),
        (StartFailure::MetalApi, "Metal API"),
        (StartFailure::MetalBackend, "Metalバックエンド"),
        (StartFailure::ServerInit, "送信サーバー"),
    ];
    let mut statuses = std::collections::BTreeSet::new();
    for (failure, expected) in cases {
        set_start_failure(&control, failure);
        let text = control.status_text();
        assert!(text.starts_with("開始失敗:") && text.contains(expected));
        assert!(!text.contains(['/', '\\']));
        assert!(control.can_retry());
        assert!(statuses.insert(text));
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FixtureSelection {
    NoMatch,
    Ambiguous,
    WrongSource,
    Match,
}

// These IDs are fixture labels, not a claim that OBS exposes a persistent ID.
fn fixture_select(sources: &[(&str, u8)], name: &str, expected: u8) -> FixtureSelection {
    let mut matches = sources.iter().filter(|&&(label, _)| label == name);
    match (matches.next(), matches.next()) {
        (None, _) => FixtureSelection::NoMatch,
        (Some(_), Some(_)) => FixtureSelection::Ambiguous,
        (Some(&(_, id)), None) if id == expected => FixtureSelection::Match,
        (Some(_), None) => FixtureSelection::WrongSource,
    }
}

#[test]
fn v0511_duplicate_sender_names_reject_first_or_last_choice() {
    use FixtureSelection::*;
    let a = ("Same", 1);
    let b = ("Same", 2);
    for providers in [[a, b], [b, a]] {
        assert_eq!(fixture_select(&providers, "Same", 2), Ambiguous);
    }
    assert_eq!(fixture_select(&[a], "Same", 2), WrongSource);
    assert_eq!(fixture_select(&[b], "Same", 2), Match);
    assert_eq!(fixture_select(&[], "Same", 2), NoMatch);
}

#[test]
fn v0512_baseline_fixtures_do_not_claim_actual_hardware_results() {
    let data = include_str!("../../docs/fixtures/syphon-compatibility-synthetic.tsv");
    let mut lines = data.lines();
    assert_eq!(
        lines.next().unwrap(),
        "case_id\tos_class\tgpu_class\treceiver_count\tinit_outcome\tfailure_category\tprovenance"
    );
    let rows: Vec<_> = lines
        .map(|line| line.split('\t').collect::<Vec<_>>())
        .collect();
    assert_eq!(
        rows,
        [
            [
                "fixture-a",
                "macos-fixture-a",
                "metal-fixture",
                "2",
                "initialized",
                "none",
                "synthetic"
            ],
            [
                "fixture-b",
                "macos-fixture-b",
                "non-metal-fixture",
                "0",
                "failed",
                "metal_backend",
                "synthetic"
            ],
        ]
    );
}

fn decode_srgb(byte: u8) -> f64 {
    let x = f64::from(byte) / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

fn encode_srgb(linear: f64) -> u8 {
    let x = linear.clamp(0.0, 1.0);
    let encoded = if x <= 0.0031308 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as u8
}

fn compose_fixture([b, g, r, a]: [u8; 4], matte: u8, premultiplied: bool) -> [u8; 3] {
    let alpha = f64::from(a) / 255.0;
    let background = decode_srgb(matte) * (1.0 - alpha);
    let source_scale = if premultiplied { 1.0 } else { alpha };
    [r, g, b].map(|channel| encode_srgb(decode_srgb(channel) * source_scale + background))
}

fn max_channel_error(actual: [u8; 3], expected: [u8; 3]) -> u8 {
    actual
        .into_iter()
        .zip(expected)
        .map(|(a, b)| a.abs_diff(b))
        .max()
        .unwrap()
}

#[test]
fn v0513_bgra_transparency_reference_reports_black_and_white_error() {
    // BGRA8UnormSrgb: RGB bytes are sRGB; the alpha byte is linear coverage.
    // The app clears to transparent in both passes. The receiver's alpha
    // interpretation is unknown: verify two independent fixture hypotheses.
    let fixtures = [
        ([0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0], [255, 255, 255]),
        (
            [0, 0, 188, 128],
            [0, 0, 255, 128],
            [188, 0, 0],
            [255, 187, 187],
        ),
        ([255, 0, 0, 255], [255, 0, 0, 255], [0, 0, 255], [0, 0, 255]),
    ];
    let mut errors = [0, 0];
    for (premultiplied, straight, black, white) in fixtures {
        for (i, (matte, golden)) in [(0, black), (255, white)].into_iter().enumerate() {
            for (source, premul) in [(premultiplied, true), (straight, false)] {
                errors[i] = errors[i].max(max_channel_error(
                    compose_fixture(source, matte, premul),
                    golden,
                ));
            }
        }
    }
    assert_eq!(errors, [0, 0], "max RGB error on black and white mattes");
    assert_eq!(
        max_channel_error(compose_fixture([0, 0, 188, 128], 0, false), [188, 0, 0]),
        50
    );
    assert!(
        max_channel_error(
            compose_fixture([0, 0, 188, 128], 255, false),
            [255, 187, 187]
        ) > 25
    );
}

fn fixture_image(projection: &Projection, points: &[Vec3]) -> Vec<u8> {
    let (w, h) = (OUTPUT_WIDTH, OUTPUT_HEIGHT);
    let mut image = vec![0; (w * h) as usize];
    for (i, &point) in points.iter().enumerate() {
        let ndc = projection.get_clip_from_view().project_point3(point);
        let x = ((1.0 + ndc.x) * 0.5 * w as f32).round() as usize;
        let y = ((1.0 - ndc.y) * 0.5 * h as f32).round() as usize;
        assert!(x < w as usize && y < h as usize);
        image[y * w as usize + x] = i as u8 + 1;
    }
    image
}

#[test]
fn v0514_syphon_follows_lens_switch_on_match_plane_without_fake_depth_parity() {
    let mut app = App::new();
    let mut control = SyphonOutputControl::default();
    control.set_enabled(true);
    set_status(&control, "fixture", true);
    app.insert_resource(control)
        .init_resource::<Stage>()
        .init_resource::<AvatarViewMode>()
        .init_resource::<Time>()
        .add_systems(Update, sync_syphon_output_camera);
    let main = app
        .world_mut()
        .spawn((
            AvatarMainCamera,
            Camera::default(),
            Transform::default(),
            Projection::Perspective(PerspectiveProjection {
                fov: std::f32::consts::FRAC_PI_2,
                aspect_ratio: 16.0 / 9.0,
                ..default()
            }),
        ))
        .id();
    let output = app
        .world_mut()
        .spawn((
            SyphonOutputCamera,
            Camera::default(),
            Transform::default(),
            Projection::default(),
        ))
        .id();
    let plane = [Vec3::new(4.0, 2.0, -9.0), Vec3::new(-4.0, -2.0, -9.0)];
    let beyond = [Vec3::new(4.0, 2.0, -18.0)];
    let mut reference = vec![0; (OUTPUT_WIDTH * OUTPUT_HEIGHT) as usize];
    // At z=-9, horizontal extent is ±16 and vertical extent ±9.
    // Independently set the two golden pixels in the 1280x720 image.
    reference[280 * 1280 + 800] = 1;
    reference[440 * 1280 + 480] = 2;
    app.update();
    let lens = app.world().get::<Projection>(output).unwrap();
    assert!(matches!(lens, Projection::Perspective(_)));
    assert!(fixture_image(lens, &plane) == reference);
    assert_eq!(fixture_image(lens, &beyond)[320 * 1280 + 720], 1);
    *app.world_mut().get_mut::<Projection>(main).unwrap() =
        Projection::Orthographic(OrthographicProjection {
            area: Rect::new(-16.0, -9.0, 16.0, 9.0),
            ..OrthographicProjection::default_3d()
        });
    app.update();
    let lens = app.world().get::<Projection>(output).unwrap();
    assert!(matches!(lens, Projection::Orthographic(_)));
    assert!(fixture_image(lens, &plane) == reference);
    assert_eq!(fixture_image(lens, &beyond)[280 * 1280 + 800], 1);
}

#[test]
fn v0515_framing_change_excludes_stale_extract_and_uses_same_update_pose() {
    fn same_update_pose(
        mut main: Single<&mut Transform, With<AvatarMainCamera>>,
        mut control: ResMut<SyphonOutputControl>,
    ) {
        let next = !control.whole_cast_framing();
        control.set_whole_cast_framing(next);
        main.translation = Vec3::new(4.0, 2.0, 5.0);
    }
    let mut app = App::new();
    let mut control = SyphonOutputControl::default();
    control.set_enabled(true);
    control.set_whole_cast_framing(true);
    set_status(&control, "fixture", true);
    app.insert_resource(control)
        .init_resource::<Stage>()
        .init_resource::<AvatarViewMode>()
        .init_resource::<Time>()
        .add_systems(
            Update,
            (same_update_pose, sync_syphon_output_camera).chain(),
        );
    app.world_mut().resource_mut::<Stage>().reduce_camera_motion = true;
    app.world_mut().spawn((
        AvatarMainCamera,
        Camera::default(),
        Transform::from_xyz(-3.0, 0.0, 1.0),
        Projection::default(),
    ));
    let output = app
        .world_mut()
        .spawn((
            SyphonOutputCamera,
            Camera::default(),
            Transform::default(),
            Projection::default(),
        ))
        .id();
    app.update();
    let extracted = app.world().resource::<SyphonOutputControl>().clone();
    assert!(extracted.framing_ready(&extracted.fence.lock().unwrap()));
    assert_eq!(
        app.world().get::<Transform>(output).unwrap().translation,
        Vec3::new(4.0, 2.0, 5.0)
    );
    app.update();
    assert!(!extracted.framing_ready(&extracted.fence.lock().unwrap()));
    let current = app.world().resource::<SyphonOutputControl>();
    assert!(current.framing_ready(&current.fence.lock().unwrap()));
}

#[test]
fn v0516_whole_cast_to_shared_has_a_per_frame_speed_cap_and_converges() {
    let mut blend = FramingBlend::default();
    let wide = Transform::from_xyz(0.0, 0.0, 10.0);
    let close = Transform::from_xyz(1.0, 2.0, 1.0).with_rotation(Quat::from_rotation_y(2.0));
    assert_eq!(blend.sample(true, close, wide, false, 0.016, 60), wide);
    let mut current = wide;
    for _ in 0..400 {
        let next = blend.sample(false, current, close, false, 0.016, 60);
        assert!(current.translation.distance(next.translation) <= 3.0 * 0.016 + 0.00001);
        assert!(
            current.rotation.angle_between(next.rotation) <= 60.0_f32.to_radians() * 0.016 + 0.0001
        );
        current = next;
        if current == close {
            break;
        }
    }
    assert_eq!(current, close);
    assert!(!blend.active);
    assert_eq!(blend.sample(true, close, wide, true, 0.0, 60), wide);
}
