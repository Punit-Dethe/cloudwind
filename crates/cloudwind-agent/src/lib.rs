mod autostart;
mod desktop_launch;
mod drops;
mod inbox;
mod install;
mod lan;
mod lan_http;
#[cfg(feature = "shelf")]
mod outbox;
mod paired_devices;
mod remote;
mod runtime;
#[cfg(feature = "shelf")]
mod shelf_api;
#[cfg(feature = "shelf")]
mod shelf_bridge;
#[cfg(feature = "shelf")]
mod shelf_runtime;
#[cfg(feature = "shelf")]
mod shelf_services;
#[cfg(feature = "shelf")]
mod shelf_sync;
#[cfg(all(windows, feature = "shelf"))]
mod shelf_ui;
mod state;
mod sync;
mod tray;
#[cfg(feature = "shelf")]
mod wake;
mod web;
#[cfg(feature = "shelf")]
mod web_shelf;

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

use inbox::{DirInbox, Inbox};
use remote::RemoteInbox;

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
    /// Create a library key and config for LAN pairing and optional backup.
    Init {
        /// Folder where decrypted photos are written (your photo app watches this).
        #[arg(long)]
        library: PathBuf,
        /// Use a local folder as the inbox (for testing).
        #[arg(long, conflicts_with = "worker_url")]
        inbox: Option<PathBuf>,
        /// Optional cloud backup Worker URL, e.g. https://cloudwind.you.workers.dev.
        #[arg(long, requires = "agent_token")]
        worker_url: Option<String>,
        /// Token this agent uses with the Worker.
        #[arg(long, env = "CLOUDWIND_AGENT_TOKEN", hide_env_values = true)]
        agent_token: Option<String>,
        /// Phone token for cloud backup (included in the QR when set with a Worker URL).
        #[arg(long, env = "CLOUDWIND_PHONE_TOKEN", hide_env_values = true)]
        phone_token: Option<String>,
    },
    /// Pull new photos from the inbox into the library.
    Sync,
    /// Run continuously: receive directly from the phone on the home network, pull from the cloud,
    /// serve the local API for the desktop app, and show a system tray icon.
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
        /// Port for the local API the desktop app talks to (127.0.0.1).
        #[arg(long)]
        ui_port: Option<u16>,
        /// Do not start the local API (the desktop app will not be able to connect).
        #[arg(long)]
        no_ui: bool,
        /// Do not show the system tray icon (run in terminal only).
        #[arg(long)]
        no_tray: bool,
        /// Open the Cloudwind desktop app on startup.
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
    /// Show a single-use LAN pairing QR code for the phone.
    Pair {
        /// LAN port to advertise if the agent runs with a port override.
        #[arg(long)]
        port: Option<u16>,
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
struct Config {
    key: String,
    library: PathBuf,
    /// Local-folder inbox (testing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inbox: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worker: Option<WorkerCfg>,
    /// Port for the direct (LAN) receiver; also what the pairing QR advertises.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lan_port: Option<u16>,
    /// Seconds between cloud checks (defaults to 60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sync_interval_secs: Option<u64>,
    /// Local API port on 127.0.0.1 for the desktop app (defaults to 47616).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ui_port: Option<u16>,
    /// Place incoming photos into 1-level subfolders (Camera, WhatsApp, etc.). Defaults to true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    organize_by_folder: Option<bool>,
    /// Folder where non-media Files Backup lands (documents, audio, etc.). Defaults to `<Documents>/Cloudwind`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    files_dir: Option<PathBuf>,
    /// Folder where "Save to PC" files land (and its `Temp` subfolder holds Quick Send files).
    /// Defaults to `<Downloads>/Cloudwind`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receive_dir: Option<PathBuf>,
    /// How long Quick Send temporary files are kept before auto-deletion (seconds, default 24h).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quick_send_ttl_secs: Option<u64>,
    /// Friendly name for this PC (shown to paired phones).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_name: Option<String>,
    /// Desktop app appearance ("black", "dark", or "system").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    theme: Option<String>,
    #[cfg(feature = "shelf")]
    #[serde(default)]
    shelf: cloudwind_shelf_core::ShelfSettings,
    #[cfg(not(feature = "shelf"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shelf: Option<serde_json::Value>,
}

#[derive(Serialize, Deserialize)]
struct WorkerCfg {
    url: String,
    agent_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phone_token: Option<String>,
}

fn open_inbox(cfg: &Config) -> Result<Box<dyn Inbox>> {
    match (&cfg.worker, &cfg.inbox) {
        (Some(w), _) => Ok(Box::new(RemoteInbox::new(&w.url, &w.agent_token))),
        (None, Some(d)) => Ok(Box::new(DirInbox { root: d.clone() })),
        _ => bail!("config has no inbox"),
    }
}

impl Config {
    /// The defaults `cloudwind init` writes: a fresh library key, LAN only unless a backup inbox
    /// is given, shelf on, and the other folders at their defaults (`Downloads\Cloudwind` for
    /// received files, `Documents\Cloudwind` for other files), created when first used.
    fn new(library: PathBuf, inbox: Option<PathBuf>, worker: Option<WorkerCfg>) -> Self {
        Config {
            key: LibraryKey::generate().to_base64(),
            library,
            inbox,
            worker,
            lan_port: None,
            sync_interval_secs: None,
            ui_port: None,
            organize_by_folder: Some(true),
            files_dir: None,
            receive_dir: None,
            quick_send_ttl_secs: None,
            device_name: None,
            theme: None,
            shelf: Default::default(),
        }
    }
}

/// Write a brand-new config. Never replaces an existing file: its key could not be recovered.
fn create_config(path: &Path, cfg: &Config) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("could not create {parent:?}"))?;
    }
    write_private(path, &serde_json::to_vec_pretty(cfg)?)
        .with_context(|| format!("could not create {path:?}"))
}

