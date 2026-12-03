mod autostart;
mod cloud;
mod drops;
mod inbox;
mod install;
mod lan;
mod remote;
mod runtime;
mod s3;
mod state;
mod sync;
mod tray;
mod web;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use cloudwind_core::{encrypt, LibraryKey};
use serde::{Deserialize, Serialize};

use cloud::{CloudClient, CloudSummary, DynamicCloud};
use inbox::{DirInbox, Inbox};
use remote::RemoteInbox;
use s3::{S3Cfg, S3Inbox};

#[derive(Parser)]
#[command(name = "cloudwind", version, about = "Cloudwind PC agent")]
struct Cli {
    /// Config file (default: ~/.config/cloudwind/config.json)
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a library key and config.
    Init {
        /// Folder where decrypted photos are written (your photo app watches this).
        #[arg(long)]
        library: PathBuf,
        /// Use a local folder as the inbox (for testing).
        #[arg(long, conflicts_with = "worker_url")]
        inbox: Option<PathBuf>,
        /// Cloudwind Worker URL, e.g. https://cloudwind.you.workers.dev
        #[arg(long, requires = "agent_token")]
        worker_url: Option<String>,
        /// Token this agent uses with the Worker.
        #[arg(long, env = "CLOUDWIND_AGENT_TOKEN", hide_env_values = true)]
        agent_token: Option<String>,
        /// Token the phone uses (goes into the pairing code).
        #[arg(long, env = "CLOUDWIND_PHONE_TOKEN", hide_env_values = true)]
        phone_token: Option<String>,
        /// S3-compatible endpoint URL (e.g. https://s3.us-east-1.amazonaws.com, https://<acct>.r2.cloudflarestorage.com, http://192.168.1.50:9000).
        #[arg(long, conflicts_with_all = ["worker_url", "inbox"])]
        s3_endpoint: Option<String>,
        /// S3 region (e.g. us-east-1 or auto for Cloudflare R2).
        #[arg(long, default_value = "us-east-1")]
        s3_region: String,
        /// S3 bucket name.
        #[arg(long)]
        s3_bucket: Option<String>,
        /// S3 access key ID.
        #[arg(long, env = "CLOUDWIND_S3_ACCESS_KEY", hide_env_values = true)]
        s3_access_key: Option<String>,
        /// S3 secret access key.
        #[arg(long, env = "CLOUDWIND_S3_SECRET_KEY", hide_env_values = true)]
        s3_secret_key: Option<String>,
        /// Optional key prefix inside the S3 bucket (e.g. cloudwind/).
        #[arg(long)]
        s3_prefix: Option<String>,
        /// Use virtual-hosted-style URLs (bucket.endpoint) instead of path-style (endpoint/bucket).
        #[arg(long)]
        s3_virtual_hosted: bool,
    },
    /// Pull new photos from the inbox into the library.
    Sync,
    /// Run continuously: receive directly from the phone on the home network, pull from the cloud,
    /// serve the local web dashboard, and show a system tray icon.
    Run {
        /// Address to listen on for the phone.
        #[arg(long, default_value = "0.0.0.0")]
        bind: String,
        /// Port for the direct receiver (default: the one in the pairing code).
        #[arg(long)]
        port: Option<u16>,
        /// Seconds between cloud checks and address announcements (default: from config or 60).
        #[arg(long)]
        interval: Option<u64>,
        /// Port for the local web dashboard (127.0.0.1).
        #[arg(long)]
        ui_port: Option<u16>,
        /// Do not start the local web dashboard.
        #[arg(long)]
        no_ui: bool,
        /// Do not show the system tray icon (run in terminal only).
        #[arg(long)]
        no_tray: bool,
        /// Open the web dashboard in your browser on startup.
        #[arg(long)]
        open: bool,
    },
    /// Install Cloudwind into Windows Apps & Start Menu (per-user, no admin required).
    Install {
        /// Also enable starting Cloudwind automatically when Windows starts.
        #[arg(long)]
        autostart: bool,
    },
    /// Remove Cloudwind from Windows Apps, Start Menu, and Startup (keeps your photos and config).
    Uninstall,
    /// Show what is waiting in the inbox and whether the phone is still backing up.
    Status,
    /// Show the pairing QR code for the phone.
    Pair {
        /// Your terminal has a light background (the default assumes a dark one).
        #[arg(long)]
        light: bool,
        /// Also write the QR code as an image (open it in a browser) for consoles that garble it.
        #[arg(long, value_name = "FILE")]
        svg: Option<PathBuf>,
    },
    /// Encrypt a file into the inbox, as the phone will (for testing).
    Upload { file: PathBuf },
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Config {
    pub(crate) key: String,
    pub(crate) library: PathBuf,
    /// Local-folder inbox (testing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) inbox: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) worker: Option<WorkerCfg>,
    /// Any S3-compatible bucket (AWS S3, Cloudflare R2, Backblaze B2, MinIO, Wasabi, Spaces, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) s3: Option<S3Cfg>,
    /// Port for the direct (LAN) receiver; also what the pairing QR advertises.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) lan_port: Option<u16>,
    /// Seconds between cloud checks (defaults to 60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sync_interval_secs: Option<u64>,
    /// Local web dashboard port on 127.0.0.1 (defaults to 47616).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ui_port: Option<u16>,
    /// Place incoming photos into 1-level subfolders (Camera, WhatsApp, etc.). Defaults to true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) organize_by_folder: Option<bool>,
    /// Folder where non-media Files Backup lands (documents, audio, etc.). Defaults to `<Documents>/Cloudwind`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) files_dir: Option<PathBuf>,
    /// Folder where "Save to PC" files land. Defaults to `<Downloads>/Cloudwind`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) receive_dir: Option<PathBuf>,
    /// Optional custom folder where temporary Quick Send files land (defaults to `<receive_dir>/Temp`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) temp_dir: Option<PathBuf>,
    /// How long Quick Send temporary files are kept before auto-deletion (seconds, default 24h).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) quick_send_ttl_secs: Option<u64>,
}

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct WorkerCfg {
    pub(crate) url: String,
    pub(crate) agent_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) phone_token: Option<String>,
}

