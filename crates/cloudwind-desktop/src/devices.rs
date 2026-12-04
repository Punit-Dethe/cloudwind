//! Devices page controller: This PC name, paired phone & pairing QR, LocalSend peers & trust.

use std::{
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use qrcode::{Color, QrCode};
use serde::Deserialize;
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel, Weak};

use crate::{
    api::Api, send::fmt_ago, DevicesState, MainWindow, NearbyPeerView, PairedPhoneView,
    TrustedPeerView,
};

#[derive(Deserialize, Default)]
struct DevicesPayload {
    #[serde(default)]
    this_pc: ThisPcPayload,
    #[serde(default)]
    phone: PhonePayload,
    #[serde(default)]
    paired_phones: Vec<PairedPhonePayload>,
    #[serde(default)]
    shelf_available: bool,
    #[serde(default)]
    localsend_enabled: bool,
    #[serde(default)]
    localsend_pin_set: bool,
    #[serde(default)]
    localsend_devices: Vec<LocalSendPeerPayload>,
    #[serde(default)]
    trusted_devices: Vec<TrustedPayload>,
}

#[derive(Deserialize, Default)]
struct PairedPhonePayload {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    reported_name: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    legacy: bool,
    #[serde(default)]
    last_seen: Option<u64>,
    #[serde(default)]
    online: bool,
}

#[derive(Deserialize, Default)]
struct ThisPcPayload {
    #[serde(default)]
    name: String,
    #[serde(default)]
    default_name: String,
    #[serde(default)]
    lan_ips: Vec<String>,
    #[serde(default)]
    lan_port: u16,
    #[serde(default)]
    cert_fingerprint: String,
}

#[derive(Deserialize, Default)]
struct PhonePayload {
    #[serde(default)]
    name: String,
    #[serde(default)]
    paired: bool,
    #[serde(default)]
    known: bool,
    #[serde(default)]
    online: bool,
    #[serde(default)]
    last_seen: Option<u64>,
    #[serde(default)]
    can_send: bool,
    #[serde(default)]
    unpair_supported: bool,
}

#[derive(Deserialize)]
struct LocalSendPeerPayload {
    id: String,
    alias: String,
    #[serde(default)]
    device_type: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    online: bool,
    #[serde(default)]
    trusted: bool,
}

#[derive(Deserialize)]
struct TrustedPayload {
    id: String,
    alias: String,
}

#[derive(Deserialize)]
struct PairPayload {
    code: String,
}