/// Where backed-up phone photos land when the config was made without `init --library`.
fn default_library_dir() -> PathBuf {
    match std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        Some(home) => PathBuf::from(home).join("Pictures").join("Cloudwind"),
        None => PathBuf::from("Cloudwind-Photos"),
    }
}

/// First run of the portable app: create the default config when there is none, returning `true`
/// if it did. An existing config is never touched, even one that fails to parse (`load` reports
/// that instead of replacing the key).
fn ensure_default_config(path: &Path) -> Result<bool> {
    if path.try_exists().with_context(|| format!("could not check {path:?}"))? {
        return Ok(false);
    }
    let created = create_config(path, &Config::new(default_library_dir(), None, None));
    match created {
        Ok(()) => Ok(true),
        // Another instance created it first; use that one.
        Err(e) if is_already_exists(&e) => Ok(false),
        Err(e) => Err(e),
    }
}

fn is_already_exists(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists)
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

fn load(path: &Path) -> Result<(Config, LibraryKey)> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("no config at {path:?}; run `cloudwind init` first"))?;
    // Notepad and Windows PowerShell often save UTF-8 with a byte-order mark, which serde_json rejects.
    let cfg: Config = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .with_context(|| format!("could not read {path:?}"))?;
    #[cfg(not(feature = "shelf"))]
    let cfg = {
        // Preserve other shelf settings so a full build can still use them.
        let mut cfg = cfg;
        if let Some(serde_json::Value::Object(shelf)) = &mut cfg.shelf {
            for key in ["localsend_enabled", "localsend_pin", "trusted_devices"] {
                shelf.remove(key);
            }
        }
        cfg
    };
    let key = LibraryKey::from_base64(&cfg.key)?;
    Ok((cfg, key))
}

#[cfg(test)]
#[test]
fn old_config_drops_retired_interop_keys_on_save() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("config.json");
    let old = serde_json::json!({
        "key": LibraryKey::generate().to_base64(),
        "library": temp.path().join("photos"),
        "shelf": {
            "localsend_enabled": true,
            "localsend_pin": "1234",
            "trusted_devices": [{"id": "A".repeat(64), "alias": "Old phone"}],
            "hotkey": "Alt+Space",
        },
    });
    fs::write(&path, old.to_string()).unwrap();

    let (cfg, _) = load(&path).unwrap();
    persist_config(&path, &cfg).unwrap();

    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    let shelf = saved["shelf"].as_object().unwrap();
    assert_eq!(shelf["hotkey"], "Alt+Space");
    for retired in ["localsend_enabled", "localsend_pin", "trusted_devices"] {
        assert!(!shelf.contains_key(retired));
    }
}

/// Atomically persist mutable settings back into `config.json`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn update_config_file(
    path: &Path,
    library: Option<&Path>,
    files_dir: Option<&Path>,
    receive_dir: Option<&Path>,
    quick_send_ttl_secs: Option<u64>,
    sync_interval_secs: Option<u64>,
    ui_port: Option<u16>,
    organize_by_folder: Option<bool>,
    device_name: Option<Option<&str>>,
    theme: Option<&str>,
    #[cfg(feature = "shelf")] shelf: Option<&cloudwind_shelf_core::ShelfSettings>,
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
    if let Some(name) = device_name {
        cfg.device_name = name.map(str::to_string);
    }
    if let Some(theme) = theme {
        cfg.theme = Some(theme.to_string());
    }
    #[cfg(feature = "shelf")]
    if let Some(shelf) = shelf {
        cfg.shelf = shelf.clone();
    }
    persist_config(path, &cfg)
}

