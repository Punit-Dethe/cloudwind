use std::{mem, ptr};

use windows_sys::Win32::{
    Foundation::{LPARAM, POINT, RECT},
    Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO,
        MONITOR_DEFAULTTOPRIMARY,
    },
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        WindowsAndMessaging::{GetCursorPos, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER},
    },
};

use super::{hwnd, last_error};
use crate::{
    monitor_for_point, top_center_rect, MonitorChoice, PlatformError, Point, Rect, Result,
    ShelfWindowHandle, Size,
};

/// The winit UI is per-monitor DPI aware. Read the destination monitor's DPI before moving,
/// since GetDpiForWindow would still describe the source monitor on a cross-monitor move.
pub(crate) fn place_top_center(
    h: &ShelfWindowHandle,
    size: Size,
    choice: MonitorChoice,
) -> Result<()> {
    place(h, size, choice, false)
}

/// Place the notch flush with the display edge, even if the work area has a top app bar.
pub fn place_notch_top_center(
    h: &ShelfWindowHandle,
    size: Size,
    choice: MonitorChoice,
) -> Result<()> {
    place(h, size, choice, true)
}

fn place(
    h: &ShelfWindowHandle,
    size: Size,
    choice: MonitorChoice,
    display_edge: bool,
) -> Result<()> {
    let hwnd = hwnd(h)?;
    let monitor = select_monitor(choice)?;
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

    let bounds = if display_edge {
        info.rcMonitor
    } else {
        info.rcWork
    };
    let placed = top_center_rect(physical_rect(bounds), size, x_dpi as f32 / 96.0);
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
