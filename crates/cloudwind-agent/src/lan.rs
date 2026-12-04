//! Direct (LAN) receiver: phone -> PC over HTTPS with a pinned self-signed certificate.
//!
//! The PC is the arbiter. The phone describes what it has (`plan`); the PC answers which files it
//! already has, which it will pull from the cloud itself, and which it wants sent (with the byte
//! offset to resume from). Files arrive raw over TLS and are verified by SHA-256 before being placed.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use cloudwind_core::{base64, LibraryKey, DELIVERY_FILES};
use serde::{Deserialize, Serialize};

use crate::{
    drops::{DropMode, DropStore},
    paired_devices::{AuthOutcome, PairedDevices},
    runtime::Runtime,
    state::State,
    sync,
};

pub const DEFAULT_PORT: u16 = 47615;
const MAX_JSON_BODY: u64 = 8 << 20;
const MAX_PAIR_BODY: u64 = 4096;
const QUICK_IDEMPOTENCY_TTL_SECS: u64 = 24 * 3600;
const MAX_QUICK_RECEIPTS: usize = 512;
const MAX_CLIENT_ID_LEN: usize = 128;

/// What the receiver needs from the cloud route (so it can be faked in tests).
pub trait CloudLink: Send + Sync {
    /// Object ids waiting in the cloud that the PC has not pulled yet.
    fn pending_ids(&self) -> Result<HashSet<String>>;
    /// Tell the cloud this object is done, so its copy can be evicted.
    fn mark_synced(&self, id: &str) -> Result<()>;
}

// ---- identity (certificate) ------------------------------------------------------------------

pub struct Identity {
    pub cert_pem: String,
    pub key_pem: String,
    /// SHA-256 of the certificate (DER), as lowercase hex for status and raw bytes for pairing.
    pub fingerprint: String,
    pub fingerprint_bytes: [u8; 32],
}

pub(crate) fn pem_to_der(pem: &str) -> Result<Vec<u8>> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    Ok(STANDARD.decode(body.trim())?)
}

/// Load the PC's certificate, creating it on first use. It never changes unless deleted.
pub fn load_or_create_identity(dir: &Path) -> Result<Identity> {
    let (cp, kp) = (dir.join("lan-cert.pem"), dir.join("lan-key.pem"));
    if cp.exists() && kp.exists() {
        let cert_pem = fs::read_to_string(&cp)?;
        let digest = Sha256::digest(pem_to_der(&cert_pem)?);
        return Ok(Identity {
            cert_pem,
            key_pem: fs::read_to_string(&kp)?,
            fingerprint: format!("{digest:x}"),
            fingerprint_bytes: digest.into(),
        });
    }
    fs::create_dir_all(dir)?;
    let ck = rcgen::generate_simple_self_signed(vec!["cloudwind.local".to_string()])?;
    let (cert_pem, key_pem) = (ck.cert.pem(), ck.signing_key.serialize_pem());
    let digest = Sha256::digest(ck.cert.der().as_ref());
    fs::write(&cp, &cert_pem)?;
    write_private(&kp, key_pem.as_bytes())?;
    Ok(Identity {
        cert_pem,
        key_pem,
        fingerprint: format!("{digest:x}"),
        fingerprint_bytes: digest.into(),
    })
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
        f.write_all(data)?;
    }
    #[cfg(not(unix))]
    fs::write(path, data)?;
    Ok(())
}

// ---- protocol types --------------------------------------------------------------------------

#[derive(Deserialize, Debug)]
pub struct PlanItem {
    pub id: String,
    pub sha256: String,
    pub size: u64,
    /// The cloud object this file was already uploaded as, if any.
    #[serde(default)]
    pub object_id: Option<String>,
    /// Optional delivery mode (`"files"` for non-media Files Backup, `"quick"` / `"save"` for Send to PC).
    #[serde(default)]
    pub delivery: Option<String>,
    /// Optional client-generated idempotency ID for Quick Send / Save to PC retries (24 h window per device).
    #[serde(default)]
    pub client_id: Option<String>,
}

#[derive(Deserialize)]
struct PlanRequest {
    items: Vec<PlanItem>,
}

#[derive(Serialize, Debug, PartialEq, Eq, Default)]
pub struct Want {
    pub id: String,
    pub offset: u64,
}

#[derive(Serialize, Debug, PartialEq, Eq, Default)]
pub struct PlanReply {
    /// The PC already has these bytes: the phone can mark them safe to delete.
    pub have: Vec<String>,
    /// Already in the cloud; the PC will pull them itself, the phone sends nothing.
    pub cloud: Vec<String>,
    /// Send these, starting at `offset`.
    pub want: Vec<Want>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Received {
    /// Stored so far, waiting for more bytes.
    Progress { have: u64 },
    /// Complete and verified. `path` is None when the PC already had these bytes.
    Stored { path: Option<PathBuf> },
    /// Complete and verified Send-to-PC drop with `client_id` idempotency tracking.
    DropStored {
        path: Option<PathBuf>,
        drop_id: String,
        duplicate: bool,
    },
    /// The offset didn't match what the PC holds; resume from `have`.
    Conflict { have: u64 },
    /// Hash mismatch: the partial file was discarded, start again from 0.
    BadHash,
    /// Another transfer of the same file is running.
    Busy,
    /// The paired device was revoked mid-transfer.
    Revoked,
}

fn valid_sha(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_client_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_CLIENT_ID_LEN
        && s.bytes().all(|b| b.is_ascii_graphic())
}

fn drop_transfer_key(device_id: &str, client_id: Option<&str>, sha256: &str) -> String {
    let mut key = Sha256::new();
    key.update(device_id.as_bytes());
    key.update([0]);
    key.update(client_id.unwrap_or_default().as_bytes());
    key.update([0]);
    key.update(sha256.as_bytes());
    hex_lower(&key.finalize())
}

#[derive(Clone, Serialize, Deserialize)]
struct QuickSendReceipt {
    device_id: String,
    client_id: String,
    drop_id: String,
    recorded_at: u64,
}

struct QuickReceiptStore {
    path: PathBuf,
    entries: Mutex<Vec<QuickSendReceipt>>,
}

impl QuickReceiptStore {
    fn load(path: PathBuf) -> Self {
        let now = crate::paired_devices::now_secs();
        let mut entries: Vec<QuickSendReceipt> = File::open(&path)
            .ok()
            .and_then(|file| serde_json::from_reader(file.take(512 * 1024)).ok())
            .unwrap_or_default();
        entries.retain(|r| now < r.recorded_at.saturating_add(QUICK_IDEMPOTENCY_TTL_SECS));
        entries.drain(..entries.len().saturating_sub(MAX_QUICK_RECEIPTS));
        entries.shrink_to_fit();
        Self {
            path,
            entries: Mutex::new(entries),
        }
    }

    fn lookup(&self, device_id: &str, client_id: &str, now: u64) -> Option<QuickSendReceipt> {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|r| now < r.recorded_at.saturating_add(QUICK_IDEMPOTENCY_TTL_SECS));
        g.iter()
            .find(|r| r.device_id == device_id && r.client_id == client_id)
            .cloned()
    }

    fn record(&self, device_id: &str, client_id: &str, drop_id: &str, now: u64) {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|r| now < r.recorded_at.saturating_add(QUICK_IDEMPOTENCY_TTL_SECS));
        g.retain(|r| !(r.device_id == device_id && r.client_id == client_id));
        g.push(QuickSendReceipt {
            device_id: device_id.to_owned(),
            client_id: client_id.to_owned(),
            drop_id: drop_id.to_owned(),
            recorded_at: now,
        });
        if g.len() > MAX_QUICK_RECEIPTS {
            let excess = g.len() - MAX_QUICK_RECEIPTS;
            g.drain(0..excess);
        }
        if let Ok(data) = serde_json::to_vec(&*g) {
            let tmp = self.path.with_extension("json.tmp");
            if fs::write(&tmp, &data).and_then(|()| fs::rename(&tmp, &self.path)).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        }
    }
}

// ---- the receiver ----------------------------------------------------------------------------

/// Who currently owns the partial file for a hash, and when it last made progress.
struct Slot {
    gen: u64,
    last: Instant,
}