fn persist_config(path: &Path, cfg: &Config) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    let data = serde_json::to_vec_pretty(cfg)?;
    fs::write(&tmp, &data)?;
    #[cfg(all(windows, not(feature = "shelf")))]
    {
        // On Windows `fs::rename` fails if the destination exists; write directly after validating tmp.
        fs::write(path, &data)?;
        let _ = fs::remove_file(&tmp);
    }
    #[cfg(any(not(windows), feature = "shelf"))]
    {
        fs::rename(&tmp, path)?;
    }
    Ok(())
}

fn state_dir(config: &Path) -> Result<PathBuf> {
    Ok(config.parent().context("config has no parent dir")?.join("state"))
}

/// Returns true if an adapter name looks like a virtual switch, container bridge, VM host-only NIC,
/// or VPN/tunnel interface that a phone on home Wi-Fi cannot reach.
fn is_virtual_or_vpn_interface(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    if n.is_empty() {
        return false;
    }
    const VIRTUAL_SUBSTRINGS: &[&str] = &[
        "vethernet",
        "hyper-v",
        "wsl",
        "docker",
        "podman",
        "virtualbox",
        "vbox",
        "vmware",
        "vmnet",
        "qemu",
        "virbr",
        "veth",
        "parallels",
        "wintun",
        "wireguard",
        "tailscale",
        "zerotier",
        "openvpn",
        "nordlynx",
        "mullvad",
        "proton",
        "cloudflare",
        "warp",
        "hamachi",
        "radmin",
        "vpn",
        "teredo",
        "isatap",
        "6to4",
        "loopback",
        "local area connection*",
    ];
    if VIRTUAL_SUBSTRINGS.iter().any(|s| n.contains(s)) {
        return true;
    }
    const VIRTUAL_PREFIXES: &[&str] = &["tap", "tun", "utun", "wg", "br-", "cni", "flannel", "calico", "ppp", "lo"];
    VIRTUAL_PREFIXES.iter().any(|p| {
        n == *p
            || n.strip_prefix(p).is_some_and(|rest| {
                rest.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '_' || c == ' ')
            })
    })
}

fn is_preferred_physical_interface(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    n.contains("wi-fi")
        || n.contains("wifi")
        || n.contains("wlan")
        || n.contains("wireless")
        || n.contains("ethernet")
        || n.starts_with("en")
        || n.starts_with("eth")
        || n.starts_with("wl")
}

fn is_usable_lan_ipv4(ip: std::net::Ipv4Addr) -> bool {
    ip.is_private()
}

fn private_range_rank(ip: std::net::Ipv4Addr) -> u8 {
    match ip.octets() {
        [192, 168, _, _] => 0,
        [10, _, _, _] => 1,
        [172, 16..=31, _, _] => 2,
        _ => 3,
    }
}

/// Ask the OS routing table which local IPv4 address carries the default route (UDP `connect`
/// performs a route lookup only and sends zero packets).
fn default_route_ipv4() -> Option<std::net::Ipv4Addr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(v4) if is_usable_lan_ipv4(v4) => Some(v4),
        _ => None,
    }
}

/// Filter virtual/VPN adapters, reject loopback/link-local addresses, and rank candidate LAN IPv4
/// addresses with the active default-route physical Wi-Fi/Ethernet interface first.
fn select_lan_addrs(
    candidates: &[(String, std::net::Ipv4Addr)],
    default_route: Option<std::net::Ipv4Addr>,
) -> Vec<String> {
    let mut ranked: Vec<(u8, u8, std::net::Ipv4Addr)> = Vec::new();
    for (name, ip) in candidates {
        if !is_usable_lan_ipv4(*ip) || is_virtual_or_vpn_interface(name) {
            continue;
        }
        let tier = if default_route == Some(*ip) {
            0
        } else if is_preferred_physical_interface(name) {
            1
        } else {
            2
        };
        ranked.push((tier, private_range_rank(*ip), *ip));
    }

    ranked.sort_unstable();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(ranked.len());
    for (_, _, ip) in ranked {
        if seen.insert(ip) {
            out.push(ip.to_string());
        }
    }
    out
}

#[cfg(windows)]
fn windows_virtual_adapter(index: u32) -> bool {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetIfEntry2, MIB_IF_ROW2};

    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: index,
        ..Default::default()
    };
    if unsafe { GetIfEntry2(&mut row) } != 0 {
        return false;
    }
    let len = row.Description.iter().position(|&ch| ch == 0).unwrap_or(row.Description.len());
    is_virtual_or_vpn_interface(&String::from_utf16_lossy(&row.Description[..len]))
}

