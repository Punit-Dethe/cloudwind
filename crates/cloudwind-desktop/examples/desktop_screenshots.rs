//! Headless screenshot generator for `cloudwind-desktop` (Send, Devices, Settings)
//! using Slint's software renderer.
//!
//! Renders realistic fake data into `docs/screenshots/desktop/*.png` without needing an OS
//! display server.
//!
//! Usage:
//!   cargo run -p cloudwind-desktop --example desktop_screenshots

use std::{
    cell::RefCell,
    fs::{self, File},
    io::BufWriter,
    path::{Path, PathBuf},
    rc::Rc,
};

use qrcode::{Color, QrCode};
use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
        Platform, PlatformError, WindowAdapter,
    },
    ComponentHandle, Image, LogicalSize, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel,
};

slint::include_modules!();

const SCALE: f32 = 2.0;

thread_local! {
    static CURRENT_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct HeadlessPlatform;

impl Platform for HeadlessPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
            scale_factor: SCALE,
        });
        CURRENT_WINDOW.with(|slot| *slot.borrow_mut() = Some(win.clone()));
        Ok(win)
    }
}

fn render_qr_image(payload: &str, scale: usize) -> Image {
    let code = QrCode::new(payload.as_bytes()).expect("qr");
    let width = code.width();
    let quiet = 2usize;
    let total = width + quiet * 2;
    let side = (total * scale) as u32;
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(side, side);
    let pixels = buf.make_mut_slice();
    let white = Rgba8Pixel::new(255, 255, 255, 255);
    let black = Rgba8Pixel::new(10, 10, 12, 255);
    pixels.fill(white);
    for my in 0..width {
        for mx in 0..width {
            if code[(mx, my)] == Color::Dark {
                let x0 = (mx + quiet) * scale;
                let y0 = (my + quiet) * scale;
                for dy in 0..scale {
                    let row = (y0 + dy) * (side as usize);
                    for dx in 0..scale {
                        pixels[row + x0 + dx] = black;
                    }
                }
            }
        }
    }
    Image::from_rgba8(buf)
}

fn render_window_to_png(window: &MainWindow, width: f32, height: f32, path: &Path) -> anyhow::Result<()> {
    window.window().set_size(LogicalSize::new(width, height));
    slint::platform::update_timers_and_animations();

    let win = CURRENT_WINDOW
        .with(|slot| slot.borrow().clone())
        .expect("headless software window");
    let size = win.size();
    win.request_redraw();
    let mut buf = vec![
        PremultipliedRgbaColor {
            alpha: 0,
            red: 0,
            green: 0,
            blue: 0,
        };
        (size.width * size.height) as usize
    ];
    win.draw_if_needed(|renderer| {
        renderer.render(&mut buf, size.width as usize);
    });

    let mut rgba = vec![0u8; (size.width * size.height * 4) as usize];
    for (i, p) in buf.iter().enumerate() {
        let idx = i * 4;
        rgba[idx] = p.red;
        rgba[idx + 1] = p.green;
        rgba[idx + 2] = p.blue;
        rgba[idx + 3] = 255;
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = File::create(path)?;
    let w = BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, size.width, size.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&rgba)?;
    println!("Saved {}", path.display());
    Ok(())
}

fn screenshots_dir() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("docs")
        .join("screenshots")
        .join("desktop")
}

