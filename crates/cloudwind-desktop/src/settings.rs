//! Settings page controller: Shelf, Clipboard, Folders, Startup, Phone backup (add-on), and the
//! session activity log. The desktop app is the only Cloudwind UI (the web dashboard is retired).

use std::thread;

use serde::Deserialize;
use slint::{ComponentHandle, ModelRc, VecModel, Weak};

use crate::{
    api::Api,
    send::{fmt_ago, fmt_bytes},
    ActivityView, MainWindow, SettingsState, ThroughputBarView,
};

/// Rows shown in the Recent activity list.
const ACTIVITY_ROWS: usize = 8;

#[derive(Deserialize, Default)]
struct SettingsPayload {
    firewall_warning: Option<String>,
    #[serde(default)]
    start_on_login: bool,
    #[serde(default)]
    sync_interval_secs: u64,
    #[serde(default = "default_true")]
    organize_by_folder: bool,
    #[serde(default)]
    library: String,
    #[serde(default)]
    files_dir: String,
    #[serde(default)]
    receive_dir: String,
    #[serde(default)]
    quick_send_ttl_secs: u64,
    #[serde(default)]
    lan_port: u16,
    #[serde(default)]
    ui_port: u16,
    #[serde(default)]
    config_path: String,
    #[serde(default)]
    installed: bool,
    #[serde(default)]
    install_dir: Option<String>,
    #[serde(default)]
    exe_path: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    shelf: Option<ShelfPayload>,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize, Default)]
struct ShelfPayload {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    hotkey: String,
    #[serde(default)]
    hot_zone_enabled: bool,
    #[serde(default)]
    hot_zone_edge: String,
    #[serde(default)]
    hover_open_enabled: bool,
    #[serde(default)]
    hover_open_delay_ms: u32,
    #[serde(default)]
    auto_reveal: bool,
    #[serde(default)]
    clipboard_capture: bool,
    #[serde(default)]
    link_preview_opt_in: bool,
    #[serde(default)]
    retention: RetentionPayload,
}

#[derive(Deserialize, Default)]
struct RetentionPayload {
    #[serde(default)]
    clipboard_max_items: usize,
    #[serde(default)]
    clipboard_max_age_secs: u64,
}

#[derive(Deserialize, Default)]
struct StatusPayload {
    #[serde(default)]
    now: u64,
    #[serde(default)]
    syncing: bool,
    #[serde(default)]
    last_check_at: Option<u64>,
    #[serde(default)]
    last_sync_error: Option<String>,
    #[serde(default)]
    last_hint_error: Option<String>,
    #[serde(default)]
    recent: Vec<ActivityPayload>,
    #[serde(default)]
    cert_fingerprint: String,
    #[serde(default)]
    worker_url: Option<String>,
    #[serde(default)]
    health: Option<HealthPayload>,
    #[serde(default)]
    shelf_health: Option<ShelfHealthPayload>,
    #[serde(default)]
    pipeline: Option<PipelinePayload>,
    #[serde(default)]
    throughput: Option<ThroughputPayload>,
}

#[derive(Deserialize, Default)]
struct ActivityPayload {
    #[serde(default)]
    at: u64,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize, Default)]
struct HealthPayload {
    #[serde(default)]
    phone_stalled: bool,
    #[serde(default)]
    phone_description: String,
}

#[derive(Deserialize, Default)]
struct ShelfHealthPayload {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    recovered_backup: Option<String>,
    #[serde(default)]
    wal_warning: Option<String>,
}

impl ShelfHealthPayload {
    fn is_ok(&self) -> bool {
        self.kind.is_empty() || self.kind == "ok"
    }

    fn banner_text(&self) -> Option<String> {
        if !self.is_ok() {
            return Some(
                self.message
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Shelf storage is unavailable.".to_owned()),
            );
        }
        if let Some(backup) = &self.recovered_backup {
            return Some(self.message.clone().unwrap_or_else(|| {
                format!(
                    "Shelf database was corrupted and reset. Previous copy saved as {backup}; your files on disk were left untouched."
                )
            }));
        }
        if let Some(wal) = &self.wal_warning {
            return Some(format!("Shelf WAL warning: {wal}"));
        }
        None
    }
}