/// Private IPv4 addresses of this machine: what the phone should try on the home network.
/// Filters out virtual/VPN adapters and prefers the active default-route Wi-Fi/Ethernet NIC.
pub(crate) fn local_addrs() -> Vec<String> {
    let candidates: Vec<(String, std::net::Ipv4Addr)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.is_oper_up() && !i.is_p2p && !i.is_loopback())
        .filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(v4) => {
                #[cfg(windows)]
                if i.index.is_some_and(windows_virtual_adapter) {
                    return None;
                }
                Some((i.name, v4))
            }
            _ => None,
        })
        .collect();
    select_lan_addrs(&candidates, default_route_ipv4())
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

impl Config {
    fn pairing_source(&self, identity: &lan::Identity, port: u16) -> runtime::PairingSource {
        runtime::PairingSource {
            key_b64: self.key.clone(),
            backup: self.worker.as_ref().and_then(|worker| {
                let token = worker.phone_token.as_ref().filter(|token| !token.trim().is_empty())?;
                Some((worker.url.clone(), token.clone()))
            }),
            lan_port: port,
            fingerprint: identity.fingerprint_bytes,
        }
    }
}

fn pairing_code_for_cli(
    cfg: &Config,
    identity: &lan::Identity,
    port: Option<u16>,
    pair_token: &str,
) -> String {
    let source = cfg.pairing_source(identity, port.or(cfg.lan_port).unwrap_or(lan::DEFAULT_PORT));
    let pc_name = cfg
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(runtime::default_device_name);
    source.encode(pair_token, &pc_name, &local_addrs())
}

/// Holds a named Windows mutex so double-clicking the app while it's already running
/// simply opens the desktop app instead of starting a duplicate instance.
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

