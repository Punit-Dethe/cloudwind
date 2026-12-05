use std::{mem, ptr};

use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO,
        MONITOR_DEFAULTTOPRIMARY,
    },
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        Shell::{
            SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX,
            APPBARDATA,
        },
        WindowsAndMessaging::{
            GetCursorPos, GetWindowRect, IsWindowVisible, SetWindowPos, SWP_NOACTIVATE,
            SWP_NOZORDER,
        },
    },
};

use super::{hwnd, last_error};
use crate::{
    edge_rect, effective_work_area, monitor_for_point, top_center_rect, Edge, MonitorChoice,
    MonitorMetrics, PlatformError, Point, Rect, Result, ShelfWindowHandle, Size,
};

/// The winit UI is per-monitor DPI aware. Read the destination monitor's DPI before moving,
/// since GetDpiForWindow would still describe the source monitor on a cross-monitor move.
pub(crate) fn place_top_center(
    h: &ShelfWindowHandle,
    size: Size,
    choice: MonitorChoice,
) -> Result<()> {
    let monitor = select_monitor(choice)?;
    let (_, work, scale) = raw_metrics(monitor)?;
    set_rect(h, top_center_rect(work, size, scale))
}

/// Place the notch flush with the display edge, even if the work area has a top app bar.
/// Kept for the spikes and probes; the shelf uses [`place_notch`].
pub fn place_notch_top_center(
    h: &ShelfWindowHandle,
    size: Size,
    choice: MonitorChoice,
) -> Result<()> {
    let monitor = select_monitor(choice)?;
    let (bounds, _, scale) = raw_metrics(monitor)?;
    set_rect(h, top_center_rect(bounds, size, scale))
}

/// The monitor the shelf would open on for `choice`, with its effective work area and scale.
/// Read it first so the UI can size itself for that monitor, then [`place_notch`] there.
pub fn shelf_monitor(choice: MonitorChoice) -> Result<MonitorMetrics> {
    metrics(select_monitor(choice)?)
}

/// Move the shelf canvas (`size` in logical pixels) flush with `edge` of `metrics.work`,
/// centered along it. The canvas is clamped to the work area, so it never covers a taskbar on
/// any edge (docked or auto-hide) and never leaves the screen.
pub fn place_notch(
    h: &ShelfWindowHandle,
    size: Size,
    metrics: &MonitorMetrics,
    edge: Edge,
) -> Result<()> {
    set_rect(h, edge_rect(metrics.work, size, metrics.scale, edge))
}

fn set_rect(h: &ShelfWindowHandle, placed: Rect) -> Result<()> {
    let hwnd = hwnd(h)?;
    if unsafe {
        SetWindowPos(
            hwnd,
            ptr::null_mut(),
            placed.x,
            placed.y,
            placed.width as i32,
            placed.height as i32,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    } == 0
    {
        return Err(last_error("SetWindowPos"));
    }
    Ok(())
}

/// `rcMonitor`, `rcWork` and the effective DPI scale of `monitor`.
fn raw_metrics(monitor: HMONITOR) -> Result<(Rect, Rect, f32)> {
    let mut info = MONITORINFO {
        cbSize: mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return Err(last_error("GetMonitorInfoW"));
    }
    let mut x_dpi = 0;
    let mut y_dpi = 0;
    let status = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x_dpi, &mut y_dpi) };
    if status < 0 {
        return Err(PlatformError::Os {
            op: "GetDpiForMonitor",
            code: status.into(),
        });
    }
    let scale = if x_dpi > 0 { x_dpi as f32 / 96.0 } else { 1.0 };
    Ok((physical_rect(info.rcMonitor), physical_rect(info.rcWork), scale))
}

/// Metrics for `monitor`, with any auto-hide taskbar subtracted from the work area.
pub(crate) fn metrics(monitor: HMONITOR) -> Result<MonitorMetrics> {
    let (bounds, work, scale) = raw_metrics(monitor)?;
    Ok(MonitorMetrics {
        monitor: bounds,
        work: effective_work_area(bounds, work, autohide_bars(bounds)),
        scale,
    })
}