#[derive(Deserialize, Default)]
struct PipelinePayload {
    #[serde(default)]
    phone_direct: u64,
    #[serde(default)]
    phone_cloud: u64,
    #[serde(default)]
    cloud_inbox_bytes: Option<u64>,
    #[serde(default)]
    cloud_cap_bytes: Option<u64>,
    #[serde(default)]
    pc_stored: usize,
    #[serde(default)]
    retrying: usize,
    #[serde(default)]
    left_to_sync: u64,
    #[serde(default)]
    left_to_sync_bytes: u64,
}

#[derive(Deserialize, Default)]
struct ThroughputPayload {
    #[serde(default)]
    window_secs: u64,
    #[serde(default)]
    total_transfers: u32,
    #[serde(default)]
    peak_bucket: u32,
    #[serde(default)]
    buckets: Vec<ThroughputBucketPayload>,
}

#[derive(Deserialize, Default)]
struct ThroughputBucketPayload {
    #[serde(default)]
    total: u32,
}

pub fn attach(window: &MainWindow, api: Api) {
    let weak = window.as_weak();
    window.global::<crate::PathDisplay>().on_middle_elide(|path, max_chars| {
        middle_elide_path(&path, max_chars.max(0) as usize).into()
    });
    let s = window.global::<SettingsState>();

    // Refresh
    {
        let weak = weak.clone();
        let api = api.clone();
        s.on_refresh(move || fetch_all(weak.clone(), api.clone()));
    }

    // Shelf switches & inputs
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_shelf_enabled(move |v| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "shelf": { "enabled": v } }), "Shelf setting saved");
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_save_hotkey(move |hotkey| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "shelf": { "hotkey": hotkey.to_string() } }), "Global hotkey updated");
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_hot_zone_enabled(move |v| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "shelf": { "hot_zone_enabled": v } }), "Drag hot zone updated");
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_hot_zone_edge(move |edge| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "shelf": { "hot_zone_edge": edge.to_string() } }), "Hot zone edge updated");
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_hover_open_enabled(move |v| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "shelf": { "hover_open_enabled": v } }), "Hover-open setting saved");
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_save_hover_delay(move |raw| {
            match raw.trim().parse::<u32>() {
                Ok(ms) => patch(weak.clone(), api.clone(), serde_json::json!({ "shelf": { "hover_open_delay_ms": ms } }), "Hover delay updated"),
                Err(_) => set_feedback(&weak, "Enter a whole number in milliseconds (80–1000)", true),
            }
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_auto_reveal(move |v| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "shelf": { "auto_reveal": v } }), "Auto-reveal updated");
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_link_previews(move |v| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "shelf": { "link_preview_opt_in": v } }), "Link previews updated");
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_clipboard_capture(move |v| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "shelf": { "clipboard_capture": v } }), "Clipboard capture updated");
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_save_clipboard_retention(move |items_raw, days_raw| {
            let Ok(items) = items_raw.trim().parse::<usize>() else {
                set_feedback(&weak, "Enter a valid number of items", true);
                return;
            };
            let Ok(days) = days_raw.trim().parse::<f64>() else {
                set_feedback(&weak, "Enter a valid number of days", true);
                return;
            };
            if items < 1 {
                set_feedback(&weak, "History must keep at least 1 item", true);
                return;
            }
            if !days.is_finite() || days < 1.0 {
                set_feedback(&weak, "History must keep items for at least 1 day", true);
                return;
            }
            let secs = (days * 86_400.0).round() as u64;
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({
                    "shelf": {
                        "retention": {
                            "clipboard_max_items": items,
                            "clipboard_max_age_secs": secs,
                        }
                    }
                }),
                "Clipboard retention saved",
            );
        });
    }

    // Folders & Quick Send
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_save_receive_dir(move |dir| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "receive_dir": dir.to_string() }), "Received folder updated");
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_open_receive_dir(move || {
            post_open(weak.clone(), api.clone(), "/api/open-received", Some(serde_json::json!({ "temp": false })));
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_quick_send_ttl(move |secs| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "quick_send_ttl_secs": secs as u64 }), "Quick Send expiry updated");
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_save_files_dir(move |dir| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "files_dir": dir.to_string() }), "Files folder updated");
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_open_files_dir(move || {
            post_open(weak.clone(), api.clone(), "/api/open-files", None);
        });
    }

    // Startup & system
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_start_on_login(move |v| {
            patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "start_on_login": v }),
                if v { "Starts automatically with Windows" } else { "Startup with Windows off" },
            );
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_install_app(move || {
            let api2 = api.clone();
            let weak2 = weak.clone();
            thread::spawn(move || {
                let res: anyhow::Result<SettingsPayload> =
                    api2.post("/api/install", &serde_json::json!({}));
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(snap) => {
                        let warning = snap.firewall_warning.clone();
                        if let Some(w) = weak2.upgrade() {
                            apply_settings(&w, snap);
                        }
                        match warning {
                            Some(message) => set_feedback(&weak2, &message, true),
                            None => set_feedback(&weak2, "Installed Cloudwind to Windows Apps", false),
                        }
                    }
                    Err(err) => set_feedback(&weak2, &format!("Install failed: {err}"), true),
                });
            });
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_save_ui_port(move |raw| match raw.trim().parse::<u16>() {
            Ok(port) => patch(
                weak.clone(),
                api.clone(),
                serde_json::json!({ "ui_port": port }),
                "Local API port saved (applies next restart)",
            ),
            Err(_) => set_feedback(&weak, "Enter a port between 1024 and 65535", true),
        });
    }

    // Phone backup (optional add-on)
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_trigger_sync(move || {
            let api2 = api.clone();
            let weak2 = weak.clone();
            thread::spawn(move || {
                let res = api2.post_empty("/api/sync");
                let _ = slint::invoke_from_event_loop(move || match res {
                    Ok(()) => {
                        set_feedback(&weak2, "Checking cloud inbox…", false);
                        fetch_all(weak2.clone(), api2.clone());
                    }
                    Err(err) => set_feedback(&weak2, &format!("Sync failed: {err}"), true),
                });
            });
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_save_library_dir(move |dir| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "library": dir.to_string() }), "Photo library updated");
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_open_library_dir(move || {
            post_open(weak.clone(), api.clone(), "/api/open-library", None);
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_organize_by_folder(move |v| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "organize_by_folder": v }), "Folder organization updated");
        });
    }
    {
        let (weak, api) = (weak.clone(), api.clone());
        s.on_set_sync_interval(move |secs| {
            patch(weak.clone(), api.clone(), serde_json::json!({ "sync_interval_secs": secs as u64 }), "Cloud check interval updated");
        });
    }

    fetch_all(weak, api);
}