pub fn attach(window: &MainWindow, api: Api) {
    let weak = window.as_weak();
    let state = window.global::<DevicesState>();

    // Refresh
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_refresh(move || {
            fetch_devices(weak.clone(), api.clone());
        });
    }

    // Save PC device name
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_save_pc_name(move |name| {
            let api2 = api.clone();
            let weak2 = weak.clone();
            let trimmed = name.trim().to_string();
            thread::spawn(move || {
                let res: anyhow::Result<serde_json::Value> =
                    api2.post("/api/settings", &serde_json::json!({ "device_name": trimmed }));
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(_) => {
                        set_feedback(&weak2, "Device name saved", false);
                        fetch_devices(weak2.clone(), api2.clone());
                    }
                    Err(err) => set_feedback(&weak2, &format!("{err}"), true),
                });
            });
        });
    }

    // Toggle Pair QR panel & fetch /api/pair
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_toggle_pair_panel(move || {
            let Some(w) = weak.upgrade() else { return };
            let s = w.global::<DevicesState>();
            let next = !s.get_pair_panel_open();
            s.set_pair_panel_open(next);
            if !next {
                return;
            }
            fetch_pair_qr(weak.clone(), api.clone());
        });
    }

    // Regenerate Pair QR (mints a fresh single-use pairing offer)
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_regenerate_pair_qr(move || {
            fetch_pair_qr(weak.clone(), api.clone());
        });
    }

    // Start / cancel / save PC-side label override for a paired phone
    {
        let weak = weak.clone();
        state.on_start_rename_phone(move |id, current| {
            let Some(w) = weak.upgrade() else { return };
            let s = w.global::<DevicesState>();
            s.set_confirm_unpair_id(SharedString::new());
            s.set_renaming_phone_id(id);
            s.set_renaming_phone_input(current);
        });
    }
    {
        let weak = weak.clone();
        state.on_cancel_rename_phone(move || {
            let Some(w) = weak.upgrade() else { return };
            let s = w.global::<DevicesState>();
            s.set_renaming_phone_id(SharedString::new());
            s.set_renaming_phone_input(SharedString::new());
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_save_phone_name(move |id, label| {
            let id_str = id.to_string();
            let label_str = label.trim().to_string();
            let api2 = api.clone();
            let weak2 = weak.clone();
            thread::spawn(move || {
                let path = format!("/api/devices/phones/{id_str}/rename");
                let res: anyhow::Result<DevicesPayload> =
                    api2.post(&path, &serde_json::json!({ "label": label_str }));
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak2.upgrade() else { return };
                    match res {
                        Ok(data) => {
                            let s = w.global::<DevicesState>();
                            s.set_renaming_phone_id(SharedString::new());
                            s.set_renaming_phone_input(SharedString::new());
                            apply_devices(&w, data);
                            set_feedback(&weak2, "Phone name updated", false);
                        }
                        Err(err) => set_feedback(&weak2, &format!("{err}"), true),
                    }
                });
            });
        });
    }

    // Request / cancel / confirm unpair for a paired phone
    {
        let weak = weak.clone();
        state.on_request_unpair_phone(move |id| {
            let Some(w) = weak.upgrade() else { return };
            let s = w.global::<DevicesState>();
            s.set_renaming_phone_id(SharedString::new());
            s.set_renaming_phone_input(SharedString::new());
            s.set_confirm_unpair_id(id);
        });
    }
    {
        let weak = weak.clone();
        state.on_cancel_unpair_phone(move || {
            let Some(w) = weak.upgrade() else { return };
            w.global::<DevicesState>()
                .set_confirm_unpair_id(SharedString::new());
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_confirm_unpair_phone(move |id| {
            let id_str = id.to_string();
            let api2 = api.clone();
            let weak2 = weak.clone();
            thread::spawn(move || {
                let path = format!("/api/devices/phones/{id_str}/unpair");
                let res: anyhow::Result<DevicesPayload> =
                    api2.post(&path, &serde_json::json!({}));
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(w) = weak2.upgrade() else { return };
                    let s = w.global::<DevicesState>();
                    s.set_confirm_unpair_id(SharedString::new());
                    match res {
                        Ok(data) => {
                            apply_devices(&w, data);
                            set_feedback(&weak2, "Phone unpaired and LAN access revoked", false);
                        }
                        Err(err) => set_feedback(&weak2, &format!("{err}"), true),
                    }
                });
            });
        });
    }

    // Copy pairing code to clipboard (never log!)
    {
        let weak = weak.clone();
        state.on_copy_pair_code(move || {
            let Some(w) = weak.upgrade() else { return };
            let code = w.global::<DevicesState>().get_pair_code().to_string();
            if code.is_empty() {
                return;
            }
            if copy_text(&code) {
                set_feedback(&weak, "Pairing code copied to clipboard", false);
            } else {
                set_feedback(&weak, "Could not access clipboard", true);
            }
        });
    }

    // LocalSend on/off
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_set_localsend_enabled(move |enabled| {
            let api2 = api.clone();
            let weak2 = weak.clone();
            thread::spawn(move || {
                let res: anyhow::Result<serde_json::Value> = api2.post(
                    "/api/settings",
                    &serde_json::json!({ "shelf": { "localsend_enabled": enabled } }),
                );
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(_) => {
                        set_feedback(
                            &weak2,
                            if enabled { "LocalSend enabled" } else { "LocalSend disabled" },
                            false,
                        );
                        fetch_devices(weak2.clone(), api2.clone());
                    }
                    Err(err) => {
                        set_feedback(&weak2, &format!("{err}"), true);
                        fetch_devices(weak2.clone(), api2.clone());
                    }
                });
            });
        });
    }

    // Save LocalSend PIN
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_save_localsend_pin(move |pin| {
            let pin_str = pin.to_string();
            if pin_str.is_empty() {
                return;
            }
            if let Some(w) = weak.upgrade() {
                w.global::<DevicesState>().set_localsend_pin_input(SharedString::new());
            }
            let api2 = api.clone();
            let weak2 = weak.clone();
            thread::spawn(move || {
                let res: anyhow::Result<serde_json::Value> = api2.post(
                    "/api/settings",
                    &serde_json::json!({ "shelf": { "localsend_pin": pin_str } }),
                );
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(_) => {
                        set_feedback(&weak2, "LocalSend PIN saved", false);
                        fetch_devices(weak2.clone(), api2.clone());
                    }
                    Err(err) => set_feedback(&weak2, &format!("{err}"), true),
                });
            });
        });
    }

    // Clear LocalSend PIN
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_clear_localsend_pin(move || {
            let api2 = api.clone();
            let weak2 = weak.clone();
            thread::spawn(move || {
                let res: anyhow::Result<serde_json::Value> = api2.post(
                    "/api/settings",
                    &serde_json::json!({ "shelf": { "localsend_pin": "" } }),
                );
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(_) => {
                        set_feedback(&weak2, "LocalSend PIN cleared", false);
                        fetch_devices(weak2.clone(), api2.clone());
                    }
                    Err(err) => set_feedback(&weak2, &format!("{err}"), true),
                });
            });
        });
    }

    // Scan nearby peers
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_scan_nearby(move || {
            set_feedback(&weak, "Scanning local Wi-Fi for LocalSend peers…", false);
            let api2 = api.clone();
            let weak2 = weak.clone();
            thread::spawn(move || {
                let res = api2.post_empty("/api/devices/scan");
                let _ = slint::invoke_from_event_loop(move || {
                    if let Err(err) = res {
                        set_feedback(&weak2, &format!("{err}"), true);
                    }
                    fetch_devices(weak2.clone(), api2.clone());
                });
            });
        });
    }

    // Remove trusted device
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_remove_trusted(move |id| {
            let api2 = api.clone();
            let weak2 = weak.clone();
            let id = id.to_string();
            thread::spawn(move || {
                let res: anyhow::Result<serde_json::Value> = api2.post(
                    "/api/settings",
                    &serde_json::json!({ "shelf": { "remove_trusted_device": id } }),
                );
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(_) => {
                        set_feedback(&weak2, "Removed trusted device", false);
                        fetch_devices(weak2.clone(), api2.clone());
                    }
                    Err(err) => set_feedback(&weak2, &format!("{err}"), true),
                });
            });
        });
    }

    fetch_devices(weak, api);
}

