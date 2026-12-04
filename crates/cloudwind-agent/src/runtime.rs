//! Shared live state for the running daemon: recent transfers, cloud health,
//! live settings, sync triggers, and shutdown coordination between the LAN server,
//! cloud loop, local web dashboard, and system tray.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Condvar, Mutex, OnceLock,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::{
    drops::{temp_dir_for, MAX_QUICK_TTL_SECS, MIN_QUICK_TTL_SECS},
    remote::Health,
};

#[cfg(feature = "shelf")]
use {
    crate::{localsend_glue::PromptQueue, shelf_bridge::ShelfBridge},
    cloudwind_shelf_core::{
        clamp_hover_open_delay_ms, ShelfEdge, ShelfSettings, TrustedDevice,
    },
    std::sync::MutexGuard,
};

const MAX_RECENT: usize = 50;

#[cfg(feature = "shelf")]
type SettingsWatcher = Box<dyn Fn() -> bool + Send + Sync>;

#[derive(Serialize, Clone, Debug)]
pub struct ActivityEvent {
    pub at: u64,
    /// `"direct"`, `"cloud"`, `"error"`, or `"info"`.
    pub kind: String,
    pub message: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct HealthSnapshot {
    pub phone_last_seen: Option<u64>,
    pub pending_count: u64,
    pub pending_bytes: u64,
    pub inbox_bytes: u64,
    pub cap_bytes: u64,
    pub now: u64,
    pub phone_stalled: bool,
    pub phone_description: String,
}

impl HealthSnapshot {
    pub fn from_health(h: &Health) -> Self {
        let (desc, stalled) = crate::describe_phone(h);
        Self {
            phone_last_seen: h.phone_last_seen,
            pending_count: h.pending_count,
            pending_bytes: h.pending_bytes,
            inbox_bytes: h.inbox_bytes,
            cap_bytes: h.cap_bytes,
            now: h.now,
            phone_stalled: stalled,
            phone_description: desc,
        }
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct StatusSnapshot {
    pub started_at: u64,
    pub now: u64,
    pub syncing: bool,
    pub last_check_at: Option<u64>,
    pub last_sync_error: Option<String>,
    pub last_hint_error: Option<String>,
    pub library: String,
    pub files_dir: String,
    pub receive_dir: String,
    pub quick_send_count: usize,
    pub lan_port: u16,
    pub lan_ips: Vec<String>,
    pub cert_fingerprint: String,
    pub worker_url: Option<String>,
    pub has_pairing_code: bool,
    pub total_stored: usize,
    pub backed_off: usize,
    pub session_direct: u64,
    pub session_cloud: u64,
    pub health: Option<HealthSnapshot>,
    pub recent: Vec<ActivityEvent>,
}

#[derive(Serialize, Clone, Debug)]
pub struct SettingsSnapshot {
    pub start_on_login: bool,
    pub sync_interval_secs: u64,
    pub organize_by_folder: bool,
    pub library: String,
    pub files_dir: String,
    pub receive_dir: String,
    pub temp_dir: String,
    pub quick_send_ttl_secs: u64,
    pub lan_port: u16,
    pub ui_port: u16,
    pub config_path: String,
    pub installed: bool,
    pub install_dir: Option<String>,
    pub exe_path: String,
    pub version: String,
    pub device_name: String,
    pub default_device_name: String,
    pub theme: String,
    #[cfg(feature = "shelf")]
    pub shelf: ShelfSettings,
    #[cfg(feature = "shelf")]
    pub localsend_pin_set: bool,
}

#[derive(Deserialize, Default, Debug)]
pub struct SettingsPatch {
    pub start_on_login: Option<bool>,
    pub sync_interval_secs: Option<u64>,
    pub organize_by_folder: Option<bool>,
    pub library: Option<String>,
    pub files_dir: Option<String>,
    pub receive_dir: Option<String>,
    pub quick_send_ttl_secs: Option<u64>,
    pub ui_port: Option<u16>,
    pub device_name: Option<String>,
    pub theme: Option<String>,
    #[cfg(feature = "shelf")]
    pub shelf: Option<ShelfSettingsPatch>,
}

#[cfg(feature = "shelf")]
#[derive(Deserialize, Default)]
pub struct ShelfSettingsPatch {
    enabled: Option<bool>,
    hotkey: Option<String>,
    hot_zone_enabled: Option<bool>,
    hot_zone_edge: Option<ShelfEdge>,
    hover_open_enabled: Option<bool>,
    hover_open_delay_ms: Option<u32>,
    auto_reveal: Option<bool>,
    clipboard_capture: Option<bool>,
    retention: Option<ClipboardRetentionPatch>,
    link_preview_opt_in: Option<bool>,
    localsend_enabled: Option<bool>,
    // Missing leaves the PIN in place. An empty string clears it.
    localsend_pin: Option<String>,
    remove_trusted_device: Option<String>,
}

#[cfg(feature = "shelf")]
impl std::fmt::Debug for ShelfSettingsPatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShelfSettingsPatch").finish_non_exhaustive()
    }
}

#[cfg(feature = "shelf")]
#[derive(Deserialize)]
struct ClipboardRetentionPatch {
    clipboard_max_items: Option<usize>,
    clipboard_max_age_secs: Option<u64>,
}

#[cfg(feature = "shelf")]
impl ShelfSettingsPatch {
    fn apply(self, s: &mut ShelfSettings) -> Result<()> {
        if let Some(hotkey) = self.hotkey {
            cloudwind_platform::parse_hotkey(&hotkey)?;
            s.hotkey = hotkey.trim().to_owned();
        }
        if let Some(pin) = self.localsend_pin {
            if pin.len() > 64 || pin.chars().any(char::is_control) {
                bail!("LocalSend PIN must be at most 64 bytes with no control characters");
            }
            s.localsend_pin = Some(pin).filter(|pin| !pin.is_empty());
        }
        s.enabled = self.enabled.unwrap_or(s.enabled);
        s.hot_zone_enabled = self.hot_zone_enabled.unwrap_or(s.hot_zone_enabled);
        s.hot_zone_edge = self.hot_zone_edge.unwrap_or(s.hot_zone_edge);
        s.hover_open_enabled = self.hover_open_enabled.unwrap_or(s.hover_open_enabled);
        if let Some(delay_ms) = self.hover_open_delay_ms {
            s.hover_open_delay_ms = clamp_hover_open_delay_ms(delay_ms);
        }
        s.auto_reveal = self.auto_reveal.unwrap_or(s.auto_reveal);
        s.clipboard_capture = self.clipboard_capture.unwrap_or(s.clipboard_capture);
        s.link_preview_opt_in = self.link_preview_opt_in.unwrap_or(s.link_preview_opt_in);
        s.localsend_enabled = self.localsend_enabled.unwrap_or(s.localsend_enabled);
        if let Some(retention) = self.retention {
            if let Some(items) = retention.clipboard_max_items {
                s.retention.clipboard_max_items = items;
            }
            if let Some(secs) = retention.clipboard_max_age_secs {
                s.retention.clipboard_max_age_secs = secs;
            }
        }
        if let Some(id) = self.remove_trusted_device {
            s.trusted_devices.retain(|d| !d.id.0.eq_ignore_ascii_case(&id));
        }
        Ok(())
    }
}

struct Live {
    syncing: bool,
    last_check_at: Option<u64>,
    last_sync_error: Option<String>,
    last_hint_error: Option<String>,
    health: Option<HealthSnapshot>,
    session_direct: u64,
    session_cloud: u64,
    recent: VecDeque<ActivityEvent>,
    library: PathBuf,
    files_dir: PathBuf,
    receive_dir: PathBuf,
    ui_port: u16,
    device_name: Option<String>,
    theme: String,
    #[cfg(feature = "shelf")]
    shelf: ShelfSettings,
}

#[derive(Clone)]
pub struct PairingSource {
    pub key_b64: String,
    pub backup: Option<(String, String)>,
    pub lan_port: u16,
    pub fingerprint: [u8; 32],
}

impl PairingSource {
    pub fn encode(&self, pair_token: &str, pc_name: &str, addrs: &[String]) -> String {
        use cloudwind_core::base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        use serde_json::json;

        let address_bytes: Vec<u8> = addrs.iter()
            .filter_map(|addr| addr.parse::<std::net::Ipv4Addr>().ok())
            .flat_map(|addr| addr.octets())
            .collect();
        let mut payload = json!({
            "v": 2,
            "f": URL_SAFE_NO_PAD.encode(self.fingerprint),
            "t": pair_token,
            "n": pc_name,
            "a": URL_SAFE_NO_PAD.encode(address_bytes),
        });
        if self.lan_port != crate::lan::DEFAULT_PORT {
            payload["p"] = json!(self.lan_port);
        }
        if let Some((url, token)) = &self.backup {
            payload["k"] = json!(self.key_b64);
            payload["u"] = json!(url);
            payload["b"] = json!(token);
        }

        format!("cloudwind://pair/{}", URL_SAFE_NO_PAD.encode(payload.to_string()))
    }
}

pub struct Runtime {
    pub started_at: u64,
    pub config_path: Option<PathBuf>,
    pub lan_port: u16,
    pub cert_fingerprint: String,
    pub worker_url: Option<String>,
    pub pairing_code: Option<String>,
    pub ui_url: String,
    interval_secs: AtomicU64,
    organize_by_folder: AtomicBool,
    quick_send_ttl_secs: AtomicU64,
    live: Mutex<Live>,
    tray_thread_id: AtomicU32,
    tray_autostart_dirty: AtomicBool,
    wake_lock: Mutex<bool>,
    wake_cv: Condvar,
    shutdown: AtomicBool,
    pub(crate) paired_devices: OnceLock<Arc<crate::paired_devices::PairedDevices>>,
    pairing_source: OnceLock<PairingSource>,
    #[cfg(feature = "shelf")]
    settings_lock: Mutex<()>,
    /// Run after a settings change or a shutdown request; a hook returning `false` is dropped.
    #[cfg(feature = "shelf")]
    settings_watchers: Mutex<Vec<SettingsWatcher>>,
    #[cfg(feature = "shelf")]
    pub(crate) shelf_bridge: OnceLock<Arc<ShelfBridge>>,
    /// The shelf runtime owns the API, which itself holds an Arc to this runtime.
    #[cfg(feature = "shelf")]
    pub(crate) shelf_api: OnceLock<std::sync::Weak<crate::shelf_api::AgentShelfApi>>,
    #[cfg(feature = "shelf")]
    pub(crate) outbox: OnceLock<Arc<crate::outbox::Outbox>>,
    #[cfg(all(feature = "shelf", windows))]
    pub(crate) shelf_ui: OnceLock<Arc<dyn crate::shelf_runtime::ShelfUiHandle>>,
    #[cfg(feature = "shelf")]
    pub(crate) localsend_prompts: PromptQueue,
}

pub fn default_device_name() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "Cloudwind PC".to_string()
    } else {
        cleaned
    }
}

