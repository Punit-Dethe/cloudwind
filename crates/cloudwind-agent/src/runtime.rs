//! Shared live state for the running daemon: recent transfers, cloud health,
//! live settings, sync triggers, and shutdown coordination between the LAN server,
//! cloud loop, local web dashboard, and system tray.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    cloud::{CloudClient, CloudConfigReq, CloudSummary, DynamicCloud},
    drops::{same_dir_path, temp_dir_for, MAX_QUICK_TTL_SECS, MIN_QUICK_TTL_SECS},
    remote::{Health, RemoteInbox},
    s3::{S3Cfg, S3Inbox},
};

const MAX_RECENT: usize = 50;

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
    pub temp_dir: String,
    pub quick_send_count: usize,
    pub lan_port: u16,
    pub lan_ips: Vec<String>,
    pub cert_fingerprint: String,
    pub worker_url: Option<String>,
    pub cloud: CloudSummary,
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
    pub temp_dir_custom: bool,
    pub quick_send_ttl_secs: u64,
    pub cloud: CloudSummary,
    pub lan_port: u16,
    pub ui_port: u16,
    pub config_path: String,
    pub installed: bool,
    pub install_dir: Option<String>,
    pub exe_path: String,
    pub version: String,
}

#[derive(Deserialize, Default, Debug)]
pub struct SettingsPatch {
    pub start_on_login: Option<bool>,
    pub sync_interval_secs: Option<u64>,
    pub organize_by_folder: Option<bool>,
    pub library: Option<String>,
    pub files_dir: Option<String>,
    pub receive_dir: Option<String>,
    pub temp_dir: Option<String>,
    pub quick_send_ttl_secs: Option<u64>,
    pub ui_port: Option<u16>,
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
    custom_temp_dir: Option<PathBuf>,
    ui_port: u16,
    cloud_summary: CloudSummary,
    pairing_code: Option<String>,
}

