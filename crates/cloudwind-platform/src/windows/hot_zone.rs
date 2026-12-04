use std::{cell::Cell, mem::size_of, sync::OnceLock};

use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
            Gdi::{
                GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HMONITOR, MONITORINFO,
                MONITOR_DEFAULTTONULL,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{
                SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            },
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON},
            Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GetDesktopWindow,
                GetForegroundWindow, GetPhysicalCursorPos, GetShellWindow, GetWindowLongPtrW,
                GetWindowRect, IsIconic, IsZoomed, KillTimer, RegisterClassW,
                SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
                GWLP_USERDATA, HWND_TOPMOST, LWA_ALPHA, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE,
                WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
};

use crate::{
    drag::{drag_strip, foreground_is_fullscreen},
    Edge, PlatformError, Point, Rect, Result, ShelfWindowHandle,
};

use super::{
    drop_target::{register_hot_zone, DropGuardInner},
    ole::{ffi, last_error, os_error},
};

const CLASS_NAME: PCWSTR = w!("CloudwindShelfOleHotZone");
const REFRESH_TIMER: usize = 1;
const REFRESH_MS: u32 = 32;

pub(crate) struct HotZoneInner {
    // Drop order matters: revoke the OLE registration before destroying the native window.
    _target: DropGuardInner,
    window: StripWindow,
}

impl HotZoneInner {
    pub(crate) fn set_below(&self, window: Option<&ShelfWindowHandle>) -> Result<()> {
        let position = &self.window.position;
        let below = match window {
            Some(window) => HWND(super::hwnd(window)?),
            None => HWND_TOPMOST,
        };
        if position.below.replace(below) != below {
            position.refresh(self.window.hwnd)?;
        }
        Ok(())
    }

    pub(crate) fn contains(&self, point: Point) -> bool {
        self.window
            .position
            .shown
            .get()
            .is_some_and(|rect| rect.contains(point))
    }
}

struct StripWindow {
    hwnd: HWND,
    position: Box<Position>,
}

impl Drop for StripWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), REFRESH_TIMER);
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

struct Position {
    edge: Edge,
    thickness: u32,
    shown: Cell<Option<Rect>>,
    below: Cell<HWND>,
    placed_below: Cell<HWND>,
}

impl Position {
    fn refresh(&self, hwnd: HWND) -> Result<()> {
        // Arm the window during a potential drag so an ordinary click at the
        // screen edge still reaches the app underneath. Only OLE can open the shelf.
        let desired = if [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON]
            .into_iter()
            .any(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0)
        {
            let mut cursor = POINT::default();
            unsafe { GetPhysicalCursorPos(&mut cursor) }
                .map_err(os_error("GetPhysicalCursorPos"))?;
            let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONULL) };
            monitor_bounds(monitor)
                .filter(|&bounds| !fullscreen_on(monitor, bounds))
                .and_then(|bounds| drag_strip(bounds, self.edge, self.thickness))
        } else {
            None
        };
        let below = self.below.get();
        if desired == self.shown.get() && (desired.is_none() || below == self.placed_below.get()) {
            return Ok(());
        }
        if trace_enabled() && desired != self.shown.get() {
            eprintln!("Shelf hot-zone strip: {desired:?}");
        }
        if let Some(rect) = desired {
            unsafe {
                SetWindowPos(
                    hwnd,
                    Some(below),
                    rect.x,
                    rect.y,
                    rect.width as i32,
                    rect.height as i32,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )
            }
            .map_err(os_error("SetWindowPos(hot zone)"))?;
            self.placed_below.set(below);
        } else {
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        self.shown.set(desired);
        Ok(())
    }
}