fn open_cloud_client(cfg: &Config) -> Result<Option<CloudClient>> {
    if let Some(s) = &cfg.s3 {
        return Ok(Some(CloudClient::S3(Arc::new(S3Inbox::new(s.clone())?))));
    }
    if let Some(w) = &cfg.worker {
        return Ok(Some(CloudClient::Worker(Arc::new(RemoteInbox::new(&w.url, &w.agent_token)))));
    }
    Ok(None)
}

fn cloud_summary_for(cfg: &Config) -> CloudSummary {
    if let Some(s) = &cfg.s3 {
        CloudSummary::s3(s)
    } else if let Some(w) = &cfg.worker {
        CloudSummary::cloudflare(&w.url, !w.agent_token.is_empty(), w.phone_token.is_some())
    } else if let Some(d) = &cfg.inbox {
        CloudSummary::local(d)
    } else {
        CloudSummary::none()
    }
}

fn open_inbox(cfg: &Config) -> Result<Box<dyn Inbox>> {
    if let Some(c) = open_cloud_client(cfg)? {
        return Ok(Box::new(c));
    }
    if let Some(d) = &cfg.inbox {
        return Ok(Box::new(DirInbox { root: d.clone() }));
    }
    bail!("config has no cloud inbox configured")
}

fn default_config_path() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    Ok(PathBuf::from(home.context("no home directory")?).join(".config/cloudwind/config.json"))
}

fn config_path(cli: &Cli) -> Result<PathBuf> {
    if let Some(p) = &cli.config {
        return Ok(p.clone());
    }
    default_config_path()
}

pub(crate) fn load_config_only(path: &Path) -> Result<Config> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("no config at {path:?}; run `cloudwind init` first"))?;
    // Notepad and Windows PowerShell often save UTF-8 with a byte-order mark, which serde_json rejects.
    let cfg: Config = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .with_context(|| format!("could not read {path:?}"))?;
    Ok(cfg)
}

fn load(path: &Path) -> Result<(Config, LibraryKey)> {
    let cfg = load_config_only(path)?;
    let key = LibraryKey::from_base64(&cfg.key)?;
    Ok((cfg, key))
}

fn write_config_atomic(path: &Path, cfg: &Config) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    let data = serde_json::to_vec_pretty(cfg)?;
    fs::write(&tmp, &data)?;
    #[cfg(windows)]
    {
        // On Windows `fs::rename` fails if the destination exists; write directly after validating tmp.
        fs::write(path, &data)?;
        let _ = fs::remove_file(&tmp);
    }
    #[cfg(not(windows))]
    {
        fs::rename(&tmp, path)?;
    }
    Ok(())
}

