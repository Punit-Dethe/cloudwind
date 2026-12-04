//! Send page controller: two-way transfer (phone outbox, LocalSend sends/prompts, received drops,
//! OLE drag-and-drop, native file picker, and Paste & send).

use std::{
    collections::HashSet,
    time::Duration,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
};

use serde::Deserialize;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};

use crate::{
    api::Api, IncomingPromptView, MainWindow, OutgoingItemView, ReceivedItemView, SendState,
    SendTarget,
};

#[derive(Deserialize, Default)]
struct DevicesPayload {
    #[serde(default)]
    phone: PhonePayload,
    #[serde(default)]
    localsend_enabled: bool,
    #[serde(default)]
    localsend_devices: Vec<LocalSendDevicePayload>,
}

#[derive(Deserialize, Default)]
struct PhonePayload {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    paired: bool,
    #[serde(default)]
    online: bool,
    #[serde(default)]
    can_send: bool,
}

#[derive(Deserialize)]
struct LocalSendDevicePayload {
    id: String,
    alias: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    online: bool,
    #[serde(default)]
    trusted: bool,
}

#[derive(Deserialize)]
struct OutboxSummary {
    id: String,
    kind: String,
    name: Option<String>,
    size: u64,
    bytes_served: Option<u64>,
}

#[derive(Deserialize)]
struct TransferSnapshot {
    handle: String,
    device_alias: String,
    label: String,
    progress: TransferProgress,
}

#[derive(Deserialize)]
struct TransferProgress {
    state: TransferState,
    bytes_sent: u64,
    bytes_total: u64,
    items_done: u32,
    items_total: u32,
}

#[derive(Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
enum TransferState {
    Pending,
    Queued,
    AwaitingAccept,
    NeedsPin,
    Sending,
    Done,
    Rejected,
    Cancelled,
    Expired,
    Failed(String),
}

#[derive(Deserialize, Default)]
struct DropsPayload {
    #[serde(default)]
    now: u64,
    #[serde(default)]
    quick: Vec<DropEntry>,
    #[serde(default)]
    saved: Vec<DropEntry>,
}

#[derive(Deserialize, Clone)]
struct DropEntry {
    id: String,
    name: String,
    size: u64,
    source: String,
    received_at: u64,
    remaining_secs: Option<u64>,
}

#[derive(Deserialize)]
struct PromptEntry {
    id: u64,
    alias: String,
    #[serde(default)]
    files: Vec<PromptFileEntry>,
    #[serde(default)]
    is_inline_text: bool,
    #[serde(default)]
    can_always_trust: bool,
}

#[derive(Deserialize)]
struct PromptFileEntry {
    name: String,
    size: u64,
}

struct SendSnapshot {
    devices: DevicesPayload,
    outbox: Vec<OutboxSummary>,
    transfers: Vec<TransferSnapshot>,
    drops: DropsPayload,
    prompts: Vec<PromptEntry>,
}

#[derive(Default)]
struct CachedDrops {
    now: u64,
    quick: Vec<DropEntry>,
    saved: Vec<DropEntry>,
}

