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
    Lane, LinkMeta, NewItem, Origin, SendProgress, SendState, ShelfApi, SourceApp,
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
// The notch host (WP-V1) adds ~16px to the 206px base height; render at that size.
const LOGICAL_H: u32 = 222;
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
    let ctrl =
        ShelfController::attach_deterministic(window, api.clone() as Arc<dyn ShelfApi>, FIXED_NOW);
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

    // 11. Hover overlay (glass scrim + Copy / Star / More) on an image and a text card
    ctrl.select_tab("history");
    ctrl.set_force_hover_index(Some(1));
    render_window_to_png(&out_dir.join("11_hover_actions.png"), false)?;
    ctrl.set_force_hover_index(Some(3));
    render_window_to_png(&out_dir.join("11b_hover_actions_text.png"), false)?;
    ctrl.set_force_hover_index(None);

    // 12. Card menu (right-click / "more") open on the image card, then its category page
    ctrl.select_tab("history");
    ctrl.window().invoke_open_menu_for_slot(1, 250.0, 104.0);
    render_window_to_png(&out_dir.join("12_card_menu.png"), false)?;
    ctrl.window().set_category_menu_page("categories".into());
    render_window_to_png(&out_dir.join("12b_card_menu_categories.png"), false)?;
    ctrl.window().set_category_menu_open(false);
    ctrl.window().set_category_menu_page("main".into());

    // 12c. Menu near the right edge stays inside the window (Quick Send card: Save permanently)
    ctrl.select_tab("quick-send");
    ctrl.window().invoke_open_menu_for_slot(4, 900.0, 60.0);
    render_window_to_png(&out_dir.join("12c_card_menu_edge_quick_send.png"), false)?;
    ctrl.window().set_category_menu_open(false);

    // 13. Search field focused: underline visible (it is hidden until focus)
    ctrl.select_tab("history");
    ctrl.window().invoke_focus_search();
    render_window_to_png(&out_dir.join("13_search_focused.png"), false)?;
    ctrl.window().invoke_focus_cards();

    // 13b. Keyboard focus ring after arrow navigation (no selection UI otherwise)
    ctrl.window().set_keyboard_nav(true);
    render_window_to_png(&out_dir.join("13b_keyboard_focus.png"), false)?;
    ctrl.window().set_keyboard_nav(false);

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

    // 19. Light theme now maps to the same black notch body (on a light wallpaper)
    ctrl.set_theme(ThemeMode::Light);
    ctrl.select_tab("history");
    render_window_to_png(&out_dir.join("19_theme_light_is_black.png"), true)?;
    ctrl.set_theme(ThemeMode::Dark);

    // 20. Link / long-text clamping: titles and URLs wrap to 2-3 lines, then an ellipsis
    {
        let store = api.store();
        let origin = || {
            Origin::pc(Some(SourceApp {
                name: "Firefox".into(),
                icon_png: None,
            }))
        };
        store.insert(NewItem::from_text(
            Lane::Clipboard,
            "Ship the notch shelf: black body, pill tabs, roomy cards, a glass hover bar, \
             a single menu for every action, smooth wheel scrolling and no more selection \
             borders. Long notes like this one must stop after three lines.",
            origin(),
            FIXED_NOW - 40,
        ))?;
        let titled = store.insert(NewItem::from_text(
            Lane::Clipboard,
            "https://www.example.com/design/continuous-corners",
            origin(),
            FIXED_NOW - 30,
        ))?;
        api.fake_store().set_link_meta(
            &titled.id,
            Some(LinkMeta {
                title: Some(
                    "Why continuous corners make every rounded rectangle on screen feel \
                     softer, calmer and more natural"
                        .into(),
                ),
                image: None,
                fetched_at: FIXED_NOW,
            }),
        )?;
        store.insert(NewItem::from_text(
            Lane::Clipboard,
            "https://github.com/slint-ui/slint/blob/master/docs/astro/src/content/docs/reference/elements/text.mdx?plain=1#L120-L188",
            origin(),
            FIXED_NOW - 20,
        ))?;
        store.insert(NewItem::from_text(
            Lane::Clipboard,
            "https://docs.rs/slint",
            origin(),
            FIXED_NOW - 10,
        ))?;
    }
    ctrl.refresh();
    ctrl.select_tab("history");
    render_window_to_png(&out_dir.join("20_link_text_clamp.png"), false)?;

    // 22-24. Real pointer events (not forced state) to verify the interaction fixes.
    {
        use slint::{platform::PointerEventButton, platform::WindowEvent, LogicalPosition};
        let win = ctrl.window().window();
        // Card slot 1 spans x 172..320; cards start ~16px below the tab row at this height.
        let card_y = 94.0 + 56.0;
        win.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(240.0, card_y),
        });
        // Move onto the "more" button of the overlay (top-right of the card).
        win.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(302.0, 94.0 + 18.0),
        });
        render_window_to_png(&out_dir.join("22_pointer_on_overlay_button.png"), false)?;

        // Wheel: three vertical notches scroll the card row horizontally.
        for _ in 0..3 {
            win.dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(240.0, card_y),
                delta_x: 0.0,
                delta_y: -60.0,
            });
        }
        let scrolled = ctrl.window().get_card_scroll_target();
        println!("wheel: card-scroll-target after 3 notches = {scrolled}px");
        assert!(
            scrolled > 200.0,
            "vertical wheel must scroll the cards horizontally"
        );
        render_window_to_png(&out_dir.join("23_wheel_scrolled.png"), false)?;

        // Press-drag on a card (toward bottom-left): fires drag-out, never pans the row.
        let dragged = Rc::new(RefCell::new(String::new()));
        let d = dragged.clone();
        ctrl.window()
            .on_card_drag_started(move |id| *d.borrow_mut() = id.to_string());
        win.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(400.0, card_y),
        });
        win.dispatch_event(WindowEvent::PointerPressed {
            position: LogicalPosition::new(400.0, card_y),
            button: PointerEventButton::Left,
        });
        for step in 1..=10 {
            win.dispatch_event(WindowEvent::PointerMoved {
                position: LogicalPosition::new(
                    400.0 - step as f32 * 20.0,
                    card_y + step as f32 * 3.0,
                ),
            });
        }
        win.dispatch_event(WindowEvent::PointerReleased {
            position: LogicalPosition::new(200.0, card_y + 30.0),
            button: PointerEventButton::Left,
        });
        let after = ctrl.window().get_card_scroll_target();
        println!(
            "drag: started for {:?}, scroll target {scrolled} -> {after}",
            dragged.borrow()
        );
        assert!(
            !dragged.borrow().is_empty(),
            "press-drag must start a drag-out"
        );
        assert_eq!(scrolled, after, "press-drag must not pan the card row");

        // Right-click opens the card menu at the pointer.
        win.dispatch_event(WindowEvent::PointerPressed {
            position: LogicalPosition::new(560.0, card_y),
            button: PointerEventButton::Right,
        });
        win.dispatch_event(WindowEvent::PointerReleased {
            position: LogicalPosition::new(560.0, card_y),
            button: PointerEventButton::Right,
        });
        assert!(
            ctrl.window().get_category_menu_open(),
            "right-click must open the card menu"
        );
        render_window_to_png(&out_dir.join("24_right_click_menu.png"), false)?;
        // Outside click dismisses it.
        win.dispatch_event(WindowEvent::PointerPressed {
            position: LogicalPosition::new(60.0, 30.0),
            button: PointerEventButton::Left,
        });
        win.dispatch_event(WindowEvent::PointerReleased {
            position: LogicalPosition::new(60.0, 30.0),
            button: PointerEventButton::Left,
        });
        assert!(
            !ctrl.window().get_category_menu_open(),
            "outside click must close the menu"
        );
        win.dispatch_event(WindowEvent::PointerExited);
    }

    // 21. Empty shelf state (truly empty store)
    let empty_api = Arc::new(FakeShelfApi::with_store(Arc::new(FakeStore::new()), vec![]));
    let empty_win = ShelfWindow::new()?;
    let empty_ctrl =
        ShelfController::attach_deterministic(empty_win, empty_api as Arc<dyn ShelfApi>, FIXED_NOW);
    empty_ctrl.set_reduced_motion(true);
    empty_ctrl.set_theme(ThemeMode::Dark);
    empty_ctrl.window().show()?;
    render_window_to_png(&out_dir.join("21_empty_shelf.png"), false)?;

    Ok(())
}