/// Ctrl+C / Ctrl+Break in a console `run` take the same path as Quit, so the shelf database and
/// settings close normally. A second press while shutdown is still running falls through to the
/// default handler, which ends the process at once.
#[cfg(windows)]
fn handle_console_ctrl(rt: &Arc<runtime::Runtime>) {
    use std::sync::{OnceLock, Weak};
    use windows_sys::{
        core::BOOL,
        Win32::System::Console::{SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT},
    };

    static RUNTIME: OnceLock<Weak<runtime::Runtime>> = OnceLock::new();

    unsafe extern "system" fn on_ctrl(kind: u32) -> BOOL {
        if kind != CTRL_C_EVENT && kind != CTRL_BREAK_EVENT {
            return 0;
        }
        match RUNTIME.get().and_then(Weak::upgrade) {
            Some(rt) if !rt.is_shutdown() => {
                rt.request_shutdown();
                1
            }
            _ => 0,
        }
    }

    if RUNTIME.set(Arc::downgrade(rt)).is_ok() {
        unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) };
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
                    desktop_launch::open_desktop(&format!("http://127.0.0.1:{ui_port}"), None);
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
    let quick_ttl = cfg.quick_send_ttl_secs.unwrap_or(drops::DEFAULT_QUICK_TTL_SECS);
    let identity = lan::load_or_create_identity(&state_dir)?;
    let remote: Option<Arc<RemoteInbox>> = cfg.worker.as_ref().map(|w| Arc::new(RemoteInbox::new(&w.url, &w.agent_token)));
    let link: Option<Arc<dyn lan::CloudLink>> = remote.clone().map(|r| r as Arc<dyn lan::CloudLink>);

    let port = opts.port.or(cfg.lan_port).unwrap_or(lan::DEFAULT_PORT);
    let (lan_server, addr) = lan::start(&identity, opts.bind, port).with_context(|| {
        format!("Could not start the LAN listener on TCP port {port}. Check whether the port is already in use or blocked by Windows network policy.")
    })?;
    println!("listening on {addr} (certificate {})", identity.fingerprint);

    let (ui_server, ui_url) = if opts.no_ui {
        (None, String::new())
    } else {
        match web::start(ui_port) {
            Ok(srv) => {
                let url = format!("http://{}", srv.addr());
                println!("local API at {url}");
                (Some(srv), url)
            }
            Err(e) => {
                eprintln!("warning: {e:#}");
                (None, String::new())
            }
        }
    };
    std::io::stdout().flush()?;

    let rt = Arc::new(runtime::Runtime::new(
        Some(opts.config_path),
        cfg.library.clone(),
        files_dir.clone(),
        receive_dir.clone(),
        quick_ttl,
        addr.port(),
        ui_port,
        interval,
        cfg.organize_by_folder.unwrap_or(true),
        identity.fingerprint.clone(),
        cfg.worker.as_ref().map(|w| w.url.clone()),
        None,
        ui_url.clone(),
    ));
    #[cfg(windows)]
    handle_console_ctrl(&rt);
    rt.load_identity_prefs(cfg.device_name.clone(), cfg.theme.clone());
    // The port actually bound (e.g. `run --port`), not just the configured default.
    rt.set_pairing_source(cfg.pairing_source(&identity, addr.port()));
    rt.record_info(format!("Listening on port {}", addr.port()));

    #[cfg(feature = "shelf")]
    match outbox::Outbox::open(&state_dir) {
        Ok(outbox) => { let _ = rt.outbox.set(Arc::new(outbox)); }
        Err(_) => rt.record_error("Phone outbox could not open".into()),
    }

    #[cfg(all(windows, feature = "shelf"))]
    let use_shelf_ui = !opts.no_tray && match shelf_ui::select_backend() {
        Ok(()) => true,
        Err(err) => {
            rt.record_error(format!("Shelf window backend unavailable: {err:#}"));
            false
        }
    };

    #[cfg(feature = "shelf")]
    let shelf = {
        rt.load_shelf_settings(cfg.shelf);
        let ui: Arc<dyn shelf_runtime::ShelfUiHandle> = Arc::new(shelf_runtime::LogShelfUi::new(&rt));
        #[cfg(all(windows, feature = "shelf"))]
        let ui: Arc<dyn shelf_runtime::ShelfUiHandle> =
            if use_shelf_ui { Arc::new(shelf_ui::SlintShelfUi) } else { ui };
        match shelf_runtime::ShelfRuntime::start(&state_dir, rt.clone(), drop_store.clone(), ui) {
            Ok(shelf) => Some(shelf),
            Err(err) => {
                rt.record_error(format!("Shelf could not start: {err:#}"));
                None
            }
        }
    };
    // Clean up any expired Quick Send files on startup.
    let now_s = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let _ = drop_store.sweep_expired(quick_ttl, now_s);
    #[cfg(all(windows, feature = "shelf"))]
    let desktop_shelf = shelf.as_ref().filter(|_| use_shelf_ui).map(|shelf| {
        shelf_ui::DesktopShelf::install(rt.clone(), shelf.api())
    });

    #[cfg(feature = "shelf")]
    let legacy_phone_name = shelf.as_ref().and_then(|s| s.sync().device_name());
    #[cfg(not(feature = "shelf"))]
    let legacy_phone_name: Option<String> = None;

    let paired_devices = Arc::new(paired_devices::PairedDevices::load(&state_dir, legacy_phone_name)?);
    rt.set_paired_devices(paired_devices.clone());
    #[cfg(feature = "shelf")]
    if let Some(outbox) = rt.outbox.get() {
        let paired_ids: Vec<String> = paired_devices.list().into_iter().map(|d| d.id).collect();
        if let Err(err) = outbox.migrate_legacy_items(&paired_ids) {
            rt.record_error(format!("Phone outbox migration failed: {err:#}"));
        }
    }

    let receiver = lan::Lan::new(cfg.library.clone(), state.clone(), &key, link)
        .with_runtime(rt.clone())
        .with_paired_devices(paired_devices)
        .with_files_dir(files_dir.clone())
        .with_drops(drop_store.clone(), receive_dir.clone());
    #[cfg(feature = "shelf")]
    let receiver = receiver
        .with_outbox(rt.outbox.get().cloned())
        .with_shelf_sync(shelf.as_ref().map(|shelf| shelf.sync()));
    let receiver = Arc::new(receiver);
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
        desktop_launch::open_desktop(&ui_url, None);
    }

    // Reuse the single RemoteInbox/ureq::Agent instead of building a second TLS root store + pool.
    let inbox: Option<Box<dyn Inbox>> = match (&remote, &cfg.inbox) {
        (Some(r), _) => Some(Box::new(r.clone())),
        (None, Some(d)) => Some(Box::new(DirInbox { root: d.clone() })),
        _ => None,
    };
    let rt_sync = rt.clone();
    let st_sync = state.clone();
    let dr_sync = drop_store.clone();
    let lan_port = addr.port();
    let sync_handle = std::thread::Builder::new()
        .name("sync-loop".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            loop {
                let now_s = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                #[cfg(feature = "shelf")]
                if let Some(outbox) = rt_sync.outbox.get() {
                    let _ = outbox.sweep(now_s);
                }
                let swept = {
                    #[cfg(feature = "shelf")]
                    let _settings = rt_sync.lock_settings();
                    dr_sync.sweep_expired(rt_sync.quick_send_ttl_secs(), now_s)
                };
                if swept > 0 {
                    rt_sync.record_info(format!("Auto-deleted {swept} expired Quick Send file{}", if swept == 1 { "" } else { "s" }));
                }
                if let Some(inbox) = &inbox {
                    rt_sync.set_syncing(true);
                    sync_inbox_once(inbox.as_ref(), &key, &st_sync, &rt_sync);
                    rt_sync.set_syncing(false);
                }
                if let Some(r) = &remote {
                    if let Ok(h) = r.health() {
                        rt_sync.set_health(h);
                    }
                    match lan_hint(&key, lan_port).and_then(|h| r.put_lan_hint(&h)) {
                        Ok(()) => rt_sync.set_hint_error(None),
                        Err(e) => {
                            let msg = format!("{e:#}");
                            eprintln!("could not announce address: {msg}");
                            rt_sync.set_hint_error(Some(msg));
                        }
                    }
                }
                runtime::trim_memory();
                let wait = Duration::from_secs(rt_sync.interval_secs());
                if !rt_sync.wait_or_shutdown(wait) {
                    break;
                }
            }
        })?;

    let mut sync_handle = Some(sync_handle);
    if opts.no_tray {
        if let Some(h) = sync_handle.take() {
            let _ = h.join();
        }
    } else if let Err(e) = tray::run(rt.clone(), ui_server.is_some()) {
        eprintln!("warning: system tray unavailable ({e:#}); continuing without tray");
        if let Some(h) = sync_handle.take() {
            let _ = h.join();
        }
    }
    #[cfg(all(windows, feature = "shelf"))]
    drop(desktop_shelf);
    rt.request_shutdown();
    #[cfg(feature = "shelf")]
    {
        if let Some(outbox) = rt.outbox.get() {
            outbox.shutdown();
        }
        if let Some(shelf) = &shelf {
            shelf.sync().wake_all();
        }
    }
    lan_server.unblock();
    if let Some(srv) = &ui_server {
        srv.unblock();
    }
    if let Some(h) = sync_handle.take() {
        let _ = h.join();
    }
    Ok(())
}