pub fn attach(window: &MainWindow, api: Api) {
    let weak = window.as_weak();
    let cached_drops = Arc::new(Mutex::new(CachedDrops::default()));
    let state = window.global::<SendState>();

    // Target selection
    {
        let weak = weak.clone();
        state.on_select_target(move |id| {
            if let Some(w) = weak.upgrade() {
                select_target_ui(&w, &id);
            }
        });
    }

    // Refresh
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_refresh(move || {
            refresh_with_cache(weak.clone(), api.clone(), drops_cache.clone());
        });
    }

    // Open Devices page
    {
        let weak = weak.clone();
        state.on_open_devices(move || {
            if let Some(w) = weak.upgrade() {
                w.set_page("devices".into());
                w.invoke_page_changed("devices".into());
            }
        });
    }

    // Scan nearby LocalSend peers
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_scan_nearby(move || {
            set_feedback(&weak, "Scanning Wi-Fi for LocalSend devices…", false);
            let api2 = api.clone();
            let weak2 = weak.clone();
            thread::spawn(move || {
                let res = api2.post_empty("/api/devices/scan");
                let _ = slint::invoke_from_event_loop(move || {
                    if let Err(err) = res {
                        set_feedback(&weak2, &format!("Scan failed: {err}"), true);
                    }
                });
            });
            refresh_with_cache(weak.clone(), api.clone(), drops_cache.clone());
        });
    }

    // Choose files…
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_choose_files(move || {
            let Some(w) = weak.upgrade() else { return };
            let target_id = w.global::<SendState>().get_selected_target_id().to_string();
            let target_name = w.global::<SendState>().get_selected_target_name().to_string();
            if target_id.is_empty() {
                set_feedback(&weak, "Select a device first", true);
                return;
            }
            let api2 = api.clone();
            let weak2 = weak.clone();
            let drops_cache_ref = drops_cache.clone();
            thread::spawn(move || {
                let files = pick_files_dialog();
                if files.is_empty() {
                    return;
                }
                let paths: Vec<String> = files
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect();
                let body = serde_json::json!({
                    "device_id": target_id,
                    "files": paths,
                });
                let res: anyhow::Result<serde_json::Value> = api2.post("/api/send", &body);
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(_) => {
                        set_feedback(&weak2, &format!("Sending to {target_name}…"), false);
                        refresh_with_cache(weak2.clone(), api2.clone(), drops_cache_ref);
                    }
                    Err(err) => set_feedback(&weak2, &format!("Send failed: {err}"), true),
                });
            });
        });
    }

    // Paste & send (clipboard text/link — never logged!)
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_paste_and_send(move || {
            let Some(w) = weak.upgrade() else { return };
            let target_id = w.global::<SendState>().get_selected_target_id().to_string();
            let target_name = w.global::<SendState>().get_selected_target_name().to_string();
            if target_id.is_empty() {
                set_feedback(&weak, "Select a device first", true);
                return;
            }
            let Some(text) = read_clipboard_text() else {
                set_feedback(&weak, "Clipboard has no text to send", true);
                return;
            };
            if text.is_empty() {
                set_feedback(&weak, "Clipboard is empty", true);
                return;
            }
            send_payload_async(
                weak.clone(),
                api.clone(),
                drops_cache.clone(),
                target_id,
                target_name,
                Vec::new(),
                Some(text),
            );
        });
    }

    // Quick compose text/link send
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_send_compose(move |text| {
            let text_str = text.to_string();
            if text_str.trim().is_empty() {
                return;
            }
            let Some(w) = weak.upgrade() else { return };
            let target_id = w.global::<SendState>().get_selected_target_id().to_string();
            let target_name = w.global::<SendState>().get_selected_target_name().to_string();
            if target_id.is_empty() {
                set_feedback(&weak, "Select a device first", true);
                return;
            }
            w.global::<SendState>().set_compose_text(SharedString::new());
            send_payload_async(
                weak.clone(),
                api.clone(),
                drops_cache.clone(),
                target_id,
                target_name,
                Vec::new(),
                Some(text_str),
            );
        });
    }

    // Cancel outgoing (outbox or LocalSend)
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_cancel_outgoing(move |channel, id| {
            let api2 = api.clone();
            let weak2 = weak.clone();
            let drops_cache2 = drops_cache.clone();
            let channel = channel.to_string();
            let id = id.to_string();
            thread::spawn(move || {
                let res = if channel == "outbox" {
                    api2.post_empty(&format!("/api/outbox/{id}/cancel"))
                } else {
                    api2.post::<_, serde_json::Value>(
                        "/api/send/cancel",
                        &serde_json::json!({ "handle": id }),
                    )
                    .map(|_| ())
                };
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(()) => {
                        set_feedback(&weak2, "Transfer cancelled", false);
                        refresh_with_cache(weak2.clone(), api2.clone(), drops_cache2);
                    }
                    Err(err) => set_feedback(&weak2, &format!("Cancel failed: {err}"), true),
                });
            });
        });
    }

    // Dismiss finished LocalSend transfer
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_dismiss_outgoing(move |handle| {
            let api2 = api.clone();
            let weak2 = weak.clone();
            let drops_cache2 = drops_cache.clone();
            let handle = handle.to_string();
            thread::spawn(move || {
                let _ = api2.post::<_, serde_json::Value>(
                    "/api/send/dismiss",
                    &serde_json::json!({ "handle": handle }),
                );
                let _ = slint::invoke_from_event_loop(move || {
                    refresh_with_cache(weak2.clone(), api2.clone(), drops_cache2);
                });
            });
        });
    }

    // Submit PIN for LocalSend send
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_submit_pin(move |handle, pin| {
            let pin_str = pin.to_string();
            if pin_str.is_empty() {
                set_feedback(&weak, "Enter the receiver's PIN", true);
                return;
            }
            if let Some(w) = weak.upgrade() {
                w.global::<SendState>().set_pin_input(SharedString::new());
            }
            let api2 = api.clone();
            let weak2 = weak.clone();
            let drops_cache2 = drops_cache.clone();
            let handle = handle.to_string();
            thread::spawn(move || {
                let res: anyhow::Result<serde_json::Value> = api2.post(
                    "/api/send/pin",
                    &serde_json::json!({ "handle": handle, "pin": pin_str }),
                );
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(_) => {
                        set_feedback(&weak2, "PIN submitted", false);
                        refresh_with_cache(weak2.clone(), api2.clone(), drops_cache2);
                    }
                    Err(err) => set_feedback(&weak2, &format!("PIN error: {err}"), true),
                });
            });
        });
    }

    // Accept / Reject incoming LocalSend prompt
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_accept_prompt(move |id, always_trust| {
            let api2 = api.clone();
            let weak2 = weak.clone();
            let drops_cache2 = drops_cache.clone();
            thread::spawn(move || {
                let res: anyhow::Result<serde_json::Value> = api2.post(
                    &format!("/api/localsend/prompts/{id}/accept"),
                    &serde_json::json!({ "always_trust": always_trust }),
                );
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(_) => {
                        if let Some(w) = weak2.upgrade() {
                            w.global::<SendState>().set_prompt_always_trust(false);
                        }
                        set_feedback(&weak2, "Accepted incoming transfer", false);
                        refresh_with_cache(weak2.clone(), api2.clone(), drops_cache2);
                    }
                    Err(err) => set_feedback(&weak2, &format!("{err}"), true),
                });
            });
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_reject_prompt(move |id| {
            let api2 = api.clone();
            let weak2 = weak.clone();
            let drops_cache2 = drops_cache.clone();
            thread::spawn(move || {
                let res = api2.post_empty(&format!("/api/localsend/prompts/{id}/reject"));
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(()) => {
                        if let Some(w) = weak2.upgrade() {
                            w.global::<SendState>().set_prompt_always_trust(false);
                        }
                        set_feedback(&weak2, "Rejected incoming transfer", false);
                        refresh_with_cache(weak2.clone(), api2.clone(), drops_cache2);
                    }
                    Err(err) => set_feedback(&weak2, &format!("{err}"), true),
                });
            });
        });
    }

    // Received filter & drop actions
    {
        let weak = weak.clone();
        let drops_cache = cached_drops.clone();
        state.on_set_received_filter(move |filter| {
            if let Some(w) = weak.upgrade() {
                w.global::<SendState>().set_received_filter(filter);
                let cache = drops_cache.lock().unwrap_or_else(|e| e.into_inner());
                apply_received_filter(&w, &cache);
            }
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_save_drop(move |id| {
            drop_action(weak.clone(), api.clone(), drops_cache.clone(), "/api/drops/save", id.to_string(), "Saved permanently to Received folder");
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_open_drop(move |id| {
            drop_action(weak.clone(), api.clone(), drops_cache.clone(), "/api/drops/open", id.to_string(), "");
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_reveal_drop(move |id| {
            drop_action(weak.clone(), api.clone(), drops_cache.clone(), "/api/drops/reveal", id.to_string(), "");
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        let drops_cache = cached_drops.clone();
        state.on_delete_drop(move |id| {
            drop_action(weak.clone(), api.clone(), drops_cache.clone(), "/api/drops/delete", id.to_string(), "Deleted temporary file");
        });
    }
    {
        let weak = weak.clone();
        let api = api.clone();
        state.on_open_received_folder(move || {
            let api2 = api.clone();
            let weak2 = weak.clone();
            thread::spawn(move || {
                let res: anyhow::Result<serde_json::Value> =
                    api2.post("/api/open-received", &serde_json::json!({ "temp": false }));
                if let Err(err) = res {
                    let _ = slint::invoke_from_event_loop(move || {
                        set_feedback(&weak2, &format!("Could not open folder: {err}"), true);
                    });
                }
            });
        });
    }

    refresh_with_cache(weak, api, cached_drops);
}

/// Trigger a refresh of the Send page (called on page switch and periodic poll timer).
pub fn refresh(window: &MainWindow) {
    window.global::<SendState>().invoke_refresh();
}

/// Handle an OLE drop onto the desktop window while the Send page is active.
#[cfg(windows)]
pub fn create_drop_sink(window: &MainWindow, api: Api) -> Arc<dyn cloudwind_platform::DropSink> {
    Arc::new(DesktopDropSink {
        window: window.as_weak(),
        api,
    })
}

#[cfg(windows)]
struct DesktopDropSink {
    window: Weak<MainWindow>,
    api: Api,
}

#[cfg(windows)]
impl cloudwind_platform::DropSink for DesktopDropSink {
    fn on_enter(&self, p: cloudwind_platform::IncomingDrag) {
        let label = describe_incoming_drag(&p);
        let weak = self.window.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                if w.get_page().as_str() == "send" {
                    let s = w.global::<SendState>();
                    s.set_drag_active(true);
                    s.set_drag_label(label.into());
                }
            }
        });
    }

    fn on_over(&self, _pos: cloudwind_platform::Point) {}

    fn on_leave(&self) {
        let weak = self.window.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                let s = w.global::<SendState>();
                s.set_drag_active(false);
                s.set_drag_label(SharedString::new());
            }
        });
    }

    fn on_drop(&self, p: cloudwind_platform::IncomingDrag, _pos: cloudwind_platform::Point) {
        let weak = self.window.clone();
        let api = self.api.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            let s = w.global::<SendState>();
            s.set_drag_active(false);
            s.set_drag_label(SharedString::new());
            if w.get_page().as_str() != "send" {
                return;
            }
            let target_id = s.get_selected_target_id().to_string();
            let target_name = s.get_selected_target_name().to_string();
            if target_id.is_empty() {
                set_feedback(&weak, "Select a device before dropping", true);
                return;
            }

            let mut files: Vec<String> = p
                .files
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            let text = p.url.or(p.text);
            let mut temp_image_path: Option<PathBuf> = None;

            if files.is_empty() && text.is_none() {
                if let Some(img) = p.image {
                    if let Ok(path) = write_temp_png(&img) {
                        files.push(path.display().to_string());
                        temp_image_path = Some(path);
                    }
                }
            }

            if files.is_empty() && text.as_deref().unwrap_or("").is_empty() {
                set_feedback(&weak, "Nothing sendable in that drop", true);
                return;
            }

            let summary = format!("Sending to {target_name}…");

            let weak2 = weak.clone();
            let api2 = api.clone();
            thread::spawn(move || {
                let body = serde_json::json!({
                    "device_id": target_id,
                    "files": files,
                    "text": text,
                });
                let res: anyhow::Result<serde_json::Value> = api2.post("/api/send", &body);
                if let Some(tmp) = temp_image_path {
                    let _ = std::fs::remove_file(tmp);
                }
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(_) => {
                        set_feedback(&weak2, &summary, false);
                        if let Some(w) = weak2.upgrade() {
                            w.global::<SendState>().invoke_refresh();
                        }
                    }
                    Err(err) => set_feedback(&weak2, &format!("Send failed: {err}"), true),
                });
            });
        });
    }
}