/// Atomically persist mutable settings back into `config.json`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn update_config_file(
    path: &Path,
    library: Option<&Path>,
    files_dir: Option<&Path>,
    receive_dir: Option<&Path>,
    temp_dir: Option<Option<&Path>>,
    quick_send_ttl_secs: Option<u64>,
    sync_interval_secs: Option<u64>,
    ui_port: Option<u16>,
    organize_by_folder: Option<bool>,
) -> Result<()> {
    let (mut cfg, _) = load(path)?;
    if let Some(lib) = library {
        cfg.library = lib.to_path_buf();
    }
    if let Some(files) = files_dir {
        cfg.files_dir = Some(files.to_path_buf());
    }
    if let Some(recv) = receive_dir {
        cfg.receive_dir = Some(recv.to_path_buf());
    }
    if let Some(t) = temp_dir {
        cfg.temp_dir = t.map(Path::to_path_buf);
    }
    if let Some(ttl) = quick_send_ttl_secs {
        cfg.quick_send_ttl_secs = Some(ttl);
    }
    if let Some(secs) = sync_interval_secs {
        cfg.sync_interval_secs = Some(secs);
    }
    if let Some(port) = ui_port {
        cfg.ui_port = Some(port);
    }
    if let Some(org) = organize_by_folder {
        cfg.organize_by_folder = Some(org);
    }
    write_config_atomic(path, &cfg)
}

/// Atomically persist updated cloud provider config (`worker` or `s3`, or neither) into `config.json`,
/// preserving the library key and all other settings untouched.
pub(crate) fn update_config_cloud(
    path: &Path,
    worker: Option<WorkerCfg>,
    s3: Option<S3Cfg>,
) -> Result<()> {
    let (mut cfg, _) = load(path)?;
    cfg.worker = worker;
    cfg.s3 = s3;
    write_config_atomic(path, &cfg)
}

fn state_dir(config: &Path) -> Result<PathBuf> {
    Ok(config.parent().context("config has no parent dir")?.join("state"))
}

/// Private IPv4 addresses of this machine: what the phone should try on the home network.
pub(crate) fn local_addrs() -> Vec<String> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback())
        .filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(v4) if v4.is_private() => Some(v4.to_string()),
            _ => None,
        })
        .collect()
}

/// Encrypted with the library key, so the cloud only ever sees an opaque blob.
fn lan_hint(key: &LibraryKey, port: u16) -> Result<String> {
    use cloudwind_core::base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let json = serde_json::json!({ "addrs": local_addrs(), "port": port, "at": now }).to_string();
    let mut ct = Vec::new();
    encrypt(key, "lan", None, || Ok(json.as_bytes()), &mut ct)?;
    Ok(URL_SAFE_NO_PAD.encode(ct))
}

pub(crate) fn pairing_code_for_worker(
    key_b64: &str,
    fingerprint: &str,
    lan_port: u16,
    w: &WorkerCfg,
) -> Option<String> {
    let token = w.phone_token.as_ref()?;
    let payload = serde_json::json!({
        "v": 1,
        "key": key_b64,
        "fp": fingerprint,
        "port": lan_port,
        "url": &w.url,
        "token": token,
    });
    use cloudwind_core::base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    Some(format!("cloudwind://pair/{}", URL_SAFE_NO_PAD.encode(payload.to_string())))
}

pub(crate) fn pairing_code_for_s3(
    key_b64: &str,
    fingerprint: &str,
    lan_port: u16,
    s: &S3Cfg,
) -> String {
    let mut s3_obj = serde_json::Map::new();
    s3_obj.insert("endpoint".into(), serde_json::Value::String(s.endpoint.clone()));
    s3_obj.insert("region".into(), serde_json::Value::String(s.region.clone()));
    s3_obj.insert("bucket".into(), serde_json::Value::String(s.bucket.clone()));
    s3_obj.insert("ak".into(), serde_json::Value::String(s.access_key_id.clone()));
    s3_obj.insert("sk".into(), serde_json::Value::String(s.secret_access_key.clone()));
    if let Some(ref p) = s.prefix {
        if !p.trim().is_empty() {
            s3_obj.insert("prefix".into(), serde_json::Value::String(p.clone()));
        }
    }
    s3_obj.insert("path_style".into(), serde_json::Value::Bool(s.path_style));
    s3_obj.insert("cap_bytes".into(), serde_json::Value::Number(s.effective_cap_bytes().into()));
    let payload = serde_json::json!({
        "v": 2,
        "type": "s3",
        "key": key_b64,
        "fp": fingerprint,
        "port": lan_port,
        "s3": s3_obj,
    });
    use cloudwind_core::base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    format!("cloudwind://pair/{}", URL_SAFE_NO_PAD.encode(payload.to_string()))
}

fn pairing_code(cfg: &Config, identity: &lan::Identity) -> Option<String> {
    let port = cfg.lan_port.unwrap_or(lan::DEFAULT_PORT);
    if let Some(s) = &cfg.s3 {
        return Some(pairing_code_for_s3(&cfg.key, &identity.fingerprint, port, s));
    }
    let w = cfg.worker.as_ref()?;
    pairing_code_for_worker(&cfg.key, &identity.fingerprint, port, w)
}

/// Holds a named Windows mutex so double-clicking the app while it's already running
/// simply opens the existing dashboard instead of starting a duplicate instance.
struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
        }
    }
}

