//! The window: its rounded corners, and the size it takes on a screen.

use super::*;

/// Windows 11 squares off a window that has no frame; ask for the usual
/// rounded corners (and the shadow that comes with them) back.
#[cfg(windows)]
pub(super) fn round_corners(hwnd: isize) {
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
    let preference = DWMWCP_ROUND;
    unsafe {
        DwmSetWindowAttribute(
            hwnd as _,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &preference as *const _ as *const _,
            std::mem::size_of_val(&preference) as u32,
        );
    }
}

#[cfg(not(windows))]
pub(super) fn round_corners(_hwnd: isize) {}

/// A work area written as `<width>x<height>`, in points.
pub(super) fn area_named(value: &str) -> Option<[f32; 2]> {
    let (w, h) = value.split_once('x')?;
    Some([w.parse().ok()?, h.parse().ok()?])
}

/// Whether two work areas are one: they are worked out from pixels and a
/// scale, and so not to the last fraction of a point the same each time.
pub(super) fn same_area(a: Option<[f32; 2]>, b: Option<[f32; 2]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => (a[0] - b[0]).abs() < 1.0 && (a[1] - b[1]).abs() < 1.0,
        (None, None) => true,
        _ => false,
    }
}

/// The size the window is to be given, in points, where that is another
/// than the size it has (`now`): locked to `size` or free, on a monitor
/// with `work` room for windows (`None`: not known). `wanted`: the size a
/// free window is to have where there is room for it.
pub(super) fn fit_target(locked: bool, size: WindowSize, work: Option<[f32; 2]>, now: Vec2, wanted: Vec2, maximized: bool) -> Option<Vec2> {
    let target = match locked {
        // Never larger than the screen has room for: a locked window that
        // reaches past the edge cannot be made to fit by hand.
        true => Vec2::from(size.within(work)),
        // Maximized, it is Windows that fits it.
        false if maximized => return None,
        // A free one keeps the size it was dragged to where that fits.
        // Windows does not make it smaller than the smallest it can be
        // dragged to, whatever is asked.
        false => wanted.min(Vec2::from(work?)).max(Vec2::from(MIN_SIZE)),
    };
    // A window that has just been made usually has the size already.
    ((now - target).abs().max_elem() > 1.0).then_some(target)
}

/// The size a free window is to have where there is room for it: the one
/// it had before a monitor without the room made it smaller, as the window
/// remembers it. A window that has just been made remembers nothing, and
/// the one that comes back from the tray is as large as the one that went
/// there, which may be as large as a monitor let it be: for that one,
/// `left_at` is the size the settings have, which is the last a free
/// window was left at by its user. Else the size it has.
pub(super) fn wanted_size(remembered: Option<Vec2>, left_at: Option<[f32; 2]>, now: Vec2) -> Vec2 {
    remembered.or(left_at.map(|size| Vec2::from(size).max(Vec2::from(MIN_SIZE)))).unwrap_or(now)
}

/// What a free window that has the size `now`, and is given `target` if
/// that is another, remembers for as long as it is smaller than `wanted`:
/// see `LauncherApp::made_smaller`.
pub(super) fn smaller_than_wanted(wanted: Vec2, target: Option<Vec2>, now: Vec2) -> Option<(Vec2, Vec2, Vec2)> {
    let given = target.unwrap_or(now);
    ((wanted - given).max_elem() > 1.0).then_some((wanted, given, now))
}

/// The window has no frame to resize it by, so its edges do that themselves.
pub(super) fn window_resize(ctx: &egui::Context) {
    use egui::viewport::ResizeDirection as Dir;
    use egui::CursorIcon as Cursor;
    const EDGE: f32 = 6.0;
    let rect = ctx.screen_rect();
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else { return };
    let west = pos.x < rect.left() + EDGE;
    let east = pos.x > rect.right() - EDGE;
    let north = pos.y < rect.top() + EDGE;
    let south = pos.y > rect.bottom() - EDGE;
    let (dir, cursor) = match (west, east, north, south) {
        (true, _, true, _) => (Dir::NorthWest, Cursor::ResizeNwSe),
        (_, true, true, _) => (Dir::NorthEast, Cursor::ResizeNeSw),
        (true, _, _, true) => (Dir::SouthWest, Cursor::ResizeNeSw),
        (_, true, _, true) => (Dir::SouthEast, Cursor::ResizeNwSe),
        (true, ..) => (Dir::West, Cursor::ResizeHorizontal),
        (_, true, ..) => (Dir::East, Cursor::ResizeHorizontal),
        (_, _, true, _) => (Dir::North, Cursor::ResizeVertical),
        (_, _, _, true) => (Dir::South, Cursor::ResizeVertical),
        _ => return,
    };
    ctx.set_cursor_icon(cursor);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}