#[cfg(windows)]
fn describe_incoming_drag(p: &cloudwind_platform::IncomingDrag) -> String {
    if !p.files.is_empty() {
        let n = p.files.len();
        format!("Release to send {n} file{}", if n == 1 { "" } else { "s" })
    } else if p.url.is_some() {
        "Release to send link".into()
    } else if p.has_image || p.image.is_some() {
        "Release to send image".into()
    } else {
        "Release to send text".into()
    }
}

#[cfg(windows)]
fn write_temp_png(img: &cloudwind_platform::Image) -> anyhow::Result<PathBuf> {
    let dir = std::env::temp_dir();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let path = dir.join(format!("cloudwind-drop-{ts}.png"));
    let file = std::fs::File::create(&path)?;
    let w = std::io::BufWriter::new(file);
    let mut enc = png::Encoder::new(w, img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header()?;
    writer.write_image_data(&img.rgba)?;
    Ok(path)
}

fn send_payload_async(
    weak: Weak<MainWindow>,
    api: Api,
    drops_cache: Arc<Mutex<CachedDrops>>,
    device_id: String,
    target_name: String,
    files: Vec<String>,
    text: Option<String>,
) {
    thread::spawn(move || {
        let body = serde_json::json!({
            "device_id": device_id,
            "files": files,
            "text": text,
        });
        let res: anyhow::Result<serde_json::Value> = api.post("/api/send", &body);
        let _ = slint::invoke_from_event_loop(move || match res {
            Ok(_) => {
                set_feedback(&weak, &format!("Sending to {target_name}…"), false);
                refresh_with_cache(weak.clone(), api.clone(), drops_cache);
            }
            Err(err) => set_feedback(&weak, &format!("Send failed: {err}"), true),
        });
    });
}

fn drop_action(
    weak: Weak<MainWindow>,
    api: Api,
    drops_cache: Arc<Mutex<CachedDrops>>,
    endpoint: &'static str,
    id: String,
    ok_msg: &'static str,
) {
    thread::spawn(move || {
        let res: anyhow::Result<serde_json::Value> =
            api.post(endpoint, &serde_json::json!({ "id": id }));
        let _ = slint::invoke_from_event_loop(move || match res {
            Ok(_) => {
                if !ok_msg.is_empty() {
                    set_feedback(&weak, ok_msg, false);
                }
                refresh_with_cache(weak.clone(), api.clone(), drops_cache);
            }
            Err(err) => set_feedback(&weak, &format!("Action failed: {err}"), true),
        });
    });
}

fn refresh_with_cache(weak: Weak<MainWindow>, api: Api, drops_cache: Arc<Mutex<CachedDrops>>) {
    thread::spawn(move || {
        let devices: DevicesPayload = api.get("/api/devices").unwrap_or_default();
        let outbox: Vec<OutboxSummary> = api.get("/api/outbox").unwrap_or_default();
        let transfers: Vec<TransferSnapshot> = api.get("/api/send/transfers").unwrap_or_default();
        let drops: DropsPayload = api.get("/api/drops").unwrap_or_default();
        let prompts: Vec<PromptEntry> = api.get("/api/localsend/prompts").unwrap_or_default();
        let auto_dismiss: Vec<String> = transfers
            .iter()
            .filter(|t| clears_itself(&t.progress.state))
            .map(|t| t.handle.clone())
            .collect();
        let snap = SendSnapshot {
            devices,
            outbox,
            transfers,
            drops,
            prompts,
        };
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                apply_snapshot(&w, snap, &drops_cache);
            }
            schedule_auto_dismiss(&weak, &api, &drops_cache, auto_dismiss);
        });
    });
}

