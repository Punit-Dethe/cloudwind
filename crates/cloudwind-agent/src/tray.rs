//! Native system tray icon (Windows). Degrades cleanly on non-Windows platforms.

use std::sync::Arc;

use anyhow::Result;

use crate::runtime::Runtime;

#[cfg(windows)]
pub fn run(runtime: Arc<Runtime>, has_ui: bool) -> Result<()> {
    use tray_icon::{
        menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
        Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
    };
    use windows_sys::Win32::{
        System::Threading::GetCurrentThreadId,
        UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, PostQuitMessage, TranslateMessage, MSG,
        },
    };

    use crate::desktop_launch::open_desktop_or_browser;

    let menu = Menu::new();
    let item_open = MenuItem::new("Open Cloudwind", has_ui, None);
    #[cfg(feature = "shelf")]
    let item_shelf = MenuItem::new("Open shelf", runtime.shelf_ui.get().is_some(), None);
    let item_send = MenuItem::new("Send…", has_ui, None);
    let item_quit = MenuItem::new("Quit", true, None);

    menu.append(&item_open)?;
    #[cfg(feature = "shelf")]
    menu.append(&item_shelf)?;
    menu.append(&item_send)?;
    menu.append(&PredefinedMenuItem::separator())?;
    menu.append(&item_quit)?;

    let id_open = item_open.id().clone();
    #[cfg(feature = "shelf")]
    let id_shelf = item_shelf.id().clone();
    let id_send = item_send.id().clone();
    let id_quit = item_quit.id().clone();

    runtime.register_tray_thread(unsafe { GetCurrentThreadId() });

    let (rgba, w, h) = make_icon_rgba();
    let icon = Icon::from_rgba(rgba, w, h)?;

    let _tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Cloudwind")
        .with_icon(icon)
        .build()?;
    crate::runtime::trim_memory();

    let rt_menu = runtime.clone();
    #[cfg(feature = "shelf")]
    let slint_loop = runtime.shelf_ui.get().is_some();
    MenuEvent::set_event_handler(Some(Arc::new(move |ev: MenuEvent| {
        #[cfg(feature = "shelf")]
        if ev.id == id_shelf {
            if rt_menu.with_shelf_settings(|s| s.enabled) {
                if let Some(ui) = rt_menu.shelf_ui.get() {
                    ui.toggle();
                }
            }
            return;
        }
        if ev.id == id_open {
            if has_ui {
                open_desktop_or_browser(&rt_menu.ui_url, Some("library"));
            }
        } else if ev.id == id_send {
            if has_ui {
                open_desktop_or_browser(&rt_menu.ui_url, Some("send"));
            }
        } else if ev.id == id_quit {
            rt_menu.request_shutdown();
            #[cfg(feature = "shelf")]
            if slint_loop {
                let _ = cloudwind_shelf_ui::slint::quit_event_loop();
                return;
            }
            unsafe { PostQuitMessage(0) };
        }
    })));

    let rt_click = runtime.clone();
    TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = ev
        {
            if has_ui {
                open_desktop_or_browser(&rt_click.ui_url, Some("library"));
            }
        }
    }));

    #[cfg(feature = "shelf")]
    if slint_loop {
        use cloudwind_shelf_ui::slint;

        // Quit when shutdown is requested from another thread (web UI, Ctrl+C). The watcher
        // stays registered until the process exits; quitting twice is harmless.
        let watched = Arc::downgrade(&runtime);
        runtime.watch_settings(move || {
            let Some(runtime) = watched.upgrade() else {
                return false;
            };
            if runtime.is_shutdown() {
                let _ = slint::quit_event_loop();
            }
            true
        });
        // Catch a request made before the loop started (starting the loop clears a quit).
        let early = runtime.clone();
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            if early.is_shutdown() {
                let _ = slint::quit_event_loop();
            }
        });
        return Ok(slint::run_event_loop_until_quit()?);
    }

    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            let _ = runtime.take_tray_autostart_dirty();
            if runtime.is_shutdown() {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn run(runtime: Arc<Runtime>, _has_ui: bool) -> Result<()> {
    // Non-Windows platforms run headless until terminated.
    while !runtime.is_shutdown() {
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Ok(())
}

/// Generate a crisp 32x32 RGBA Cloudwind tray icon (rounded blue badge + white cloud)
/// so the binary stays 100% self-contained with no external asset files.
#[cfg(windows)]
fn make_icon_rgba() -> (Vec<u8>, u32, u32) {
    const SIZE: usize = 32;
    let mut buf = vec![0u8; SIZE * SIZE * 4];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;

            // Rounded-square background: center (16, 16), half-size 14.5, corner radius 7.
            let bx = (fx - 16.0).abs() - 7.5;
            let by = (fy - 16.0).abs() - 7.5;
            let bg_dist = (bx.max(0.0).hypot(by.max(0.0)) + bx.max(by).min(0.0)) - 7.0;
            let bg_alpha = (0.5 - bg_dist).clamp(0.0, 1.0);

            // Cloud silhouette: union of 3 circles + flat base pill.
            let c1 = (fx - 15.0).hypot(fy - 14.5) - 5.4;
            let c2 = (fx - 10.2).hypot(fy - 18.0) - 4.0;
            let c3 = (fx - 21.0).hypot(fy - 17.6) - 4.4;
            let rx = (fx - 15.8).abs() - 5.4;
            let ry = (fy - 19.6).abs() - 2.4;
            let rect = rx.max(0.0).hypot(ry.max(0.0)) + rx.max(ry).min(0.0);
            let cloud_dist = c1.min(c2).min(c3).min(rect);
            let cloud_alpha = (0.5 - cloud_dist).clamp(0.0, 1.0);

            // Blend white cloud over Cloudwind blue (#2563EB).
            let r = (37.0 * (1.0 - cloud_alpha) + 255.0 * cloud_alpha) as u8;
            let g = (99.0 * (1.0 - cloud_alpha) + 255.0 * cloud_alpha) as u8;
            let b = (235.0 * (1.0 - cloud_alpha) + 255.0 * cloud_alpha) as u8;
            let a = (bg_alpha * 255.0) as u8;

            let idx = (y * SIZE + x) * 4;
            buf[idx] = r;
            buf[idx + 1] = g;
            buf[idx + 2] = b;
            buf[idx + 3] = a;
        }
    }
    (buf, SIZE as u32, SIZE as u32)
}