pub struct Lan {
    library: PathBuf,
    state: Arc<State>,
    token: String,
    link: Option<Arc<dyn CloudLink>>,
    flights: Mutex<HashMap<String, Slot>>,
    next_gen: AtomicU64,
    /// A transfer with no progress for this long can be taken over by a retry. If the phone vanished
    /// mid-send (Wi-Fi gone, no clean close), its receiving thread may wait forever; without takeover
    /// that file would answer "busy" to every retry.
    stale_after: Duration,
    cloud_cache: Mutex<Option<(Instant, HashSet<String>)>>,
    runtime: Option<Arc<Runtime>>,
    paired_devices: Option<Arc<PairedDevices>>,
    drops: Option<Arc<DropStore>>,
    quick_receipts: QuickReceiptStore,
    receive_dir: Option<PathBuf>,
    files_dir: Option<PathBuf>,
    #[cfg(feature = "shelf")]
    outbox: Option<Arc<crate::outbox::Outbox>>,
    #[cfg(feature = "shelf")]
    shelf_sync: Option<Arc<crate::shelf_sync::ShelfSync>>,
}

/// Releases ownership when a transfer ends, but only if it still owns the slot.
struct Flight<'a> {
    lan: &'a Lan,
    sha: String,
    gen: u64,
}
impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut f = self.lan.flights.lock().unwrap_or_else(|e| e.into_inner());
        if f.get(&self.sha).is_some_and(|s| s.gen == self.gen) {
            f.remove(&self.sha);
        }
    }
}

impl Lan {
    pub fn new(library: PathBuf, state: Arc<State>, key: &LibraryKey, link: Option<Arc<dyn CloudLink>>) -> Self {
        let receipts_path = state
            .lan_part_path("receipts")
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("quick_ids.json");
        let quick_receipts = QuickReceiptStore::load(receipts_path);
        Self {
            library,
            state,
            token: key.lan_auth_token(),
            link,
            flights: Mutex::new(HashMap::new()),
            next_gen: AtomicU64::new(1),
            stale_after: Duration::from_secs(15),
            cloud_cache: Mutex::new(None),
            runtime: None,
            paired_devices: None,
            drops: None,
            quick_receipts,
            receive_dir: None,
            files_dir: None,
            #[cfg(feature = "shelf")]
            outbox: None,
            #[cfg(feature = "shelf")]
            shelf_sync: None,
        }
    }

    #[cfg(feature = "shelf")]
    pub(crate) fn with_outbox(mut self, outbox: Option<Arc<crate::outbox::Outbox>>) -> Self {
        if let (Some(pd), Some(ob)) = (&self.paired_devices, &outbox) {
            let weak = Arc::downgrade(ob);
            pd.on_revoke(move |dev_id| {
                if let Some(ob) = weak.upgrade() {
                    let _ = ob.purge_device(dev_id);
                }
            });
        }
        if let (Some(sync), Some(ob)) = (&self.shelf_sync, &outbox) {
            ob.set_shelf_cursor(sync.current_cursor());
            let weak = Arc::downgrade(ob);
            sync.on_shared_change(move |cursor| {
                if let Some(ob) = weak.upgrade() {
                    ob.notify_shelf_changed(cursor);
                }
            });
        }
        self.outbox = outbox;
        self
    }

    /// Shared-category sync (`/lan/v1/shelf/*`, docs/SHELF_SYNC.md).
    #[cfg(feature = "shelf")]
    pub(crate) fn with_shelf_sync(mut self, sync: Option<Arc<crate::shelf_sync::ShelfSync>>) -> Self {
        if let (Some(pd), Some(s)) = (&self.paired_devices, &sync) {
            let weak = Arc::downgrade(s);
            pd.on_revoke(move |_dev_id| {
                if let Some(s) = weak.upgrade() {
                    s.wake_all();
                }
            });
        }
        if let (Some(s), Some(ob)) = (&sync, &self.outbox) {
            ob.set_shelf_cursor(s.current_cursor());
            let weak = Arc::downgrade(ob);
            s.on_shared_change(move |cursor| {
                if let Some(ob) = weak.upgrade() {
                    ob.notify_shelf_changed(cursor);
                }
            });
        }
        self.shelf_sync = sync;
        self
    }

    pub fn with_runtime(mut self, runtime: Arc<Runtime>) -> Self {
        self.runtime = Some(runtime);
        self
    }

    pub fn with_paired_devices(mut self, paired_devices: Arc<PairedDevices>) -> Self {
        #[cfg(feature = "shelf")]
        {
            if let Some(ob) = &self.outbox {
                let weak = Arc::downgrade(ob);
                paired_devices.on_revoke(move |dev_id| {
                    if let Some(ob) = weak.upgrade() {
                        let _ = ob.purge_device(dev_id);
                    }
                });
            }
            if let Some(s) = &self.shelf_sync {
                let weak = Arc::downgrade(s);
                paired_devices.on_revoke(move |_dev_id| {
                    if let Some(s) = weak.upgrade() {
                        s.wake_all();
                    }
                });
            }
        }
        self.paired_devices = Some(paired_devices);
        self
    }

    fn is_device_active(&self, device_id: &str) -> bool {
        self.paired_devices
            .as_ref()
            .is_none_or(|pd| pd.is_device_active(device_id))
    }

    pub fn with_drops(mut self, drops: Arc<DropStore>, receive_dir: PathBuf) -> Self {
        self.drops = Some(drops);
        self.receive_dir = Some(receive_dir);
        self
    }

    pub fn with_files_dir(mut self, files_dir: PathBuf) -> Self {
        self.files_dir = Some(files_dir);
        self
    }

    /// Take ownership of a hash's partial file, or None if a live transfer holds it.
    fn acquire(&self, sha: &str) -> Option<u64> {
        let mut f = self.flights.lock().unwrap_or_else(|e| e.into_inner());
        if f.get(sha).is_some_and(|s| s.last.elapsed() < self.stale_after) {
            return None;
        }
        let gen = self.next_gen.fetch_add(1, Ordering::Relaxed);
        f.insert(sha.to_string(), Slot { gen, last: Instant::now() });
        Some(gen)
    }