pub(crate) fn create_hot_zone(
    edge: Edge,
    thickness_px: u32,
    callback: Box<dyn Fn() + Send>,
) -> Result<HotZoneInner> {
    let _dpi = DpiContext::physical()?;
    let instance = HINSTANCE(
        unsafe { GetModuleHandleW(None) }
            .map_err(os_error("GetModuleHandleW"))?
            .0,
    );
    register_class(instance)?;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            CLASS_NAME,
            CLASS_NAME,
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .map_err(os_error("CreateWindowExW(hot zone)"))?;
    let window = StripWindow {
        hwnd,
        position: Box::new(Position {
            edge,
            thickness: thickness_px,
            shown: Cell::new(None),
            below: Cell::new(HWND_TOPMOST),
            placed_below: Cell::new(HWND_TOPMOST),
        }),
    };
    unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA) }
        .map_err(os_error("SetLayeredWindowAttributes(hot zone)"))?;
    let target = register_hot_zone(
        hwnd,
        Box::new(move |point| {
            // Recheck at entry in case the fullscreen window or monitor changed before the timer ran.
            let cursor = POINT {
                x: point.x,
                y: point.y,
            };
            let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONULL) };
            let accepted = monitor_bounds(monitor).is_some_and(|bounds| {
                !fullscreen_on(monitor, bounds)
                    && drag_strip(bounds, edge, thickness_px)
                        .is_some_and(|rect| rect.contains(point))
            });
            if trace_enabled() {
                eprintln!("Shelf hot-zone DragEnter at {point:?}: accepted={accepted}");
            }
            if accepted {
                callback();
            }
        }),
    )?;
    let ptr = std::ptr::from_ref(window.position.as_ref()) as isize;
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr) };
    if unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } != ptr {
        return Err(last_error("SetWindowLongPtrW(hot zone)"));
    }
    if unsafe { SetTimer(Some(hwnd), REFRESH_TIMER, REFRESH_MS, None) } == 0 {
        return Err(last_error("SetTimer(hot zone)"));
    }
    window.position.refresh(hwnd)?;
    Ok(HotZoneInner {
        _target: target,
        window,
    })
}

fn register_class(instance: HINSTANCE) -> Result<()> {
    static REGISTERED: OnceLock<std::result::Result<(), u32>> = OnceLock::new();
    let result = REGISTERED.get_or_init(|| unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::Win32::Foundation::GetLastError().0);
        }
        Ok(())
    });
    result.map_err(|code| PlatformError::Os {
        op: "RegisterClassW(hot zone)",
        code: i64::from(code),
    })
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER && wp.0 == REFRESH_TIMER {
        return ffi(
            || LRESULT(0),
            || {
                let position = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Position;
                // The guard owns this allocation and clears GWLP_USERDATA before destroying it.
                if let Some(position) = unsafe { position.as_ref() } {
                    let _ = position.refresh(hwnd);
                }
                LRESULT(0)
            },
        );
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn trace_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CLOUDWIND_SHELF_DRAG_TRACE").is_some())
}

fn monitor_bounds(monitor: HMONITOR) -> Option<Rect> {
    if monitor.is_invalid() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(monitor, &mut info) }
        .as_bool()
        .then(|| rect(info.rcMonitor))
}

fn fullscreen_on(monitor: HMONITOR, bounds: Rect) -> bool {
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_invalid()
        || unsafe {
            foreground == GetDesktopWindow()
                || foreground == GetShellWindow()
                || IsIconic(foreground).as_bool()
                || MonitorFromWindow(foreground, MONITOR_DEFAULTTONULL) != monitor
        }
    {
        return false;
    }
    let exclusive = unsafe { SHQueryUserNotificationState() }
        .is_ok_and(|state| state == QUNS_RUNNING_D3D_FULL_SCREEN);
    let mut frame = RECT::default();
    let frame_result = unsafe {
        DwmGetWindowAttribute(
            foreground,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            std::ptr::from_mut(&mut frame).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if frame_result.is_err() && unsafe { GetWindowRect(foreground, &mut frame) }.is_err() {
        return exclusive;
    }
    foreground_is_fullscreen(
        bounds,
        rect(frame),
        unsafe { IsZoomed(foreground) }.as_bool(),
        exclusive,
    )
}

fn rect(raw: RECT) -> Rect {
    Rect::new(
        raw.left,
        raw.top,
        u32::try_from(i64::from(raw.right) - i64::from(raw.left)).unwrap_or(0),
        u32::try_from(i64::from(raw.bottom) - i64::from(raw.top)).unwrap_or(0),
    )
}

struct DpiContext(DPI_AWARENESS_CONTEXT);

impl DpiContext {
    fn physical() -> Result<Self> {
        let old =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if old.is_invalid() {
            return Err(last_error("SetThreadDpiAwarenessContext"));
        }
        Ok(Self(old))
    }
}

impl Drop for DpiContext {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}
