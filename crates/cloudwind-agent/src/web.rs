//! Minimal 1-thread local-only HTTP/1.1 dashboard server on 127.0.0.1.
//!
//! Uses a plain `TcpListener` instead of `tiny_http` to avoid spawning 5 permanent
//! background threads and their stacks/channels for a low-traffic local UI.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::Arc,
    time::Duration,
};

use anyhow::{anyhow, Result};

use crate::{
    drops::{temp_dir_for, DropStore},
    runtime::{open_target, reveal_in_folder, ActivityEvent, Runtime, SettingsPatch, StatusSnapshot},
    state::State,
};

pub const DEFAULT_UI_PORT: u16 = 47616;
const INDEX_HTML: &str = include_str!("ui.html");
const MAX_HEADER_LINES: usize = 64;
const MAX_POST_BODY: usize = 16 * 1024;
#[cfg(feature = "shelf")]
const MAX_SEND_BODY: usize = 2 * 1024 * 1024;
#[cfg(feature = "shelf")]
const LOCALSEND_PROMPTS: &str = "/api/localsend/prompts";
#[cfg(feature = "shelf")]
const PHONE_OUTBOX: &str = "/api/outbox";
#[cfg(feature = "shelf")]
const SHELF_CATEGORIES: &str = "/api/shelf/categories";

pub struct WebServer {
    listener: TcpListener,
    addr: SocketAddr,
}

impl WebServer {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Wake the blocking `accept()` loop during shutdown.
    pub fn unblock(&self) {
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
    }
}

pub fn start(port: u16) -> Result<Arc<WebServer>> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| anyhow!("cannot start web dashboard on 127.0.0.1:{port}: {e}"))?;
    let addr = listener.local_addr()?;
    Ok(Arc::new(WebServer { listener, addr }))
}

pub fn serve(runtime: Arc<Runtime>, state: Arc<State>, drops: Arc<DropStore>, server: Arc<WebServer>) {
    for conn in server.listener.incoming() {
        if runtime.is_shutdown() {
            break;
        }
        if let Ok(stream) = conn {
            handle_conn(stream, &runtime, &state, &drops);
        }
    }
}

fn is_local_origin(origin: Option<&str>) -> bool {
    match origin {
        None => true,
        Some(o) => {
            o.starts_with("http://127.0.0.1:")
                || o.starts_with("http://localhost:")
                || o == "http://127.0.0.1"
                || o == "http://localhost"
        }
    }
}

#[cfg(feature = "shelf")]
fn is_shelf_dashboard_request(host: Option<&str>, origin: Option<&str>, port: u16) -> bool {
    let Some(host) = host else { return false };
    let local_host = ["127.0.0.1", "localhost"].iter().any(|name| {
        host.eq_ignore_ascii_case(&format!("{name}:{port}")) || (port == 80 && host == *name)
    });
    local_host && origin.is_none_or(|origin| origin == format!("http://{host}"))
}