    /// Append a chunk only while we still own the slot. A taken-over (stale) transfer writes nothing.
    fn write_owned(&self, sha: &str, gen: u64, out: &mut File, chunk: &[u8]) -> Result<bool> {
        let mut f = self.flights.lock().unwrap_or_else(|e| e.into_inner());
        match f.get_mut(sha) {
            Some(s) if s.gen == gen => {
                s.last = Instant::now();
                out.write_all(chunk)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Object ids waiting in the cloud. Cached briefly: the phone plans in batches.
    fn cloud_pending(&self) -> HashSet<String> {
        let Some(link) = &self.link else { return HashSet::new() };
        let mut c = self.cloud_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, ids)) = c.as_ref() {
            if at.elapsed() < Duration::from_secs(20) {
                return ids.clone();
            }
        }
        let ids = link.pending_ids().unwrap_or_default();
        *c = Some((Instant::now(), ids.clone()));
        ids
    }

    #[cfg(test)]
    fn part_len(&self, sha: &str) -> u64 {
        fs::metadata(self.state.lan_part_path(sha)).map(|m| m.len()).unwrap_or(0)
    }

    fn cloud_done(&self, object: Option<&str>) {
        if let (Some(link), Some(id)) = (&self.link, object) {
            let _ = link.mark_synced(id); // best effort: the daily cleanup still removes it
        }
    }

    #[allow(dead_code)]
    pub fn plan(&self, items: &[PlanItem]) -> PlanReply {
        self.plan_for_device(crate::paired_devices::LEGACY_DEVICE_ID, items)
    }

    pub fn plan_for_device(&self, device_id: &str, items: &[PlanItem]) -> PlanReply {
        let mut in_cloud = None;
        let mut r = PlanReply::default();
        let now = crate::paired_devices::now_secs();
        for it in items {
            if !valid_sha(&it.sha256) {
                continue;
            }
            if DropMode::parse(it.delivery.as_deref()).is_some() {
                let client_id = it.client_id.as_deref().map(str::trim).filter(|s| valid_client_id(s));
                if let Some(cid) = client_id {
                    if self.quick_receipts.lookup(device_id, cid, now).is_some() {
                        r.have.push(it.id.clone());
                        continue;
                    }
                }
                // Send-to-PC transfers never skip via photo dedup, but report their partial offset for LAN resume.
                let key = drop_transfer_key(device_id, client_id, &it.sha256);
                let part = self.state.lan_drop_part_path(&key);
                let offset = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
                r.want.push(Want { id: it.id.clone(), offset: if offset <= it.size { offset } else { 0 } });
                continue;
            }
            let is_files = it.delivery.as_deref() == Some(DELIVERY_FILES);
            let seen = if is_files {
                self.state.has_seen_file(&it.sha256)
            } else {
                self.state.has_seen(&it.sha256)
            };
            if seen {
                self.cloud_done(it.object_id.as_deref());
                r.have.push(it.id.clone());
            } else if it.object_id.as_ref().is_some_and(|o| in_cloud.get_or_insert_with(|| self.cloud_pending()).contains(o)) {
                r.cloud.push(it.id.clone());
            } else {
                let part = if is_files {
                    self.state.lan_file_part_path(&it.sha256)
                } else {
                    self.state.lan_part_path(&it.sha256)
                };
                let offset = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
                r.want.push(Want { id: it.id.clone(), offset: if offset <= it.size { offset } else { 0 } });
            }
        }
        r
    }

    /// Append `body` to the partial file for `sha256` at `offset`; when complete, verify and place it.
    #[allow(dead_code)]
    pub fn receive(
        &self,
        sha256: &str,
        size: u64,
        offset: u64,
        name: &str,
        folder: Option<&str>,
        modified: Option<u64>,
        object: Option<&str>,
        body: &mut dyn Read,
    ) -> Result<Received> {
        self.receive_with_delivery(sha256, size, offset, name, folder, None, modified, object, body)
    }

    /// Like [`receive`], also supporting Send-to-PC delivery modes (`"save"` | `"quick"`).
    #[allow(clippy::too_many_arguments)]
    pub fn receive_with_delivery(
        &self,
        sha256: &str,
        size: u64,
        offset: u64,
        name: &str,
        folder: Option<&str>,
        delivery: Option<&str>,
        modified: Option<u64>,
        object: Option<&str>,
        body: &mut dyn Read,
    ) -> Result<Received> {
        self.receive_for_device(
            crate::paired_devices::LEGACY_DEVICE_ID,
            sha256,
            size,
            offset,
            name,
            folder,
            delivery,
            None,
            modified,
            object,
            crate::paired_devices::now_secs(),
            body,
        )
    }

    /// Per-device receive with optional `client_id` idempotency for Quick Send / Save to PC drops.
    #[allow(clippy::too_many_arguments)]
    pub fn receive_for_device(
        &self,
        device_id: &str,
        sha256: &str,
        size: u64,
        offset: u64,
        name: &str,
        folder: Option<&str>,
        delivery: Option<&str>,
        client_id: Option<&str>,
        modified: Option<u64>,
        object: Option<&str>,
        now: u64,
        body: &mut dyn Read,
    ) -> Result<Received> {
        if !valid_sha(sha256) {
            bail!("bad hash");
        }
        let drop_mode = DropMode::parse(delivery);
        let is_files = delivery == Some(DELIVERY_FILES);
        let clean_client_id = client_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(cid) = clean_client_id {
            if !valid_client_id(cid) {
                bail!("bad client_id");
            }
            if drop_mode.is_some() {
                if let Some(existing) = self.quick_receipts.lookup(device_id, cid, now) {
                    return Ok(Received::DropStored {
                        path: None,
                        drop_id: existing.drop_id,
                        duplicate: true,
                    });
                }
            }
        }
        if drop_mode.is_none() {
            let already = if is_files {
                self.state.has_seen_file(sha256)
            } else {
                self.state.has_seen(sha256)
            };
            if already {
                self.cloud_done(object);
                return Ok(Received::Stored { path: None });
            }
        }
        let drop_key = drop_mode.map(|_| drop_transfer_key(device_id, clean_client_id, sha256));
        let flight_key = if let Some(key) = &drop_key {
            if let Some(cid) = clean_client_id {
                format!("drop:{device_id}:{cid}")
            } else {
                format!("drop:{key}")
            }
        } else if is_files {
            format!("file:{sha256}")
        } else {
            sha256.to_string()
        };
        let Some(gen) = self.acquire(&flight_key) else { return Ok(Received::Busy) };
        let _flight = Flight { lan: self, sha: flight_key.clone(), gen };
        if drop_mode.is_some() {
            if let Some(cid) = clean_client_id {
                if let Some(existing) = self.quick_receipts.lookup(device_id, cid, now) {
                    return Ok(Received::DropStored {
                        path: None,
                        drop_id: existing.drop_id,
                        duplicate: true,
                    });
                }
            }
        }

        let part = if let Some(key) = &drop_key {
            self.state.lan_drop_part_path(key)
        } else if is_files {
            self.state.lan_file_part_path(sha256)
        } else {
            self.state.lan_part_path(sha256)
        };
        let have = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if offset != 0 && (offset != have || offset > size) {
            return Ok(Received::Conflict { have: if have <= size { have } else { 0 } });
        }

        // Hash while receiving, so a finished file is verified without reading it back. A resumed
        // transfer first hashes the prefix the PC already holds (the only re-read left).
        let mut hasher = Sha256::new();
        let mut out = if offset == 0 {
            File::create(&part)? // start (or restart) from the beginning
        } else {
            let mut f = OpenOptions::new().read(true).append(true).open(&part)?;
            io::copy(&mut (&mut f).take(offset), &mut hasher)?;
            f
        };
        let mut limited = body.take(size.saturating_sub(offset));
        let mut buf = vec![0u8; crate::lan_http::BUF];
        let mut len = offset;
        loop {
            if !self.is_device_active(device_id) {
                drop(out);
                let _ = fs::remove_file(&part);
                return Ok(Received::Revoked);
            }
            let (n, ended) = read_full(&mut limited, &mut buf);
            if n > 0 {
                if !self.is_device_active(device_id) {
                    drop(out);
                    let _ = fs::remove_file(&part);
                    return Ok(Received::Revoked);
                }
                if !self.write_owned(&flight_key, gen, &mut out, &buf[..n])? {
                    return Ok(Received::Busy); // a retry took over while we were stalled
                }
                hasher.update(&buf[..n]);
                len += n as u64;
            }
            if ended {
                break; // done, or the phone dropped: keep what arrived, it can resume
            }
        }
        out.flush()?;
        drop(out);
        if !self.is_device_active(device_id) {
            let _ = fs::remove_file(&part);
            return Ok(Received::Revoked);
        }

        if len < size {
            return Ok(Received::Progress { have: len });
        }
        let got = hex_lower(&hasher.finalize());
        if got != sha256 {
            let _ = fs::remove_file(&part);
            return Ok(Received::BadHash);
        }

        if let Some(mode) = drop_mode {
            let drops = self.drops.as_ref().context("Send to PC drop store not configured")?;
            let recv_dir = self
                .runtime
                .as_ref()
                .map(|r| r.receive_dir())
                .or_else(|| self.receive_dir.clone())
                .unwrap_or_else(crate::drops::default_receive_dir);
            let entry = drops.place(&recv_dir, &part, name, mode, "direct", modified, sha256)?;
            println!("received {} (direct, {})", entry.path.display(), mode.as_str());
            if let Some(rt) = &self.runtime {
                rt.record_drop(&entry.name, mode == DropMode::Quick, true);
            }
            if let Some(cid) = clean_client_id {
                self.quick_receipts.record(device_id, cid, &entry.id, now);
                crate::runtime::trim_memory_when_idle();
                return Ok(Received::DropStored {
                    path: Some(entry.path),
                    drop_id: entry.id,
                    duplicate: false,
                });
            }
            crate::runtime::trim_memory_when_idle();
            return Ok(Received::Stored { path: Some(entry.path) });
        }

        if is_files {
            let files_root = self
                .runtime
                .as_ref()
                .map(|r| r.files_dir())
                .or_else(|| self.files_dir.clone())
                .unwrap_or_else(sync::default_files_dir);
            let organize = self.runtime.as_ref().map(|r| r.organize_by_folder()).unwrap_or(true);
            let stored = sync::place_file(&files_root, &self.state, &part, name, folder, organize, modified, sha256)?;
            match &stored {
                Some(p) => {
                    println!("received {} (direct, files)", p.display());
                    if let Some(rt) = &self.runtime {
                        let label = p
                            .strip_prefix(&files_root)
                            .ok()
                            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                            .unwrap_or_else(|| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| name.to_string()));
                        rt.record_direct(&label, false);
                    }
                }
                None => {
                    println!("received {name} (direct, files, already had it)");
                    if let Some(rt) = &self.runtime {
                        rt.record_direct(name, true);
                    }
                }
            }
            self.cloud_done(object);
            crate::runtime::trim_memory_when_idle();
            return Ok(Received::Stored { path: stored });
        }

        let lib = self.runtime.as_ref().map(|r| r.library_path()).unwrap_or_else(|| self.library.clone());
        let organize = self.runtime.as_ref().map(|r| r.organize_by_folder()).unwrap_or(true);
        let stored = sync::place(&lib, &self.state, &part, name, folder, organize, modified, sha256)?;
        match &stored {
            Some(p) => {
                println!("received {} (direct)", p.display());
                if let Some(rt) = &self.runtime {
                    let label = p
                        .strip_prefix(&lib)
                        .ok()
                        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_else(|| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| name.to_string()));
                    rt.record_direct(&label, false);
                }
            }
            None => {
                println!("received {name} (direct, already had it)");
                if let Some(rt) = &self.runtime {
                    rt.record_direct(name, true);
                }
            }
        }
        self.cloud_done(object);
        crate::runtime::trim_memory_when_idle();
        Ok(Received::Stored { path: stored })
    }

    // ---- HTTP -----------------------------------------------------------------------------

    fn authenticate(&self, req: &crate::lan_http::Request<'_>) -> AuthOutcome {
        let Some(auth) = req.header("Authorization") else {
            return AuthOutcome::Unauthorized;
        };
        let Some(bearer) = auth.strip_prefix("Bearer ") else {
            return AuthOutcome::Unauthorized;
        };
        if let Some(pd) = &self.paired_devices {
            pd.authenticate(bearer, &self.token, crate::paired_devices::now_secs())
        } else if constant_time_eq(bearer.as_bytes(), self.token.as_bytes()) {
            AuthOutcome::Authorized {
                device_id: crate::paired_devices::LEGACY_DEVICE_ID.to_string(),
                display_name: String::new(),
                legacy: true,
            }
        } else {
            AuthOutcome::Unauthorized
        }
    }

    fn pc_name(&self) -> String {
        self.runtime
            .as_ref()
            .map(|rt| rt.device_name())
            .unwrap_or_else(crate::runtime::default_device_name)
    }

    fn handle_pair(&self, req: &mut crate::lan_http::Request<'_>) {
        #[derive(Deserialize)]
        struct PairReq {
            pair_token: String,
            #[serde(default)]
            device_name: Option<String>,
        }
        let Some(pd) = &self.paired_devices else {
            req.close_after();
            req.respond_json(404, r#"{"error":"not_found"}"#);
            return;
        };
        let mut buf = String::new();
        let Ok(parsed) = req
            .take(MAX_PAIR_BODY)
            .read_to_string(&mut buf)
            .ok()
            .and_then(|_| serde_json::from_str::<PairReq>(&buf).ok())
            .ok_or(())
        else {
            req.close_after();
            req.respond_json(400, r#"{"error":"bad_request"}"#);
            return;
        };
        let header_name = req.header("X-Cloudwind-Device-Name").map(percent_decode);
        let reported_name = parsed
            .device_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(header_name.as_deref());
        let now = crate::paired_devices::now_secs();
        match pd.redeem_offer(&parsed.pair_token, reported_name, now) {
            Ok(Some((dev, lan_token))) => {
                let pc_name = self.pc_name();
                req.set_response_header("X-Cloudwind-Pc-Name", percent_encode_header(&pc_name));
                #[cfg(feature = "shelf")]
                {
                    if let Some(outbox) = &self.outbox {
                        outbox.record_seen(now);
                    }
                    if let Some(sync) = &self.shelf_sync {
                        if let Some(n) = dev.reported_name.as_deref() {
                            sync.record_device_name(&percent_encode_header(n));
                        }
                    }
                    if let Some(api) = self.runtime.as_ref().and_then(|rt| rt.shelf_api()) {
                        api.notify_devices();
                    }
                }
                let reply = serde_json::json!({
                    "v": 1,
                    "device_id": dev.id,
                    "lan_token": lan_token,
                    "pc_name": pc_name,
                    "addrs": crate::local_addrs(),
                })
                .to_string();
                req.respond_json(200, &reply);
            }
            Ok(None) => {
                req.close_after();
                req.respond_json(401, r#"{"error":"invalid_pair_token"}"#);
            }
            Err(_) => {
                req.close_after();
                req.respond_json(500, r#"{"error":"internal"}"#);
            }
        }
    }

    pub fn handle(&self, req: &mut crate::lan_http::Request<'_>) {
        let (path, query) = (req.path.clone(), req.query.clone());
        if req.method == "POST" && path == "/lan/v1/pair" {
            self.handle_pair(req);
            return;
        }
        let device_id = match self.authenticate(req) {
            AuthOutcome::Authorized { device_id, .. } => device_id,
            AuthOutcome::Revoked => {
                req.close_after();
                req.respond_json(401, r#"{"error":"device_revoked"}"#);
                return;
            }
            AuthOutcome::Unauthorized => {
                req.close_after();
                req.respond_json(401, r#"{"error":"unauthorized"}"#);
                return;
            }
        };
        if let Some(rt) = &self.runtime {
            req.set_response_header("X-Cloudwind-Pc-Name", percent_encode_header(&rt.device_name()));
        }
        let raw_header_name = req.header("X-Cloudwind-Device-Name").map(str::to_owned);
        let mut name_changed = false;
        if let (Some(pd), Some(raw)) = (&self.paired_devices, raw_header_name.as_deref()) {
            let decoded = percent_decode(raw);
            name_changed = pd.record_reported_name(&device_id, &decoded);
        }
        // Only pass a per-request device display name if the device has an explicit label or reported name.
        let explicit_device_name = self.paired_devices.as_ref().and_then(|pd| {
            pd.list()
                .into_iter()
                .find(|d| d.id == device_id)
                .and_then(|d| {
                    d.label
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| d.reported_name.filter(|s| !s.trim().is_empty()))
                })
        });
        #[cfg(feature = "shelf")]
        {
            if let Some(outbox) = &self.outbox {
                outbox.record_seen(crate::outbox::now_secs());
            }
            if name_changed {
                if let Some(api) = self.runtime.as_ref().and_then(|rt| rt.shelf_api()) {
                    api.notify_devices();
                }
            }
            if let Some(sync) = &self.shelf_sync {
                if let Some(name) = raw_header_name.as_deref() {
                    sync.record_device_name(name);
                }
                if let Some(suffix) = path.strip_prefix("/lan/v1/shelf/") {
                    let is_active = || self.is_device_active(&device_id);
                    crate::shelf_sync::serve_lan(
                        sync,
                        req,
                        &format!("/{suffix}"),
                        explicit_device_name.as_deref(),
                        &is_active,
                    );
                    return;
                }
            }
            if req.method == "GET" && (path == "/lan/v1/outbox/events" || path == "/lan/v1/events") {
                if req.has_body() {
                    req.close_after();
                    req.respond_json(400, r#"{"error":"unexpected_body"}"#);
                    return;
                }
                let q = parse_query(&query);
                let after = q
                    .iter()
                    .find(|(k, _)| k == "after")
                    .and_then(|(_, value)| value.parse::<u64>().ok());
                let after_outbox = q
                    .iter()
                    .find(|(k, _)| k == "after_outbox")
                    .and_then(|(_, value)| value.parse::<u64>().ok());
                let since_shelf = q
                    .iter()
                    .find(|(k, _)| k == "since_shelf")
                    .map(|(_, value)| value.as_str())
                    .filter(|s| !s.is_empty());
                match self.outbox.as_ref().map(|outbox| {
                    outbox.event(&device_id, after, after_outbox, since_shelf, event_wait(&query), || {
                        self.is_device_active(&device_id)
                    })
                }) {
                    Some(Some(reply)) => match self.authenticate(req) {
                        AuthOutcome::Authorized { .. } => {
                            let body = serde_json::to_string(&reply).unwrap_or_else(|_| "{}".into());
                            req.respond_json(200, &body);
                        }
                        _ => {
                            req.close_after();
                            req.respond_json(401, r#"{"error":"device_revoked"}"#);
                        }
                    },
                    Some(None) => {
                        req.close_after();
                        req.respond_json(409, r#"{"error":"event_listener_busy"}"#);
                    }
                    None => req.respond_json(404, r#"{"error":"outbox_unavailable"}"#),
                }
                return;
            }
            if let Some(suffix) = path
                .strip_prefix("/lan/v1/outbox")
                .filter(|s| s.is_empty() || s.starts_with('/'))
            {
                if let Some(outbox) = &self.outbox {
                    self.handle_outbox(outbox, &device_id, req, suffix, &query);
                } else {
                    req.respond_json(500, r#"{"error":"outbox_unavailable"}"#);
                }
                return;
            }
        }
        #[cfg(not(feature = "shelf"))]
        let _ = (name_changed, explicit_device_name);

        let (status, body) = match (req.method.as_str(), path.as_str()) {
            ("GET", "/lan/v1/hello") => {
                let mut obj = serde_json::json!({
                    "v": 2,
                    "service": "cloudwind",
                    "keepalive": true,
                    "pc_name": self.pc_name(),
                    "addrs": crate::local_addrs(),
                });
                if self.paired_devices.is_some() {
                    obj["device_id"] = serde_json::Value::String(device_id);
                }
                (200, obj.to_string())
            }
            ("POST", "/lan/v1/plan") => {
                let mut buf = String::new();
                match req.take(MAX_JSON_BODY).read_to_string(&mut buf).ok().and_then(|_| serde_json::from_str::<PlanRequest>(&buf).ok()) {
                    Some(p) => (200, serde_json::to_string(&self.plan_for_device(&device_id, &p.items)).unwrap()),
                    None => (400, r#"{"error":"bad_request"}"#.to_string()),
                }
            }
            ("PUT", p) if p.starts_with("/lan/v1/file/") => {
                let sha = p.trim_start_matches("/lan/v1/file/").to_string();
                self.handle_put(&device_id, req, &sha, &query)
            }
            _ => (404, r#"{"error":"not_found"}"#.to_string()),
        };
        req.respond_json(status, &body);
    }

    fn handle_put(
        &self,
        device_id: &str,
        req: &mut crate::lan_http::Request<'_>,
        sha: &str,
        query: &str,
    ) -> (u16, String) {
        let q = parse_query(query);
        let get = |k: &str| q.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        let (Some(size), Some(offset)) = (get("size").and_then(|v| v.parse().ok()), get("offset").and_then(|v| v.parse().ok())) else {
            return (400, r#"{"error":"size_and_offset_required"}"#.into());
        };
        let client_id = get("client_id").map(str::trim).filter(|s| !s.is_empty());
        if let Some(cid) = client_id {
            if !valid_client_id(cid) {
                return (400, r#"{"error":"bad_client_id"}"#.into());
            }
        }
        let name = get("name").unwrap_or("file");
        let folder = get("folder");
        let delivery = get("delivery");
        let modified = get("modified").and_then(|v| v.parse().ok());
        match self.receive_for_device(
            device_id,
            sha,
            size,
            offset,
            name,
            folder,
            delivery,
            client_id,
            modified,
            get("object"),
            crate::paired_devices::now_secs(),
            req,
        ) {
            Ok(Received::Progress { have }) => (202, format!(r#"{{"have":{have}}}"#)),
            Ok(Received::Stored { path }) => (200, format!(r#"{{"stored":{}}}"#, path.is_some())),
            Ok(Received::DropStored { drop_id, duplicate, .. }) => {
                if duplicate {
                    (
                        200,
                        serde_json::json!({
                            "stored": true,
                            "duplicate": true,
                            "drop_id": drop_id,
                        })
                        .to_string(),
                    )
                } else {
                    (
                        200,
                        serde_json::json!({
                            "stored": true,
                            "drop_id": drop_id,
                        })
                        .to_string(),
                    )
                }
            }
            Ok(Received::Conflict { have }) => (409, format!(r#"{{"error":"offset_mismatch","have":{have}}}"#)),
            Ok(Received::BadHash) => (422, r#"{"error":"hash_mismatch"}"#.into()),
            Ok(Received::Busy) => (423, r#"{"error":"busy"}"#.into()),
            Ok(Received::Revoked) => {
                req.close_after();
                (401, r#"{"error":"device_revoked"}"#.into())
            }
            Err(e) => (500, format!(r#"{{"error":"{}"}}"#, e.to_string().replace('"', "'"))),
        }
    }
}

pub(crate) fn percent_encode_header(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

#[cfg(feature = "shelf")]
fn event_wait(query: &str) -> Duration {
    let seconds = query.split('&')
        .find_map(|part| part.strip_prefix("wait="))
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(60);
    Duration::from_secs(seconds.min(60))
}

#[cfg(feature = "shelf")]
fn outbox_wait(query: &str) -> Duration {
    let seconds = parse_query(query)
        .into_iter()
        .find(|(k, _)| k == "wait")
        .map(|(_, value)| match value.parse::<i64>() {
            Ok(n) => n.clamp(0, 25),
            Err(err) if err.kind() == &std::num::IntErrorKind::PosOverflow => 25,
            Err(_) => 0,
        })
        .unwrap_or(0);
    Duration::from_secs(seconds as u64)
}

#[cfg(feature = "shelf")]
impl Lan {
    fn handle_outbox(
        &self,
        outbox: &crate::outbox::Outbox,
        device_id: &str,
        req: &mut crate::lan_http::Request<'_>,
        suffix: &str,
        query: &str,
    ) {
        use crate::outbox::Download;

        const UNAVAILABLE: &str = r#"{"error":"outbox_unavailable"}"#;
        const NOT_FOUND: &str = r#"{"error":"not_found"}"#;
        match (req.method.as_str(), suffix) {
            ("GET", "") => {
                // Each connection has its own thread. Only two of those may wait on the queue's
                // condvar, so backup requests on other connections are never starved.
                match outbox.list_while_active(device_id, outbox_wait(query), || {
                    self.is_device_active(device_id)
                }) {
                    Ok(list) => {
                        if !self.is_device_active(device_id) {
                            req.close_after();
                            req.respond_json(401, r#"{"error":"device_revoked"}"#);
                            return;
                        }
                        let body = serde_json::to_string(&list).unwrap();
                        if req.respond_stream(200, &[("Content-Type", "application/json")], body.len() as u64, &mut body.as_bytes()) {
                            list.mark_inline_served();
                        }
                    }
                    Err(_) => req.respond_json(500, UNAVAILABLE),
                }
            }
            ("GET", path) if path.len() > 1 && !path[1..].contains('/') => {
                let range = req.header("Range").map(str::to_string);
                match outbox.download(device_id, &path[1..], range.as_deref()) {
                    Ok(Download::Body { mut body, size, offset, mime, sha256 }) => {
                        let content_range = format!("bytes {offset}-{}/{size}", size.saturating_sub(1));
                        let etag = sha256.as_ref().map(|h| format!("\"{h}\""));
                        let mut headers = vec![("Content-Type", mime.as_str()), ("Accept-Ranges", "bytes")];
                        if let Some(ref tag) = etag {
                            headers.push(("ETag", tag.as_str()));
                        }
                        if range.is_some() {
                            headers.push(("Content-Range", content_range.as_str()));
                        }
                        let status = if range.is_some() { 206 } else { 200 };
                        req.respond_stream(status, &headers, size - offset, &mut body);
                    }
                    Ok(Download::Missing) => req.respond_json(404, NOT_FOUND),
                    Ok(Download::Unsatisfiable(size)) => {
                        let cr = format!("bytes */{size}");
                        req.respond_empty(416, &[("Content-Range", cr.as_str()), ("Accept-Ranges", "bytes")]);
                    }
                    Err(_) => req.respond_json(500, UNAVAILABLE),
                }
            }
            ("POST", path) => {
                let id = path
                    .strip_prefix('/')
                    .and_then(|p| p.strip_suffix("/ack"))
                    .filter(|id| !id.is_empty() && !id.contains('/'));
                match id {
                    Some(id) if outbox.ack(device_id, id).is_ok() => req.respond_empty(204, &[]),
                    Some(_) => req.respond_json(500, UNAVAILABLE),
                    None => req.respond_json(404, NOT_FOUND),
                }
            }
            _ => req.respond_json(404, NOT_FOUND),
        }
    }
}

#[cfg(all(test, feature = "shelf"))]
#[path = "lan_outbox_tests.rs"]
mod outbox_tests;

/// Fill `buf` as far as the reader allows. Returns the byte count and whether the stream ended
/// (cleanly or with an error: what arrived is still valid).
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> (usize, bool) {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => return (n, true),
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return (n, true),
        }
    }
    (n, false)
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => { out.push(b' '); i += 1; }
            b'%' if b.len() >= i + 3 => match std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                Some(v) => { out.push(v); i += 3; }
                None => { out.push(b'%'); i += 1; }
            },
            c => { out.push(c); i += 1; }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

/// Start the TLS listener. `bind` like "0.0.0.0", port 0 picks a free one. Returns the server and its address.
pub fn start(identity: &Identity, bind: &str, port: u16) -> Result<(Arc<crate::lan_http::Server>, std::net::SocketAddr)> {
    let server = crate::lan_http::Server::bind(identity, bind, port)?;
    let addr = server.addr();
    Ok((server, addr))
}

/// Serve requests until [`crate::lan_http::Server::unblock`]; one lean thread per connection.
pub fn serve(lan: Arc<Lan>, server: Arc<crate::lan_http::Server>) {
    server.serve(Arc::new(move |req: &mut crate::lan_http::Request<'_>| lan.handle(req)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct FakeCloud {
        pending: Mutex<HashSet<String>>,
        synced: Mutex<Vec<String>>,
    }
    impl CloudLink for FakeCloud {
        fn pending_ids(&self) -> Result<HashSet<String>> {
            Ok(self.pending.lock().unwrap().clone())
        }
        fn mark_synced(&self, id: &str) -> Result<()> {
            self.synced.lock().unwrap().push(id.to_string());
            Ok(())
        }
    }

    struct Env {
        _d: tempfile::TempDir,
        lan: Lan,
        lib: PathBuf,
        cloud: Arc<FakeCloud>,
    }

    fn env() -> Env {
        let d = tempfile::tempdir().unwrap();
        let state = Arc::new(State::load(&d.path().join("state")).unwrap());
        let cloud = Arc::new(FakeCloud { pending: Mutex::new(HashSet::new()), synced: Mutex::new(vec![]) });
        let lib = d.path().join("photos");
        fs::create_dir_all(&lib).unwrap();
        let lan = Lan::new(lib.clone(), state, &LibraryKey::generate(), Some(cloud.clone()));
        Env { _d: d, lan, lib, cloud }
    }

    fn sha(data: &[u8]) -> String {
        cloudwind_core::hash_reader(data).unwrap().0
    }

    #[test]
    fn plan_separates_have_cloud_and_want() {
        let e = env();
        let (a, b, c) = (b"already here".to_vec(), b"in the cloud".to_vec(), b"only on the phone".to_vec());
        e.lan.receive(&sha(&a), a.len() as u64, 0, "a.jpg", None, None, None, &mut Cursor::new(&a)).unwrap();
        e.cloud.pending.lock().unwrap().insert("obj-b".into());

        let items = vec![
            PlanItem { id: "1".into(), sha256: sha(&a), size: a.len() as u64, object_id: Some("obj-a".into()), delivery: None, client_id: None },
            PlanItem { id: "2".into(), sha256: sha(&b), size: b.len() as u64, object_id: Some("obj-b".into()), delivery: None, client_id: None },
            PlanItem { id: "3".into(), sha256: sha(&c), size: c.len() as u64, object_id: None, delivery: None, client_id: None },
            PlanItem { id: "4".into(), sha256: "../../etc".into(), size: 1, object_id: None, delivery: None, client_id: None },
        ];
        let r = e.lan.plan(&items);
        assert_eq!(r.have, vec!["1"]);
        assert_eq!(r.cloud, vec!["2"]);
        assert_eq!(r.want, vec![Want { id: "3".into(), offset: 0 }]);
        assert_eq!(*e.cloud.synced.lock().unwrap(), vec!["obj-a"], "PC already had it, so the cloud copy is released");
    }

    #[test]
    fn receives_verifies_places_and_releases_the_cloud_copy() {
        let e = env();
        let data: Vec<u8> = (0..500_000u32).map(|i| (i % 253) as u8).collect();
        let r = e.lan.receive(&sha(&data), data.len() as u64, 0, "IMG_1.jpg", Some("WhatsApp"), Some(1_700_000_000), Some("obj-1"), &mut Cursor::new(&data)).unwrap();
        let Received::Stored { path: Some(p) } = r else { panic!("{r:?}") };
        assert_eq!(fs::read(&p).unwrap(), data);
        assert_eq!(p.parent().unwrap(), e.lib.join("WhatsApp"));
        assert_eq!(*e.cloud.synced.lock().unwrap(), vec!["obj-1"]);
    }

    #[test]
    fn dropped_transfer_resumes_from_the_byte_the_pc_holds() {
        let e = env();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let s = sha(&data);
        // Phone sends 100k then the connection dies (body ends early).
        let r = e.lan.receive(&s, 300_000, 0, "v.mp4", None, None, None, &mut Cursor::new(&data[..100_000])).unwrap();
        assert_eq!(r, Received::Progress { have: 100_000 });
        // The plan now tells the phone where to continue.
        let plan = e.lan.plan(&[PlanItem { id: "9".into(), sha256: s.clone(), size: 300_000, object_id: None, delivery: None, client_id: None }]);
        assert_eq!(plan.want, vec![Want { id: "9".into(), offset: 100_000 }]);
        // A wrong offset is refused with the truth.
        let r = e.lan.receive(&s, 300_000, 50_000, "v.mp4", None, None, None, &mut Cursor::new(&data[50_000..])).unwrap();
        assert_eq!(r, Received::Conflict { have: 100_000 });
        // Resuming at the right offset completes and verifies the whole file.
        let r = e.lan.receive(&s, 300_000, 100_000, "v.mp4", None, None, None, &mut Cursor::new(&data[100_000..])).unwrap();
        let Received::Stored { path: Some(p) } = r else { panic!("{r:?}") };
        assert_eq!(fs::read(p).unwrap(), data);
    }

    #[test]
    fn corrupt_bytes_are_discarded_not_stored() {
        let e = env();
        let good = b"the real photo".to_vec();
        let mut bad = good.clone();
        bad[3] ^= 1;
        let r = e.lan.receive(&sha(&good), good.len() as u64, 0, "x.jpg", None, None, None, &mut Cursor::new(&bad)).unwrap();
        assert_eq!(r, Received::BadHash);
        assert!(fs::read_dir(&e.lib).unwrap().next().is_none());
        assert_eq!(e.lan.part_len(&sha(&good)), 0, "bad partial removed");
    }

    #[test]
    fn same_bytes_twice_store_once() {
        let e = env();
        let d = b"duplicate me".to_vec();
        let s = sha(&d);
        e.lan.receive(&s, d.len() as u64, 0, "a.jpg", None, None, None, &mut Cursor::new(&d)).unwrap();
        let r = e.lan.receive(&s, d.len() as u64, 0, "b.jpg", None, None, Some("obj-x"), &mut Cursor::new(&d)).unwrap();
        assert_eq!(r, Received::Stored { path: None });
        assert_eq!(fs::read_dir(&e.lib).unwrap().count(), 1);
        assert_eq!(*e.cloud.synced.lock().unwrap(), vec!["obj-x"]);
    }

    #[test]
    fn a_stalled_transfer_is_taken_over_and_can_never_write_again() {
        let mut e = env();
        e.lan.stale_after = Duration::from_millis(50);
        let data: Vec<u8> = (0..20_000u32).map(|i| (i % 249) as u8).collect();
        let s = sha(&data);

        // A transfer starts and then goes silent (the phone lost Wi-Fi without closing the connection).
        let stalled = e.lan.acquire(&s).unwrap();
        assert_eq!(
            e.lan.receive(&s, 20_000, 0, "v.mp4", None, None, None, &mut Cursor::new(&data)).unwrap(),
            Received::Busy,
            "a live transfer is not interrupted"
        );
        std::thread::sleep(Duration::from_millis(80));

        // The retry takes over and completes.
        let r = e.lan.receive(&s, 20_000, 0, "v.mp4", None, None, None, &mut Cursor::new(&data)).unwrap();
        assert!(matches!(r, Received::Stored { path: Some(_) }), "{r:?}");

        // If the stalled thread wakes up later, it is not allowed to write.
        let mut f = OpenOptions::new().create(true).append(true).open(e.lan.state.lan_part_path(&s)).unwrap();
        assert!(!e.lan.write_owned(&s, stalled, &mut f, b"late bytes").unwrap());
    }

    #[test]
    fn empty_file_works() {
        let e = env();
        let r = e.lan.receive(&sha(b""), 0, 0, "empty.txt", None, None, None, &mut Cursor::new(Vec::<u8>::new())).unwrap();
        assert!(matches!(r, Received::Stored { path: Some(_) }));
    }

    #[test]
    fn query_parsing_decodes_names() {
        let q = parse_query("size=10&name=My%20Photo+%C3%BC.jpg&offset=0");
        assert_eq!(q[1], ("name".to_string(), "My Photo ü.jpg".to_string()));
        assert_eq!(percent_decode("100%"), "100%");
    }

    /// The LAN server keeps one TLS connection alive across requests, drains a body it did not need
    /// (old phones write the whole body before reading a 409), honours `Expect: 100-continue`, and
    /// closes after a 401.
    #[test]
    fn keep_alive_drain_continue_and_unauthorized_close() {
        use std::io::{BufRead, BufReader};
        let d = tempfile::tempdir().unwrap();
        let identity = load_or_create_identity(&d.path().join("id")).unwrap();
        let state = Arc::new(State::load(&d.path().join("state")).unwrap());
        let drops = Arc::new(DropStore::load(&d.path().join("state")).unwrap());
        let key = LibraryKey::generate();
        let recv = d.path().join("recv");
        let lan = Arc::new(Lan::new(d.path().join("photos"), state, &key, None).with_drops(drops, recv.clone()));
        let (server, addr) = start(&identity, "127.0.0.1", 0).unwrap();
        let srv = server.clone();
        let t = std::thread::spawn(move || serve(lan, srv));

        let mut roots = rustls::RootCertStore::empty();
        roots.add(pem_to_der(&identity.cert_pem).unwrap().into()).unwrap();
        let cfg = Arc::new(rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth());
        let connect = || {
            let conn = rustls::ClientConnection::new(cfg.clone(), "cloudwind.local".try_into().unwrap()).unwrap();
            BufReader::new(rustls::StreamOwned::new(conn, std::net::TcpStream::connect(addr).unwrap()))
        };
        // Read one response: (status, body, connection-close?)
        fn response(r: &mut BufReader<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>>) -> (u16, String, bool) {
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            let status: u16 = line.split(' ').nth(1).unwrap().parse().unwrap();
            let (mut len, mut close) = (0usize, false);
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                let h = h.trim_end().to_ascii_lowercase();
                if h.is_empty() {
                    break;
                }
                if let Some(v) = h.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                close |= h == "connection: close";
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            (status, String::from_utf8(body).unwrap(), close)
        }
        let auth = format!("Authorization: Bearer {}\r\n", key.lan_auth_token());

        let mut c = connect();
        // 1. hello
        write!(c.get_mut(), "GET /lan/v1/hello HTTP/1.1\r\nHost: x\r\n{auth}\r\n").unwrap();
        assert_eq!(response(&mut c).0, 200);
        // 2. a PUT at the wrong offset with a <= 1 MiB body: answered 409, the body is drained and connection stays alive.
        let small = vec![7u8; 512 * 1024];
        let s_small = sha(&small);
        write!(c.get_mut(), "PUT /lan/v1/file/{s_small}?size=524288&offset=5&delivery=save HTTP/1.1\r\nHost: x\r\n{auth}Content-Length: 524283\r\n\r\n").unwrap();
        c.get_mut().write_all(&small[5..]).unwrap();
        let (status, body, close) = response(&mut c);
        assert_eq!((status, close), (409, false), "{body}");
        // 3. the real upload with Expect: 100-continue, still on the same connection.
        let data = vec![7u8; 3_000_000];
        let s = sha(&data);
        write!(c.get_mut(), "PUT /lan/v1/file/{s}?size=3000000&offset=0&name=a.bin&delivery=save HTTP/1.1\r\nHost: x\r\n{auth}Expect: 100-continue\r\nContent-Length: 3000000\r\n\r\n").unwrap();
        c.get_mut().flush().unwrap();
        let mut line = String::new();
        c.read_line(&mut line).unwrap();
        assert!(line.starts_with("HTTP/1.1 100"), "{line}");
        c.read_line(&mut line).unwrap();
        c.get_mut().write_all(&data).unwrap();
        let (status, body, _) = response(&mut c);
        assert_eq!(status, 200, "{body}");
        assert_eq!(fs::read(recv.join("a.bin")).unwrap(), data);
        // 4. a rejected authenticated PUT with an unread body > 1 MiB closes instead of draining unbounded bytes.
        write!(c.get_mut(), "PUT /lan/v1/file/{s}?size=104857600&offset=5&delivery=save HTTP/1.1\r\nHost: x\r\n{auth}Content-Length: 104857595\r\n\r\n").unwrap();
        c.get_mut().flush().unwrap();
        let (status, body, close) = response(&mut c);
        assert_eq!((status, close), (409, true), "{body}");
        // 5. a wrong token is answered and the connection closed.
        let mut c = connect();
        write!(c.get_mut(), "GET /lan/v1/hello HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer nope\r\n\r\n").unwrap();
        let (status, _, close) = response(&mut c);
        assert_eq!((status, close), (401, true));

        server.unblock();
        t.join().unwrap();
    }

    #[test]
    fn identity_is_created_once_and_stable() {
        let d = tempfile::tempdir().unwrap();
        let a = load_or_create_identity(d.path()).unwrap();
        let b = load_or_create_identity(d.path()).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(a.fingerprint.len(), 64);
    }

    #[test]
    fn direct_send_to_pc_routes_to_receive_dir_and_temp_ignoring_photo_dedup() {
        struct NoInbox;
        impl CloudLink for NoInbox {
            fn pending_ids(&self) -> Result<HashSet<String>> {
                panic!("the local transfer must not list cloud objects")
            }
            fn mark_synced(&self, _: &str) -> Result<()> {
                panic!("the local transfer must not acknowledge cloud objects")
            }
        }

        let d = tempfile::tempdir().unwrap();
        let state = Arc::new(State::load(&d.path().join("state")).unwrap());
        let drops = Arc::new(DropStore::load(&d.path().join("state")).unwrap());
        let lib = d.path().join("photos");
        let recv = d.path().join("Downloads").join("Cloudwind");
        fs::create_dir_all(&lib).unwrap();
        let lan = Lan::new(lib.clone(), state, &LibraryKey::generate(), Some(Arc::new(NoInbox))).with_drops(drops.clone(), recv.clone());

        let data = b"shared screenshot bytes".to_vec();
        let s = sha(&data);
        // Back up to photo library first.
        lan.receive(&s, data.len() as u64, 0, "shot.png", None, None, None, &mut Cursor::new(&data)).unwrap();
        assert!(lib.join("shot.png").exists());

        // Sending the same file via Save to PC & Quick Send still delivers cleanly.
        let r_save = lan
            .receive_with_delivery(&s, data.len() as u64, 0, "shot.png", None, Some("save"), None, None, &mut Cursor::new(&data))
            .unwrap();
        assert_eq!(r_save, Received::Stored { path: Some(recv.join("shot.png")) });

        let r_quick = lan
            .receive_with_delivery(&s, data.len() as u64, 0, "shot.png", None, Some("quick"), None, Some("old-object-id"), &mut Cursor::new(&data))
            .unwrap();
        assert_eq!(r_quick, Received::Stored { path: Some(recv.join("Temp").join("shot.png")) });
        assert_eq!(drops.quick_count(86_400), 1);

        // Partial drop transfer reports resume offset via plan(delivery = "quick").
        let big = vec![42u8; 4000];
        let bs = sha(&big);
        let p0 = lan
            .receive_with_delivery(&bs, 4000, 0, "big.bin", None, Some("quick"), None, None, &mut Cursor::new(&big[..1500]))
            .unwrap();
        assert_eq!(p0, Received::Progress { have: 1500 });
        let pl = lan.plan(&[PlanItem { id: "d1".into(), sha256: bs.clone(), size: 4000, object_id: Some("old-object-id".into()), delivery: Some("quick".into()), client_id: None }]);
        assert_eq!(pl.want, vec![Want { id: "d1".into(), offset: 1500 }]);
        let p1 = lan
            .receive_with_delivery(&bs, 4000, 1500, "big.bin", None, Some("quick"), None, None, &mut Cursor::new(&big[1500..]))
            .unwrap();
        assert_eq!(p1, Received::Stored { path: Some(recv.join("Temp").join("big.bin")) });
    }

    #[test]
    fn direct_files_backup_routes_to_files_dir_with_subfolders_and_own_dedup() {
        let d = tempfile::tempdir().unwrap();
        let state = Arc::new(State::load(&d.path().join("state")).unwrap());
        let lib = d.path().join("photos");
        let files_dir = d.path().join("Documents").join("Cloudwind");
        fs::create_dir_all(&lib).unwrap();
        let lan = Lan::new(lib.clone(), state, &LibraryKey::generate(), None).with_files_dir(files_dir.clone());

        let doc = b"quarterly report pdf".to_vec();
        let s = sha(&doc);
        let plan0 = lan.plan(&[PlanItem { id: "f1".into(), sha256: s.clone(), size: doc.len() as u64, object_id: None, delivery: Some("files".into()), client_id: None }]);
        assert_eq!(plan0.want.len(), 1);

        let r = lan
            .receive_with_delivery(&s, doc.len() as u64, 0, "Q4.pdf", Some("Documents/Finance/2026"), Some("files"), None, None, &mut Cursor::new(&doc))
            .unwrap();
        assert_eq!(r, Received::Stored { path: Some(files_dir.join("Documents").join("Finance").join("2026").join("Q4.pdf")) });
        assert!(!lib.join("Documents").exists());

        let plan1 = lan.plan(&[PlanItem { id: "f1".into(), sha256: s, size: doc.len() as u64, object_id: None, delivery: Some("files".into()), client_id: None }]);
        assert_eq!(plan1.have, vec!["f1"]);
    }

    #[test]
    fn quick_send_client_id_is_idempotent_per_device_for_24h_and_survives_restart() {
        let d = tempfile::tempdir().unwrap();
        let state_dir = d.path().join("state");
        let state = Arc::new(State::load(&state_dir).unwrap());
        let drops = Arc::new(DropStore::load(&state_dir).unwrap());
        let lib = d.path().join("photos");
        let recv = d.path().join("Downloads").join("Cloudwind");
        fs::create_dir_all(&lib).unwrap();
        let key = LibraryKey::generate();
        let lan = Lan::new(lib.clone(), state.clone(), &key, None).with_drops(drops.clone(), recv.clone());

        let data = b"quick send retry payload".to_vec();
        let s = sha(&data);
        let t0 = crate::paired_devices::now_secs();

        // Identical SHA and job IDs on two phones still get independent resume offsets.
        let part = &data[..5];
        assert!(matches!(
            lan.receive_for_device(
                "dev-a", &s, data.len() as u64, 0, "clip.txt", None, Some("quick"),
                Some("job-uuid-1"), None, None, t0, &mut Cursor::new(part),
            ).unwrap(),
            Received::Progress { have: 5 }
        ));
        let job = PlanItem {
            id: "job".into(),
            sha256: s.clone(),
            size: data.len() as u64,
            object_id: None,
            delivery: Some("quick".into()),
            client_id: Some("job-uuid-1".into()),
        };
        assert_eq!(lan.plan_for_device("dev-a", std::slice::from_ref(&job)).want[0].offset, 5);
        assert_eq!(lan.plan_for_device("dev-b", &[job]).want[0].offset, 0);

        // 1. First Quick Send with client_id stores the file and records the receipt.
        let r1 = lan
            .receive_for_device(
                "dev-a",
                &s,
                data.len() as u64,
                0,
                "clip.txt",
                None,
                Some("quick"),
                Some("job-uuid-1"),
                None,
                None,
                t0,
                &mut Cursor::new(&data),
            )
            .unwrap();
        let Received::DropStored {
            path: Some(p1),
            drop_id: id1,
            duplicate: false,
        } = r1
        else {
            panic!("expected initial DropStored, got {r1:?}");
        };
        assert!(p1.exists());
        assert_eq!(drops.quick_count(86_400), 1);

        // 2. Retried upload from the SAME device with the SAME client_id within 24h returns
        //    the original drop_id without creating a duplicate file.
        let r2 = lan
            .receive_for_device(
                "dev-a",
                &s,
                data.len() as u64,
                0,
                "clip.txt",
                None,
                Some("quick"),
                Some("job-uuid-1"),
                None,
                None,
                t0 + 60,
                &mut Cursor::new(&data),
            )
            .unwrap();
        assert_eq!(
            r2,
            Received::DropStored {
                path: None,
                drop_id: id1.clone(),
                duplicate: true,
            }
        );
        assert_eq!(drops.quick_count(86_400), 1);

        // 3. Plan with client_id also short-circuits as `have` for the same device, but `want` for another device.
        let plan_a = lan.plan_for_device(
            "dev-a",
            &[PlanItem {
                id: "q1".into(),
                sha256: s.clone(),
                size: data.len() as u64,
                object_id: None,
                delivery: Some("quick".into()),
                client_id: Some("job-uuid-1".into()),
            }],
        );
        assert_eq!(plan_a.have, vec!["q1"]);
        assert!(plan_a.want.is_empty());

        let plan_b = lan.plan_for_device(
            "dev-b",
            &[PlanItem {
                id: "q1".into(),
                sha256: s.clone(),
                size: data.len() as u64,
                object_id: None,
                delivery: Some("quick".into()),
                client_id: Some("job-uuid-1".into()),
            }],
        );
        assert!(plan_b.have.is_empty());
        assert_eq!(plan_b.want, vec![Want { id: "q1".into(), offset: 0 }]);

        // 4. Reloading Lan from disk preserves the 24h idempotency receipt across restarts.
        let lan_reloaded = Lan::new(lib.clone(), state.clone(), &key, None).with_drops(drops.clone(), recv.clone());
        let r3 = lan_reloaded
            .receive_for_device(
                "dev-a",
                &s,
                data.len() as u64,
                0,
                "clip.txt",
                None,
                Some("quick"),
                Some("job-uuid-1"),
                None,
                None,
                t0 + 120,
                &mut Cursor::new(&data),
            )
            .unwrap();
        assert_eq!(
            r3,
            Received::DropStored {
                path: None,
                drop_id: id1.clone(),
                duplicate: true,
            }
        );
        assert_eq!(drops.quick_count(86_400), 1);

        // 5. Same client_id from a DIFFERENT device is NOT deduplicated.
        let r_other = lan_reloaded
            .receive_for_device(
                "dev-b",
                &s,
                data.len() as u64,
                0,
                "clip.txt",
                None,
                Some("quick"),
                Some("job-uuid-1"),
                None,
                None,
                t0 + 120,
                &mut Cursor::new(&data),
            )
            .unwrap();
        assert!(matches!(
            r_other,
            Received::DropStored {
                path: Some(_),
                duplicate: false,
                ..
            }
        ));
        assert_eq!(drops.quick_count(86_400), 2);

        // 6. Same (device, client_id) AFTER 24h is accepted as a new drop.
        let r_expired = lan_reloaded
            .receive_for_device(
                "dev-a",
                &s,
                data.len() as u64,
                0,
                "clip.txt",
                None,
                Some("quick"),
                Some("job-uuid-1"),
                None,
                None,
                t0 + QUICK_IDEMPOTENCY_TTL_SECS,
                &mut Cursor::new(&data),
            )
            .unwrap();
        assert!(matches!(
            r_expired,
            Received::DropStored {
                path: Some(_),
                duplicate: false,
                ..
            }
        ));
        assert_eq!(drops.quick_count(86_400), 3);

        // 7. Old clients without client_id keep working unchanged (each upload creates a new drop).
        let r_old = lan_reloaded
            .receive_for_device(
                "dev-a",
                &s,
                data.len() as u64,
                0,
                "clip.txt",
                None,
                Some("quick"),
                None,
                None,
                None,
                t0 + 10,
                &mut Cursor::new(&data),
            )
            .unwrap();
        assert!(matches!(r_old, Received::Stored { path: Some(_) }));
        assert_eq!(drops.quick_count(86_400), 4);
    }
}