/// Successful (and cancelled) transfers leave the queue on their own shortly after they
/// finish; only errors keep a Dismiss button.
fn clears_itself(state: &TransferState) -> bool {
    matches!(state, TransferState::Done | TransferState::Cancelled)
}

/// How long a finished-successfully row stays visible.
const SUCCESS_LINGER: Duration = Duration::from_millis(1600);

thread_local! {
    static AUTO_DISMISSED: std::cell::RefCell<HashSet<String>> = std::cell::RefCell::default();
}

fn schedule_auto_dismiss(
    weak: &Weak<MainWindow>,
    api: &Api,
    drops_cache: &Arc<Mutex<CachedDrops>>,
    handles: Vec<String>,
) {
    for handle in handles {
        let fresh = AUTO_DISMISSED.with(|set| set.borrow_mut().insert(handle.clone()));
        if !fresh {
            continue;
        }
        let (weak, api, drops_cache) = (weak.clone(), api.clone(), drops_cache.clone());
        slint::Timer::single_shot(SUCCESS_LINGER, move || {
            thread::spawn(move || {
                let _ = api.post::<_, serde_json::Value>(
                    "/api/send/dismiss",
                    &serde_json::json!({ "handle": handle }),
                );
                let _ = slint::invoke_from_event_loop(move || {
                    refresh_with_cache(weak, api, drops_cache);
                });
            });
        });
    }
}