fn sync_inbox_once(
    inbox: &dyn Inbox,
    key: &LibraryKey,
    state: &state::State,
    rt: &runtime::Runtime,
) {
    let library = rt.library_path();
    let files_root = rt.files_dir();
    match sync::run_with_routes(
        inbox,
        key,
        &library,
        Some(&files_root),
        state,
        rt.organize_by_folder(),
    ) {
        Ok(r) => {
            rt.set_sync_error(None);
            for p in &r.synced {
                println!("synced {}", p.display());
                let label = p
                    .strip_prefix(&library)
                    .ok()
                    .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|| {
                        p.file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| p.display().to_string())
                    });
                rt.record_cloud(&label);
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
                rt.record_cloud(&label);
            }
            for (id, e) in &r.failed {
                eprintln!("FAILED {id}: {e}");
                rt.record_error(format!("{id}: {e}"));
            }
        }
        Err(e) => {
            let msg = format!("{e:#}");
            eprintln!("cloud check failed: {msg}");
            rt.set_sync_error(Some(msg));
        }
    }
}

/// Entry point for the windowless desktop launcher (`cloudwind-app.exe`).
pub fn run_desktop_app() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut open = false;
    let mut config = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--uninstall") => return install::uninstall(),
            Some("--open") => open = true,
            Some("--config") => config = Some(PathBuf::from(args.next().context("--config requires a path")?)),
            _ => {}
        }
    }
    let custom_config = config.is_some();
    let path = config.map_or_else(default_config_path, Ok)?;
    // A double-clicked portable copy needs no terminal: create the defaults `init` would, then
    // show the desktop window once so the user sees Cloudwind started.
    if !custom_config && ensure_default_config(&path)? {
        open = true;
    }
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
            enforce_single_instance: !custom_config,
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
        Cmd::Init { library, inbox, worker_url, agent_token, phone_token } => {
            if path.exists() {
                bail!("{path:?} already exists; refusing to overwrite the key");
            }
            let worker = match (worker_url, agent_token) {
                (Some(url), Some(t)) => Some(WorkerCfg {
                    url: url.trim_end_matches('/').to_string(),
                    agent_token: t,
                    phone_token,
                }),
                _ => None,
            };
            let cfg = Config::new(library, inbox, worker);
            create_config(&path, &cfg)?;
            println!("Created {path:?}\nLibrary key (keep a copy somewhere safe): {}", cfg.key);
        }
        Cmd::Install { autostart } => {
            let port = load(&path)
                .ok()
                .and_then(|(config, _)| config.lan_port)
                .unwrap_or(lan::DEFAULT_PORT);
            if let Some(warning) = install::install(autostart, port)? {
                eprintln!("{warning}");
            }
        }
        Cmd::Uninstall => {
            install::uninstall()?;
        }
        Cmd::Pair { port, light, svg } => {
            let (cfg, _) = load(&path)?;
            let st_dir = state_dir(&path)?;
            let identity = lan::load_or_create_identity(&st_dir)?;
            let paired = paired_devices::PairedDevices::load(&st_dir, None)?;
            let offer = paired.create_offer(paired_devices::now_secs())?;
            let code = pairing_code_for_cli(&cfg, &identity, port, &offer);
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
                eprintln!("Wrote {} (delete it after pairing).", svg_path.display());
            }
            println!("{qr}\nScan this with the Cloudwind app (if it won't scan, try `cloudwind pair --light`). Keep this pairing code private.\n\nOr paste this code into the app:\n{code}");
        }
        Cmd::Sync => {
            let (cfg, key) = load(&path)?;
            let st_dir = state_dir(&path)?;
            let st = state::State::load(&st_dir)?;
            let files_dir = cfg.files_dir.clone().unwrap_or_else(sync::default_files_dir);
            let r = sync::run_with_routes(
                open_inbox(&cfg)?.as_ref(),
                &key,
                &cfg.library,
                Some(&files_dir),
                &st,
                cfg.organize_by_folder.unwrap_or(true),
            )?;
            for p in &r.synced {
                println!("synced {}", p.display());
            }
            for p in &r.synced_files {
                println!("synced file {}", p.display());
            }
            for (id, e) in &r.failed {
                eprintln!("FAILED {id}: {e}");
            }
            println!(
                "{} synced, {} files, {} duplicate(s) skipped, {} waiting to retry, {} failed",
                r.synced.len(), r.synced_files.len(), r.duplicates, r.backed_off, r.failed.len()
            );
            if let Some(w) = &cfg.worker {
                if let Ok(h) = RemoteInbox::new(&w.url, &w.agent_token).health() {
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
            let w = cfg.worker.context("status needs a Worker inbox (run init with --worker-url)")?;
            let h = RemoteInbox::new(&w.url, &w.agent_token).health()?;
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
            let res = enc.map_err(anyhow::Error::from).and_then(|_| match (&cfg.worker, &cfg.inbox) {
                (Some(w), _) => {
                    let t = w.phone_token.as_deref().context("no phone_token in config (needed to simulate the phone)")?;
                    RemoteInbox::new(&w.url, t).upload(&id, &tmp)
                }
                (None, Some(d)) => DirInbox { root: d.clone() }.put(&fs::read(&tmp)?).map(|_| ()),
                _ => bail!("config has no inbox"),
            });
            let _ = fs::remove_file(&tmp);
            res?;
            println!("uploaded {name} as {id}");
        }
    }
    Ok(())
}