/// Returns `Some(guard)` if we are the primary instance, or `None` if already running.
fn try_acquire_single_instance() -> Option<SingleInstanceGuard> {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS},
            System::Threading::CreateMutexW,
        };
        let name: Vec<u16> = "Local\\CloudwindAgentSingleInstance\0".encode_utf16().collect();
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if h.is_null() {
            return Some(SingleInstanceGuard { handle: std::ptr::null_mut() });
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(h);
            return None;
        }
        Some(SingleInstanceGuard { handle: h })
    }
    #[cfg(not(windows))]
    {
        Some(SingleInstanceGuard {})
    }
}

struct RunOpts<'a> {
    config_path: PathBuf,
    bind: &'a str,
    port: Option<u16>,
    interval: Option<u64>,
    ui_port: Option<u16>,
    no_ui: bool,
    no_tray: bool,
    open: bool,
    enforce_single_instance: bool,
}

fn daemon(cfg: Config, key: LibraryKey, state_dir: PathBuf, opts: RunOpts<'_>) -> Result<()> {
    use std::io::Write;

    let ui_port = opts.ui_port.or(cfg.ui_port).unwrap_or(web::DEFAULT_UI_PORT);
    let interval = opts.interval.or(cfg.sync_interval_secs).unwrap_or(60).clamp(10, 3600);

    let _single_guard = if opts.enforce_single_instance {
        match try_acquire_single_instance() {
            Some(g) => Some(g),
            None => {
                if opts.open && !opts.no_ui {
                    runtime::open_target(&format!("http://127.0.0.1:{ui_port}"));
                }
                return Ok(());
            }
        }
    } else {
        None
    };

    let state = Arc::new(state::State::load(&state_dir)?);
    let drop_store = Arc::new(drops::DropStore::load(&state_dir)?);
    let files_dir = cfg.files_dir.clone().unwrap_or_else(sync::default_files_dir);
    let receive_dir = cfg.receive_dir.clone().unwrap_or_else(drops::default_receive_dir);
    let custom_temp_dir = cfg.temp_dir.clone();
    let effective_temp_dir = custom_temp_dir
        .clone()
        .unwrap_or_else(|| drops::temp_dir_for(&receive_dir));
    let quick_ttl = cfg.quick_send_ttl_secs.unwrap_or(drops::DEFAULT_QUICK_TTL_SECS);
    // Clean up any expired Quick Send files on startup.
    let now_s = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let _ = drop_store.sweep_expired(&receive_dir, &effective_temp_dir, quick_ttl, now_s);
    let identity = lan::load_or_create_identity(&state_dir)?;
    let initial_cloud = open_cloud_client(&cfg)?;
    let dynamic_cloud = Arc::new(DynamicCloud::new(initial_cloud));
    let link: Option<Arc<dyn lan::CloudLink>> = Some(dynamic_cloud.clone() as Arc<dyn lan::CloudLink>);

    let port = opts.port.or(cfg.lan_port).unwrap_or(lan::DEFAULT_PORT);
    let (lan_server, addr) = lan::start(&identity, opts.bind, port)?;
    println!("listening on {addr} (certificate {})", identity.fingerprint);

    let (ui_server, ui_url) = if opts.no_ui {
        (None, String::new())
    } else {
        match web::start(ui_port) {
            Ok(srv) => {
                let url = format!("http://{}", srv.addr());
                println!("dashboard at {url}");
                (Some(srv), url)
            }
            Err(e) => {
                eprintln!("warning: {e:#}");
                (None, String::new())
            }
        }
    };
    std::io::stdout().flush()?;

    let initial_pair = pairing_code(&cfg, &identity);
    let initial_summary = cloud_summary_for(&cfg);
    let rt = Arc::new(runtime::Runtime::new(
        Some(opts.config_path),
        cfg.library.clone(),
        files_dir.clone(),
        receive_dir.clone(),
        custom_temp_dir,
        quick_ttl,
        addr.port(),
        ui_port,
        interval,
        cfg.organize_by_folder.unwrap_or(true),
        identity.fingerprint.clone(),
        cfg.key.clone(),
        dynamic_cloud,
        initial_summary,
        initial_pair,
        ui_url.clone(),
    ));
    rt.record_info(format!("Listening on port {}", addr.port()));

    let receiver = Arc::new(
        lan::Lan::new(cfg.library.clone(), state.clone(), &key, link)
            .with_runtime(rt.clone())
            .with_files_dir(files_dir.clone())
            .with_drops(drop_store.clone(), receive_dir.clone())
            .with_temp_dir(effective_temp_dir),
    );
    let lan_srv_thread = lan_server.clone();
    std::thread::Builder::new()
        .name("lan-srv".into())
        .stack_size(256 * 1024)
        .spawn(move || lan::serve(receiver, lan_srv_thread))?;

    if let Some(srv) = &ui_server {
        let rt_web = rt.clone();
        let st_web = state.clone();
        let dr_web = drop_store.clone();
        let srv_web = srv.clone();
        std::thread::Builder::new()
            .name("web-ui".into())
            .stack_size(256 * 1024)
            .spawn(move || web::serve(rt_web, st_web, dr_web, srv_web))?;
    }

    if opts.open && !ui_url.is_empty() {
        runtime::open_target(&ui_url);
    }

    let local_inbox: Option<DirInbox> = cfg.inbox.clone().map(|root| DirInbox { root });
    let rt_sync = rt.clone();
    let st_sync = state.clone();
    let dr_sync = drop_store.clone();
    let lan_port = addr.port();
    let sync_handle = std::thread::Builder::new()
        .name("sync-loop".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut last_s3_hint: Option<(Vec<String>, u64)> = None;
            loop {
                rt_sync.set_syncing(true);
                let lib = rt_sync.library_path();
                let files_root = rt_sync.files_dir();
                let recv = rt_sync.receive_dir();
                let temp = rt_sync.temp_dir();
                let organize = rt_sync.organize_by_folder();
                let now_s = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                let swept = dr_sync.sweep_expired(&recv, &temp, rt_sync.quick_send_ttl_secs(), now_s);
                if swept > 0 {
                    rt_sync.record_info(format!("Auto-deleted {swept} expired Quick Send file{}", if swept == 1 { "" } else { "s" }));
                }
                let active_cloud = rt_sync.cloud_client();
                let sync_res = if let Some(ref client) = active_cloud {
                    Some(sync::run_with_routes(
                        client,
                        &key,
                        &lib,
                        Some(&files_root),
                        &st_sync,
                        organize,
                        Some((&dr_sync, &recv, &temp)),
                    ))
                } else if let Some(ref local) = local_inbox {
                    Some(sync::run_with_routes(
                        local,
                        &key,
                        &lib,
                        Some(&files_root),
                        &st_sync,
                        organize,
                        Some((&dr_sync, &recv, &temp)),
                    ))
                } else {
                    None
                };

                if let Some(res) = sync_res {
                    match res {
                        Ok(r) => {
                            rt_sync.set_sync_error(None);
                            for p in &r.synced {
                                println!("synced {}", p.display());
                                let label = p
                                    .strip_prefix(&lib)
                                    .ok()
                                    .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                                    .unwrap_or_else(|| {
                                        p.file_name()
                                            .map(|n| n.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| p.display().to_string())
                                    });
                                rt_sync.record_cloud(&label);
                            }
                            for p in &r.synced_files {
                                println!("synced file {}", p.display());
                                let label = p
                                    .strip_prefix(&files_root)
                                    .ok()
                                    .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                                    .unwrap_or_else(|| {
                                        p.file_name()
                                            .map(|n| n.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| p.display().to_string())
                                    });
                                rt_sync.record_cloud(&label);
                            }
                            for d in &r.drops {
                                println!("received {} (cloud, {})", d.path.display(), d.mode.as_str());
                                rt_sync.record_drop(&d.name, d.mode == drops::DropMode::Quick, false);
                            }
                            for (id, e) in &r.failed {
                                eprintln!("FAILED {id}: {e}");
                                rt_sync.record_error(format!("{id}: {e}"));
                            }
                        }
                        Err(e) => {
                            let msg = format!("{e:#}");
                            eprintln!("cloud check failed: {msg}");
                            rt_sync.set_sync_error(Some(msg));
                        }
                    }
                }
                if let Some(client) = &active_cloud {
                    let _ = client.maybe_maintain();
                    if let Ok(h) = client.health() {
                        rt_sync.set_health(h);
                    }
                    let should_publish_hint = if client.is_s3() {
                        let cur_addrs = local_addrs();
                        match &last_s3_hint {
                            Some((prev_addrs, prev_at))
                                if *prev_addrs == cur_addrs && now_s.saturating_sub(*prev_at) < 300 =>
                            {
                                false
                            }
                            _ => true,
                        }
                    } else {
                        true
                    };
                    if should_publish_hint {
                        match lan_hint(&key, lan_port).and_then(|h| client.put_lan_hint(&h)) {
                            Ok(()) => {
                                rt_sync.set_hint_error(None);
                                if client.is_s3() {
                                    last_s3_hint = Some((local_addrs(), now_s));
                                }
                            }
                            Err(e) => {
                                let msg = format!("{e:#}");
                                eprintln!("could not announce address: {msg}");
                                rt_sync.set_hint_error(Some(msg));
                            }
                        }
                    }
                } else {
                    last_s3_hint = None;
                }
                rt_sync.set_syncing(false);
                runtime::trim_memory();
                let wait = Duration::from_secs(rt_sync.interval_secs());
                if !rt_sync.wait_or_shutdown(wait) {
                    break;
                }
            }
        })?;

    if opts.no_tray {
        let _ = sync_handle.join();
    } else if let Err(e) = tray::run(rt.clone(), ui_server.is_some()) {
        eprintln!("warning: system tray unavailable ({e:#}); continuing without tray");
        let _ = sync_handle.join();
    } else {
        rt.request_shutdown();
        lan_server.unblock();
        if let Some(srv) = &ui_server {
            srv.unblock();
        }
        let _ = sync_handle.join();
    }
    Ok(())
}

