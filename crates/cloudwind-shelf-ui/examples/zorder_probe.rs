//! Z-order probe for the native Win32 shelf window (Windows only).
//!
//! Creates its own competitor windows (a normal window over the shelf area, a borderless
//! monitor-sized popup, and another always-on-top window), shows the shelf the way the agent
//! does, and checks that the shelf is above all of them with `GetWindow` and `WindowFromPoint`.
//! It never moves the mouse and never activates a window, so it does not take focus from the
//! user's apps. Exits non-zero if a check fails.
//!
//! Usage:
//!   cargo run -p cloudwind-shelf-ui --example zorder_probe

#[cfg(not(windows))]
fn main() {
    eprintln!("zorder_probe only runs on Windows");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    probe::run()
}

#[cfg(windows)]
mod probe {
    use std::{cell::Cell, ptr, rc::Rc, sync::Arc, time::Duration};

    use cloudwind_platform::{place_notch_top_center, MonitorChoice, ShelfWindowHandle, Size};
    use cloudwind_shelf_core::fake::FakeShelfApi;
    use cloudwind_shelf_ui::{
        slint::{self, ComponentHandle, Timer},
        windows::{select_notch_backend, NotchSurface},
        ShelfController, ShelfWindow,
    };
    use windows_sys::Win32::{
        Foundation::{HWND, POINT, RECT},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, GetTopWindow, GetWindow,
            GetWindowLongPtrW, GetWindowRect, IsWindowVisible, RegisterClassW, SetWindowPos,
            WindowFromPoint, GWL_EXSTYLE, GW_HWNDNEXT, HWND_TOP, HWND_TOPMOST, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
            WS_OVERLAPPEDWINDOW, WS_POPUP,
        },
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    struct Competitors {
        normal: HWND,
        fullscreen: HWND,
        topmost: HWND,
    }

    fn create_competitors(shelf: RECT) -> Competitors {
        let class = wide("CloudwindZOrderProbe");
        unsafe {
            let hinstance = GetModuleHandleW(ptr::null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(DefWindowProcW),
                hInstance: hinstance,
                lpszClassName: class.as_ptr(),
                hbrBackground: 6 as _, // COLOR_WINDOW + 1
                ..Default::default()
            };
            RegisterClassW(&wc);
            let make = |ex: u32, style: u32, r: RECT, title: &str| {
                let hwnd = CreateWindowExW(
                    ex | WS_EX_TOOLWINDOW,
                    class.as_ptr(),
                    wide(title).as_ptr(),
                    style,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    hinstance,
                    ptr::null(),
                );
                assert!(!hwnd.is_null(), "CreateWindowExW failed");
                hwnd
            };
            let pad = RECT {
                left: shelf.left - 40,
                top: shelf.top,
                right: shelf.right + 40,
                bottom: shelf.bottom + 200,
            };
            let monitor_ish = RECT {
                left: shelf.left - 200,
                top: shelf.top,
                right: shelf.right + 200,
                bottom: shelf.bottom + 400,
            };
            let normal = make(0, WS_OVERLAPPEDWINDOW, pad, "probe normal");
            let fullscreen = make(0, WS_POPUP, monitor_ish, "probe borderless");
            let topmost = make(WS_EX_TOPMOST, WS_POPUP, pad, "probe topmost");
            Competitors {
                normal,
                fullscreen,
                topmost,
            }
        }
    }