pub fn refresh(window: &MainWindow) {
    window.global::<DevicesState>().invoke_refresh();
}

fn fetch_devices(weak: Weak<MainWindow>, api: Api) {
    thread::spawn(move || {
        let res: anyhow::Result<DevicesPayload> = api.get("/api/devices");
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            let state = w.global::<DevicesState>();
            match res {
                Ok(data) => {
                    state.set_load_error("".into());
                    apply_devices(&w, data);
                }
                Err(err) => state.set_load_error(format!("Could not reach agent: {err}").into()),
            }
        });
    });
}

fn apply_devices(w: &MainWindow, data: DevicesPayload) {
    let s = w.global::<DevicesState>();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    s.set_pc_name(data.this_pc.name.into());
    s.set_pc_default_name(data.this_pc.default_name.into());
    let lan_info = if data.this_pc.lan_ips.is_empty() {
        format!("Port {}", data.this_pc.lan_port)
    } else {
        format!("{} : {}", data.this_pc.lan_ips.join(", "), data.this_pc.lan_port)
    };
    s.set_pc_lan_info(lan_info.into());
    let fp = data.this_pc.cert_fingerprint;
    let fp_short = if fp.len() > 16 {
        format!("{}…{}", &fp[..8], &fp[fp.len() - 8..])
    } else {
        fp
    };
    s.set_pc_fingerprint_short(fp_short.into());

    s.set_phone_name(
        if data.phone.name.is_empty() {
            "Your phone".into()
        } else {
            data.phone.name.into()
        },
    );
    s.set_phone_paired(data.phone.paired);
    s.set_phone_known(data.phone.known);
    s.set_phone_online(data.phone.online);
    s.set_phone_last_seen(fmt_ago(data.phone.last_seen, now).into());
    let channel_note = if data.phone.online {
        "Direct Wi-Fi ready"
    } else if data.phone.can_send {
        "Items queue for pickup"
    } else if data.phone.paired {
        "Open Cloudwind on Wi-Fi once"
    } else {
        "Pair to connect"
    };
    s.set_phone_channel_note(channel_note.into());
    s.set_unpair_supported(data.phone.unpair_supported);

    let paired_phones: Vec<PairedPhoneView> = data
        .paired_phones
        .into_iter()
        .map(|p| PairedPhoneView {
            id: p.id.into(),
            name: if p.name.is_empty() {
                "Paired phone".into()
            } else {
                p.name.into()
            },
            reported_name: p.reported_name.unwrap_or_default().into(),
            label: p.label.unwrap_or_default().into(),
            legacy: p.legacy,
            online: p.online,
            last_seen: fmt_ago(p.last_seen, now).into(),
        })
        .collect();
    s.set_paired_phones(ModelRc::new(VecModel::from(paired_phones)));

    s.set_shelf_available(data.shelf_available);
    s.set_localsend_enabled(data.localsend_enabled);
    s.set_localsend_pin_set(data.localsend_pin_set);

    let peers: Vec<NearbyPeerView> = data
        .localsend_devices
        .into_iter()
        .map(|p| {
            let detail = match p.model {
                Some(m) if !m.is_empty() => format!("{} · {m}", p.device_type),
                _ => p.device_type,
            };
            NearbyPeerView {
                id: p.id.into(),
                alias: p.alias.into(),
                detail: detail.into(),
                online: p.online,
                trusted: p.trusted,
            }
        })
        .collect();
    s.set_nearby_peers(ModelRc::new(VecModel::from(peers)));

    let trusted: Vec<TrustedPeerView> = data
        .trusted_devices
        .into_iter()
        .map(|d| {
            let short = if d.id.len() > 12 {
                format!("{}…{}", &d.id[..6], &d.id[d.id.len() - 6..])
            } else {
                d.id.clone()
            };
            TrustedPeerView {
                id: d.id.into(),
                alias: d.alias.into(),
                short_id: short.into(),
            }
        })
        .collect();
    s.set_trusted_devices(ModelRc::new(VecModel::from(trusted)));
}