pub struct Runtime {
    pub started_at: u64,
    pub config_path: Option<PathBuf>,
    pub lan_port: u16,
    pub cert_fingerprint: String,
    pub ui_url: String,
    library_key_b64: String,
    cloud: Arc<DynamicCloud>,
    interval_secs: AtomicU64,
    organize_by_folder: AtomicBool,
    quick_send_ttl_secs: AtomicU64,
    live: Mutex<Live>,
    tray_thread_id: AtomicU32,
    tray_autostart_dirty: AtomicBool,
    wake_lock: Mutex<bool>,
    wake_cv: Condvar,
    shutdown: AtomicBool,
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
        custom_temp_dir: Option<PathBuf>,
        quick_send_ttl_secs: u64,
        lan_port: u16,
        ui_port: u16,
        interval_secs: u64,
        organize_by_folder: bool,
        cert_fingerprint: String,
        library_key_b64: String,
        cloud: Arc<DynamicCloud>,
        cloud_summary: CloudSummary,
        pairing_code: Option<String>,
        ui_url: String,
    ) -> Self {
        Self {
            started_at: now_secs(),
            config_path,
            lan_port,
            cert_fingerprint,
            ui_url,
            library_key_b64,
            cloud,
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
                custom_temp_dir,
                ui_port,
                cloud_summary,
                pairing_code,
            }),
            tray_thread_id: AtomicU32::new(0),
            tray_autostart_dirty: AtomicBool::new(false),
            wake_lock: Mutex::new(false),
            wake_cv: Condvar::new(),
            shutdown: AtomicBool::new(false),
        }
    }

    pub fn register_tray_thread(&self, tid: u32) {
        self.tray_thread_id.store(tid, Ordering::Release);
    }

    pub fn notify_tray_autostart_changed(&self) {
        self.tray_autostart_dirty.store(true, Ordering::Release);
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

    pub fn library_path(&self) -> PathBuf {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).library.clone()
    }

    pub fn files_dir(&self) -> PathBuf {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).files_dir.clone()
    }

    pub fn receive_dir(&self) -> PathBuf {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).receive_dir.clone()
    }

    pub fn temp_dir(&self) -> PathBuf {
        let g = self.live.lock().unwrap_or_else(|e| e.into_inner());
        g.custom_temp_dir
            .clone()
            .unwrap_or_else(|| temp_dir_for(&g.receive_dir))
    }

    pub fn pairing_code(&self) -> Option<String> {
        self.live.lock().unwrap_or_else(|e| e.into_inner()).pairing_code.clone()
    }

    pub fn cloud_client(&self) -> Option<CloudClient> {
        self.cloud.get()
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
        let effective_temp = g
            .custom_temp_dir
            .clone()
            .unwrap_or_else(|| temp_dir_for(&g.receive_dir));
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
            temp_dir: effective_temp.display().to_string(),
            quick_send_count,
            lan_port: self.lan_port,
            lan_ips,
            cert_fingerprint: self.cert_fingerprint.clone(),
            worker_url: g.cloud_summary.worker_url.clone(),
            cloud: g.cloud_summary.clone(),
            has_pairing_code: g.pairing_code.is_some(),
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
        let effective_temp = g
            .custom_temp_dir
            .clone()
            .unwrap_or_else(|| temp_dir_for(&g.receive_dir));
        SettingsSnapshot {
            start_on_login: crate::autostart::is_enabled(),
            sync_interval_secs: self.interval_secs(),
            organize_by_folder: self.organize_by_folder(),
            library: g.library.display().to_string(),
            files_dir: g.files_dir.display().to_string(),
            receive_dir: g.receive_dir.display().to_string(),
            temp_dir: effective_temp.display().to_string(),
            temp_dir_custom: g.custom_temp_dir.is_some(),
            quick_send_ttl_secs: self.quick_send_ttl_secs(),
            cloud: g.cloud_summary.clone(),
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
        }
    }

    pub fn update_settings(&self, patch: SettingsPatch) -> Result<SettingsSnapshot> {
        if let Some(enable) = patch.start_on_login {
            crate::autostart::set_enabled(enable)?;
            self.notify_tray_autostart_changed();
        }

        let mut persist_cfg = false;
        let mut new_interval: Option<u64> = None;
        let mut new_library: Option<PathBuf> = None;
        let mut new_files_dir: Option<PathBuf> = None;
        let mut new_receive_dir: Option<PathBuf> = None;
        // Outer Option = whether patched; Inner Option = Some(custom) or None(reset to default).
        let mut new_temp_dir: Option<Option<PathBuf>> = None;
        let mut new_quick_ttl: Option<u64> = None;
        let mut new_ui_port: Option<u16> = None;
        let mut new_organize: Option<bool> = None;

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

        let (cur_recv, cur_custom_temp) = {
            let g = self.live.lock().unwrap_or_else(|e| e.into_inner());
            (g.receive_dir.clone(), g.custom_temp_dir.clone())
        };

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

        let effective_recv = new_receive_dir.as_ref().unwrap_or(&cur_recv);

        if let Some(ref temp) = patch.temp_dir {
            let trimmed = temp.trim();
            if trimmed.is_empty() {
                new_temp_dir = Some(None);
                persist_cfg = true;
            } else {
                let p = PathBuf::from(trimmed);
                if same_dir_path(&p, effective_recv) {
                    bail!("temporary folder must be different from received folder");
                }
                std::fs::create_dir_all(&p)?;
                new_temp_dir = Some(Some(p));
                persist_cfg = true;
            }
        } else if let (Some(ref next_recv), Some(ref existing_temp)) = (&new_receive_dir, &cur_custom_temp) {
            if same_dir_path(next_recv, existing_temp) {
                bail!("received folder must be different from temporary folder");
            }
        }

        if let Some(ttl) = patch.quick_send_ttl_secs {
            if !(MIN_QUICK_TTL_SECS..=MAX_QUICK_TTL_SECS).contains(&ttl) {
                bail!("Quick Send auto-delete must be between 5 minutes and 30 days");
            }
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

        if persist_cfg {
            if let Some(cfg_path) = &self.config_path {
                crate::update_config_file(
                    cfg_path,
                    new_library.as_deref(),
                    new_files_dir.as_deref(),
                    new_receive_dir.as_deref(),
                    new_temp_dir.as_ref().map(|o| o.as_deref()),
                    new_quick_ttl,
                    new_interval,
                    new_ui_port,
                    new_organize,
                )?;
            }
            let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = new_library {
                g.library = p;
            }
            if let Some(p) = new_files_dir {
                g.files_dir = p;
            }
            if let Some(p) = new_receive_dir {
                g.receive_dir = p;
            }
            if let Some(t) = new_temp_dir {
                g.custom_temp_dir = t;
            }
            if let Some(port) = new_ui_port {
                g.ui_port = port;
            }
        }

        if new_interval.is_some() {
            self.trigger_sync();
        }

        Ok(self.settings_snapshot())
    }

    fn resolve_cloud_req(&self, req: CloudConfigReq) -> Result<ResolvedCloud> {
        let existing_cfg = self
            .config_path
            .as_deref()
            .and_then(|p| crate::load_config_only(p).ok());
        match req {
            CloudConfigReq::Cloudflare {
                url,
                agent_token,
                phone_token,
            } => {
                let url = url.trim().trim_end_matches('/').to_string();
                if !(url.starts_with("https://") || url.starts_with("http://")) {
                    bail!("Worker URL must start with https:// or http://");
                }
                let prev = existing_cfg.as_ref().and_then(|c| c.worker.as_ref());
                let agent = agent_token
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| prev.map(|w| w.agent_token.clone()))
                    .context("agent token is required")?;
                let phone = phone_token
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| prev.and_then(|w| w.phone_token.clone()));
                Ok(ResolvedCloud::Worker(crate::WorkerCfg {
                    url,
                    agent_token: agent,
                    phone_token: phone,
                }))
            }
            CloudConfigReq::S3 {
                endpoint,
                region,
                bucket,
                access_key_id,
                secret_access_key,
                prefix,
                path_style,
                cap_bytes,
                grace_days,
            } => {
                let prev = existing_cfg.as_ref().and_then(|c| c.s3.as_ref());
                let secret = secret_access_key
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| prev.map(|s| s.secret_access_key.clone()))
                    .context("S3 secret access key is required")?;
                let clean_prefix = prefix
                    .map(|s| s.trim().trim_matches('/').to_string())
                    .filter(|s| !s.is_empty());
                let cfg = S3Cfg {
                    endpoint: endpoint.trim().trim_end_matches('/').to_string(),
                    region: region.trim().to_string(),
                    bucket: bucket.trim().to_string(),
                    access_key_id: access_key_id.trim().to_string(),
                    secret_access_key: secret,
                    prefix: clean_prefix,
                    path_style,
                    cap_bytes: cap_bytes.filter(|&b| b > 0),
                    grace_days,
                };
                cfg.validate()?;
                Ok(ResolvedCloud::S3(cfg))
            }
        }
    }

    /// Validate and test connectivity to a candidate cloud provider without modifying config.
    pub fn test_cloud(&self, req: CloudConfigReq) -> Result<()> {
        match self.resolve_cloud_req(req)? {
            ResolvedCloud::Worker(w) => RemoteInbox::new(&w.url, &w.agent_token).health().map(|_| ()),
            ResolvedCloud::S3(s) => S3Inbox::new(s)?.check_access(),
        }
    }

    /// Persist a new cloud provider (Cloudflare Worker or S3-compatible bucket), hot-swap the live
    /// client, regenerate the pairing QR, and wake the sync loop.
    pub fn save_cloud(&self, req: CloudConfigReq) -> Result<SettingsSnapshot> {
        let resolved = self.resolve_cloud_req(req)?;
        let (client, summary, new_pair, log_msg) = match &resolved {
            ResolvedCloud::Worker(w) => {
                let c = CloudClient::Worker(Arc::new(RemoteInbox::new(&w.url, &w.agent_token)));
                let sum = CloudSummary::cloudflare(&w.url, true, w.phone_token.is_some());
                let pair = crate::pairing_code_for_worker(
                    &self.library_key_b64,
                    &self.cert_fingerprint,
                    self.lan_port,
                    w,
                );
                let msg = format!("Cloud storage set to Cloudflare Worker ({})", sum.host);
                (c, sum, pair, msg)
            }
            ResolvedCloud::S3(s) => {
                let inbox = S3Inbox::new(s.clone())?;
                let c = CloudClient::S3(Arc::new(inbox));
                let sum = CloudSummary::s3(s);
                let pair = Some(crate::pairing_code_for_s3(
                    &self.library_key_b64,
                    &self.cert_fingerprint,
                    self.lan_port,
                    s,
                ));
                let msg = format!("Cloud storage set to S3 bucket ({})", sum.host);
                (c, sum, pair, msg)
            }
        };

        if let Some(cfg_path) = &self.config_path {
            match &resolved {
                ResolvedCloud::Worker(w) => crate::update_config_cloud(cfg_path, Some(w.clone()), None)?,
                ResolvedCloud::S3(s) => crate::update_config_cloud(cfg_path, None, Some(s.clone()))?,
            }
        }

        self.cloud.set(Some(client));
        {
            let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
            g.cloud_summary = summary;
            g.pairing_code = new_pair;
            g.health = None;
            g.last_sync_error = None;
            g.last_hint_error = None;
            push_event(&mut g.recent, "info", log_msg);
        }
        self.trigger_sync();
        Ok(self.settings_snapshot())
    }

    /// Remove the active cloud provider (preserving library key, folders, and LAN direct sync).
    pub fn remove_cloud(&self) -> Result<SettingsSnapshot> {
        if let Some(cfg_path) = &self.config_path {
            crate::update_config_cloud(cfg_path, None, None)?;
        }
        self.cloud.set(None);
        {
            let mut g = self.live.lock().unwrap_or_else(|e| e.into_inner());
            g.cloud_summary = CloudSummary::none();
            g.pairing_code = None;
            g.health = None;
            g.last_sync_error = None;
            g.last_hint_error = None;
            push_event(&mut g.recent, "info", "Cloud storage provider removed (Direct Wi-Fi only)".into());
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

enum ResolvedCloud {
    Worker(crate::WorkerCfg),
    S3(S3Cfg),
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