/// Entry point for the windowless desktop launcher (`cloudwind-app.exe`).
pub fn run_desktop_app() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--uninstall") {
        return install::uninstall();
    }
    let open = args.iter().any(|a| a == "--open");
    let path = default_config_path()?;
    let (cfg, key) = load(&path)?;
    daemon(
        cfg,
        key,
        state_dir(&path)?,
        RunOpts {
            config_path: path,
            bind: "0.0.0.0",
            port: None,
            interval: None,
            ui_port: None,
            no_ui: false,
            no_tray: false,
            open,
            enforce_single_instance: true,
        },
    )
}

/// Entry point for the CLI binary (`cloudwind.exe`).
pub fn run_cli() -> Result<()> {
    let cli = Cli::parse();
    let path = config_path(&cli)?;
    let cmd = cli.cmd.unwrap_or(Cmd::Run {
        bind: "0.0.0.0".to_string(),
        port: None,
        interval: None,
        ui_port: None,
        no_ui: false,
        no_tray: false,
        open: false,
    });
    match cmd {
        Cmd::Init {
            library,
            inbox,
            worker_url,
            agent_token,
            phone_token,
            s3_endpoint,
            s3_region,
            s3_bucket,
            s3_access_key,
            s3_secret_key,
            s3_prefix,
            s3_virtual_hosted,
        } => {
            if path.exists() {
                bail!("{path:?} already exists; refusing to overwrite the key");
            }
            let key = LibraryKey::generate();
            let worker = match (worker_url, agent_token) {
                (Some(url), Some(t)) => Some(WorkerCfg {
                    url: url.trim_end_matches('/').to_string(),
                    agent_token: t,
                    phone_token,
                }),
                _ => None,
            };
            let s3 = if let Some(endpoint) = s3_endpoint {
                let cfg = S3Cfg {
                    endpoint: endpoint.trim().trim_end_matches('/').to_string(),
                    region: s3_region.trim().to_string(),
                    bucket: s3_bucket.context("--s3-bucket is required with --s3-endpoint")?,
                    access_key_id: s3_access_key.context("--s3-access-key (or CLOUDWIND_S3_ACCESS_KEY) is required with --s3-endpoint")?,
                    secret_access_key: s3_secret_key.context("--s3-secret-key (or CLOUDWIND_S3_SECRET_KEY) is required with --s3-endpoint")?,
                    prefix: s3_prefix.map(|s| s.trim().trim_matches('/').to_string()).filter(|s| !s.is_empty()),
                    path_style: !s3_virtual_hosted,
                    cap_bytes: None,
                    grace_days: None,
                };
                cfg.validate()?;
                Some(cfg)
            } else {
                None
            };
            if worker.is_none() && s3.is_none() && inbox.is_none() {
                bail!("give --worker-url (with an agent token), --s3-endpoint (with bucket and keys), or --inbox");
            }
            let cfg = Config {
                key: key.to_base64(),
                library,
                inbox,
                worker,
                s3,
                lan_port: None,
                sync_interval_secs: None,
                ui_port: None,
                organize_by_folder: Some(true),
                files_dir: None,
                receive_dir: None,
                temp_dir: None,
                quick_send_ttl_secs: None,
            };
            fs::create_dir_all(path.parent().unwrap())?;
            write_private(&path, &serde_json::to_vec_pretty(&cfg)?)?;
            println!("Created {path:?}\nLibrary key (keep a copy somewhere safe): {}", cfg.key);
        }
        Cmd::Install { autostart } => {
            install::install(autostart)?;
        }
        Cmd::Uninstall => {
            install::uninstall()?;
        }
        Cmd::Pair { light, svg } => {
            let (cfg, _) = load(&path)?;
            let identity = lan::load_or_create_identity(&state_dir(&path)?)?;
            let code = pairing_code(&cfg, &identity)
                .context("no phone token in config: re-run init with --phone-token (or CLOUDWIND_PHONE_TOKEN)")?;
            use qrcode::render::unicode::Dense1x2;
            let (dark, bg) = if light { (Dense1x2::Dark, Dense1x2::Light) } else { (Dense1x2::Light, Dense1x2::Dark) };
            let qr = qrcode::QrCode::new(code.as_bytes())?
                .render::<Dense1x2>()
                .dark_color(dark)
                .light_color(bg)
                .quiet_zone(true)
                .build();
            if let Some(svg_path) = svg {
                let image = qrcode::QrCode::new(code.as_bytes())?
                    .render::<qrcode::render::svg::Color>()
                    .min_dimensions(400, 400)
                    .build();
                fs::write(&svg_path, image)?;
                eprintln!("Wrote {} (it contains your key: delete it after pairing).", svg_path.display());
            }
            println!("{qr}\nScan this with the Cloudwind app (if it won't scan, try `cloudwind pair --light`). It contains your encryption key: don't share a screenshot.\n\nOr paste this code into the app:\n{code}");
        }
        Cmd::Sync => {
            let (cfg, key) = load(&path)?;
            let st_dir = state_dir(&path)?;
            let st = state::State::load(&st_dir)?;
            let drop_store = drops::DropStore::load(&st_dir)?;
            let files_dir = cfg.files_dir.clone().unwrap_or_else(sync::default_files_dir);
            let recv_dir = cfg.receive_dir.clone().unwrap_or_else(drops::default_receive_dir);
            let temp_dir = cfg.temp_dir.clone().unwrap_or_else(|| drops::temp_dir_for(&recv_dir));
            let r = sync::run_with_routes(
                open_inbox(&cfg)?.as_ref(),
                &key,
                &cfg.library,
                Some(&files_dir),
                &st,
                cfg.organize_by_folder.unwrap_or(true),
                Some((&drop_store, &recv_dir, &temp_dir)),
            )?;
            for p in &r.synced {
                println!("synced {}", p.display());
            }
            for p in &r.synced_files {
                println!("synced file {}", p.display());
            }
            for d in &r.drops {
                println!("received {} ({})", d.path.display(), d.mode.as_str());
            }
            for (id, e) in &r.failed {
                eprintln!("FAILED {id}: {e}");
            }
            println!(
                "{} synced, {} files, {} received, {} duplicate(s) skipped, {} waiting to retry, {} failed",
                r.synced.len(), r.synced_files.len(), r.drops.len(), r.duplicates, r.backed_off, r.failed.len()
            );
            if let Some(c) = open_cloud_client(&cfg)? {
                let _ = c.maybe_maintain();
                if let Ok(h) = c.health() {
                    if phone_stalled(&h) {
                        eprintln!("warning: {}", describe_phone(&h).0);
                    }
                }
            }
            if !r.failed.is_empty() {
                std::process::exit(1);
            }
        }
        Cmd::Run { bind, port, interval, ui_port, no_ui, no_tray, open } => {
            let (cfg, key) = load(&path)?;
            let custom_ports = port.is_some() || ui_port.is_some();
            daemon(
                cfg,
                key,
                state_dir(&path)?,
                RunOpts {
                    config_path: path,
                    bind: &bind,
                    port,
                    interval,
                    ui_port,
                    no_ui,
                    no_tray,
                    open,
                    enforce_single_instance: !custom_ports,
                },
            )?;
        }
        Cmd::Status => {
            let (cfg, _) = load(&path)?;
            let c = open_cloud_client(&cfg)?
                .context("status needs a cloud inbox (Cloudflare Worker or S3 bucket)")?;
            let h = c.health()?;
            for line in report_lines(&h) {
                println!("{line}");
            }
        }
        Cmd::Upload { file } => {
            let (cfg, key) = load(&path)?;
            let modified = fs::metadata(&file)?
                .modified()?
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs());
            let name = file.file_name().context("no file name")?.to_string_lossy();
            let tmp = std::env::temp_dir().join(format!(".cloudwind-up-{}", inbox::random_id()));
            let enc = encrypt(&key, &name, modified, || fs::File::open(&file), std::io::BufWriter::new(fs::File::create(&tmp)?));
            let id = inbox::random_id();
            let res = enc.map_err(anyhow::Error::from).and_then(|_| {
                if let Some(s) = &cfg.s3 {
                    S3Inbox::new(s.clone())?.upload(&id, &tmp)
                } else if let Some(w) = &cfg.worker {
                    let t = w.phone_token.as_deref().context("no phone_token in config (needed to simulate the phone)")?;
                    RemoteInbox::new(&w.url, t).upload(&id, &tmp)
                } else if let Some(d) = &cfg.inbox {
                    DirInbox { root: d.clone() }.put(&fs::read(&tmp)?).map(|_| ())
                } else {
                    bail!("config has no inbox")
                }
            });
            let _ = fs::remove_file(&tmp);
            res?;
            println!("uploaded {name} as {id}");
        }
    }
    Ok(())
}