fn apply_snapshot(
    w: &MainWindow,
    snap: SendSnapshot,
    drops_cache: &Arc<Mutex<CachedDrops>>,
) {
    let s = w.global::<SendState>();
    s.set_localsend_enabled(snap.devices.localsend_enabled);
    s.set_phone_paired(snap.devices.phone.paired);

    // Build target chips
    let mut targets = Vec::new();
    let phone = &snap.devices.phone;
    if phone.can_send {
        let subtitle = if phone.online {
            "Cloudwind · Online".to_string()
        } else {
            "Cloudwind · Queues offline".to_string()
        };
        targets.push(SendTarget {
            id: phone.id.clone().into(),
            name: phone.name.clone().into(),
            subtitle: subtitle.into(),
            online: phone.online,
            is_phone: true,
            trusted: true,
            can_send: true,
        });
    }
    for peer in &snap.devices.localsend_devices {
        let subtitle = match (&peer.model, peer.online) {
            (Some(m), true) if !m.is_empty() => format!("LocalSend · {m}"),
            (_, true) => "LocalSend · Online".to_string(),
            (_, false) => "LocalSend · Offline".to_string(),
        };
        targets.push(SendTarget {
            id: peer.id.clone().into(),
            name: peer.alias.clone().into(),
            subtitle: subtitle.into(),
            online: peer.online,
            is_phone: false,
            trusted: peer.trusted,
            can_send: peer.online,
        });
    }

    let current_id = s.get_selected_target_id().to_string();
    let chosen_id = if targets.iter().any(|t| t.id.as_str() == current_id && t.can_send) {
        current_id
    } else {
        targets
            .iter()
            .find(|t| t.can_send)
            .map(|t| t.id.to_string())
            .unwrap_or_default()
    };

    s.set_targets(ModelRc::new(VecModel::from(targets)));
    select_target_ui(w, &chosen_id);

    // Build outgoing queue (phone outbox + LocalSend sends)
    let mut outgoing = Vec::new();
    let phone_display = if phone.name.is_empty() {
        "Your phone".to_string()
    } else {
        phone.name.clone()
    };
    for item in &snap.outbox {
        let kind_label = match item.kind.as_str() {
            "file" => "FILE",
            "link" => "LINK",
            _ => "TEXT",
        };
        let title = item
            .name
            .clone()
            .unwrap_or_else(|| match item.kind.as_str() {
                "link" => "Link".into(),
                _ => "Text message".into(),
            });
        let (status_text, status_tone, progress) = match item.bytes_served {
            Some(served) if item.size > 0 => {
                let frac = (served as f32 / item.size as f32).clamp(0.0, 1.0);
                (
                    format!("Downloading to phone · {}%", (frac * 100.0).round() as u32),
                    "sending",
                    frac,
                )
            }
            Some(_) => ("Delivering to phone…".into(), "sending", 0.5),
            None => ("Queued · waiting for phone".into(), "queued", 0.08),
        };
        outgoing.push(OutgoingItemView {
            id: item.id.clone().into(),
            channel: "outbox".into(),
            kind_label: kind_label.into(),
            title: title.into(),
            target_name: phone_display.clone().into(),
            size_text: fmt_bytes(item.size).into(),
            status_text: status_text.into(),
            status_tone: status_tone.into(),
            progress,
            can_cancel: true,
            needs_pin: false,
            finished: false,
        });
    }
    for tr in &snap.transfers {
        let frac = if tr.progress.bytes_total == 0 {
            1.0
        } else {
            (tr.progress.bytes_sent as f32 / tr.progress.bytes_total as f32).clamp(0.0, 1.0)
        };
        let (status_text, status_tone, can_cancel, needs_pin, finished) = match &tr.progress.state {
            TransferState::Pending => ("Connecting…".into(), "queued", true, false, false),
            TransferState::Queued => ("Queued".into(), "queued", true, false, false),
            TransferState::AwaitingAccept => {
                ("Waiting for device to accept…".into(), "awaiting", true, false, false)
            }
            TransferState::NeedsPin => ("Receiver requires a PIN".into(), "needs_pin", true, true, false),
            TransferState::Sending => (
                format!(
                    "Sending · {}% ({}/{})",
                    (frac * 100.0).round() as u32,
                    tr.progress.items_done,
                    tr.progress.items_total
                ),
                "sending",
                true,
                false,
                false,
            ),
            TransferState::Done => (
                if tr.device_alias.trim().is_empty() {
                    "Sent".to_string()
                } else {
                    format!("Sent to {}", tr.device_alias.trim())
                },
                "done",
                false,
                false,
                true,
            ),
            TransferState::Rejected => ("Rejected by receiver".into(), "error", false, false, true),
            TransferState::Cancelled => ("Cancelled".into(), "cancelled", false, false, true),
            TransferState::Expired => ("Expired".into(), "error", false, false, true),
            TransferState::Failed(msg) => (format!("Failed: {msg}"), "error", false, false, true),
        };
        outgoing.push(OutgoingItemView {
            id: tr.handle.clone().into(),
            channel: "localsend".into(),
            kind_label: "LOCALSEND".into(),
            title: tr.label.clone().into(),
            target_name: tr.device_alias.clone().into(),
            size_text: fmt_bytes(tr.progress.bytes_total).into(),
            status_text: status_text.into(),
            status_tone: status_tone.into(),
            progress: frac,
            can_cancel,
            needs_pin,
            finished,
        });
    }
    s.set_outgoing(ModelRc::new(VecModel::from(outgoing)));

    // Incoming LocalSend prompts
    let prompts: Vec<IncomingPromptView> = snap
        .prompts
        .into_iter()
        .map(|p| {
            let (summary, files_detail) = if p.is_inline_text {
                ("Wants to send a text message".to_string(), String::new())
            } else {
                let total_bytes: u64 = p.files.iter().map(|f| f.size).sum();
                let count = p.files.len();
                let summary = format!(
                    "Wants to send {count} file{} ({})",
                    if count == 1 { "" } else { "s" },
                    fmt_bytes(total_bytes)
                );
                let detail = p
                    .files
                    .iter()
                    .take(4)
                    .map(|f| f.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                (summary, detail)
            };
            IncomingPromptView {
                id: p.id as i32,
                alias: p.alias.into(),
                summary: summary.into(),
                files_detail: files_detail.into(),
                can_always_trust: p.can_always_trust,
            }
        })
        .collect();
    s.set_incoming_prompts(ModelRc::new(VecModel::from(prompts)));

    // Cache & render received drops
    {
        let mut cache = drops_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.now = snap.drops.now;
        cache.quick = snap.drops.quick;
        cache.saved = snap.drops.saved;
        apply_received_filter(w, &cache);
    }
}

fn select_target_ui(w: &MainWindow, id: &str) {
    let s = w.global::<SendState>();
    let targets = s.get_targets();
    for i in 0..targets.row_count() {
        if let Some(t) = targets.row_data(i) {
            if t.id.as_str() == id {
                s.set_selected_target_id(t.id.clone());
                s.set_selected_target_name(t.name.clone());
                let hint = if t.online {
                    "Online on Wi-Fi".to_string()
                } else if t.is_phone {
                    "Delivers when your phone checks in".to_string()
                } else {
                    "Device offline".to_string()
                };
                s.set_selected_target_hint(hint.into());
                s.set_has_selected_target(t.can_send);
                return;
            }
        }
    }
    s.set_selected_target_id(SharedString::new());
    s.set_selected_target_name(SharedString::new());
    s.set_selected_target_hint(SharedString::new());
    s.set_has_selected_target(false);
}

fn apply_received_filter(w: &MainWindow, cache: &CachedDrops) {
    let s = w.global::<SendState>();
    s.set_quick_count(cache.quick.len() as i32);
    s.set_saved_count(cache.saved.len() as i32);
    let filter = s.get_received_filter().to_string();
    let mut rows = Vec::new();
    if filter == "all" || filter == "quick" {
        for item in &cache.quick {
            rows.push(drop_to_row(item, true, cache.now));
        }
    }
    if filter == "all" || filter == "saved" {
        for item in &cache.saved {
            rows.push(drop_to_row(item, false, cache.now));
        }
    }
    s.set_received(ModelRc::new(VecModel::from(rows)));
}

fn drop_to_row(item: &DropEntry, is_quick: bool, now: u64) -> ReceivedItemView {
    let source_label = match item.source.as_str() {
        "direct" => "Direct Wi-Fi",
        "cloud" => "Cloud inbox",
        "localsend" => "LocalSend",
        other => other,
    };
    let expiry_text = item
        .remaining_secs
        .map(fmt_remaining)
        .unwrap_or_else(|| "Temporary".into());
    ReceivedItemView {
        id: item.id.clone().into(),
        name: item.name.clone().into(),
        size_text: fmt_bytes(item.size).into(),
        source_label: source_label.into(),
        is_quick,
        expiry_text: expiry_text.into(),
        age_text: fmt_ago(Some(item.received_at), now).into(),
    }
}

/// Show a one-line status above the page. Confirmations fade out on their own after a short
/// moment; errors stay until the next action replaces them.
fn set_feedback(weak: &Weak<MainWindow>, msg: &str, is_error: bool) {
    if let Some(w) = weak.upgrade() {
        let s = w.global::<SendState>();
        let msg: SharedString = msg.into();
        s.set_feedback(msg.clone());
        s.set_feedback_error(is_error);
        if !is_error && !msg.is_empty() {
            let weak = weak.clone();
            slint::Timer::single_shot(FEEDBACK_LINGER, move || {
                if let Some(w) = weak.upgrade() {
                    let s = w.global::<SendState>();
                    if s.get_feedback() == msg && !s.get_feedback_error() {
                        s.set_feedback(SharedString::new());
                    }
                }
            });
        }
    }
}

const FEEDBACK_LINGER: Duration = Duration::from_millis(2500);

pub fn fmt_bytes(b: u64) -> String {
    if b < 1024 {
        format!("{b} B")
    } else if b < 1_048_576 {
        format!("{:.1} KB", b as f64 / 1024.0)
    } else if b < 1_073_741_824 {
        format!("{:.1} MB", b as f64 / 1_048_576.0)
    } else {
        format!("{:.2} GB", b as f64 / 1_073_741_824.0)
    }
}

pub fn fmt_remaining(secs: u64) -> String {
    if secs == 0 {
        return "Expiring".into();
    }
    if secs < 60 {
        return "<1m left".into();
    }
    if secs < 3600 {
        return format!("{}m left", secs / 60);
    }
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    if h < 24 {
        if m > 0 && h < 6 {
            format!("{h}h {m}m left")
        } else {
            format!("{h}h left")
        }
    } else {
        let d = h / 24;
        let rh = h % 24;
        if rh > 0 {
            format!("{d}d {rh}h left")
        } else {
            format!("{d}d left")
        }
    }
}

pub fn fmt_ago(ts: Option<u64>, now: u64) -> String {
    let Some(ts) = ts else {
        return "Never connected".into();
    };
    let s = now.saturating_sub(ts);
    match s {
        0..=59 => "Just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86399 => format!("{} h ago", s / 3600),
        _ => {
            let d = s / 86400;
            format!("{d} day{} ago", if d == 1 { "" } else { "s" })
        }
    }
}

/// Native Windows multi-file open dialog via `GetOpenFileNameW`.
#[cfg(windows)]
fn pick_files_dialog() -> Vec<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OPENFILENAMEW,
    };

    let mut buf = vec![0u16; 32_768];
    let filter: Vec<u16> = "All Files (*.*)\0*.*\0\0".encode_utf16().collect();
    let title: Vec<u16> = "Choose files to send\0".encode_utf16().collect();
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_ALLOWMULTISELECT | OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR;

    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return Vec::new();
    }
    let parts: Vec<OsString> = buf
        .split(|&c| c == 0)
        .take_while(|slice| !slice.is_empty())
        .map(OsString::from_wide)
        .collect();
    match parts.as_slice() {
        [] => Vec::new(),
        [single] => vec![PathBuf::from(single)],
        [dir, rest @ ..] => {
            let base = PathBuf::from(dir);
            rest.iter().map(|name| base.join(name)).collect()
        }
    }
}