/// Write a new file readable only by this user; fails if `path` already exists.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(data)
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
    fn first_run_creates_default_config_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".config/cloudwind/config.json");
        assert!(ensure_default_config(&path).unwrap());
        let (cfg, _key) = load(&path).unwrap();
        assert!(cfg.worker.is_none() && cfg.inbox.is_none(), "cloud backup stays off");
        assert_eq!(cfg.library, default_library_dir());
        assert_eq!(cfg.files_dir, None, "defaults to Documents\\Cloudwind");
        assert_eq!(cfg.receive_dir, None, "defaults to Downloads\\Cloudwind");
        assert_eq!(cfg.organize_by_folder, Some(true));
        #[cfg(feature = "shelf")]
        assert!(cfg.shelf.enabled);
        // A second start keeps the key it made the first time.
        let first = fs::read(&path).unwrap();
        assert!(!ensure_default_config(&path).unwrap());
        assert_eq!(fs::read(&path).unwrap(), first);
    }

    #[test]
    fn first_run_leaves_existing_config_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        for existing in [&b"{ not json"[..], &br#"{"key":"x","library":"D:\\Photos"}"#[..]] {
            fs::write(&path, existing).unwrap();
            assert!(!ensure_default_config(&path).unwrap());
            assert_eq!(fs::read(&path).unwrap(), existing);
        }
        assert!(load(&path).is_err(), "a broken config is reported, not replaced");
        let err = create_config(&path, &Config::new(dir.path().into(), None, None)).unwrap_err();
        assert!(is_already_exists(&err), "{err:#}");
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
    fn select_lan_addrs_filters_virtual_and_vpn_and_prefers_default_route_physical() {
        use std::net::Ipv4Addr;
        let ip = |s: &str| s.parse::<Ipv4Addr>().unwrap();
        let candidates = vec![
            ("vEthernet (WSL (Hyper-V firewall))".into(), ip("172.24.16.1")),
            ("vEthernet (Default Switch)".into(), ip("172.29.112.1")),
            ("VirtualBox Host-Only Network".into(), ip("192.168.56.1")),
            ("VMware Network Adapter VMnet8".into(), ip("192.168.184.1")),
            ("Tailscale".into(), ip("100.64.1.2")),
            ("WireGuard Tunnel".into(), ip("10.66.66.2")),
            ("Wintun Userspace Tunnel".into(), ip("10.8.0.2")),
            ("TAP-Windows Adapter V9".into(), ip("10.9.0.2")),
            ("Local Area Connection* 10".into(), ip("192.168.137.1")),
            ("Loopback Pseudo-Interface 1".into(), ip("127.0.0.1")),
            ("Ethernet 2".into(), ip("169.254.12.34")),
            ("Ethernet".into(), ip("10.0.0.12")),
            ("Wi-Fi".into(), ip("192.168.1.42")),
        ];

        // Active default route is Ethernet -> Ethernet comes first, then Wi-Fi; all virtual/VPN/link-local excluded.
        let picked = select_lan_addrs(&candidates, Some(ip("10.0.0.12")));
        assert_eq!(picked, vec!["10.0.0.12", "192.168.1.42"]);

        // If default route goes through a full-tunnel VPN (filtered out), physical Wi-Fi/Ethernet still win!
        let picked_vpn = select_lan_addrs(&candidates, Some(ip("10.66.66.2")));
        assert_eq!(picked_vpn, vec!["192.168.1.42", "10.0.0.12"]);

        let virtual_only = vec![("vEthernet (Default Switch)".into(), ip("172.20.0.5"))];
        assert!(select_lan_addrs(&virtual_only, Some(ip("172.20.0.5"))).is_empty());
    }
}