pub fn refresh(window: &MainWindow) {
    window.global::<SettingsState>().invoke_refresh();
}

fn fetch_all(weak: Weak<MainWindow>, api: Api) {
    thread::spawn(move || {
        let settings: anyhow::Result<SettingsPayload> = api.get("/api/settings");
        let status: anyhow::Result<StatusPayload> = api.get("/api/status");
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = weak.upgrade() else { return };
            let state = w.global::<SettingsState>();
            match settings {
                Ok(snap) => {
                    state.set_load_error("".into());
                    apply_settings(&w, snap);
                }
                Err(err) => state.set_load_error(format!("Could not load settings: {err}").into()),
            }
            if let Ok(st) = status {
                apply_status(&w, st);
            }
        });
    });
}

fn patch(weak: Weak<MainWindow>, api: Api, body: serde_json::Value, ok_msg: &'static str) {
    thread::spawn(move || {
        let res: anyhow::Result<SettingsPayload> = api.post("/api/settings", &body);
        let _ = slint::invoke_from_event_loop(move || match res {
            Ok(snap) => {
                if let Some(w) = weak.upgrade() {
                    apply_settings(&w, snap);
                }
                set_feedback(&weak, ok_msg, false);
            }
            Err(err) => {
                set_feedback(&weak, &format!("{err}"), true);
                fetch_all(weak.clone(), api.clone());
            }
        });
    });
}

fn post_open(weak: Weak<MainWindow>, api: Api, endpoint: &'static str, body: Option<serde_json::Value>) {
    thread::spawn(move || {
        let res = match body {
            Some(b) => api.post::<_, serde_json::Value>(endpoint, &b).map(|_| ()),
            None => api.post_empty(endpoint),
        };
        if let Err(err) = res {
            let _ = slint::invoke_from_event_loop(move || {
                set_feedback(&weak, &format!("Could not open folder: {err}"), true);
            });
        }
    });
}