#[cfg(not(windows))]
fn pick_files_dialog() -> Vec<PathBuf> {
    Vec::new()
}

/// Read Unicode text from the Windows clipboard without logging any content.
#[cfg(windows)]
fn read_clipboard_text() -> Option<String> {
    use windows_sys::Win32::System::{
        DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard},
        Memory::{GlobalLock, GlobalUnlock},
    };
    const CF_UNICODETEXT: u32 = 13;

    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let result = if handle.is_null() {
            None
        } else {
            let ptr = GlobalLock(handle) as *const u16;
            if ptr.is_null() {
                None
            } else {
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let text = String::from_utf16_lossy(slice);
                GlobalUnlock(handle);
                Some(text)
            }
        };
        CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
fn read_clipboard_text() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_and_remaining_cleanly() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(2048), "2.0 KB");
        assert_eq!(fmt_bytes(3 * 1_048_576), "3.0 MB");
        assert_eq!(fmt_remaining(0), "Expiring");
        assert_eq!(fmt_remaining(45), "<1m left");
        assert_eq!(fmt_remaining(90 * 60), "1h 30m left");
        assert_eq!(fmt_remaining(26 * 3600), "1d 2h left");
        assert_eq!(fmt_ago(None, 1000), "Never connected");
        assert_eq!(fmt_ago(Some(980), 1000), "Just now");
        assert_eq!(fmt_ago(Some(700), 1000), "5 min ago");
    }
}