#[cfg(test)]
mod pairing_tests {
    use super::*;
    use cloudwind_core::base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use serde_json::{json, Value};

    #[test]
    fn lan_only_qr_fits_under_200_characters_with_two_addresses() {
        let source = runtime::PairingSource {
            key_b64: LibraryKey::generate().to_base64(),
            backup: None,
            lan_port: lan::DEFAULT_PORT,
            fingerprint: [0xab; 32],
        };
        let offer = URL_SAFE_NO_PAD.encode([0xcd; 16]);
        let code = source.encode(&offer, "Studio PC", &["192.168.1.5".into(), "10.0.0.2".into()]);
        assert!(code.len() < 200, "LAN-only QR length: {}", code.len());

        let encoded = code.strip_prefix("cloudwind://pair/").unwrap();
        let payload: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded).unwrap()).unwrap();
        assert!(payload.get("p").is_none());
        assert_eq!(payload["a"], URL_SAFE_NO_PAD.encode([192, 168, 1, 5, 10, 0, 0, 2]));
    }

    #[test]
    fn cli_pairing_code_includes_backup_credentials_only_when_configured() {
        let dir = tempfile::tempdir().unwrap();
        let identity = lan::load_or_create_identity(dir.path()).unwrap();
        let key = LibraryKey::generate().to_base64();
        let mut config: Config = serde_json::from_value(json!({
            "key": key, "library": dir.path().join("photos"), "device_name": "Studio PC"
        })).unwrap();
        let paired = paired_devices::PairedDevices::load(dir.path(), None).unwrap();
        let offer = paired.create_offer(paired_devices::now_secs()).unwrap();
        for backup in [false, true] {
            if backup {
                config.worker = Some(WorkerCfg {
                    url: "https://cloudwind.example".into(),
                    agent_token: "agent-only".into(),
                    phone_token: Some("phone-token".into()),
                });
            }
            let code = pairing_code_for_cli(&config, &identity, Some(48415), &offer);
            let encoded = code.strip_prefix("cloudwind://pair/").unwrap();
            let payload: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded).unwrap()).unwrap();
            assert_eq!(payload["v"], 2);
            assert_eq!(payload["f"], URL_SAFE_NO_PAD.encode(identity.fingerprint_bytes));
            assert_eq!(payload["p"], 48415);
            assert_eq!(payload["t"], offer);
            assert_eq!(payload["n"], "Studio PC");
            assert!(payload["a"].is_string());
            if backup {
                assert_eq!(payload["k"], key);
                assert_eq!(payload["u"], "https://cloudwind.example");
                assert_eq!(payload["b"], "phone-token");
            } else {
                assert!(payload.get("k").is_none());
                assert!(payload.get("u").is_none());
                assert!(payload.get("b").is_none());
            }
        }
    }
}