fn write_private(path: &PathBuf, data: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
        f.write_all(data)?;
    }
    #[cfg(not(unix))]
    fs::write(path, data)?;
    Ok(())
}

const PHONE_QUIET_WARN_SECS: u64 = 48 * 3600;

fn ago(secs: u64) -> String {
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86399 => format!("{} h ago", secs / 3600),
        _ => format!("{} day{} ago", secs / 86400, if secs / 86400 == 1 { "" } else { "s" }),
    }
}

/// True when the phone has not contacted the inbox for two days. Quiet is only worrying if the
/// phone has been seen before; a fresh install has simply never connected.
fn phone_stalled(h: &remote::Health) -> bool {
    h.phone_last_seen.map_or(false, |t| h.now.saturating_sub(t) > PHONE_QUIET_WARN_SECS)
}

pub(crate) fn describe_phone(h: &remote::Health) -> (String, bool) {
    match h.phone_last_seen {
        None => ("Phone has not contacted the inbox yet.".into(), false),
        Some(t) if phone_stalled(h) => (
            format!(
                "Phone last contacted the inbox {}. Backups may have stopped: open Cloudwind on the phone, and check its battery settings.",
                ago(h.now.saturating_sub(t))
            ),
            true,
        ),
        Some(t) => (format!("Phone last contacted the inbox {}.", ago(h.now.saturating_sub(t))), false),
    }
}