/// Thickness in physical pixels of the auto-hide app bar (normally the taskbar) on each edge of
/// the monitor at `bounds`, as `[top, bottom, left, right]`. `rcWork` does not exclude these.
fn autohide_bars(bounds: Rect) -> [u32; 4] {
    let rect = RECT {
        left: bounds.x,
        top: bounds.y,
        right: (bounds.right()).min(i64::from(i32::MAX)) as i32,
        bottom: (bounds.bottom()).min(i64::from(i32::MAX)) as i32,
    };
    [ABE_TOP, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT].map(|edge| {
        let mut data = APPBARDATA {
            cbSize: mem::size_of::<APPBARDATA>() as u32,
            uEdge: edge,
            rc: rect,
            ..Default::default()
        };
        let bar = unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut data) } as HWND;
        if bar.is_null() || unsafe { IsWindowVisible(bar) } == 0 {
            return 0;
        }
        let mut frame = RECT::default();
        if unsafe { GetWindowRect(bar, &mut frame) } == 0 {
            return 0;
        }
        let frame = physical_rect(frame);
        // A sane bar is a strip; never let a bogus rect eat more than a quarter of the screen.
        if edge == ABE_TOP || edge == ABE_BOTTOM {
            frame.height.min(bounds.height / 4)
        } else {
            frame.width.min(bounds.width / 4)
        }
    })
}

fn select_monitor(choice: MonitorChoice) -> Result<HMONITOR> {
    let point = match choice {
        MonitorChoice::Primary => {
            return Ok(unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) });
        }
        MonitorChoice::UnderCursor => {
            let mut cursor = POINT::default();
            if unsafe { GetCursorPos(&mut cursor) } == 0 {
                // No cursor on a locked session or the secure desktop (ERROR_ACCESS_DENIED).
                return select_monitor(MonitorChoice::Primary);
            }
            Point {
                x: cursor.x,
                y: cursor.y,
            }
        }
        MonitorChoice::ContainingPoint(point) => point,
    };
    let mut monitors: Vec<(HMONITOR, Rect)> = Vec::new();
    if unsafe {
        EnumDisplayMonitors(
            ptr::null_mut(),
            ptr::null(),
            Some(collect_monitor),
            (&raw mut monitors) as LPARAM,
        )
    } == 0
    {
        return Err(last_error("EnumDisplayMonitors"));
    }
    let rects: Vec<_> = monitors.iter().map(|(_, rect)| *rect).collect();
    monitor_for_point(&rects, point)
        .map(|index| monitors[index].0)
        .ok_or(PlatformError::Unsupported(
            "placing a shelf without a display",
        ))
}

unsafe extern "system" fn collect_monitor(
    monitor: HMONITOR,
    _: HDC,
    bounds: *mut RECT,
    data: LPARAM,
) -> i32 {
    let monitors = unsafe { &mut *(data as *mut Vec<(HMONITOR, Rect)>) };
    monitors.push((monitor, physical_rect(unsafe { *bounds })));
    1
}

fn physical_rect(rect: RECT) -> Rect {
    Rect::new(
        rect.left,
        rect.top,
        rect.right.abs_diff(rect.left),
        rect.bottom.abs_diff(rect.top),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_primary_metrics_are_sane() {
        let m = shelf_monitor(MonitorChoice::Primary).expect("primary monitor");
        assert!(m.scale >= 1.0 && m.scale <= 5.0, "{m:?}");
        assert!(m.work.width > 0 && m.work.height > 0);
        assert!(m.work.x >= m.monitor.x && m.work.y >= m.monitor.y);
        assert!(m.work.right() <= m.monitor.right() && m.work.bottom() <= m.monitor.bottom());
    }
}