pub fn normalize_theme(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "black" | "oled" => Some("black"),
        "dark" => Some("dark"),
        "system" => Some("system"),
        _ => None,
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl Runtime {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config_path: Option<PathBuf>,
        library: PathBuf,
        files_dir: PathBuf,
        receive_dir: PathBuf,
        quick_send_ttl_secs: u64,
        lan_port: u16,
        ui_port: u16,
        interval_secs: u64,
        organize_by_folder: bool,
        cert_fingerprint: String,
        worker_url: Option<String>,
        pairing_code: Option<String>,
        ui_url: String,
    ) -> Self {
        Self {
            started_at: now_secs(),
            config_path,
            lan_port,
            cert_fingerprint,
            worker_url,
            pairing_code,
            ui_url,
            interval_secs: AtomicU64::new(interval_secs.clamp(10, 3600)),
            organize_by_folder: AtomicBool::new(organize_by_folder),
            quick_send_ttl_secs: AtomicU64::new(quick_send_ttl_secs.clamp(MIN_QUICK_TTL_SECS, MAX_QUICK_TTL_SECS)),
            live: Mutex::new(Live {
                syncing: false,
                last_check_at: None,
                last_sync_error: None,
                last_hint_error: None,
                health: None,
                session_direct: 0,
                session_cloud: 0,
                recent: VecDeque::new(),
                library,
                files_dir,
                receive_dir,
                ui_port,
                device_name: None,
                theme: "black".to_string(),
                #[cfg(feature = "shelf")]
                shelf: ShelfSettings::default(),
            }),
            tray_thread_id: AtomicU32::new(0),
            tray_autostart_dirty: AtomicBool::new(false),
            wake_lock: Mutex::new(false),
            wake_cv: Condvar::new(),
            shutdown: AtomicBool::new(false),
            paired_devices: OnceLock::new(),
            pairing_source: OnceLock::new(),
            #[cfg(feature = "shelf")]
            settings_lock: Mutex::new(()),
            #[cfg(feature = "shelf")]
            settings_watchers: Mutex::new(Vec::new()),
            #[cfg(feature = "shelf")]
            shelf_bridge: OnceLock::new(),
            #[cfg(feature = "shelf")]
            shelf_api: OnceLock::new(),
            #[cfg(feature = "shelf")]
            outbox: OnceLock::new(),
            #[cfg(all(feature = "shelf", windows))]
            shelf_ui: OnceLock::new(),
            #[cfg(feature = "shelf")]
            localsend_prompts: PromptQueue::default(),
        }
    }

    pub fn set_paired_devices(&self, devices: Arc<crate::paired_devices::PairedDevices>) {
        let _ = self.paired_devices.set(devices);
    }

    pub fn paired_devices(&self) -> Option<&Arc<crate::paired_devices::PairedDevices>> {
        self.paired_devices.get()
    }

    pub fn set_pairing_source(&self, source: PairingSource) {
        let _ = self.pairing_source.set(source);
    }

    pub fn has_pairing_code(&self) -> bool {
        self.pairing_source.get().is_some() || self.pairing_code.is_some()
    }

    /// Build a fresh pairing code with a single-use `pair_token` (when `PairingSource` is set),
    /// current PC name, and current LAN addresses.
    pub fn generate_pairing_code(&self) -> Option<String> {
        if let Some(src) = self.pairing_source.get() {
            let pair_token = self
                .paired_devices
                .get()?
                .create_offer(crate::paired_devices::now_secs())
                .ok()?;
            return Some(src.encode(&pair_token, &self.device_name(), &crate::local_addrs()));
        }
        self.pairing_code.clone()
    }

    pub fn register_tray_thread(&self, tid: u32) {
        self.tray_thread_id.store(tid, Ordering::Release);
    }

    pub fn notify_tray_autostart_changed(&self) {
        self.tray_autostart_dirty.store(true, Ordering::Release);
        self.wake_tray_thread();
    }

    /// Wake the plain tray message loop (used when there is no shelf window).
    fn wake_tray_thread(&self) {
        #[cfg(windows)]
        {
            let tid = self.tray_thread_id.load(Ordering::Acquire);
            if tid != 0 {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                        tid,
                        windows_sys::Win32::UI::WindowsAndMessaging::WM_APP,
                        0,
                        0,
                    );
                }
            }
        }
    }

    pub fn take_tray_autostart_dirty(&self) -> bool {
        self.tray_autostart_dirty.swap(false, Ordering::AcqRel)
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn shelf_api(&self) -> Option<Arc<crate::shelf_api::AgentShelfApi>> {
        self.shelf_api.get().and_then(std::sync::Weak::upgrade)
    }

    pub fn library_path(&self) -> PathBuf {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).library.clone()
    }

    pub fn files_dir(&self) -> PathBuf {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).files_dir.clone()
    }

    pub fn receive_dir(&self) -> PathBuf {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).receive_dir.clone()
    }

    pub fn load_identity_prefs(&self, device_name: Option<String>, theme: Option<String>) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        g.device_name = device_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s.len() <= 64 && !s.chars().any(char::is_control));
        if let Some(t) = theme.as_deref().and_then(normalize_theme) {
            g.theme = t.to_string();
        }
    }

    pub fn device_name(&self) -> String {
        let g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        g.device_name.clone().unwrap_or_else(default_device_name)
    }

    #[cfg(test)]
    pub fn theme(&self) -> String {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).theme.clone()
    }

    pub fn health_phone_last_seen(&self) -> Option<u64> {
        self.live
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .health
            .as_ref()
            .and_then(|h| h.phone_last_seen)
    }

    pub fn quick_send_ttl_secs(&self) -> u64 {
        self.quick_send_ttl_secs.load(Ordering::Relaxed)
    }

    pub fn interval_secs(&self) -> u64 {
        self.interval_secs.load(Ordering::Relaxed)
    }

    pub fn organize_by_folder(&self) -> bool {
        self.organize_by_folder.load(Ordering::Relaxed)
    }

    pub fn set_syncing(&self, syncing: bool) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        g.syncing = syncing;
        if !syncing {
            g.last_check_at = Some(now_secs());
        }
    }

    pub fn set_sync_error(&self, err: Option<String>) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        g.last_sync_error = err;
    }

    pub fn set_hint_error(&self, err: Option<String>) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        g.last_hint_error = err;
    }

    pub fn set_health(&self, h: Health) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        g.health = Some(HealthSnapshot::from_health(&h));
    }

    pub fn record_direct(&self, name: &str, duplicate: bool) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        if !duplicate {
            g.session_direct += 1;
        }
        let msg = if duplicate {
            format!("{name} (already in library)")
        } else {
            name.to_string()
        };
        push_event(&mut g.recent, "direct", msg);
    }

    pub fn record_cloud(&self, name: &str) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        g.session_cloud += 1;
        push_event(&mut g.recent, "cloud", name.to_string());
    }

    pub fn record_drop(&self, name: &str, is_quick: bool, is_direct: bool) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        if is_direct {
            g.session_direct += 1;
        } else {
            g.session_cloud += 1;
        }
        let kind = if is_quick { "quick" } else { "saved" };
        let prefix = if is_quick { "Quick Send" } else { "Save to PC" };
        push_event(&mut g.recent, kind, format!("{prefix} / {name}"));
    }

    pub fn record_error(&self, msg: String) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        push_event(&mut g.recent, "error", msg);
    }

    pub fn record_info(&self, msg: String) {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        push_event(&mut g.recent, "info", msg);
    }

    pub fn snapshot(
        &self,
        total_stored: usize,
        backed_off: usize,
        quick_send_count: usize,
        lan_ips: Vec<String>,
    ) -> StatusSnapshot {
        let g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        StatusSnapshot {
            started_at: self.started_at,
            now: now_secs(),
            syncing: g.syncing,
            last_check_at: g.last_check_at,
            last_sync_error: g.last_sync_error.clone(),
            last_hint_error: g.last_hint_error.clone(),
            library: g.library.display().to_string(),
            files_dir: g.files_dir.display().to_string(),
            receive_dir: g.receive_dir.display().to_string(),
            quick_send_count,
            lan_port: self.lan_port,
            lan_ips,
            cert_fingerprint: self.cert_fingerprint.clone(),
            worker_url: self.worker_url.clone(),
            has_pairing_code: self.has_pairing_code(),
            total_stored,
            backed_off,
            session_direct: g.session_direct,
            session_cloud: g.session_cloud,
            health: g.health.clone(),
            recent: g.recent.iter().cloned().collect(),
        }
    }

    pub fn settings_snapshot(&self) -> SettingsSnapshot {
        let g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "shelf")]
        let (shelf, localsend_pin_set) = {
            let mut shelf = g.shelf.clone();
            shelf.retention.quick_send_ttl_secs = self.quick_send_ttl_secs();
            let pin_set = shelf.localsend_pin.take().is_some();
            (shelf, pin_set)
        };
        SettingsSnapshot {
            start_on_login: crate::autostart::is_enabled(),
            sync_interval_secs: self.interval_secs(),
            organize_by_folder: self.organize_by_folder(),
            library: g.library.display().to_string(),
            files_dir: g.files_dir.display().to_string(),
            receive_dir: g.receive_dir.display().to_string(),
            temp_dir: temp_dir_for(&g.receive_dir).display().to_string(),
            quick_send_ttl_secs: self.quick_send_ttl_secs(),
            lan_port: self.lan_port,
            ui_port: g.ui_port,
            config_path: self
                .config_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            installed: crate::install::is_installed(),
            install_dir: crate::install::install_dir().map(|p| p.display().to_string()),
            exe_path: std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            device_name: g.device_name.clone().unwrap_or_else(default_device_name),
            default_device_name: default_device_name(),
            theme: g.theme.clone(),
            #[cfg(feature = "shelf")]
            shelf,
            #[cfg(feature = "shelf")]
            localsend_pin_set,
        }
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn lock_settings(&self) -> MutexGuard<'_, ()> {
        self.settings_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn load_shelf_settings(&self, mut settings: ShelfSettings) {
        settings.hover_open_delay_ms = clamp_hover_open_delay_ms(settings.hover_open_delay_ms);
        self.live.lock().unwrap_or_else(|e| e.into_inner()).shelf = settings;
        self.notify_settings_changed();
    }

    /// Call `hook` after every settings change and on shutdown, until it returns `false`. The
    /// hook must be quick and must not call back into the runtime's settings.
    #[cfg(feature = "shelf")]
    pub(crate) fn watch_settings(&self, hook: impl Fn() -> bool + Send + Sync + 'static) {
        self.settings_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(hook));
    }

    #[cfg(feature = "shelf")]
    fn notify_settings_changed(&self) {
        self.settings_watchers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|hook| hook());
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn shelf_settings(&self) -> ShelfSettings {
        let mut s = self.with_shelf_settings(Clone::clone);
        s.retention.quick_send_ttl_secs = self.quick_send_ttl_secs();
        s
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn with_shelf_settings<T>(&self, read: impl FnOnce(&ShelfSettings) -> T) -> T {
        read(&self.live.lock().unwrap_or_else(|e| e.into_inner()).shelf)
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn localsend_enabled(&self) -> bool {
        self.with_shelf_settings(|s| s.localsend_enabled)
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn trust_localsend_device(&self, device: TrustedDevice) -> Result<()> {
        let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let mut shelf = g.shelf.clone();
        shelf.trusted_devices.retain(|d| !d.id.0.eq_ignore_ascii_case(&device.id.0));
        shelf.trusted_devices.push(device);
        if let Some(path) = &self.config_path {
            crate::update_config_file(path, None, None, None, None, None, None, None, None, None, Some(&shelf))?;
        }
        g.shelf = shelf;
        drop(g);
        self.notify_settings_changed();
        Ok(())
    }

    pub fn update_settings(&self, patch: SettingsPatch) -> Result<SettingsSnapshot> {
        #[cfg(feature = "shelf")]
        let _settings = self.lock_settings();
        #[cfg(feature = "shelf")]
        let new_shelf = if let Some(shelf_patch) = patch.shelf {
            let mut shelf = self.shelf_settings();
            shelf_patch.apply(&mut shelf)?;
            Some(shelf)
        } else {
            None
        };
        if let Some(enable) = patch.start_on_login {
            crate::autostart::set_enabled(enable)?;
            self.notify_tray_autostart_changed();
        }

        let mut persist_cfg = false;
        #[cfg(feature = "shelf")]
        if new_shelf.is_some() {
            persist_cfg = true;
        }
        let mut new_interval: Option<u64> = None;
        let mut new_library: Option<PathBuf> = None;
        let mut new_files_dir: Option<PathBuf> = None;
        let mut new_receive_dir: Option<PathBuf> = None;
        let mut new_quick_ttl: Option<u64> = None;
        let mut new_ui_port: Option<u16> = None;
        let mut new_organize: Option<bool> = None;
        let mut new_device_name: Option<Option<String>> = None;
        let mut new_theme: Option<String> = None;

        if let Some(secs) = patch.sync_interval_secs {
            if !(10..=3600).contains(&secs) {
                bail!("sync interval must be between 10 and 3600 seconds");
            }
            self.interval_secs.store(secs, Ordering::Relaxed);
            new_interval = Some(secs);
            persist_cfg = true;
        }

        if let Some(org) = patch.organize_by_folder {
            self.organize_by_folder.store(org, Ordering::Relaxed);
            new_organize = Some(org);
            persist_cfg = true;
        }

        if let Some(ref lib) = patch.library {
            let trimmed = lib.trim();
            if trimmed.is_empty() {
                bail!("library folder path cannot be empty");
            }
            let p = PathBuf::from(trimmed);
            std::fs::create_dir_all(&p)?;
            new_library = Some(p);
            persist_cfg = true;
        }

        if let Some(ref files) = patch.files_dir {
            let trimmed = files.trim();
            if trimmed.is_empty() {
                bail!("files backup folder path cannot be empty");
            }
            let p = PathBuf::from(trimmed);
            std::fs::create_dir_all(&p)?;
            new_files_dir = Some(p);
            persist_cfg = true;
        }

        if let Some(ref recv) = patch.receive_dir {
            let trimmed = recv.trim();
            if trimmed.is_empty() {
                bail!("received files folder path cannot be empty");
            }
            let p = PathBuf::from(trimmed);
            std::fs::create_dir_all(&p)?;
            new_receive_dir = Some(p);
            persist_cfg = true;
        }

        if let Some(ttl) = patch.quick_send_ttl_secs {
            if !(MIN_QUICK_TTL_SECS..=MAX_QUICK_TTL_SECS).contains(&ttl) {
                bail!("Quick Send auto-delete must be between 5 minutes and 30 days");
            }
            #[cfg(not(feature = "shelf"))]
            self.quick_send_ttl_secs.store(ttl, Ordering::Relaxed);
            new_quick_ttl = Some(ttl);
            persist_cfg = true;
        }

        if let Some(port) = patch.ui_port {
            if port < 1024 {
                bail!("dashboard port must be between 1024 and 65535");
            }
            new_ui_port = Some(port);
            persist_cfg = true;
        }

        if let Some(ref name) = patch.device_name {
            let trimmed = name.trim();
            if trimmed.len() > 64 || trimmed.chars().any(char::is_control) {
                bail!("device name must be at most 64 bytes with no control characters");
            }
            new_device_name = Some(if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            });
            persist_cfg = true;
        }

        if let Some(ref raw_theme) = patch.theme {
            let Some(norm) = normalize_theme(raw_theme) else {
                bail!("theme must be 'black', 'dark', or 'system'");
            };
            new_theme = Some(norm.to_string());
            persist_cfg = true;
        }

        if persist_cfg {
            if let Some(cfg_path) = &self.config_path {
                crate::update_config_file(
                    cfg_path,
                    new_library.as_deref(),
                    new_files_dir.as_deref(),
                    new_receive_dir.as_deref(),
                    new_quick_ttl,
                    new_interval,
                    new_ui_port,
                    new_organize,
                    new_device_name.as_ref().map(|o| o.as_deref()),
                    new_theme.as_deref(),
                    #[cfg(feature = "shelf")]
                    new_shelf.as_ref(),
                )?;
            }
            #[cfg(feature = "shelf")]
            if let Some(ttl) = new_quick_ttl {
                if let Some(bridge) = self.shelf_bridge.get() {
                    if let Err(err) = bridge.set_quick_ttl(ttl) {
                        self.record_error(format!("Shelf could not update Quick Send expiry: {err:#}"));
                    }
                }
                self.quick_send_ttl_secs.store(ttl, Ordering::Relaxed);
            }
            let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "shelf")]
            if let Some(shelf) = new_shelf {
                if !shelf.localsend_enabled {
                    self.localsend_prompts.clear();
                }
                g.shelf = shelf;
            }
            if let Some(p) = new_library {
                g.library = p;
            }
            if let Some(p) = new_files_dir {
                g.files_dir = p;
            }
            if let Some(p) = new_receive_dir {
                g.receive_dir = p;
            }
            if let Some(port) = new_ui_port {
                g.ui_port = port;
            }
            if let Some(name) = new_device_name {
                g.device_name = name;
            }
            if let Some(theme) = new_theme {
                g.theme = theme;
            }
        }

        #[cfg(feature = "shelf")]
        self.notify_settings_changed();
        if new_interval.is_some() {
            self.trigger_sync();
        }

        Ok(self.settings_snapshot())
    }

    /// Wake the cloud sync loop immediately (e.g. "Sync now" from tray or web UI).
    pub fn trigger_sync(&self) {
        let mut w = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        *w = true;
        self.wake_cv.notify_all();
    }

    /// Wait up to `dur` for either a manual sync trigger or shutdown.
    /// Returns `false` if shutdown was requested.
    pub fn wait_or_shutdown(&self, dur: Duration) -> bool {
        if self.is_shutdown() {
            return false;
        }
        let mut w = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        if *w {
            *w = false;
            return !self.is_shutdown();
        }
        let (mut w, _) = self.wake_cv.wait_timeout(w, dur).unwrap_or_else(|e| e.into_inner());
        *w = false;
        !self.is_shutdown()
    }

    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        #[cfg(feature = "shelf")]
        self.notify_settings_changed();
        self.wake_tray_thread();
        let mut w = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        *w = true;
        self.wake_cv.notify_all();
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }
}