fn mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1_048_576.0)
}

fn report_lines(h: &remote::Health) -> Vec<String> {
    vec![
        format!("Waiting for this PC: {} item(s), {}", h.pending_count, mb(h.pending_bytes)),
        format!("Inbox: {} of {} used", mb(h.inbox_bytes), mb(h.cap_bytes)),
        describe_phone(h).0,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn health(last_seen: Option<u64>, now: u64) -> remote::Health {
        remote::Health { phone_last_seen: last_seen, pending_count: 3, pending_bytes: 5_242_880, inbox_bytes: 0, cap_bytes: 8 << 30, now }
    }

    #[test]
    fn phone_quiet_for_two_days_is_flagged() {
        let day = 86_400;
        assert!(!phone_stalled(&health(Some(1000), 1000 + day)));
        assert!(phone_stalled(&health(Some(1000), 1000 + 2 * day + 1)));
        assert!(!phone_stalled(&health(None, 9_999_999)), "never seen is not 'stalled'");
    }

    #[test]
    fn report_reads_naturally() {
        let l = report_lines(&health(Some(1000), 1000 + 3 * 3600));
        assert_eq!(l[0], "Waiting for this PC: 3 item(s), 5.0 MB");
        assert!(l[2].contains("3 h ago"));
        assert!(describe_phone(&health(None, 5)).0.contains("not contacted"));
        let stalled = describe_phone(&health(Some(0), 3 * 86_400));
        assert!(stalled.1 && stalled.0.contains("3 days ago") && stalled.0.contains("battery"));
    }

    #[test]
    fn legacy_cloudflare_config_loads_and_generates_v1_pairing_untouched() {
        let d = tempfile::tempdir().unwrap();
        let key = LibraryKey::generate();
        let cfg_path = d.path().join("config.json");
        // Exact pre-S3 config.json shape written by existing Cloudwind v0.1.1 installs.
        let legacy_json = serde_json::json!({
            "key": key.to_base64(),
            "library": d.path().join("Photos"),
            "worker": {
                "url": "https://cloudwind.example.workers.dev",
                "agent_token": "agent-tok",
                "phone_token": "phone-tok"
            }
        });
        fs::write(&cfg_path, serde_json::to_vec_pretty(&legacy_json).unwrap()).unwrap();

        let (cfg, loaded_key) = load(&cfg_path).unwrap();
        assert_eq!(loaded_key.to_base64(), key.to_base64());
        assert!(cfg.worker.is_some());
        assert!(cfg.s3.is_none());
        assert!(cfg.temp_dir.is_none());

        let id = lan::load_or_create_identity(&d.path().join("state")).unwrap();
        let code = pairing_code(&cfg, &id).unwrap();
        let raw = code.strip_prefix("cloudwind://pair/").unwrap();
        use cloudwind_core::base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        let decoded: serde_json::Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(raw).unwrap()).unwrap();
        assert_eq!(decoded["v"], 1);
        assert_eq!(decoded["url"], "https://cloudwind.example.workers.dev");
        assert_eq!(decoded["token"], "phone-tok");
    }
}
