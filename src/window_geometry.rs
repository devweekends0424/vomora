use bevy::prelude::{IVec2, Query, UVec2, Window};
use bevy::window::Monitor;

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
    monitors: &Query<&Monitor>,
) {
    if let Some([width, height]) = size {
        window.resolution.set_physical_resolution(width, height);
    }
    if let Some([x, y]) = position {
        let position = IVec2::new(x, y);
        if saved_window_position_visible(position, window.resolution.physical_size(), monitors) {
            window.position.set(position);
        }
    }
}
