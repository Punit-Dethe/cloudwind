//! Interactive Cloudwind Shelf gallery powered by `FakeShelfApi`.
//!
//! Usage:
//!   cargo run -p cloudwind-shelf-ui --example gallery -- [options]
//!
//! Options:
//!   --theme dark|oled|light   Initial theme (all three render the black notch palette)
//!   --drag                    Start in Drag Mode (drop zone + Quick Send replace the cards)
//!   --drag-hover ID           Drag Mode hovering a target: a tab id (e.g. history or a
//!                             category id), "history-zone" for the dashed zone, or quick-send
//!   --about                   Open About screen on launch
//!   --500                     Seed 500 extra clipboard items to test smooth virtualization
//!   --hover N                 Force the hover overlay on card N (0-based, History tab)
//!   --menu N                  Open the card menu for card N on launch
//!   --keyboard                Show the keyboard focus ring (as after arrow-key navigation)

use std::sync::Arc;

use cloudwind_shelf_core::{fake::FakeShelfApi, Lane, NewItem, Origin, ShelfApi, SourceApp};
use cloudwind_shelf_ui::{ShelfController, ShelfMode, ShelfWindow, ThemeMode};
use slint::ComponentHandle;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let mut theme = ThemeMode::Dark;
    let mut mode = ShelfMode::Normal;
    let mut show_about = false;
    let mut seed_500 = false;
    let mut hover: Option<usize> = None;
    let mut menu: Option<usize> = None;
    let mut keyboard = false;
    let mut drag_hover: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--drag" => mode = ShelfMode::Drag,
            "--about" => show_about = true,
            "--500" => seed_500 = true,
            "--keyboard" => keyboard = true,
            "--drag-hover" => {
                mode = ShelfMode::Drag;
                drag_hover = args.get(i + 1).cloned();
                i += 1;
            }
            "--hover" => {
                hover = args.get(i + 1).and_then(|v| v.parse().ok());
                i += 1;
            }
            "--menu" => {
                menu = args.get(i + 1).and_then(|v| v.parse().ok());
                i += 1;
            }
            "--theme" => {
                if let Some(val) = args.get(i + 1) {
                    theme = match val.as_str() {
                        "light" => ThemeMode::Light,
                        "oled" | "oled-dark" => ThemeMode::OledDark,
                        _ => ThemeMode::Dark,
                    };
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    let api = Arc::new(FakeShelfApi::new());
    if seed_500 {
        let store = api.store();
        let now = cloudwind_shelf_core::now_secs();
        for idx in 0..500u64 {
            let text = format!(
                "Virtualized clipboard entry #{:03} — smooth horizontal scrolling test",
                idx + 1
            );
            let _ = store.insert(NewItem::from_text(
                Lane::Clipboard,
                text,
                Origin::pc(Some(SourceApp {
                    name: "Windows Terminal".into(),
                    key: None,
                    icon_png: None,
                })),
                now.saturating_sub(3600 + idx * 17),
            ));
        }
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        cloudwind_shelf_ui::windows::select_notch_backend()?;
    }
    let window = ShelfWindow::new()?;
    let controller = ShelfController::attach(window, api as Arc<dyn ShelfApi>);
    controller.set_theme(theme);
    controller.set_mode(mode);
    if let Some(target) = &drag_hover {
        // The zone itself reports "history", the same id as the History pill.
        let target = if target == "history-zone" { "history" } else { target.as_str() };
        controller.window().set_hovered_drop_target(target.into());
    }
    if show_about {
        controller.window().set_show_about(true);
    }
    if hover.is_some() {
        controller.set_force_hover_index(hover);
    }
    if keyboard {
        controller.window().set_keyboard_nav(true);
    }
    if let Some(slot) = menu {
        // Anchor just below the card's top-right corner (card stride 160px, 12px panel padding).
        let ui = controller.window();
        let left = (ui.get_shelf_canvas_width() - ui.get_shelf_width()) / 2.0;
        let x = left + 12.0 + slot as f32 * ui.get_card_stride() + 100.0;
        controller
            .window()
            .invoke_open_menu_for_slot(slot as i32, x, 90.0);
    }

    eprintln!(
        "Cloudwind Shelf gallery running. Wheel scrolls cards, right-click a card for its menu, \
         Ctrl+F searches, arrows navigate, Esc closes."
    );
    run_gallery(&controller)
}

#[cfg(not(windows))]
fn run_gallery(controller: &ShelfController) -> anyhow::Result<()> {
    controller.window().run()?;
    Ok(())
}

#[cfg(windows)]
fn run_gallery(controller: &ShelfController) -> anyhow::Result<()> {
    use std::{cell::RefCell, rc::Rc};

    use cloudwind_platform::client_area_animations;
    let ui = controller.window();
    let reduced = !client_area_animations();
    controller.set_reduced_motion(reduced);
    ui.set_layered_preview(true);
    let weak = ui.as_weak();
    let result = Rc::new(RefCell::new(Ok(())));
    let setup_result = result.clone();
    slint::spawn_local(async move {
        if let Some(ui) = weak.upgrade() {
            if let Err(error) = show_notch(&ui, reduced).await {
                *setup_result.borrow_mut() = Err(error);
                let _ = slint::quit_event_loop();
            }
        }
    })?;
    slint::run_event_loop_until_quit()?;
    result.replace(Ok(()))
}

#[cfg(windows)]
async fn show_notch(ui: &ShelfWindow, reduced: bool) -> anyhow::Result<()> {
    use cloudwind_platform::{place_notch_top_center, MonitorChoice, ShelfWindowHandle, Size};
    use cloudwind_shelf_ui::{windows::NotchSurface, NotchMotion};
    use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::SetForegroundWindow};

    let window = ui.window();
    let native = ShelfWindowHandle::from_window(&window.window_handle())?;
    let surface = NotchSurface::attach(ui, &native, |err| eprintln!("{err:#}"))?;
    let close_surface = surface.clone();
    let motion = NotchMotion::new(ui, surface.clone(), move || {
        close_surface.release_buffer();
        let _ = slint::quit_event_loop();
    });
    let close = motion.clone();
    ui.on_request_close(move || close.close());
    let close = motion.clone();
    window.on_close_requested(move || {
        close.close();
        slint::CloseRequestResponse::KeepWindowShown
    });
    place_notch_top_center(
        &native,
        Size {
            width: ui.get_shelf_canvas_width() as u32,
            height: ui.get_shelf_canvas_height() as u32,
        },
        MonitorChoice::UnderCursor,
    )?;
    motion.open(reduced);
    ui.show()?;
    // The standalone gallery is an interactive preview. Follow the launch
    // with an explicit focus request so its keyboard shortcuts work.
    if let Some(hwnd) = native.hwnd() {
        unsafe { SetForegroundWindow(hwnd as HWND) };
    }
    ui.invoke_focus_cards();
    Ok(())
}