#[cfg(feature = "shelf")]
fn handle_prompt_decision(
    stream: &mut TcpStream,
    runtime: &Runtime,
    suffix: &str,
    body: &[u8],
    content_len: usize,
) {
    use crate::localsend_glue::{resolve_prompt, PromptError};
    const JSON: &str = "application/json; charset=utf-8";

    #[derive(serde::Deserialize, Default)]
    struct Approval {
        #[serde(default)]
        always_trust: bool,
    }

    let Some((id, action)) = suffix.strip_prefix('/').and_then(|s| s.split_once('/')) else {
        write_response(stream, "404 Not Found", JSON, br#"{"error":"not_found"}"#);
        return;
    };
    let (Ok(id), Some(accept)) = (id.parse(), match action {
        "accept" => Some(true),
        "reject" => Some(false),
        _ => None,
    }) else {
        write_response(stream, "404 Not Found", JSON, br#"{"error":"not_found"}"#);
        return;
    };
    let approval = if content_len == 0 {
        Approval::default()
    } else {
        let Ok(approval) = serde_json::from_slice::<Approval>(body) else {
            write_response(stream, "400 Bad Request", JSON, br#"{"error":"invalid_json"}"#);
            return;
        };
        approval
    };
    let (status, response) = match resolve_prompt(runtime, id, accept, approval.always_trust) {
        Ok(()) => ("200 OK", br#"{"ok":true}"#.as_slice()),
        Err(PromptError::Gone) => ("404 Not Found", br#"{"error":"This offer is no longer pending"}"#.as_slice()),
        Err(PromptError::Unverified) => ("400 Bad Request", br#"{"error":"The device did not prove its identity. You can accept this transfer once."}"#.as_slice()),
        Err(PromptError::TrustWrite(err)) => {
            runtime.record_error(format!("LocalSend could not save trusted device: {err:#}"));
            ("500 Internal Server Error", br#"{"error":"Transfer accepted, but device trust could not be saved"}"#.as_slice())
        }
    };
    write_response(stream, status, JSON, response);
}

pub(crate) fn write_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

#[derive(serde::Deserialize)]
struct DropIdReq {
    id: String,
}

#[derive(serde::Deserialize, Default)]
struct OpenReceivedReq {
    #[serde(default)]
    temp: bool,
}

#[derive(serde::Serialize)]
struct ThisPcInfo {
    name: String,
    default_name: String,
    lan_ips: Vec<String>,
    lan_port: u16,
    cert_fingerprint: String,
}

#[derive(serde::Serialize)]
struct PairedPhoneInfo {
    id: String,
    name: String,
    paired: bool,
    known: bool,
    online: bool,
    queues_offline: bool,
    last_seen: Option<u64>,
    can_send: bool,
    unpair_supported: bool,
}

#[derive(serde::Serialize)]
struct LocalSendPeerView {
    id: String,
    alias: String,
    device_type: String,
    model: Option<String>,
    online: bool,
    trusted: bool,
}

#[derive(serde::Serialize)]
struct TrustedDeviceView {
    id: String,
    alias: String,
}

#[derive(serde::Serialize)]
struct PairedPhoneRecordView {
    id: String,
    name: String,
    reported_name: Option<String>,
    label: Option<String>,
    legacy: bool,
    paired_at: u64,
    last_seen: Option<u64>,
    online: bool,
}

#[derive(serde::Serialize)]
struct DevicesResponse {
    this_pc: ThisPcInfo,
    phone: PairedPhoneInfo,
    paired_phones: Vec<PairedPhoneRecordView>,
    shelf_available: bool,
    localsend_enabled: bool,
    localsend_pin_set: bool,
    localsend_devices: Vec<LocalSendPeerView>,
    trusted_devices: Vec<TrustedDeviceView>,
}

#[derive(serde::Deserialize)]
struct RenamePhoneReq {
    #[serde(default)]
    label: Option<String>,
}

#[cfg(feature = "shelf")]
#[derive(serde::Deserialize)]
struct SendReq {
    device_id: String,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    text: Option<String>,
}

#[cfg(feature = "shelf")]
#[derive(serde::Deserialize)]
struct HandleReq {
    handle: String,
}

#[cfg(feature = "shelf")]
#[derive(serde::Deserialize)]
struct PinReq {
    handle: String,
    pin: String,
}

#[cfg(feature = "shelf")]
fn guess_mime_for_path(path: &std::path::Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("heic") => "image/heic",
        Some("svg") => "image/svg+xml",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("pdf") => "application/pdf",
        Some("txt" | "md" | "rs" | "json" | "toml" | "yaml" | "yml" | "csv") => "text/plain",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

fn build_devices_response(runtime: &Runtime) -> DevicesResponse {
    let now = crate::paired_devices::now_secs();
    let this_pc = ThisPcInfo {
        name: runtime.device_name(),
        default_name: crate::runtime::default_device_name(),
        lan_ips: crate::local_addrs(),
        lan_port: runtime.lan_port,
        cert_fingerprint: runtime.cert_fingerprint.clone(),
    };

    let paired_records = runtime.paired_devices().map(|pd| pd.list()).unwrap_or_default();
    let paired_phones: Vec<PairedPhoneRecordView> = paired_records
        .iter()
        .map(|d| PairedPhoneRecordView {
            id: d.id.clone(),
            name: d.display_name(),
            reported_name: d.reported_name.clone(),
            label: d.label.clone(),
            legacy: d.legacy,
            paired_at: d.paired_at,
            last_seen: d.last_seen,
            online: d.is_online(now),
        })
        .collect();
    let records_primary_name = paired_records.first().map(|d| d.display_name());
    let records_last_seen = paired_records.iter().filter_map(|d| d.last_seen).max();
    let records_any_online = paired_records.iter().any(|d| d.is_online(now));
    let has_records = !paired_records.is_empty();
    let unpair_supported = runtime.paired_devices().is_some();

    #[cfg(feature = "shelf")]
    let (phone, shelf_available, localsend_enabled, localsend_pin_set, localsend_devices, trusted_devices) = {
        use cloudwind_shelf_core::{DeviceType, ShelfApi};
        let outbox = runtime.outbox.get();
        let phone_online_opt = outbox.and_then(|o| o.phone_at(crate::outbox::now_secs()));
        let last_seen = records_last_seen
            .or_else(|| outbox.and_then(|o| o.last_seen()))
            .or_else(|| runtime.health_phone_last_seen());
        let phone_name = records_primary_name
            .clone()
            .or_else(|| outbox.and_then(|o| o.phone_name()))
            .unwrap_or_else(|| "Your phone".to_string());
        let phone = PairedPhoneInfo {
            id: crate::outbox::PHONE_ID.to_string(),
            name: phone_name,
            paired: has_records || runtime.has_pairing_code(),
            known: has_records || phone_online_opt.is_some() || last_seen.is_some(),
            online: records_any_online || phone_online_opt == Some(true),
            queues_offline: true,
            last_seen,
            can_send: has_records || phone_online_opt.is_some(),
            unpair_supported,
        };
        let snap = runtime.settings_snapshot();
        let localsend_enabled = snap.shelf.localsend_enabled;
        let localsend_pin_set = snap.localsend_pin_set;
        let trusted_devices = snap
            .shelf
            .trusted_devices
            .into_iter()
            .map(|d| TrustedDeviceView {
                id: d.id.0,
                alias: d.alias,
            })
            .collect();
        let localsend_devices = runtime
            .shelf_api()
            .map(|api| {
                api.devices()
                    .into_iter()
                    .filter(|d| d.id.0 != crate::outbox::PHONE_ID)
                    .map(|d| LocalSendPeerView {
                        id: d.id.0,
                        alias: d.alias,
                        device_type: match d.device_type {
                            DeviceType::Mobile => "mobile",
                            DeviceType::Desktop => "desktop",
                            DeviceType::Web => "web",
                            DeviceType::Headless => "headless",
                            DeviceType::Server => "server",
                        }
                        .to_string(),
                        model: d.model,
                        online: d.online,
                        trusted: d.trusted,
                    })
                    .collect()
            })
            .unwrap_or_default();
        (
            phone,
            true,
            localsend_enabled,
            localsend_pin_set,
            localsend_devices,
            trusted_devices,
        )
    };

    #[cfg(not(feature = "shelf"))]
    let (phone, shelf_available, localsend_enabled, localsend_pin_set, localsend_devices, trusted_devices) = {
        let last_seen = records_last_seen.or_else(|| runtime.health_phone_last_seen());
        let phone = PairedPhoneInfo {
            id: "cloudwind-phone".to_string(),
            name: records_primary_name.unwrap_or_else(|| "Your phone".to_string()),
            paired: has_records || runtime.has_pairing_code(),
            known: has_records || last_seen.is_some(),
            online: records_any_online,
            queues_offline: true,
            last_seen,
            can_send: false,
            unpair_supported,
        };
        (phone, false, false, false, Vec::new(), Vec::new())
    };

    DevicesResponse {
        this_pc,
        phone,
        paired_phones,
        shelf_available,
        localsend_enabled,
        localsend_pin_set,
        localsend_devices,
        trusted_devices,
    }
}

const THROUGHPUT_BUCKETS: usize = 12;

#[derive(serde::Serialize, Clone, Debug, PartialEq, Eq)]
struct PipelineSummary {
    /// Transfers initiated from the phone during this session (direct + cloud).
    phone_session_sent: u64,
    /// Direct Wi-Fi transfers during this session.
    phone_direct: u64,
    /// Cloud-relayed transfers during this session.
    phone_cloud: u64,
    /// Last timestamp the phone checked in (if known).
    phone_last_seen: Option<u64>,
    /// True when the phone has been quiet >48h while items wait.
    phone_stalled: bool,
    /// Items currently waiting in transit in the encrypted cloud inbox (not permanent storage).
    cloud_in_transit: Option<u64>,
    /// Bytes currently waiting in transit in the encrypted cloud inbox.
    cloud_in_transit_bytes: Option<u64>,
    /// Total bytes held in the cloud inbox (including grace-period copies pending cleanup).
    cloud_inbox_bytes: Option<u64>,
    /// Cloud inbox capacity cap in bytes.
    cloud_cap_bytes: Option<u64>,
    /// Verified files permanently stored on this PC.
    pc_stored: usize,
    /// Active temporary Quick Send items currently on this PC.
    pc_quick_send: usize,
    /// Items currently backed off / retrying.
    retrying: usize,
    /// Explicit "left to sync" count (items waiting in cloud transit, without double-counting retries).
    left_to_sync: u64,
    /// Explicit "left to sync" bytes waiting in cloud transit.
    left_to_sync_bytes: u64,
}

#[derive(serde::Serialize, Clone, Debug, PartialEq, Eq)]
struct ThroughputBucket {
    start: u64,
    end: u64,
    direct: u32,
    cloud: u32,
    drops: u32,
    total: u32,
}

#[derive(serde::Serialize, Clone, Debug, PartialEq, Eq)]
struct ThroughputSeries {
    window_secs: u64,
    bucket_secs: u64,
    total_transfers: u32,
    direct_transfers: u32,
    cloud_transfers: u32,
    drop_transfers: u32,
    peak_bucket: u32,
    buckets: Vec<ThroughputBucket>,
}

#[derive(serde::Serialize)]
struct StatusResponse {
    #[serde(flatten)]
    snapshot: StatusSnapshot,
    left_to_sync: u64,
    left_to_sync_bytes: u64,
    pipeline: PipelineSummary,
    throughput: ThroughputSeries,
}

fn build_pipeline(snap: &StatusSnapshot) -> PipelineSummary {
    let phone_direct = snap.session_direct;
    let phone_cloud = snap.session_cloud;
    let phone_session_sent = phone_direct.saturating_add(phone_cloud);
    let (
        phone_last_seen,
        phone_stalled,
        cloud_in_transit,
        cloud_in_transit_bytes,
        cloud_inbox_bytes,
        cloud_cap_bytes,
        left_to_sync,
        left_to_sync_bytes,
    ) = match &snap.health {
        Some(h) => (
            h.phone_last_seen,
            h.phone_stalled,
            Some(h.pending_count),
            Some(h.pending_bytes),
            Some(h.inbox_bytes),
            Some(h.cap_bytes),
            h.pending_count.max(snap.backed_off as u64),
            h.pending_bytes,
        ),
        None => (None, false, None, None, None, None, snap.backed_off as u64, 0),
    };

    PipelineSummary {
        phone_session_sent,
        phone_direct,
        phone_cloud,
        phone_last_seen,
        phone_stalled,
        cloud_in_transit,
        cloud_in_transit_bytes,
        cloud_inbox_bytes,
        cloud_cap_bytes,
        pc_stored: snap.total_stored,
        pc_quick_send: snap.quick_send_count,
        retrying: snap.backed_off,
        left_to_sync,
        left_to_sync_bytes,
    }
}

fn build_throughput(recent: &[ActivityEvent], now: u64) -> ThroughputSeries {
    let oldest = recent
        .iter()
        .filter(|ev| matches!(ev.kind.as_str(), "direct" | "cloud" | "quick" | "saved"))
        .map(|ev| ev.at.min(now))
        .min();

    let span = oldest.map(|t| now.saturating_sub(t)).unwrap_or(0);
    let (window_secs, bucket_secs) = if span <= 3_600 {
        (3_600u64, 300u64)
    } else if span <= 6 * 3_600 {
        (6 * 3_600, 1_800)
    } else if span <= 12 * 3_600 {
        (12 * 3_600, 3_600)
    } else {
        (24 * 3_600, 7_200)
    };

    let window_start = now.saturating_sub(window_secs);
    let mut buckets: Vec<ThroughputBucket> = (0..THROUGHPUT_BUCKETS)
        .map(|i| {
            let start = window_start.saturating_add(i as u64 * bucket_secs);
            ThroughputBucket {
                start,
                end: start.saturating_add(bucket_secs),
                direct: 0,
                cloud: 0,
                drops: 0,
                total: 0,
            }
        })
        .collect();

    let mut total_transfers = 0u32;
    let mut direct_transfers = 0u32;
    let mut cloud_transfers = 0u32;
    let mut drop_transfers = 0u32;

    for ev in recent {
        let kind = ev.kind.as_str();
        if !matches!(kind, "direct" | "cloud" | "quick" | "saved") {
            continue;
        }
        let ts = ev.at.min(now);
        if ts < window_start {
            continue;
        }
        let idx = ((ts.saturating_sub(window_start) / bucket_secs) as usize)
            .min(THROUGHPUT_BUCKETS - 1);
        let b = &mut buckets[idx];
        match kind {
            "direct" => {
                b.direct += 1;
                direct_transfers += 1;
            }
            "cloud" => {
                b.cloud += 1;
                cloud_transfers += 1;
            }
            "quick" | "saved" => {
                b.drops += 1;
                drop_transfers += 1;
            }
            _ => unreachable!(),
        }
        b.total += 1;
        total_transfers += 1;
    }

    let peak_bucket = buckets.iter().map(|b| b.total).max().unwrap_or(0);

    ThroughputSeries {
        window_secs,
        bucket_secs,
        total_transfers,
        direct_transfers,
        cloud_transfers,
        drop_transfers,
        peak_bucket,
        buckets,
    }
}

fn build_status_response(snap: StatusSnapshot) -> StatusResponse {
    let pipeline = build_pipeline(&snap);
    let throughput = build_throughput(&snap.recent, snap.now);
    StatusResponse {
        left_to_sync: pipeline.left_to_sync,
        left_to_sync_bytes: pipeline.left_to_sync_bytes,
        snapshot: snap,
        pipeline,
        throughput,
    }
}

fn handle_conn(mut stream: TcpStream, runtime: &Runtime, state: &State, drops: &DropStore) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut reader = BufReader::with_capacity(4096, match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");
    let path = raw_target.split('?').next().unwrap_or(raw_target);

    let mut origin: Option<String> = None;
    #[cfg(feature = "shelf")]
    let mut host = None;
    let mut content_len: usize = 0;
    let mut line = String::new();
    for _ in 0..MAX_HEADER_LINES {
        line.clear();
        let n = reader.read_line(&mut line).unwrap_or(0);
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("origin") {
                origin = Some(v.trim().to_string());
            } else if k.eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            }
            #[cfg(feature = "shelf")]
            if k.eq_ignore_ascii_case("host") {
                host = Some(v.trim().to_owned());
            }
        }
    }

    let max_body = {
        #[cfg(feature = "shelf")]
        {
            if path == "/api/send" { MAX_SEND_BODY } else { MAX_POST_BODY }
        }
        #[cfg(not(feature = "shelf"))]
        {
            MAX_POST_BODY
        }
    };
    let body = if method == "POST" && content_len > 0 && content_len <= max_body {
        let mut buf = vec![0u8; content_len];
        if reader.read_exact(&mut buf).is_ok() {
            buf
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    drop(reader);

    #[cfg(feature = "shelf")]
    let shelf_dashboard_allowed = || {
        stream.local_addr().is_ok_and(|addr| {
            is_shelf_dashboard_request(host.as_deref(), origin.as_deref(), addr.port())
        })
    };
    #[cfg(feature = "shelf")]
    if crate::web_shelf::owns(method, path) {
        // The Library API exposes clipboard history: local Host header and no foreign Origin.
        if !shelf_dashboard_allowed() {
            write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
            return;
        }
        let query = raw_target.split_once('?').map_or("", |(_, q)| q);
        crate::web_shelf::handle(stream, runtime, method, path, query, &body);
        return;
    }
    #[cfg(feature = "shelf")]
    if (path == LOCALSEND_PROMPTS
        || path.starts_with("/api/localsend/prompts/")
        || path == PHONE_OUTBOX
        || path.starts_with("/api/outbox/")
        || path == "/api/send"
        || path.starts_with("/api/send/")
        || path == "/api/devices/scan"
        || path.starts_with(SHELF_CATEGORIES))
        && !shelf_dashboard_allowed()
    {
        write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
        return;
    }

    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => {
            write_response(&mut stream, "200 OK", "text/html; charset=utf-8", INDEX_HTML.as_bytes());
        }
        ("GET", "/api/status") => {
            let quick_n = drops.quick_count(runtime.quick_send_ttl_secs());
            let snap = runtime.snapshot(state.seen_count(), state.failure_count(), quick_n, crate::local_addrs());
            let resp = build_status_response(snap);
            let body = serde_json::to_vec(&resp).unwrap_or_else(|_| b"{}".to_vec());
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &body);
        }
        ("GET", "/api/drops") => {
            let snap = drops.snapshot(&runtime.receive_dir(), runtime.quick_send_ttl_secs());
            let body = serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec());
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &body);
        }
        ("POST", "/api/drops/save") => {
            if !is_local_origin(origin.as_deref()) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            let Ok(req) = serde_json::from_slice::<DropIdReq>(&body) else {
                write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", br#"{"error":"invalid_json"}"#);
                return;
            };
            let recv = runtime.receive_dir();
            match drops.promote(&req.id, &recv) {
                Ok(item) => {
                    runtime.record_info(format!("Saved {} to Received folder", item.name));
                    let snap = drops.snapshot(&recv, runtime.quick_send_ttl_secs());
                    let out = serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec());
                    write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &out);
                }
                Err(e) => {
                    let err = serde_json::json!({ "error": format!("{e:#}") }).to_string();
                    write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", err.as_bytes());
                }
            }
        }
        ("POST", "/api/drops/delete") => {
            if !is_local_origin(origin.as_deref()) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            let Ok(req) = serde_json::from_slice::<DropIdReq>(&body) else {
                write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", br#"{"error":"invalid_json"}"#);
                return;
            };
            match drops.delete_quick(&req.id) {
                Ok(_) => {
                    let snap = drops.snapshot(&runtime.receive_dir(), runtime.quick_send_ttl_secs());
                    let out = serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec());
                    write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &out);
                }
                Err(e) => {
                    let err = serde_json::json!({ "error": format!("{e:#}") }).to_string();
                    write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", err.as_bytes());
                }
            }
        }
        ("POST", "/api/drops/open") => {
            if !is_local_origin(origin.as_deref()) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            let Ok(req) = serde_json::from_slice::<DropIdReq>(&body) else {
                write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", br#"{"error":"invalid_json"}"#);
                return;
            };
            match drops.existing_path(&req.id) {
                Ok(path) => {
                    open_target(&path.display().to_string());
                    write_response(&mut stream, "200 OK", "application/json; charset=utf-8", br#"{"ok":true}"#);
                }
                Err(e) => {
                    let err = serde_json::json!({ "error": format!("{e:#}") }).to_string();
                    write_response(&mut stream, "404 Not Found", "application/json; charset=utf-8", err.as_bytes());
                }
            }
        }
        ("POST", "/api/drops/reveal") => {
            if !is_local_origin(origin.as_deref()) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            let Ok(req) = serde_json::from_slice::<DropIdReq>(&body) else {
                write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", br#"{"error":"invalid_json"}"#);
                return;
            };
            match drops.existing_path(&req.id) {
                Ok(path) => {
                    reveal_in_folder(&path);
                    write_response(&mut stream, "200 OK", "application/json; charset=utf-8", br#"{"ok":true}"#);
                }
                Err(e) => {
                    let err = serde_json::json!({ "error": format!("{e:#}") }).to_string();
                    write_response(&mut stream, "404 Not Found", "application/json; charset=utf-8", err.as_bytes());
                }
            }
        }
        ("POST", "/api/open-received") => {
            if !is_local_origin(origin.as_deref()) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            let req: OpenReceivedReq = serde_json::from_slice(&body).unwrap_or_default();
            let dir = if req.temp {
                temp_dir_for(&runtime.receive_dir())
            } else {
                runtime.receive_dir()
            };
            let _ = std::fs::create_dir_all(&dir);
            open_target(&dir.display().to_string());
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", br#"{"ok":true}"#);
        }
        ("GET", "/api/settings") => {
            let snap = runtime.settings_snapshot();
            let body = serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec());
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &body);
        }
        ("POST", "/api/settings") => {
            if !is_local_origin(origin.as_deref()) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            let patch: SettingsPatch = match serde_json::from_slice(&body) {
                Ok(p) => p,
                Err(_) => {
                    write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", br#"{"error":"invalid_json"}"#);
                    return;
                }
            };
            #[cfg(feature = "shelf")]
            if patch.shelf.is_some() && !shelf_dashboard_allowed() {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            match runtime.update_settings(patch) {
                Ok(snap) => {
                    let out = serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec());
                    write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &out);
                }
                Err(e) => {
                    let err = serde_json::json!({ "error": format!("{e:#}") }).to_string();
                    write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", err.as_bytes());
                }
            }
        }
        #[cfg(feature = "shelf")]
        ("GET", LOCALSEND_PROMPTS) => {
            let body = serde_json::to_vec(&runtime.localsend_prompts.list()).unwrap_or_else(|_| b"[]".to_vec());
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &body);
        }
        // Shared / private categories (docs/SHELF_SYNC.md); the desktop app surfaces the toggle.
        #[cfg(feature = "shelf")]
        ("GET", SHELF_CATEGORIES) if runtime.shelf_bridge.get().is_some() => {
            let body = crate::shelf_sync::web_categories(runtime.shelf_bridge.get().unwrap().store());
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", body.as_bytes());
        }
        #[cfg(feature = "shelf")]
        ("POST", p) if p.starts_with(SHELF_CATEGORIES) && p.ends_with("/shared") && runtime.shelf_bridge.get().is_some() => {
            let id = &p[SHELF_CATEGORIES.len()..p.len() - "/shared".len()];
            let id = id.strip_prefix('/').filter(|id| !id.is_empty() && !id.contains('/'));
            let (status, json) = match id {
                Some(id) => crate::shelf_sync::web_set_shared(runtime.shelf_bridge.get().unwrap().store(), id, &body),
                None => (404, r#"{"error":"not_found"}"#.to_owned()),
            };
            let status = match status { 200 => "200 OK", 400 => "400 Bad Request", 404 => "404 Not Found", _ => "500 Internal Server Error" };
            write_response(&mut stream, status, "application/json; charset=utf-8", json.as_bytes());
        }
        #[cfg(feature = "shelf")]
        ("GET", PHONE_OUTBOX) if runtime.outbox.get().is_some() => {
            let outbox = runtime.outbox.get().unwrap();
            match outbox.summaries() {
                Ok(items) => {
                    let body = serde_json::to_vec(&items).unwrap();
                    write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &body);
                }
                Err(_) => write_response(&mut stream, "500 Internal Server Error", "application/json; charset=utf-8", br#"{"error":"outbox_unavailable"}"#),
            }
        }
        #[cfg(feature = "shelf")]
        ("POST", path) if path.starts_with("/api/outbox/") && runtime.outbox.get().is_some() => {
            let outbox = runtime.outbox.get().unwrap();
            let id = path.strip_prefix("/api/outbox/").and_then(|p| p.strip_suffix("/cancel"))
                .filter(|id| !id.is_empty() && !id.contains('/'));
            match id {
                Some(id) if outbox.cancel_item(id).is_ok() => write_response(&mut stream, "204 No Content", "application/json", b""),
                Some(_) => write_response(&mut stream, "500 Internal Server Error", "application/json; charset=utf-8", br#"{"error":"outbox_unavailable"}"#),
                None => write_response(&mut stream, "404 Not Found", "application/json; charset=utf-8", br#"{"error":"not_found"}"#),
            }
        }
        #[cfg(feature = "shelf")]
        ("POST", path) if path.starts_with("/api/localsend/prompts/") => {
            handle_prompt_decision(
                &mut stream, runtime, &path[LOCALSEND_PROMPTS.len()..], &body, content_len,
            );
        }
        ("GET", "/api/devices") => {
            if !is_local_origin(origin.as_deref()) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            let resp = build_devices_response(runtime);
            let body = serde_json::to_vec(&resp).unwrap_or_else(|_| b"{}".to_vec());
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &body);
        }
        ("POST", p) if p.starts_with("/api/devices/phones/") && p.ends_with("/rename") => {
            if !is_local_origin(origin.as_deref()) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            let Some(id) = p
                .strip_prefix("/api/devices/phones/")
                .and_then(|s| s.strip_suffix("/rename"))
                .filter(|id| !id.is_empty() && !id.contains('/'))
            else {
                write_response(&mut stream, "404 Not Found", "application/json; charset=utf-8", br#"{"error":"not_found"}"#);
                return;
            };
            let Some(pd) = runtime.paired_devices() else {
                write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", br#"{"error":"pairing_store_unavailable"}"#);
                return;
            };
            let Ok(req) = serde_json::from_slice::<RenamePhoneReq>(&body) else {
                write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", br#"{"error":"invalid_json"}"#);
                return;
            };
            match pd.rename(id, req.label.as_deref()) {
                Ok(Some(_)) => {
                    #[cfg(feature = "shelf")]
                    if let Some(api) = runtime.shelf_api() {
                        api.notify_devices();
                    }
                    let resp = build_devices_response(runtime);
                    let out = serde_json::to_vec(&resp).unwrap_or_else(|_| b"{}".to_vec());
                    write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &out);
                }
                Ok(None) => {
                    write_response(&mut stream, "404 Not Found", "application/json; charset=utf-8", br#"{"error":"device_not_found"}"#);
                }
                Err(e) => {
                    let err = serde_json::json!({ "error": format!("{e:#}") }).to_string();
                    write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", err.as_bytes());
                }
            }
        }
        ("POST", p) if p.starts_with("/api/devices/phones/") && p.ends_with("/unpair") => {
            if !is_local_origin(origin.as_deref()) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            let Some(id) = p
                .strip_prefix("/api/devices/phones/")
                .and_then(|s| s.strip_suffix("/unpair"))
                .filter(|id| !id.is_empty() && !id.contains('/'))
            else {
                write_response(&mut stream, "404 Not Found", "application/json; charset=utf-8", br#"{"error":"not_found"}"#);
                return;
            };
            let Some(pd) = runtime.paired_devices() else {
                write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", br#"{"error":"pairing_store_unavailable"}"#);
                return;
            };
            match pd.revoke(id) {
                Ok(true) => {
                    runtime.record_info("Unpaired a phone and revoked its LAN access".into());
                    #[cfg(feature = "shelf")]
                    {
                        if pd.is_empty() {
                            if let Some(outbox) = runtime.outbox.get() {
                                outbox.clear_phone_seen();
                            }
                        }
                        if let Some(api) = runtime.shelf_api() {
                            api.notify_devices();
                        }
                    }
                    let resp = build_devices_response(runtime);
                    let out = serde_json::to_vec(&resp).unwrap_or_else(|_| b"{}".to_vec());
                    write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &out);
                }
                Ok(false) => {
                    write_response(&mut stream, "404 Not Found", "application/json; charset=utf-8", br#"{"error":"device_not_found"}"#);
                }
                Err(e) => {
                    let err = serde_json::json!({ "error": format!("{e:#}") }).to_string();
                    write_response(&mut stream, "500 Internal Server Error", "application/json; charset=utf-8", err.as_bytes());
                }
            }
        }
        #[cfg(feature = "shelf")]
        ("POST", "/api/devices/scan") => {
            if let Some(api) = runtime.shelf_api() {
                api.scan_now();
            }
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", br#"{"ok":true}"#);
        }
        #[cfg(feature = "shelf")]
        ("POST", "/api/send") => {
            use crate::outbox::{Outgoing, PHONE_ID};
            use cloudwind_shelf_core::{detect_kind, DeviceId, Kind};

            if content_len > MAX_SEND_BODY {
                write_response(&mut stream, "413 Payload Too Large", "application/json; charset=utf-8", br#"{"error":"payload_too_large"}"#);
                return;
            }
            let Ok(req) = serde_json::from_slice::<SendReq>(&body) else {
                write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", br#"{"error":"invalid_json"}"#);
                return;
            };
            let mut outgoing = Vec::new();
            for raw_path in &req.files {
                let path = std::path::PathBuf::from(raw_path.trim());
                if !path.is_file() {
                    let err = serde_json::json!({ "error": "Selected file is not accessible" }).to_string();
                    write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", err.as_bytes());
                    return;
                }
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "file".to_string());
                let mime = guess_mime_for_path(&path).to_string();
                outgoing.push(Outgoing::File { path, name, mime });
            }
            if let Some(text) = req.text {
                if !text.is_empty() {
                    if detect_kind(&text) == Kind::Link {
                        outgoing.push(Outgoing::Link(text.trim().to_string()));
                    } else {
                        outgoing.push(Outgoing::Text(text));
                    }
                }
            }
            if outgoing.is_empty() {
                write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", br#"{"error":"Nothing to send"}"#);
                return;
            }
            let send_result = if let Some(api) = runtime.shelf_api() {
                api.send_items(&DeviceId(req.device_id.clone()), outgoing)
                    .map(|h| h.0)
                    .map_err(|e| e.to_string())
            } else if req.device_id == PHONE_ID {
                match runtime.outbox.get().filter(|o| o.phone_at(crate::outbox::now_secs()).is_some()) {
                    Some(outbox) => outbox
                        .enqueue(outgoing)
                        .map(|id| format!("outbox:{id}"))
                        .map_err(|e| format!("{e:#}")),
                    None => Err("Phone has not checked in yet".into()),
                }
            } else {
                Err("Sending is unavailable".into())
            };
            match send_result {
                Ok(handle) => {
                    let out = serde_json::json!({ "ok": true, "handle": handle }).to_string();
                    write_response(&mut stream, "200 OK", "application/json; charset=utf-8", out.as_bytes());
                }
                Err(msg) => {
                    let out = serde_json::json!({ "error": msg }).to_string();
                    write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", out.as_bytes());
                }
            }
        }
        #[cfg(feature = "shelf")]
        ("GET", "/api/send/transfers") => {
            let list = runtime
                .shelf_api()
                .map(|api| api.send_transfers())
                .unwrap_or_default();
            let out = serde_json::to_vec(&list).unwrap_or_else(|_| b"[]".to_vec());
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &out);
        }
        #[cfg(feature = "shelf")]
        ("POST", "/api/send/cancel") => {
            use cloudwind_shelf_core::{SendHandle, ShelfApi};
            let Ok(req) = serde_json::from_slice::<HandleReq>(&body) else {
                write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", br#"{"error":"invalid_json"}"#);
                return;
            };
            let res = if let Some(api) = runtime.shelf_api() {
                api.cancel_send(&SendHandle(req.handle)).map_err(|e| e.to_string())
            } else {
                Err("Sending is unavailable".into())
            };
            match res {
                Ok(()) => write_response(&mut stream, "200 OK", "application/json; charset=utf-8", br#"{"ok":true}"#),
                Err(msg) => {
                    let out = serde_json::json!({ "error": msg }).to_string();
                    write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", out.as_bytes());
                }
            }
        }
        #[cfg(feature = "shelf")]
        ("POST", "/api/send/pin") => {
            use cloudwind_shelf_core::{SendHandle, ShelfApi};
            let Ok(req) = serde_json::from_slice::<PinReq>(&body) else {
                write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", br#"{"error":"invalid_json"}"#);
                return;
            };
            let res = if let Some(api) = runtime.shelf_api() {
                api.provide_pin(&SendHandle(req.handle), req.pin).map_err(|e| e.to_string())
            } else {
                Err("Sending is unavailable".into())
            };
            match res {
                Ok(()) => write_response(&mut stream, "200 OK", "application/json; charset=utf-8", br#"{"ok":true}"#),
                Err(msg) => {
                    let out = serde_json::json!({ "error": msg }).to_string();
                    write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", out.as_bytes());
                }
            }
        }
        #[cfg(feature = "shelf")]
        ("POST", "/api/send/dismiss") => {
            let Ok(req) = serde_json::from_slice::<HandleReq>(&body) else {
                write_response(&mut stream, "400 Bad Request", "application/json; charset=utf-8", br#"{"error":"invalid_json"}"#);
                return;
            };
            if let Some(api) = runtime.shelf_api() {
                api.dismiss_transfer(&req.handle);
            }
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", br#"{"ok":true}"#);
        }
        ("GET", "/api/pair") => {
            let Some(code) = runtime.generate_pairing_code() else {
                write_response(&mut stream, "404 Not Found", "application/json; charset=utf-8", br#"{"error":"no_pairing_code"}"#);
                return;
            };
            let svg = qrcode::QrCode::new(code.as_bytes())
                .map(|q| {
                    q.render::<qrcode::render::svg::Color>()
                        .min_dimensions(280, 280)
                        .quiet_zone(true)
                        .build()
                })
                .unwrap_or_default();
            let body = serde_json::json!({ "code": code, "svg": svg }).to_string();
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", body.as_bytes());
        }
        ("POST", "/api/sync") => {
            if !is_local_origin(origin.as_deref()) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            runtime.trigger_sync();
            write_response(&mut stream, "202 Accepted", "application/json; charset=utf-8", br#"{"ok":true}"#);
        }
        ("POST", "/api/open-library") => {
            if !is_local_origin(origin.as_deref()) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            open_target(&runtime.library_path().display().to_string());
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", br#"{"ok":true}"#);
        }
        ("POST", "/api/open-files") => {
            if !is_local_origin(origin.as_deref()) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            let dir = runtime.files_dir();
            let _ = std::fs::create_dir_all(&dir);
            open_target(&dir.display().to_string());
            write_response(&mut stream, "200 OK", "application/json; charset=utf-8", br#"{"ok":true}"#);
        }
        ("POST", "/api/install") => {
            if !is_local_origin(origin.as_deref()) {
                write_response(&mut stream, "403 Forbidden", "application/json; charset=utf-8", br#"{"error":"forbidden_origin"}"#);
                return;
            }
            match crate::install::install(false) {
                Ok(()) => {
                    let snap = runtime.settings_snapshot();
                    let out = serde_json::to_vec(&snap).unwrap_or_else(|_| b"{}".to_vec());
                    write_response(&mut stream, "200 OK", "application/json; charset=utf-8", &out);
                }
                Err(e) => {
                    let err = serde_json::json!({ "error": format!("{e:#}") }).to_string();
                    write_response(&mut stream, "500 Internal Server Error", "application/json; charset=utf-8", err.as_bytes());
                }
            }
        }
        _ => {
            write_response(&mut stream, "404 Not Found", "application/json; charset=utf-8", br#"{"error":"not_found"}"#);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "shelf")]
    #[test]
    fn shelf_settings_and_localsend_approvals_are_local_and_persist() {
        use cloudwind_localsend::{Decision, DeviceInfo, IncomingTransfer, OfferedFile, PeerInfo, ReceivePrompt};
        use serde_json::{json, Value};

        let d = tempfile::tempdir().unwrap();
        let config = d.path().join("config.json");
        std::fs::write(&config, json!({
            "key": cloudwind_core::LibraryKey::generate().to_base64(),
            "library": d.path().join("photos"),
        }).to_string()).unwrap();
        let (old_config, _) = crate::load(&config).unwrap();
        assert_eq!(old_config.shelf, cloudwind_shelf_core::ShelfSettings::default());
        let state = Arc::new(State::load(d.path()).unwrap());
        let drops = Arc::new(DropStore::load(d.path()).unwrap());
        let runtime = Arc::new(Runtime::new(
            Some(config.clone()), d.path().join("photos"), d.path().join("files"),
            d.path().join("received"), 86_400, 0, 0, 60, true, String::new(), None, None,
            String::new(),
        ));
        let server = start(0).unwrap();
        let base = format!("http://{}", server.addr());
        let serve_runtime = runtime.clone();
        let serve_server = server.clone();
        let worker = std::thread::spawn(move || serve(serve_runtime, state, drops, serve_server));
        let settings_url = format!("{base}/api/settings");
        let prompts_url = format!("{base}{LOCALSEND_PROMPTS}");
        let get = |url| ureq::get(url).call().unwrap().into_json::<Value>().unwrap();
        let patch = || ureq::post(&settings_url);

        assert_eq!(get(&settings_url)["shelf"]["localsend_enabled"], false);
        assert_eq!(get(&settings_url)["shelf"]["hover_open_enabled"], true);
        assert_eq!(
            get(&settings_url)["shelf"]["hover_open_delay_ms"],
            cloudwind_shelf_core::DEFAULT_HOVER_OPEN_DELAY_MS
        );
        assert_eq!(get(&prompts_url), json!([]));
        let forbidden = ureq::post(&settings_url).set("Origin", "https://remote.example")
            .send_json(json!({"shelf": {"localsend_enabled": true}}));
        assert!(matches!(forbidden, Err(ureq::Error::Status(403, _))));
        let invalid = patch().send_json(json!({"shelf": {"hotkey": "No such key"}}));
        assert!(matches!(invalid, Err(ureq::Error::Status(400, _))));
        let updated = patch().send_json(json!({
            "quick_send_ttl_secs": 3600,
            "shelf": {
                "hotkey": "Alt+Space", "hot_zone_edge": "left", "localsend_enabled": true,
                "hover_open_enabled": false, "hover_open_delay_ms": 50,
                "localsend_pin": "1234", "retention": {"clipboard_max_items": 42},
            }
        })).unwrap().into_json::<Value>().unwrap();
        assert_eq!(updated["shelf"]["hot_zone_edge"], "left");
        assert_eq!(updated["shelf"]["hover_open_enabled"], false);
        assert_eq!(
            updated["shelf"]["hover_open_delay_ms"],
            cloudwind_shelf_core::MIN_HOVER_OPEN_DELAY_MS
        );
        assert_eq!(updated["shelf"]["retention"]["clipboard_max_items"], 42);
        assert_eq!(updated["shelf"]["retention"]["quick_send_ttl_secs"], 3600);
        assert_eq!(updated["shelf"]["retention"]["clipboard_max_age_secs"], 15 * 86_400);
        assert_eq!(updated["shelf"]["localsend_pin"], Value::Null);
        assert_eq!(updated["localsend_pin_set"], true);
        let reloaded = crate::load(&config).unwrap().0.shelf;
        assert_eq!(reloaded.localsend_pin.as_deref(), Some("1234"));
        assert!(!reloaded.hover_open_enabled);
        assert_eq!(
            reloaded.hover_open_delay_ms,
            cloudwind_shelf_core::MIN_HOVER_OPEN_DELAY_MS
        );
        let clamped_high = patch()
            .send_json(json!({"shelf": {"hover_open_enabled": true, "hover_open_delay_ms": 5000}}))
            .unwrap()
            .into_json::<Value>()
            .unwrap();
        assert_eq!(clamped_high["shelf"]["hover_open_enabled"], true);
        assert_eq!(
            clamped_high["shelf"]["hover_open_delay_ms"],
            cloudwind_shelf_core::MAX_HOVER_OPEN_DELAY_MS
        );

        let fingerprint = "A".repeat(64);
        let offer = |verified| {
            let (reply, answer) = std::sync::mpsc::sync_channel(1);
            runtime.localsend_prompts.push(ReceivePrompt {
                transfer: IncomingTransfer {
                    sender: PeerInfo {
                        ip: "127.0.0.1".parse().unwrap(),
                        device: DeviceInfo {
                            alias: "Test phone <sender>".into(), version: "2.2".into(),
                            device_model: None, device_type: None, fingerprint: fingerprint.clone(),
                            download: false, port: None, protocol: None,
                        },
                        authenticated_fingerprint: if verified { Some(fingerprint.clone()) } else { None },
                    },
                    files: vec![OfferedFile {
                        id: "test".into(), file_name: "example.txt".into(), size: 3,
                        mime: "text/plain".into(), sha256: None,
                    }],
                    is_inline_text: false,
                },
                reply,
            }, Duration::from_secs(60));
            let view = get(&prompts_url);
            assert_eq!(view[0]["alias"], "Test phone <sender>");
            assert_eq!(view[0]["files"][0]["name"], "example.txt");
            assert_eq!(view[0]["can_always_trust"], verified);
            (view[0]["id"].as_u64().unwrap(), answer)
        };

        let (id, answer) = offer(false);
        let spoof = ureq::post(&format!("{prompts_url}/{id}/accept"))
            .send_json(json!({"always_trust": true}));
        assert!(matches!(spoof, Err(ureq::Error::Status(400, _))));
        let blocked = ureq::post(&format!("{prompts_url}/{id}/reject"))
            .set("Origin", "https://remote.example").call();
        assert!(matches!(blocked, Err(ureq::Error::Status(403, _))));
        assert!(answer.try_recv().is_err());
        assert_eq!(ureq::post(&format!("{prompts_url}/{id}/reject")).call().unwrap().status(), 200);
        assert!(matches!(answer.recv_timeout(Duration::from_secs(1)), Ok(Decision::Reject)));
        assert!(matches!(
            ureq::post(&format!("{prompts_url}/{id}/accept")).call(),
            Err(ureq::Error::Status(404, _))
        ));
        assert_eq!(get(&prompts_url), json!([]));

        let (id, answer) = offer(true);
        assert_eq!(
            ureq::post(&format!("{prompts_url}/{id}/accept")).send_json(json!({"always_trust": true})).unwrap().status(),
            200
        );
        assert!(matches!(answer.recv_timeout(Duration::from_secs(1)), Ok(Decision::AcceptAll)));
        assert_eq!(get(&settings_url)["shelf"]["trusted_devices"][0]["id"], fingerprint);
        assert_eq!(crate::load(&config).unwrap().0.shelf.trusted_devices[0].id.0, fingerprint);
        patch().send_json(json!({"shelf": {
            "remove_trusted_device": fingerprint.to_ascii_lowercase(), "localsend_pin": ""
        }})).unwrap();
        let (stored, _) = crate::load(&config).unwrap();
        assert!(stored.shelf.trusted_devices.is_empty());
        assert_eq!(stored.shelf.localsend_pin, None);
        assert!(stored.shelf.localsend_enabled);
        assert_eq!(stored.shelf.hotkey, "Alt+Space");
        runtime.request_shutdown();
        server.unblock();
        worker.join().unwrap();
    }

    #[test]
    fn serves_dashboard_status_settings_drops_and_pair_qr() {
        let d = tempfile::tempdir().unwrap();
        let state = Arc::new(State::load(&d.path().join("state")).unwrap());
        let drops = Arc::new(DropStore::load(&d.path().join("state")).unwrap());
        state.claim("a".repeat(64).as_str()).unwrap();
        let recv = d.path().join("Downloads").join("Cloudwind");
        let files_dir = d.path().join("Documents").join("Cloudwind");
        let rt = Arc::new(Runtime::new(
            None,
            d.path().join("photos"),
            files_dir.clone(),
            recv.clone(),
            86_400,
            47615,
            47616,
            60,
            true,
            "deadbeef".repeat(8),
            Some("https://cloudwind.example.workers.dev".into()),
            Some("cloudwind://pair/testpayload".into()),
            "http://127.0.0.1:0".into(),
        ));
        rt.record_direct("IMG_0001.jpg", false);

        // Seed one Quick Send item.
        let tmp = d.path().join("q.tmp");
        std::fs::write(&tmp, b"quick bytes").unwrap();
        let q_item = drops
            .place(&recv, &tmp, "invoice.pdf", crate::drops::DropMode::Quick, "direct", None, "11")
            .unwrap();

        let server = start(0).unwrap();
        let addr = server.addr();
        let rt2 = rt.clone();
        let st2 = state.clone();
        let dr2 = drops.clone();
        let srv2 = server.clone();
        std::thread::spawn(move || serve(rt2, st2, dr2, srv2));

        let base = format!("http://{addr}");
        let html = ureq::get(&format!("{base}/")).call().unwrap().into_string().unwrap();
        assert!(html.contains("Cloudwind"));

        let status: serde_json::Value = ureq::get(&format!("{base}/api/status")).call().unwrap().into_json().unwrap();
        assert_eq!(status["total_stored"], 1);
        assert_eq!(status["quick_send_count"], 1);
        assert_eq!(status["session_direct"], 1);
        assert_eq!(status["recent"][0]["message"], "IMG_0001.jpg");

        // Drops API: list -> save -> moves out of Temp into permanent folder.
        let listed: serde_json::Value = ureq::get(&format!("{base}/api/drops")).call().unwrap().into_json().unwrap();
        assert_eq!(listed["quick"].as_array().unwrap().len(), 1);
        assert_eq!(listed["saved"].as_array().unwrap().len(), 0);

        let after_save: serde_json::Value = ureq::post(&format!("{base}/api/drops/save"))
            .send_json(serde_json::json!({ "id": q_item.id }))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(after_save["quick"].as_array().unwrap().len(), 0);
        assert_eq!(after_save["saved"].as_array().unwrap().len(), 1);
        assert!(recv.join("invoice.pdf").exists());
        assert!(!recv.join("Temp").join("invoice.pdf").exists());

        let settings: serde_json::Value = ureq::get(&format!("{base}/api/settings")).call().unwrap().into_json().unwrap();
        assert_eq!(settings["sync_interval_secs"], 60);
        assert_eq!(settings["quick_send_ttl_secs"], 86_400);

        let updated: serde_json::Value = ureq::post(&format!("{base}/api/settings"))
            .send_json(serde_json::json!({ "sync_interval_secs": 120, "quick_send_ttl_secs": 43_200 }))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(updated["sync_interval_secs"], 120);
        assert_eq!(updated["quick_send_ttl_secs"], 43_200);
        assert_eq!(rt.interval_secs(), 120);
        assert_eq!(rt.quick_send_ttl_secs(), 43_200);

        let pair: serde_json::Value = ureq::get(&format!("{base}/api/pair")).call().unwrap().into_json().unwrap();
        assert_eq!(pair["code"], "cloudwind://pair/testpayload");
        assert!(pair["svg"].as_str().unwrap().contains("<svg"));

        let sync_resp = ureq::post(&format!("{base}/api/sync")).call().unwrap();
        assert_eq!(sync_resp.status(), 202);

        let bad_origin = ureq::post(&format!("{base}/api/sync")).set("Origin", "https://evil.example").call();
        assert!(matches!(bad_origin, Err(ureq::Error::Status(403, _))));

        rt.request_shutdown();
        server.unblock();
    }

    #[test]
    fn status_exposes_backward_compatible_pipeline_left_to_sync_and_throughput() {
        let d = tempfile::tempdir().unwrap();
        let state = Arc::new(State::load(&d.path().join("state")).unwrap());
        let drops = Arc::new(DropStore::load(&d.path().join("state")).unwrap());
        state.claim(&"a".repeat(64)).unwrap();
        state.claim(&"b".repeat(64)).unwrap();
        let recv = d.path().join("Downloads").join("Cloudwind");
        let files_dir = d.path().join("Documents").join("Cloudwind");
        let rt = Arc::new(Runtime::new(
            None,
            d.path().join("photos"),
            files_dir,
            recv.clone(),
            86_400,
            47615,
            47616,
            60,
            true,
            "deadbeef".repeat(8),
            Some("https://cloudwind.example.workers.dev".into()),
            Some("cloudwind://pair/testpayload".into()),
            "http://127.0.0.1:0".into(),
        ));
        rt.record_direct("Camera/IMG_0001.jpg", false);
        rt.record_cloud("Camera/IMG_0002.jpg");
        rt.record_drop("notes.pdf", true, true);
        rt.record_info("Ignored in throughput".into());
        rt.set_health(crate::remote::Health {
            phone_last_seen: Some(1_700_000_000),
            pending_count: 6,
            pending_bytes: 184_549_376,
            inbox_bytes: 210_000_000,
            cap_bytes: 8_589_934_592,
            now: 1_700_000_120,
        });

        let server = start(0).unwrap();
        let addr = server.addr();
        let (rt2, st2, dr2, srv2) = (rt.clone(), state.clone(), drops.clone(), server.clone());
        std::thread::spawn(move || serve(rt2, st2, dr2, srv2));

        let status: serde_json::Value = ureq::get(&format!("http://{addr}/api/status"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();

        // Existing top-level fields remain intact.
        assert_eq!(status["total_stored"], 2);
        assert_eq!(status["session_direct"], 2);
        assert_eq!(status["session_cloud"], 1);
        assert_eq!(status["health"]["pending_count"], 6);

        // New additive fields: left_to_sync, pipeline, throughput.
        assert_eq!(status["left_to_sync"], 6);
        assert_eq!(status["left_to_sync_bytes"], 184_549_376);
        assert_eq!(status["pipeline"]["phone_session_sent"], 3);
        assert_eq!(status["pipeline"]["phone_direct"], 2);
        assert_eq!(status["pipeline"]["phone_cloud"], 1);
        assert_eq!(status["pipeline"]["cloud_in_transit"], 6);
        assert_eq!(status["pipeline"]["cloud_in_transit_bytes"], 184_549_376);
        assert_eq!(status["pipeline"]["pc_stored"], 2);
        assert_eq!(status["pipeline"]["left_to_sync"], 6);

        let tp = &status["throughput"];
        assert_eq!(tp["buckets"].as_array().unwrap().len(), THROUGHPUT_BUCKETS);
        assert_eq!(tp["total_transfers"], 3);
        assert_eq!(tp["direct_transfers"], 1);
        assert_eq!(tp["cloud_transfers"], 1);
        assert_eq!(tp["drop_transfers"], 1);
        assert!(tp["peak_bucket"].as_u64().unwrap() >= 1);

        rt.request_shutdown();
        server.unblock();
    }

    #[test]
    fn throughput_buckets_adapt_window_and_filter_non_transfers() {
        let now = 1_700_100_000u64;

        // Empty activity -> 1h window, 12 empty buckets of 5m.
        let empty = build_throughput(&[], now);
        assert_eq!(empty.window_secs, 3_600);
        assert_eq!(empty.bucket_secs, 300);
        assert_eq!(empty.buckets.len(), 12);
        assert_eq!(empty.total_transfers, 0);
        assert_eq!(empty.peak_bucket, 0);

        // Events spanning ~4 hours -> 6h window (1800s buckets); info/error ignored.
        let recent = vec![
            ActivityEvent { at: now - 60, kind: "direct".into(), message: "a.jpg".into() },
            ActivityEvent { at: now - 120, kind: "direct".into(), message: "b.jpg".into() },
            ActivityEvent { at: now - 3_700, kind: "cloud".into(), message: "c.jpg".into() },
            ActivityEvent { at: now - 14_000, kind: "quick".into(), message: "d.pdf".into() },
            ActivityEvent { at: now - 14_100, kind: "error".into(), message: "boom".into() },
            ActivityEvent { at: now - 14_200, kind: "info".into(), message: "saved".into() },
        ];
        let series = build_throughput(&recent, now);
        assert_eq!(series.window_secs, 6 * 3_600);
        assert_eq!(series.bucket_secs, 1_800);
        assert_eq!(series.total_transfers, 4);
        assert_eq!(series.direct_transfers, 2);
        assert_eq!(series.cloud_transfers, 1);
        assert_eq!(series.drop_transfers, 1);
        assert_eq!(series.peak_bucket, 2);
        assert_eq!(series.buckets.last().unwrap().direct, 2);
        assert_eq!(series.buckets.iter().map(|b| b.total).sum::<u32>(), 4);
    }

    #[test]
    fn devices_endpoint_and_identity_settings_persist() {
        let d = tempfile::tempdir().unwrap();
        let config = d.path().join("config.json");
        std::fs::write(
            &config,
            serde_json::json!({
                "key": cloudwind_core::LibraryKey::generate().to_base64(),
                "library": d.path().join("photos"),
            })
            .to_string(),
        )
        .unwrap();
        let state = Arc::new(State::load(d.path()).unwrap());
        let drops = Arc::new(DropStore::load(d.path()).unwrap());
        let rt = Arc::new(Runtime::new(
            Some(config.clone()),
            d.path().join("photos"),
            d.path().join("files"),
            d.path().join("received"),
            86_400,
            47615,
            47616,
            60,
            true,
            "abcd".repeat(16),
            Some("https://cloudwind.example.workers.dev".into()),
            Some("cloudwind://pair/test".into()),
            "http://127.0.0.1:0".into(),
        ));
        let server = start(0).unwrap();
        let base = format!("http://{}", server.addr());
        let (rt2, st2, dr2, srv2) = (rt.clone(), state.clone(), drops.clone(), server.clone());
        let worker = std::thread::spawn(move || serve(rt2, st2, dr2, srv2));

        // Update device_name and theme via /api/settings
        let updated: serde_json::Value = ureq::post(&format!("{base}/api/settings"))
            .send_json(serde_json::json!({ "device_name": "Studio Workstation", "theme": "dark" }))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(updated["device_name"], "Studio Workstation");
        assert_eq!(updated["theme"], "dark");
        assert_eq!(rt.theme(), "dark");

        // Reject invalid theme and remote origin
        let bad_theme = ureq::post(&format!("{base}/api/settings"))
            .send_json(serde_json::json!({ "theme": "neon" }));
        assert!(matches!(bad_theme, Err(ureq::Error::Status(400, _))));

        let bad_origin = ureq::get(&format!("{base}/api/devices"))
            .set("Origin", "https://evil.example")
            .call();
        assert!(matches!(bad_origin, Err(ureq::Error::Status(403, _))));

        // GET /api/devices reflects custom PC name and paired phone metadata
        let devices: serde_json::Value = ureq::get(&format!("{base}/api/devices"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(devices["this_pc"]["name"], "Studio Workstation");
        assert_eq!(devices["phone"]["id"], "cloudwind-phone");
        assert_eq!(devices["phone"]["name"], "Your phone");
        assert_eq!(devices["phone"]["paired"], true);

        // Reloading config from disk preserves device_name and theme
        let (reloaded, _) = crate::load(&config).unwrap();
        assert_eq!(reloaded.device_name.as_deref(), Some("Studio Workstation"));
        assert_eq!(reloaded.theme.as_deref(), Some("dark"));

        // Attach paired_devices store and test rename + unpair endpoints + origin guards
        let pd = Arc::new(crate::paired_devices::PairedDevices::load(d.path(), None).unwrap());
        let offer = pd.create_offer(crate::paired_devices::now_secs()).unwrap();
        let (dev, tok) = pd.redeem_offer(&offer, Some("Pixel 9"), crate::paired_devices::now_secs()).unwrap().unwrap();
        rt.set_paired_devices(pd.clone());

        let with_phone: serde_json::Value = ureq::get(&format!("{base}/api/devices"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(with_phone["phone"]["unpair_supported"], true);
        assert_eq!(with_phone["paired_phones"].as_array().unwrap().len(), 1);
        assert_eq!(with_phone["paired_phones"][0]["name"], "Pixel 9");

        let bad_rename_origin = ureq::post(&format!("{base}/api/devices/phones/{}/rename", dev.id))
            .set("Origin", "https://evil.example")
            .send_json(serde_json::json!({ "label": "Nope" }));
        assert!(matches!(bad_rename_origin, Err(ureq::Error::Status(403, _))));

        let renamed: serde_json::Value = ureq::post(&format!("{base}/api/devices/phones/{}/rename", dev.id))
            .send_json(serde_json::json!({ "label": "My Pixel" }))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(renamed["paired_phones"][0]["name"], "My Pixel");

        let bad_unpair_origin = ureq::post(&format!("{base}/api/devices/phones/{}/unpair", dev.id))
            .set("Origin", "https://evil.example")
            .call();
        assert!(matches!(bad_unpair_origin, Err(ureq::Error::Status(403, _))));

        let unpaired: serde_json::Value = ureq::post(&format!("{base}/api/devices/phones/{}/unpair", dev.id))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert!(unpaired["paired_phones"].as_array().unwrap().is_empty());
        assert_eq!(
            pd.authenticate(&tok, "legacy", crate::paired_devices::now_secs()),
            crate::paired_devices::AuthOutcome::Revoked
        );

        rt.request_shutdown();
        server.unblock();
        worker.join().unwrap();
    }

    #[cfg(feature = "shelf")]
    #[test]
    fn send_endpoint_enqueues_to_phone_outbox_and_enforces_local_origin() {
        let d = tempfile::tempdir().unwrap();
        let state = Arc::new(State::load(d.path()).unwrap());
        let drops = Arc::new(DropStore::load(d.path()).unwrap());
        let rt = Arc::new(Runtime::new(
            None,
            d.path().join("photos"),
            d.path().join("files"),
            d.path().join("received"),
            86_400,
            47615,
            47616,
            60,
            true,
            "abcd".repeat(16),
            None,
            Some("cloudwind://pair/test".into()),
            "http://127.0.0.1:0".into(),
        ));
        let outbox = Arc::new(crate::outbox::Outbox::open(d.path()).unwrap());
        outbox.record_seen(crate::outbox::now_secs());
        let _ = rt.outbox.set(outbox);

        let server = start(0).unwrap();
        let base = format!("http://{}", server.addr());
        let (rt2, st2, dr2, srv2) = (rt.clone(), state.clone(), drops.clone(), server.clone());
        let worker = std::thread::spawn(move || serve(rt2, st2, dr2, srv2));

        // Remote origin rejected
        let blocked = ureq::post(&format!("{base}/api/send"))
            .set("Origin", "https://remote.example")
            .send_json(serde_json::json!({ "device_id": "cloudwind-phone", "text": "hello" }));
        assert!(matches!(blocked, Err(ureq::Error::Status(403, _))));

        // Empty payload rejected
        let empty = ureq::post(&format!("{base}/api/send"))
            .send_json(serde_json::json!({ "device_id": "cloudwind-phone" }));
        assert!(matches!(empty, Err(ureq::Error::Status(400, _))));

        // Send a file and a URL to paired phone
        let sample = d.path().join("report.pdf");
        std::fs::write(&sample, b"%PDF-1.7 sample").unwrap();
        let sent: serde_json::Value = ureq::post(&format!("{base}/api/send"))
            .send_json(serde_json::json!({
                "device_id": "cloudwind-phone",
                "files": [sample.display().to_string()],
                "text": "https://example.com/docs"
            }))
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(sent["ok"], true);
        assert!(sent["handle"].as_str().unwrap().starts_with("outbox:"));

        // /api/outbox lists both items, and /api/devices marks phone online & sendable
        let devices: serde_json::Value = ureq::get(&format!("{base}/api/devices"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(devices["phone"]["online"], true);
        assert_eq!(devices["phone"]["can_send"], true);

        let queued: serde_json::Value = ureq::get(&format!("{base}/api/outbox"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(queued.as_array().unwrap().len(), 2);

        // Cancel both items via /api/outbox/<id>/cancel
        for entry in queued.as_array().unwrap() {
            let id = entry["id"].as_str().unwrap();
            let resp = ureq::post(&format!("{base}/api/outbox/{id}/cancel")).call().unwrap();
            assert_eq!(resp.status(), 204);
        }
        let after: serde_json::Value = ureq::get(&format!("{base}/api/outbox"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert!(after.as_array().unwrap().is_empty());

        // /api/send/transfers returns an empty array cleanly
        let transfers: serde_json::Value = ureq::get(&format!("{base}/api/send/transfers"))
            .call()
            .unwrap()
            .into_json()
            .unwrap();
        assert_eq!(transfers, serde_json::json!([]));

        rt.request_shutdown();
        server.unblock();
        worker.join().unwrap();
    }
}