/// `https://user@host:port/path` -> `host:port` (just the host for display).
fn url_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    authority.rsplit_once('@').map_or(authority, |(_, h)| h).to_string()
}

fn middle_elide_path(path: &str, max_chars: usize) -> String {
    let chars: Vec<_> = path.chars().collect();
    if chars.len() <= max_chars {
        return path.to_owned();
    }
    if max_chars == 0 {
        return String::new();
    }
    let prefix_len = (max_chars - 1) / 3;
    let suffix_len = max_chars - 1 - prefix_len;
    chars[..prefix_len]
        .iter()
        .copied()
        .chain(std::iter::once('…'))
        .chain(chars[chars.len() - suffix_len..].iter().copied())
        .collect()
}

#[cfg(test)]
mod path_tests {
    use super::{middle_elide_path, url_host};

    #[test]
    fn worker_url_shows_only_the_host() {
        assert_eq!(url_host("https://cloudwind.example.workers.dev/v1"), "cloudwind.example.workers.dev");
        assert_eq!(url_host("https://token@host.example:8443/x?y"), "host.example:8443");
        assert_eq!(url_host("host-only"), "host-only");
    }

    #[test]
    fn paths_keep_the_root_and_more_of_the_tail() {
        let path = r"C:\Users\someone\backups\Cloudwind\inbox";
        assert_eq!(middle_elide_path(path, 25), r"C:\Users…\Cloudwind\inbox");
    }

    #[test]
    fn path_elision_handles_unicode_and_tiny_budgets() {
        assert_eq!(middle_elide_path("📁/受信", 4), "📁/受信");
        assert_eq!(middle_elide_path("📁/長い/受信", 5), "📁…/受信");
        assert_eq!(middle_elide_path("abc", 1), "…");
        assert_eq!(middle_elide_path("abc", 0), "");
    }
}

fn apply_settings(w: &MainWindow, snap: SettingsPayload) {
    let s = w.global::<SettingsState>();
    s.set_start_on_login(snap.start_on_login);
    s.set_sync_interval_secs(snap.sync_interval_secs as i32);
    s.set_organize_by_folder(snap.organize_by_folder);
    s.set_library_dir(snap.library.into());
    s.set_files_dir(snap.files_dir.into());
    s.set_receive_dir(snap.receive_dir.into());
    s.set_quick_send_ttl_secs(snap.quick_send_ttl_secs as i32);
    s.set_lan_port(snap.lan_port.to_string().into());
    s.set_ui_port(snap.ui_port.to_string().into());
    s.set_config_path(snap.config_path.into());
    s.set_exe_path(snap.exe_path.into());
    s.set_version(snap.version.into());
    s.set_installed(snap.installed);
    let install_note = if snap.installed {
        format!(
            "Installed in {} and available in Start Menu.",
            snap.install_dir.as_deref().unwrap_or("Windows Apps")
        )
    } else {
        "Install Cloudwind into Windows Start Menu and Installed Apps (no admin required).".into()
    };
    s.set_install_note(install_note.into());

    match snap.shelf {
        Some(shelf) => {
            s.set_shelf_available(true);
            s.set_shelf_enabled(shelf.enabled);
            s.set_hotkey(shelf.hotkey.into());
            s.set_hot_zone_enabled(shelf.hot_zone_enabled);
            s.set_hot_zone_edge(shelf.hot_zone_edge.into());
            s.set_hover_open_enabled(shelf.hover_open_enabled);
            s.set_hover_open_delay_ms(shelf.hover_open_delay_ms.to_string().into());
            s.set_auto_reveal(shelf.auto_reveal);
            s.set_link_previews(shelf.link_preview_opt_in);
            s.set_clipboard_capture(shelf.clipboard_capture);
            s.set_clipboard_max_items(shelf.retention.clipboard_max_items.to_string().into());
            let days = shelf.retention.clipboard_max_age_secs as f64 / 86_400.0;
            let days_str = if (days - days.round()).abs() < 1e-6 {
                format!("{}", days.round() as u64)
            } else {
                format!("{days:.1}")
            };
            s.set_clipboard_max_days(days_str.into());
        }
        None => {
            s.set_shelf_available(false);
        }
    }
}