fn populate_send_fake(w: &MainWindow) {
    let s = w.global::<SendState>();
    s.set_localsend_enabled(true);
    s.set_phone_paired(true);
    s.set_targets(ModelRc::new(VecModel::from(vec![
        SendTarget {
            id: "cloudwind-phone".into(),
            name: "Your phone".into(),
            subtitle: "Cloudwind · Online".into(),
            online: true,
            is_phone: true,
            trusted: true,
            can_send: true,
        },
        SendTarget {
            id: "peer-pixel9".into(),
            name: "Pixel 9 Pro".into(),
            subtitle: "LocalSend · Android".into(),
            online: true,
            is_phone: false,
            trusted: true,
            can_send: true,
        },
        SendTarget {
            id: "peer-macbook".into(),
            name: "Studio MacBook".into(),
            subtitle: "LocalSend · macOS".into(),
            online: false,
            is_phone: false,
            trusted: false,
            can_send: false,
        },
    ])));
    s.set_selected_target_id("cloudwind-phone".into());
    s.set_selected_target_name("Your phone".into());
    s.set_selected_target_hint("Online on Wi-Fi".into());
    s.set_has_selected_target(true);

    s.set_incoming_prompts(ModelRc::new(VecModel::from(vec![IncomingPromptView {
        id: 1,
        alias: "iPad Pro".into(),
        summary: "Wants to send 2 files (18.4 MB)".into(),
        files_detail: "wireframes-v4.fig, release-notes.pdf".into(),
        can_always_trust: true,
    }])));

    s.set_outgoing(ModelRc::new(VecModel::from(vec![
        OutgoingItemView {
            id: "out-1".into(),
            channel: "outbox".into(),
            kind_label: "FILE".into(),
            title: "Q4-architecture-deck.pdf".into(),
            target_name: "Your phone".into(),
            size_text: "14.2 MB".into(),
            status_text: "Downloading to phone · 64%".into(),
            status_tone: "sending".into(),
            progress: 0.64,
            can_cancel: true,
            needs_pin: false,
            finished: false,
        },
        OutgoingItemView {
            id: "ls-1".into(),
            channel: "localsend".into(),
            kind_label: "LOCALSEND".into(),
            title: "demo-clip.mp4".into(),
            target_name: "Pixel 9 Pro".into(),
            size_text: "42.8 MB".into(),
            status_text: "Receiver requires a PIN".into(),
            status_tone: "needs_pin".into(),
            progress: 0.0,
            can_cancel: true,
            needs_pin: true,
            finished: false,
        },
    ])));

    s.set_quick_count(2);
    s.set_saved_count(2);
    s.set_received_filter("all".into());
    s.set_received(ModelRc::new(VecModel::from(vec![
        ReceivedItemView {
            id: "drop-1".into(),
            name: "boarding-pass-SFO.pdf".into(),
            size_text: "428.0 KB".into(),
            source_label: "Direct Wi-Fi".into(),
            is_quick: true,
            expiry_text: "22h left".into(),
            age_text: "2 min ago".into(),
        },
        ReceivedItemView {
            id: "drop-2".into(),
            name: "IMG_4821.jpg".into(),
            size_text: "4.6 MB".into(),
            source_label: "LocalSend".into(),
            is_quick: true,
            expiry_text: "18h left".into(),
            age_text: "1 h ago".into(),
        },
        ReceivedItemView {
            id: "drop-3".into(),
            name: "tax-receipt-2026.pdf".into(),
            size_text: "1.1 MB".into(),
            source_label: "Direct Wi-Fi".into(),
            is_quick: false,
            expiry_text: "".into(),
            age_text: "Yesterday".into(),
        },
    ])));
}

fn populate_devices_fake(w: &MainWindow) {
    let d = w.global::<DevicesState>();
    d.set_pc_name("Punit-Workstation".into());
    d.set_pc_default_name("DESKTOP-CLOUDWIND".into());
    d.set_pc_lan_info("192.168.1.42 : 47615".into());
    d.set_pc_fingerprint_short("a9f4c12e…83b70d41".into());

    d.set_phone_name("Pixel 9 Pro".into());
    d.set_phone_paired(true);
    d.set_phone_known(true);
    d.set_phone_online(true);
    d.set_phone_last_seen("Just now".into());
    d.set_phone_channel_note("Direct Wi-Fi ready".into());
    d.set_unpair_supported(true);
    d.set_paired_phones(ModelRc::new(VecModel::from(vec![PairedPhoneView {
        id: "dev-demo1234".into(),
        name: "Pixel 9 Pro".into(),
        reported_name: "Pixel 9 Pro".into(),
        label: "".into(),
        legacy: false,
        online: true,
        last_seen: "Just now".into(),
    }])));

    let sample_code = "cloudwind://pair/eyJ2IjoxLCJrZXkiOiJkZW1vLXBhaXJpbmcta2V5IiwicG9ydCI6NDc2MTV9";
    d.set_pair_panel_open(true);
    d.set_pair_available(true);
    d.set_pair_code(sample_code.into());
    d.set_pair_qr(render_qr_image(sample_code, 4));
    d.set_pair_error("".into());

    d.set_shelf_available(true);
    d.set_localsend_enabled(true);
    d.set_localsend_pin_set(true);
    d.set_nearby_peers(ModelRc::new(VecModel::from(vec![
        NearbyPeerView {
            id: "fp1".into(),
            alias: "Pixel 9 Pro".into(),
            detail: "mobile · Google Pixel 9 Pro".into(),
            online: true,
            trusted: true,
        },
        NearbyPeerView {
            id: "fp2".into(),
            alias: "iPad Pro".into(),
            detail: "mobile · Apple iPadOS".into(),
            online: true,
            trusted: false,
        },
    ])));
    d.set_trusted_devices(ModelRc::new(VecModel::from(vec![
        TrustedPeerView {
            id: "A1B2C3D4E5F60718293A".into(),
            alias: "Pixel 9 Pro".into(),
            short_id: "A1B2C3…18293A".into(),
        },
        TrustedPeerView {
            id: "F0E1D2C3B4A596877869".into(),
            alias: "Studio MacBook".into(),
            short_id: "F0E1D2…877869".into(),
        },
    ])));
}

