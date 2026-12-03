//! Headless screenshot generator for Cloudwind Shelf using Slint's software renderer.
//!
//! Renders every UI state and theme into `docs/screenshots/shelf/*.png` without needing an OS
//! display server.
//!
//! Usage:
//!   cargo run -p cloudwind-shelf-ui --example screenshots

use std::{
    cell::RefCell,
    fs::{self, File},
    io::BufWriter,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use cloudwind_shelf_core::{
    fake::{FakeShelfApi, FakeStore, CAT_ASSETS, CAT_COLORS, CAT_INSPIRATIONS, CAT_PROMPTS},
    SendProgress, SendState, ShelfApi,
};
use cloudwind_shelf_ui::{ShelfController, ShelfMode, ShelfWindow, ThemeMode};
use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, PlatformError, WindowAdapter,
    },
    ComponentHandle, PhysicalSize, WindowSize,
};

const LOGICAL_W: u32 = 920;
const LOGICAL_H: u32 = 206;
const SCALE: f32 = 2.0;
const PHYS_W: u32 = (LOGICAL_W as f32 * SCALE) as u32;
const PHYS_H: u32 = (LOGICAL_H as f32 * SCALE) as u32;
const PAD_X: u32 = 36;
const PAD_TOP: u32 = 20;
const PAD_BOTTOM: u32 = 36;
const FIXED_NOW: u64 = 1_800_000_000;

thread_local! {
    static CURRENT_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct HeadlessPlatform;

impl Platform for HeadlessPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        win.set_size(WindowSize::Physical(PhysicalSize::new(PHYS_W, PHYS_H)));
        win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
            scale_factor: SCALE,
        });
        CURRENT_WINDOW.with(|slot| *slot.borrow_mut() = Some(win.clone()));
        Ok(win)
    }
}

fn render_window_to_png(path: &Path, light_backdrop: bool) -> anyhow::Result<()> {
    // Advance timers/animations once before rendering.
    slint::platform::update_timers_and_animations();

    let win = CURRENT_WINDOW
        .with(|slot| slot.borrow().clone())
        .expect("headless software window must exist");

    // Ensure full redraw on every capture.
    win.request_redraw();
    let mut panel_buf = vec![
        PremultipliedRgbaColor {
            alpha: 0,
            red: 0,
            green: 0,
            blue: 0,
        };
        (PHYS_W * PHYS_H) as usize
    ];
    win.draw_if_needed(|renderer| {
        renderer.render(&mut panel_buf, PHYS_W as usize);
    });

    // Composite the floating translucent shelf panel over a clean wallpaper backdrop with soft shadow.
    let out_w = PHYS_W + PAD_X * 2;
    let out_h = PHYS_H + PAD_TOP + PAD_BOTTOM;
    let mut out_rgba = vec![0u8; (out_w * out_h * 4) as usize];

    for y in 0..out_h {
        let ny = y as f32 / out_h as f32;
        for x in 0..out_w {
            let nx = x as f32 / out_w as f32;
            let (mut r, mut g, mut b) = if light_backdrop {
                // Soft daylight desktop gradient
                let t = (nx * 0.45 + ny * 0.65).clamp(0.0, 1.0);
                (
                    214.0 + (186.0 - 214.0) * t,
                    224.0 + (206.0 - 224.0) * t,
                    238.0 + (228.0 - 238.0) * t,
                )
            } else {
                // Subtle midnight slate gradient so translucent panel & hairline border pop
                let t = (nx * 0.5 + ny * 0.7).clamp(0.0, 1.0);
                (
                    24.0 + (14.0 - 24.0) * t,
                    30.0 + (18.0 - 30.0) * t,
                    44.0 + (28.0 - 44.0) * t,
                )
            };

            // Subtle ambient drop shadow beneath the floating island
            let sx = x as f32 - PAD_X as f32;
            let sy = y as f32 - (PAD_TOP as f32 + 8.0);
            let dx = if sx < 0.0 {
                -sx
            } else if sx > PHYS_W as f32 {
                sx - PHYS_W as f32
            } else {
                0.0
            };
            let dy = if sy < 0.0 {
                -sy
            } else if sy > PHYS_H as f32 {
                sy - PHYS_H as f32
            } else {
                0.0
            };
            let dist = (dx * dx + dy * dy).sqrt();
            if dist < 26.0 {
                let shadow = (1.0 - dist / 26.0).powi(2) * if light_backdrop { 0.22 } else { 0.48 };
                r *= 1.0 - shadow;
                g *= 1.0 - shadow;
                b *= 1.0 - shadow;
            }

            let idx = ((y * out_w + x) * 4) as usize;
            out_rgba[idx] = r.round().clamp(0.0, 255.0) as u8;
            out_rgba[idx + 1] = g.round().clamp(0.0, 255.0) as u8;
            out_rgba[idx + 2] = b.round().clamp(0.0, 255.0) as u8;
            out_rgba[idx + 3] = 255;
        }
    }

    // Alpha-blend premultiplied panel pixels onto the backdrop
    for y in 0..PHYS_H {
        for x in 0..PHYS_W {
            let p = panel_buf[(y * PHYS_W + x) as usize];
            if p.alpha == 0 {
                continue;
            }
            let ox = x + PAD_X;
            let oy = y + PAD_TOP;
            let idx = ((oy * out_w + ox) * 4) as usize;
            let inv_a = 255u16 - p.alpha as u16;
            let blend = |fg_pm: u8, bg: u8| -> u8 {
                let v = fg_pm as u16 + (bg as u16 * inv_a + 127) / 255;
                v.min(255) as u8
            };
            out_rgba[idx] = blend(p.red, out_rgba[idx]);
            out_rgba[idx + 1] = blend(p.green, out_rgba[idx + 1]);
            out_rgba[idx + 2] = blend(p.blue, out_rgba[idx + 2]);
            out_rgba[idx + 3] = 255;
        }
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = File::create(path)?;
    let w = BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, out_w, out_h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&out_rgba)?;
    println!("Saved {}", path.display());
    Ok(())
}