fn apply_status(w: &MainWindow, st: StatusPayload) {
    let s = w.global::<SettingsState>();
    s.set_backup_syncing(st.syncing);
    s.set_cert_fingerprint(st.cert_fingerprint.into());
    s.set_backup_worker_host(st.worker_url.as_deref().map(url_host).unwrap_or_default().into());
    s.set_backup_last_check(
        match st.last_check_at {
            Some(at) => fmt_ago(Some(at), st.now),
            None => "Not yet".to_string(),
        }
        .into(),
    );
    let problems: Vec<String> = [
        st.last_sync_error.map(|e| format!("Cloud sync: {e}")),
        st.last_hint_error.map(|e| format!("LAN address announcement: {e}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    s.set_backup_problem(problems.join(" · ").into());
    if let Some(health) = st.shelf_health {
        let banner = health.banner_text().unwrap_or_default();
        s.set_shelf_health_banner(banner.into());
        s.set_shelf_health_error(!health.is_ok());
    } else {
        s.set_shelf_health_banner("".into());
        s.set_shelf_health_error(false);
    }
    let activity: Vec<ActivityView> = st
        .recent
        .iter()
        .take(ACTIVITY_ROWS)
        .map(|ev| ActivityView {
            kind: ev.kind.as_str().into(),
            message: ev.message.as_str().into(),
            ago: fmt_ago(Some(ev.at), st.now).into(),
        })
        .collect();
    s.set_activity(ModelRc::new(VecModel::from(activity)));

    if let Some(p) = st.pipeline {
        s.set_backup_pc_stored(p.pc_stored.to_string().into());
        s.set_backup_left_to_sync(p.left_to_sync.to_string().into());
        s.set_backup_left_bytes(fmt_bytes(p.left_to_sync_bytes).into());
        s.set_backup_session_direct(p.phone_direct.to_string().into());
        s.set_backup_session_cloud(p.phone_cloud.to_string().into());
        s.set_backup_retrying(p.retrying.to_string().into());
        match (p.cloud_inbox_bytes, p.cloud_cap_bytes) {
            (Some(used), Some(cap)) if cap > 0 => {
                s.set_backup_inbox_usage(format!("{} / {}", fmt_bytes(used), fmt_bytes(cap)).into());
                s.set_backup_inbox_ratio((used as f32 / cap as f32).clamp(0.0, 1.0));
            }
            _ => {
                let label = if st.worker_url.is_some() {
                    "Checking cloud inbox…".into()
                } else {
                    "Local inbox (no cloud worker)".into()
                };
                s.set_backup_inbox_usage(label);
                s.set_backup_inbox_ratio(0.0);
            }
        }
    }

    if let Some(h) = st.health {
        s.set_backup_phone_note(h.phone_description.into());
        s.set_backup_phone_stalled(h.phone_stalled);
    } else if st.worker_url.is_some() {
        s.set_backup_phone_note("Waiting for the cloud worker to report phone backup status.".into());
        s.set_backup_phone_stalled(false);
    } else {
        s.set_backup_phone_note("Connect your cloud worker to monitor background phone backup.".into());
        s.set_backup_phone_stalled(false);
    }

    if let Some(tp) = st.throughput {
        let win = if tp.window_secs <= 3600 {
            "Last 1h".to_string()
        } else {
            format!("Last {}h", tp.window_secs / 3600)
        };
        let summary = format!(
            "{win} · {} transfer{}",
            tp.total_transfers,
            if tp.total_transfers == 1 { "" } else { "s" }
        );
        s.set_backup_throughput_summary(summary.into());
        let peak = tp.peak_bucket.max(1) as f32;
        let bars: Vec<ThroughputBarView> = tp
            .buckets
            .into_iter()
            .map(|b| ThroughputBarView {
                fraction: if b.total == 0 { 0.0 } else { (b.total as f32 / peak).clamp(0.15, 1.0) },
                total: b.total as i32,
            })
            .collect();
        s.set_backup_throughput_bars(ModelRc::new(VecModel::from(bars)));
    }
}

fn set_feedback(weak: &Weak<MainWindow>, msg: &str, is_error: bool) {
    if let Some(w) = weak.upgrade() {
        let s = w.global::<SettingsState>();
        s.set_feedback(msg.into());
        s.set_feedback_error(is_error);
    }
}