fn populate_settings_fake(w: &MainWindow) {
    // Same middle elision as the app (src/settings.rs) so path fields render their text.
    w.global::<PathDisplay>().on_middle_elide(|path, max_chars| {
        let chars: Vec<char> = path.chars().collect();
        let max = max_chars.max(0) as usize;
        if chars.len() <= max {
            return path;
        }
        if max == 0 {
            return "".into();
        }
        let head = (max - 1) / 3;
        let tail = max - 1 - head;
        let mut out: String = chars[..head].iter().collect();
        out.push('…');
        out.extend(&chars[chars.len() - tail..]);
        out.into()
    });
    let s = w.global::<SettingsState>();
    s.set_shelf_available(true);
    s.set_shelf_enabled(true);
    s.set_hotkey("Ctrl+Shift+V".into());
    s.set_hot_zone_enabled(true);
    s.set_hot_zone_edge("top".into());
    s.set_hover_open_enabled(true);
    s.set_hover_open_delay_ms("220".into());
    s.set_auto_reveal(true);
    s.set_link_previews(false);
    s.set_clipboard_capture(true);
    s.set_clipboard_max_items("500".into());
    s.set_clipboard_max_days("15".into());

    s.set_receive_dir("C:\\Users\\punit\\Downloads\\Cloudwind".into());
    s.set_files_dir("C:\\Users\\punit\\Documents\\Cloudwind".into());
    s.set_quick_send_ttl_secs(86400);

    s.set_start_on_login(true);
    s.set_installed(true);
    s.set_install_note("Installed in C:\\Users\\punit\\AppData\\Local\\Programs\\Cloudwind and available in Start Menu.".into());
    s.set_ui_port("47616".into());
    s.set_version("0.1.1".into());
    s.set_lan_port("47615".into());
    s.set_config_path("C:\\Users\\punit\\.config\\cloudwind\\config.json".into());
    s.set_exe_path("C:\\Users\\punit\\AppData\\Local\\Programs\\Cloudwind\\cloudwind-app.exe".into());

    // Phone backup (optional add-on)
    s.set_library_dir("D:\\Photos\\Cloudwind".into());
    s.set_organize_by_folder(true);
    s.set_sync_interval_secs(60);
    s.set_backup_syncing(false);
    s.set_backup_pc_stored("14,820".into());
    s.set_backup_left_to_sync("3".into());
    s.set_backup_left_bytes("28.4 MB".into());
    s.set_backup_session_direct("42".into());
    s.set_backup_session_cloud("5".into());
    s.set_backup_retrying("0".into());
    s.set_backup_inbox_usage("412.5 MB / 8.00 GB".into());
    s.set_backup_inbox_ratio(0.052);
    s.set_backup_phone_note("Phone last contacted the inbox 4 min ago.".into());
    s.set_backup_phone_stalled(false);
    s.set_backup_throughput_summary("Last 1h · 19 transfers".into());
    let counts = [0, 1, 0, 3, 2, 0, 5, 4, 1, 0, 2, 1];
    let bars: Vec<ThroughputBarView> = counts
        .iter()
        .map(|&c| ThroughputBarView {
            fraction: if c == 0 { 0.0 } else { c as f32 / 5.0 },
            total: c,
        })
        .collect();
    s.set_backup_throughput_bars(ModelRc::new(VecModel::from(bars)));
    s.set_cert_fingerprint(
        "9F:2C:41:7A:D0:63:B8:11:4E:5A:C9:07:3D:E2:88:6B:10:F4:AB:52:9C:3E:71:D6:05:BB:48:2F:E9:60:1A:C7".into(),
    );
    s.set_backup_worker_host("cloudwind-inbox.example.workers.dev".into());
    s.set_backup_last_check("Just now".into());
    s.set_backup_problem("".into());
    let ev = |kind: &str, message: &str, ago: &str| ActivityView {
        kind: kind.into(),
        message: message.into(),
        ago: ago.into(),
    };
    s.set_activity(ModelRc::new(VecModel::from(vec![
        ev("direct", "Camera / IMG_20261205_101500.jpg", "Just now"),
        ev(
            "quick",
            "Received / invoice-december-final-version-with-a-very-long-file-name-that-must-wrap.pdf",
            "2 min ago",
        ),
        ev("cloud", "WhatsApp / VID-20261204-WA0007.mp4", "14 min ago"),
        ev("error", "Cloud sync: worker returned HTTP 503 (Service Unavailable)", "31 min ago"),
        ev("info", "Paired a new phone", "1 h ago"),
    ])));
}

