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

fn write_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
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
        }
    }

    let body = if method == "POST" && content_len > 0 && content_len <= MAX_POST_BODY {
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
        ("GET", "/api/pair") => {
            let Some(code) = &runtime.pairing_code else {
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
}
