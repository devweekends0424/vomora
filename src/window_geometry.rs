use bevy::prelude::{Entity, Has, IVec2, Query, UVec2, Window};
use bevy::window::{Monitor, MonitorSelection, PrimaryMonitor, WindowPosition};

pub(super) fn normalize_saved_window_position(position: Option<[i32; 2]>) -> Option<[i32; 2]> {
    position.filter(|[x, y]| (-65_536..=65_536).contains(x) && (-65_536..=65_536).contains(y))
}

pub(super) fn normalize_saved_window_size(
    size: Option<[u32; 2]>,
    minimum: [u32; 2],
    maximum: [u32; 2],
) -> Option<[u32; 2]> {
    size.filter(|[width, height]| {
        (minimum[0]..=maximum[0]).contains(width) && (minimum[1]..=maximum[1]).contains(height)
    })
}

pub(super) fn window_rect_visible_on_monitor(
    position: IVec2,
    size: UVec2,
    monitor_position: IVec2,
    monitor_size: UVec2,
) -> bool {
    let left = i64::from(position.x);
    let top = i64::from(position.y);
    let right = left + i64::from(size.x);
    let bottom = top + i64::from(size.y);
    let monitor_left = i64::from(monitor_position.x);
    let monitor_top = i64::from(monitor_position.y);
    let monitor_right = monitor_left + i64::from(monitor_size.x);
    let monitor_bottom = monitor_top + i64::from(monitor_size.y);
    let visible_width = right.min(monitor_right) - left.max(monitor_left);
    let visible_height = bottom.min(monitor_bottom) - top.max(monitor_top);
    visible_width >= i64::from(size.x.min(240)) && visible_height >= i64::from(size.y.min(160))
}

fn saved_window_position_visible(position: IVec2, size: UVec2, monitors: &Query<&Monitor>) -> bool {
    monitors.iter().any(|monitor| {
        window_rect_visible_on_monitor(
            position,
            size,
            monitor.physical_position,
            UVec2::new(monitor.physical_width, monitor.physical_height),
        )
    })
}

pub(super) fn restore_saved_window_geometry(
    window: &mut Window,
    position: Option<[i32; 2]>,
    size: Option<[u32; 2]>,
    logical_size: Option<[u32; 2]>,
    monitors: &Query<&Monitor>,
) {
    restore_window_size(window, size, logical_size);
    if let Some([x, y]) = position {
        let position = IVec2::new(x, y);
        if saved_window_position_visible(position, window.resolution.physical_size(), monitors) {
            window.position.set(position);
        }
    }
}

fn restore_window_size(window: &mut Window, legacy_physical_size: Option<[u32; 2]>, logical_size: Option<[u32; 2]>) {
    if let Some([width, height]) = logical_size {
        window.resolution.set(width as f32, height as f32);
    } else if let Some([width, height]) = legacy_physical_size {
        window.resolution.set_physical_resolution(width, height);
    }
}

pub(super) fn saved_logical_window_size(window: &Window, min: [u32; 2], max: [u32; 2]) -> Option<[u32; 2]> {
    normalize_saved_window_size(Some([window.resolution.width().round() as u32, window.resolution.height().round() as u32]), min, max)
}

#[test]
fn v0950_logical_window_size_is_stable_across_two_scale_factors() {
    let mut source = Window::default();
    source.resolution.set_scale_factor(2.0);
    source.resolution.set_physical_resolution(1280, 960);
    let logical = saved_logical_window_size(&source, [360, 260], [4096, 3072]);
    assert_eq!(logical, Some([640, 480]));
    for (scale, size) in [(1.0, UVec2::new(640, 480)), (2.0, UVec2::new(1280, 960))] {
        let mut target = Window::default();
        target.resolution.set_scale_factor(scale);
        restore_window_size(&mut target, Some([1280, 960]), logical);
        assert_eq!(target.resolution.physical_size(), size);
        assert_eq!(saved_logical_window_size(&target, [360, 260], [4096, 3072]), logical);
    }
    let mut legacy = Window::default();
    restore_window_size(&mut legacy, Some([1280, 960]), None);
    assert_eq!(legacy.resolution.physical_size(), UVec2::new(1280, 960));
}