fn main() -> anyhow::Result<()> {
    slint::platform::set_platform(Box::new(HeadlessPlatform))
        .expect("install headless software platform");

    let out = screenshots_dir();
    fs::create_dir_all(&out)?;

    let window = MainWindow::new()?;
    populate_send_fake(&window);
    populate_devices_fake(&window);
    populate_settings_fake(&window);
    window.show()?;

    // 1. Send page (full tall capture showing prompts, chips, drop zone, outgoing queue, and received)
    window.set_page("send".into());
    render_window_to_png(&window, 1100.0, 1080.0, &out.join("01_send.png"))?;

    // 2. Send page during active drag-over
    let send = window.global::<SendState>();
    send.set_incoming_prompts(ModelRc::new(VecModel::from(Vec::new())));
    send.set_drag_active(true);
    send.set_drag_label("Release to send 2 files".into());
    render_window_to_png(&window, 1100.0, 760.0, &out.join("02_send_drag_hover.png"))?;
    send.set_drag_active(false);

    // 3. Devices page (full capture showing This PC, Paired Phone + QR, LocalSend + Trusted devices)
    window.set_page("devices".into());
    render_window_to_png(&window, 1100.0, 1160.0, &out.join("03_devices.png"))?;

    // 4. Settings page — full capture (Shelf & Clipboard, Folders, Startup, Phone backup add-on)
    window.set_page("settings".into());
    render_window_to_png(&window, 1100.0, 2300.0, &out.join("04_settings_full.png"))?;

    // 5. Settings page at standard desktop viewport size (1100x760)
    render_window_to_png(&window, 1100.0, 760.0, &out.join("05_settings_viewport.png"))?;

    // 6. Settings page at the minimum window width (820 px): nothing may clip on the right.
    let settings = window.global::<SettingsState>();
    settings.set_backup_problem(
        "Cloud sync: listing inbox: https://cloudwind-inbox.example.workers.dev/v1/pending: Connection Failed: \
         Connect error: No connection could be made because the target machine actively refused it. (os error 10061)"
            .into(),
    );
    settings.set_library_dir(
        r"D:\Photos\A very long photo library folder name that should elide in the middle\Cloudwind Phone Backup".into(),
    );
    let long_root = r"C:\Users\someone\AppData\Local\Temp\a-rather-deep\scratch\folder\home";
    settings.set_receive_dir(format!(r"{long_root}\Downloads\Cloudwind received files with a long folder name").into());
    settings.set_files_dir(format!(r"{long_root}\Documents\Cloudwind").into());
    settings.set_config_path(format!(r"{long_root}\.config\cloudwind\config.json").into());
    settings.set_exe_path(r"C:\Users\someone\source\worktrees\cloudwind\a-long-worktree-name\target\release\cloudwind.exe".into());
    settings.set_cert_fingerprint("f03b369bf92fb5bf9f9bfbd4415c2c9c077a2a5f975316ba50334b91408bcfff".into());
    render_window_to_png(&window, 820.0, 2600.0, &out.join("06_settings_min_width.png"))?;

    Ok(())
}