fn push_event(recent: &mut VecDeque<ActivityEvent>, kind: &str, message: String) {
    recent.push_front(ActivityEvent {
        at: now_secs(),
        kind: kind.to_string(),
        message,
    });
    while recent.len() > MAX_RECENT {
        recent.pop_back();
    }
}

/// [`trim_memory`] once transfers have been quiet for a moment. Trimming after every received file
/// emptied the working set between back-to-back requests, so each next file faulted everything back
/// in (about 20 ms per small file, docs/LAN_SPEED.md). One trim after the burst keeps the RAM win.
pub fn trim_memory_when_idle() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static PENDING: AtomicBool = AtomicBool::new(false);
    const QUIET_MS: u64 = 3000;
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    LAST.store(now(), Ordering::Relaxed);
    if PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("trim-idle".into()).stack_size(64 * 1024).spawn(move || loop {
        let quiet = now().saturating_sub(LAST.load(Ordering::Relaxed));
        if quiet >= QUIET_MS {
            PENDING.store(false, Ordering::Release);
            trim_memory();
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(QUIET_MS - quiet));
    });
    if spawned.is_err() {
        PENDING.store(false, Ordering::Release);
    }
}

/// Compact the heap and trim cold working-set pages back to the OS when idle.
/// On Windows, this dramatically shrinks resident RAM (Working Set) between transfers
/// with zero impact on correctness — hot pages fault back in sub-microseconds if needed.
pub fn trim_memory() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::{
            Memory::{GetProcessHeap, HeapCompact, SetProcessWorkingSetSizeEx},
            Threading::GetCurrentProcess,
        };
        let heap = GetProcessHeap();
        if !heap.is_null() {
            HeapCompact(heap, 0);
        }
        SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
    }
}

/// Open a URL, folder, or file in the OS default handler without invoking a shell (`cmd.exe`),
/// so filenames containing `&`, `%`, `^`, or spaces are never interpreted as shell metacharacters.
pub fn open_target(target: &str) {
    #[cfg(windows)]
    {
        use std::iter::once;
        use windows_sys::Win32::UI::{
            Shell::ShellExecuteW,
            WindowsAndMessaging::SW_SHOWNORMAL,
        };
        let op: Vec<u16> = "open".encode_utf16().chain(once(0)).collect();
        let file: Vec<u16> = target.encode_utf16().chain(once(0)).collect();
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(target).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    }
}

/// Reveal a specific file in the OS file manager (highlights the file in Windows Explorer / macOS Finder).
pub fn reveal_in_folder(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Quote the target path via `raw_arg` so paths containing spaces or commas select accurately.
        let escaped = path.display().to_string().replace('"', "");
        let _ = std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{escaped}\""))
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(parent) = path.parent() {
            let _ = std::process::Command::new("xdg-open").arg(parent).spawn();
        }
    }
}