    /// Raise every competitor without activating it, as if the user just brought those apps
    /// forward: the normal ones to the top of the normal band, the topmost one to the top of
    /// the topmost band (as another always-on-top app re-asserting itself would).
    fn raise_competitors(c: &Competitors) {
        unsafe {
            for hwnd in [c.normal, c.fullscreen] {
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            SetWindowPos(
                c.topmost,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    fn z_index(target: HWND) -> Option<usize> {
        unsafe {
            let mut hwnd = GetTopWindow(ptr::null_mut());
            let mut i = 0;
            while !hwnd.is_null() {
                if hwnd == target {
                    return Some(i);
                }
                hwnd = GetWindow(hwnd, GW_HWNDNEXT);
                i += 1;
            }
        }
        None
    }

    fn check(shelf: HWND, c: &Competitors, label: &str, failures: &Rc<Cell<u32>>) {
        let shelf_z = z_index(shelf);
        let mut ok = unsafe { IsWindowVisible(shelf) } != 0;
        let topmost =
            unsafe { GetWindowLongPtrW(shelf, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST != 0;
        ok &= topmost;
        let mut report = format!(
            "[{label}] shelf visible={} topmost={topmost} z={shelf_z:?}",
            unsafe { IsWindowVisible(shelf) } != 0
        );
        for (name, hwnd) in [
            ("normal", c.normal),
            ("borderless", c.fullscreen),
            ("topmost", c.topmost),
        ] {
            let z = z_index(hwnd);
            let above = matches!((shelf_z, z), (Some(s), Some(o)) if s < o);
            ok &= above;
            report.push_str(&format!(" {name}={z:?}{}", if above { "" } else { "(ABOVE SHELF)" }));
        }
        let mut rect = RECT::default();
        unsafe { GetWindowRect(shelf, &mut rect) };
        // Upper middle of the panel: opaque in every layout.
        let point = POINT {
            x: (rect.left + rect.right) / 2,
            y: rect.top + 30,
        };
        let hit = unsafe { WindowFromPoint(point) };
        let hit_ok = hit == shelf;
        ok &= hit_ok;
        report.push_str(&format!(" WindowFromPoint=shelf:{hit_ok}"));
        println!("{} {report}", if ok { "PASS" } else { "FAIL" });
        if !ok {
            failures.set(failures.get() + 1);
        }
    }

    pub fn run() -> anyhow::Result<()> {
        select_notch_backend()?;
        let ui = ShelfWindow::new()?;
        ui.window().set_size(slint::LogicalSize::new(
            ui.get_shelf_canvas_width(),
            ui.get_shelf_canvas_height(),
        ));
        ui.set_native_host(true);
        let native = ShelfWindowHandle::from_window(&ui.window().window_handle())?;
        let surface = NotchSurface::attach(&ui, &native, |e| eprintln!("render error: {e:#}"))?;
        let controller = ShelfController::attach(ui, Arc::new(FakeShelfApi::new()));
        let shelf = native.hwnd().expect("Win32 HWND") as HWND;
        place_notch_top_center(
            &native,
            Size {
                width: controller.window().get_shelf_canvas_width() as u32,
                height: controller.window().get_shelf_canvas_height() as u32,
            },
            MonitorChoice::UnderCursor,
        )?;
        let mut rect = RECT::default();
        unsafe { GetWindowRect(shelf, &mut rect) };

        // The shelf HWND exists (created at startup like the agent's) before the other apps
        // come forward.
        let competitors = Rc::new(create_competitors(rect));
        raise_competitors(&competitors);

        let failures = Rc::new(Cell::new(0u32));
        let controller = Rc::new(controller);
        controller.resume();
        controller.window().show()?;

        let step = Rc::new(Cell::new(0u32));
        let timer = Timer::default();
        {
            let (controller, surface, competitors, failures, step) = (
                controller.clone(),
                surface.clone(),
                competitors.clone(),
                failures.clone(),
                step.clone(),
            );
            timer.start(
                slint::TimerMode::Repeated,
                Duration::from_millis(150),
                move || {
                    let n = step.get();
                    step.set(n + 1);
                    match n {
                        0 => check(shelf, &competitors, "first show", &failures),
                        1 => {
                            let _ = controller.window().hide();
                            raise_competitors(&competitors);
                        }
                        2 => {
                            let _ = controller.window().show();
                        }
                        3 => check(shelf, &competitors, "re-show after others raised", &failures),
                        4 => {
                            // Another always-on-top window re-asserts itself while the shelf
                            // is already open; re-opening (hover/hotkey) must raise it again.
                            raise_competitors(&competitors);
                            surface.raise();
                        }
                        5 => check(shelf, &competitors, "show while already visible", &failures),
                        _ => {
                            let _ = slint::quit_event_loop();
                        }
                    }
                },
            );
        }
        slint::run_event_loop_until_quit()?;
        unsafe {
            DestroyWindow(competitors.normal);
            DestroyWindow(competitors.fullscreen);
            DestroyWindow(competitors.topmost);
        }
        if failures.get() > 0 {
            anyhow::bail!("{} z-order check(s) failed", failures.get());
        }
        println!("all z-order checks passed");
        Ok(())
    }
}