/// Render a QR code string into a crisp high-contrast RGBA `slint::Image`.
///
/// `scale` is the minimum pixels per module; dense codes are never drawn smaller than that, and small
/// codes are scaled up to roughly 260 px. The page shows the image at its native size (no resampling),
/// with the 4-module quiet zone the QR spec requires, so phone cameras get clean square modules.
pub fn render_qr_image(payload: &str, scale: usize) -> Option<Image> {
    let code = QrCode::new(payload.as_bytes()).ok()?;
    let width = code.width();
    let quiet = 4usize;
    let total_modules = width + quiet * 2;
    let scale = scale.max(260 / total_modules);
    let side = (total_modules * scale) as u32;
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
    Some(Image::from_rgba8(buf))
}

fn copy_text(text: &str) -> bool {
    #[cfg(windows)]
    {
        cloudwind_platform::set_clipboard_text(text).is_ok()
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        false
    }
}

fn set_feedback(weak: &Weak<MainWindow>, msg: &str, is_error: bool) {
    if let Some(w) = weak.upgrade() {
        let s = w.global::<DevicesState>();
        s.set_feedback(msg.into());
        s.set_feedback_error(is_error);
    }
}

fn fetch_pair_qr(weak: Weak<MainWindow>, api: Api) {
    if let Some(w) = weak.upgrade() {
        w.global::<DevicesState>().set_pair_error(SharedString::new());
    }
    thread::spawn(move || {
        let res: anyhow::Result<PairPayload> = api.get("/api/pair");
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            let s = w.global::<DevicesState>();
            match res {
                Ok(pair) => {
                    if let Some(img) = render_qr_image(&pair.code, 3) {
                        s.set_pair_qr(img);
                        s.set_pair_code(pair.code.into());
                        s.set_pair_available(true);
                        s.set_pair_error(SharedString::new());
                    } else {
                        s.set_pair_available(false);
                        s.set_pair_error("Could not render pairing QR code.".into());
                    }
                }
                Err(_) => {
                    s.set_pair_available(false);
                    s.set_pair_error(
                        "No pairing code is configured on this agent. Run `cloudwind init` with a Worker URL and phone token to generate one."
                            .into(),
                    );
                }
            }
        });
    });
}