fn screenshots_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("docs")
        .join("screenshots")
        .join("shelf")
}

fn main() -> anyhow::Result<()> {
    slint::platform::set_platform(Box::new(HeadlessPlatform))
        .expect("install headless software platform");

    let out_dir = screenshots_dir();
    fs::create_dir_all(&out_dir)?;

    let api = Arc::new(FakeShelfApi::with_now(FIXED_NOW));
    let window = ShelfWindow::new()?;
    let ctrl = ShelfController::attach_deterministic(window, api.clone() as Arc<dyn ShelfApi>, FIXED_NOW);
    ctrl.set_reduced_motion(true);
    ctrl.window().show()?;

    // 1. Normal History tab (Dark theme)
    ctrl.set_theme(ThemeMode::Dark);
    ctrl.set_mode(ShelfMode::Normal);
    ctrl.select_tab("history");
    render_window_to_png(&out_dir.join("01_history_dark.png"), false)?;

    // 1b. Mid-scroll History tab (verifying both left & right edge fades)
    ctrl.window().invoke_ensure_card_visible(10);
    render_window_to_png(&out_dir.join("01b_scrolled_fades.png"), false)?;
    ctrl.window().invoke_reset_scroll();

    // 2. Quick Send lane tab (showing TTL countdown badges & all media/file/text/link/color kinds)
    ctrl.select_tab("quick-send");
    render_window_to_png(&out_dir.join("02_quick_send_ttl.png"), false)?;

    // 3. All tab (Grid chip selected)
    ctrl.select_tab("all");
    render_window_to_png(&out_dir.join("03_all_tab.png"), false)?;

    // 4. Favorites tab (Star chip selected)
    ctrl.select_tab("favorites");
    render_window_to_png(&out_dir.join("04_favorites.png"), false)?;

    // 5-8. Every category tab
    ctrl.select_tab(CAT_PROMPTS);
    render_window_to_png(&out_dir.join("05_category_prompts.png"), false)?;

    ctrl.select_tab(CAT_COLORS);
    render_window_to_png(&out_dir.join("06_category_colors.png"), false)?;

    ctrl.select_tab(CAT_ASSETS);
    render_window_to_png(&out_dir.join("07_category_assets.png"), false)?;

    ctrl.select_tab(CAT_INSPIRATIONS);
    render_window_to_png(&out_dir.join("08_category_inspirations.png"), false)?;

    // 9. Search results (Colors from Figma + Links with preview & domain-only fallback from Firefox)
    ctrl.set_search("Figma");
    render_window_to_png(&out_dir.join("09_search_results.png"), false)?;

    ctrl.set_search("Firefox");
    render_window_to_png(&out_dir.join("09b_search_link_fallback.png"), false)?;

    // 10. Search empty state + Empty History state
    ctrl.set_search("nonexistent-query-xyz");
    render_window_to_png(&out_dir.join("10_empty_search.png"), false)?;

    // 11. Hover actions bar on a card
    ctrl.select_tab("history");
    ctrl.set_force_hover_index(Some(1));
    render_window_to_png(&out_dir.join("11_hover_actions.png"), false)?;
    ctrl.set_force_hover_index(None);

    // 12. Category move popup menu open
    ctrl.select_tab("history");
    ctrl.window().set_category_menu_item_id("fake-0007".into());
    ctrl.window().set_category_menu_current_cat("".into());
    ctrl.window().set_category_menu_x(210.0);
    ctrl.window().set_category_menu_open(true);
    render_window_to_png(&out_dir.join("12_category_move_menu.png"), false)?;
    ctrl.window().set_category_menu_open(false);

    // 13. Multi-select (3 cards selected + batch action header pill)
    ctrl.select_tab("history");
    ctrl.select_indices(&[0, 1, 3]);
    render_window_to_png(&out_dir.join("13_multi_select.png"), false)?;
    ctrl.select_indices(&[0]);
    ctrl.select_indices(&[]);

    // 14. Inline "+" Add-category flow
    ctrl.select_tab("history");
    ctrl.window().set_adding_category(true);
    ctrl.window().set_new_category_name("Design Refs".into());
    render_window_to_png(&out_dir.join("14_add_category_flow.png"), false)?;
    ctrl.window().set_adding_category(false);
    ctrl.window().set_new_category_name("".into());

    // 15. Drag mode with online & offline devices
    ctrl.set_mode(ShelfMode::Drag);
    ctrl.window().set_hovered_drop_target(CAT_ASSETS.into());
    render_window_to_png(&out_dir.join("15_drag_mode_devices.png"), false)?;
    ctrl.window().set_hovered_drop_target("".into());

    // 16. Drag mode with NO devices online (disabled Quick Send box with reason)
    let saved_devices = api.devices();
    api.set_devices(vec![]);
    ctrl.refresh();
    ctrl.set_mode(ShelfMode::Drag);
    render_window_to_png(&out_dir.join("16_drag_mode_no_device.png"), false)?;
    api.set_devices(saved_devices);
    ctrl.refresh();

    // 17. Drag mode with Send in progress
    ctrl.set_mode(ShelfMode::Drag);
    let in_progress = SendProgress {
        state: SendState::Sending,
        bytes_sent: 2_280_000,
        bytes_total: 3_670_016,
        items_done: 1,
        items_total: 2,
    };
    ctrl.set_send_progress("Pixel 8", Some(&in_progress));
    render_window_to_png(&out_dir.join("17_send_in_progress.png"), false)?;
    ctrl.set_send_progress("Pixel 8", None);

    // 18. About screen (with AboutSlint widget)
    ctrl.set_mode(ShelfMode::Normal);
    ctrl.window().set_show_about(true);
    render_window_to_png(&out_dir.join("18_about_screen.png"), false)?;
    ctrl.window().set_show_about(false);

    // 19. Light theme (History tab)
    ctrl.set_theme(ThemeMode::Light);
    ctrl.select_tab("history");
    render_window_to_png(&out_dir.join("19_theme_light.png"), true)?;

    // 19b. Light theme in Drag mode (verifying light fades & drop target contrast)
    ctrl.set_mode(ShelfMode::Drag);
    ctrl.window().set_hovered_drop_target(CAT_ASSETS.into());
    render_window_to_png(&out_dir.join("19b_drag_mode_light.png"), true)?;
    ctrl.window().set_hovered_drop_target("".into());
    ctrl.set_mode(ShelfMode::Normal);

    // 20. OLED-Dark theme (History tab — exact ui.html #000000 / #1C1C1E palette)
    ctrl.set_theme(ThemeMode::OledDark);
    ctrl.select_tab("history");
    render_window_to_png(&out_dir.join("20_theme_oled_dark.png"), false)?;

    // 21. Empty shelf state (truly empty store)
    let empty_api = Arc::new(FakeShelfApi::with_store(Arc::new(FakeStore::new()), vec![]));
    let empty_win = ShelfWindow::new()?;
    let empty_ctrl = ShelfController::attach_deterministic(
        empty_win,
        empty_api as Arc<dyn ShelfApi>,
        FIXED_NOW,
    );
    empty_ctrl.set_reduced_motion(true);
    empty_ctrl.set_theme(ThemeMode::Dark);
    empty_ctrl.window().show()?;
    render_window_to_png(&out_dir.join("21_empty_shelf.png"), false)?;

    Ok(())
}