#[derive(Clone, Copy)]
pub(super) struct MonitorArea {
    pub id: Entity,
    pub origin: IVec2,
    pub size: UVec2,
    pub primary: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct WindowAnchor { monitor: Entity, offset: [i64; 2] }

pub(super) fn monitor_areas(monitors: &Query<(Entity, &Monitor, Has<PrimaryMonitor>)>) -> Vec<MonitorArea> {
    monitors.iter().map(|(id, m, primary)| MonitorArea {
        id, primary, origin: m.physical_position, size: m.physical_size(),
    }).collect()
}

pub(super) fn capture_window_anchor(position: IVec2, size: UVec2, monitors: &[MonitorArea]) -> Option<WindowAnchor> {
    let chosen = monitors.iter().filter(|m| window_rect_visible_on_monitor(position, size, m.origin, m.size))
        .min_by_key(|m| {
            let x = i64::from(position.x) - i64::from(m.origin.x);
            let y = i64::from(position.y) - i64::from(m.origin.y);
            let outside = !(0..i64::from(m.size.x)).contains(&x) || !(0..i64::from(m.size.y)).contains(&y);
            (outside, x.unsigned_abs().saturating_add(y.unsigned_abs()), !m.primary, m.id)
        })?;
    Some(WindowAnchor { monitor: chosen.id, offset: [
        i64::from(position.x) - i64::from(chosen.origin.x),
        i64::from(position.y) - i64::from(chosen.origin.y),
    ] })
}

pub(super) fn recovered_window_position(anchor: Option<WindowAnchor>, size: UVec2, monitors: &[MonitorArea]) -> Option<IVec2> {
    let known = anchor.and_then(|a| monitors.iter().find(|m| m.id == a.monitor && m.size.x > 0 && m.size.y > 0));
    let monitor = known.or_else(|| monitors.iter().filter(|m| m.size.x > 0 && m.size.y > 0)
        .min_by_key(|m| (!m.primary, m.origin.x, m.origin.y, m.id)))?;
    let max = monitor.size.saturating_sub(size);
    let offset = anchor.filter(|_| known.is_some()).map_or([i64::from(max.x / 2), i64::from(max.y / 2)], |a| a.offset);
    let axis = |origin: i32, requested: i64, bound: u32| -> i32 {
        (i64::from(origin) + requested.clamp(0, i64::from(bound)))
            .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
    };
    Some(IVec2::new(axis(monitor.origin.x, offset[0], max.x), axis(monitor.origin.y, offset[1], max.y)))
}

pub(super) fn recover_detached_window(window: &mut Window, anchor: Option<WindowAnchor>, monitors: &[MonitorArea]) {
    window.position = recovered_window_position(anchor, window.resolution.physical_size(), monitors)
        .map_or(WindowPosition::Centered(MonitorSelection::Primary), WindowPosition::At);
}

#[cfg(test)]
mod position_tests {
    use super::*;

    #[test]
    fn v0948_offscreen_and_extreme_coordinates_recover_into_primary() {
        let mut world = bevy::prelude::World::new();
        let m = MonitorArea { id: world.spawn_empty().id(), origin: IVec2::new(-1900, 50),
            size: UVec2::new(1600, 900), primary: true };
        let layout = [m];
        let size = UVec2::new(600, 400);
        let invalid = WindowAnchor { monitor: m.id, offset: [i64::MIN, i64::MAX] };
        assert_eq!(recovered_window_position(Some(invalid), size, &layout), Some(IVec2::new(-1900, 550)));
        assert_eq!(capture_window_anchor(IVec2::new(i32::MAX, i32::MIN), size, &layout), None);
        assert_eq!(recovered_window_position(None, size, &layout), Some(IVec2::new(-1400, 300)));
        assert_eq!(recovered_window_position(None, size, &[]), None);
    }

    #[test]
    fn v0949_display_swap_preserves_monitor_identity_then_falls_back() {
        let mut world = bevy::prelude::World::new();
        let left_id = world.spawn_empty().id();
        let right_id = world.spawn_empty().id();
        let size = UVec2::new(600, 400);
        let mut a = MonitorArea { id: left_id, origin: IVec2::ZERO, size: UVec2::new(1200, 800), primary: true };
        let mut b = MonitorArea { id: right_id, origin: IVec2::new(1200, 0), size: a.size, primary: false };
        let saved = capture_window_anchor(IVec2::new(1330, 60), size, &[a, b]).unwrap();
        std::mem::swap(&mut a.origin, &mut b.origin);
        assert_eq!(recovered_window_position(Some(saved), size, &[b, a]), Some(IVec2::new(130, 60)));
        assert_eq!(recovered_window_position(Some(saved), size, &[a]), Some(IVec2::new(1500, 200)));
    }
}
