//! Durable PC-to-phone Quick Send queue. Payload files are private copies named by item ID.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Cursor, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Result};
use cloudwind_shelf_core::{SendProgress, SendState};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};

/// Virtual send target ID that fans out one send to all currently paired phones with per-device acks.
pub(crate) const ALL_PHONES_ID: &str = "all-phones";
/// Legacy single-phone target alias kept for backward compatibility when exactly one phone is paired.
pub(crate) const LEGACY_TARGET_ID: &str = "cloudwind-phone";
const TTL: u64 = 7 * 24 * 60 * 60;
const ONLINE_SECS: u64 = 90;
const INLINE_LIMIT: usize = 64 * 1024;
const LIST_LIMIT: usize = 100;
const POLL_LIMIT: usize = 2;
// Leave room in the LAN server's 32-connection limit for ordinary requests.
const EVENT_LIMIT: usize = 4;

pub(crate) enum Outgoing {
    File {
        path: PathBuf,
        name: String,
        mime: String,
    },
    #[cfg(windows)]
    Png(Vec<u8>),
    Text(String),
    Link(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    File,
    Text,
    Link,
}

#[derive(Clone, Serialize, Deserialize)]
struct Item {
    id: String,
    /// Owning paired device ID (`dev-...` or `"legacy"`). Empty only on pre-migration v1 manifests.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    device_id: String,
    /// Shared `.data` file stem when fanned out to multiple phones (`None` means `<id>.data`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blob_id: Option<String>,
    kind: Kind,
    name: Option<String>,
    size: u64,
    mime: Option<String>,
    text: Option<String>,
    created: u64,
}

impl Item {
    fn payload_stem(&self) -> &str {
        self.blob_id.as_deref().unwrap_or(&self.id)
    }

    fn wire(&self) -> WireItem {
        WireItem {
            id: self.id.clone(),
            kind: self.kind,
            name: self.name.clone(),
            size: self.size,
            mime: self.mime.clone(),
            text: self.text.clone(),
            created: self.created,
        }
    }
}

/// Phone-facing wire item shape (keeps internal `device_id` and `blob_id` off the wire).
#[derive(Clone, Serialize)]
struct WireItem {
    id: String,
    kind: Kind,
    name: Option<String>,
    size: u64,
    mime: Option<String>,
    text: Option<String>,
    created: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Delivery {
    Waiting,
    Sending,
    Delivered,
    Cancelled,
    Expired,
}

struct Ticket {
    id: String,
    size: u64,
    progress: Mutex<(Delivery, u64)>,
}

impl Ticket {
    fn served(&self, bytes: u64) {
        let mut progress = self.progress.lock().unwrap();
        if matches!(progress.0, Delivery::Waiting | Delivery::Sending) {
            *progress = (Delivery::Sending, progress.1.max(bytes));
        }
    }
}

#[derive(Clone)]
struct Pending {
    item: Item,
    ticket: Arc<Ticket>,
}

impl Pending {
    fn new(item: Item) -> Self {
        let ticket = Arc::new(Ticket {
            id: item.id.clone(),
            size: item.size,
            progress: Mutex::new((Delivery::Waiting, 0)),
        });
        Self { item, ticket }
    }
}

#[derive(Serialize)]
pub(crate) struct Listing {
    v: u8,
    items: Vec<WireItem>,
    #[serde(skip)]
    tickets: Vec<(Kind, u64, Arc<Ticket>)>,
}

impl Listing {
    pub(crate) fn mark_inline_served(&self) {
        for (kind, size, ticket) in &self.tickets {
            if *kind != Kind::File {
                ticket.served(*size);
            }
        }
    }
}

/// Dashboard view without the inline payload.
#[derive(Serialize)]
pub(crate) struct Summary {
    id: String,
    device_id: String,
    kind: Kind,
    name: Option<String>,
    size: u64,
    bytes_served: Option<u64>,
    created: u64,
}

struct Batch {
    id: String,
    tickets: Vec<Arc<Ticket>>,
}

impl Batch {
    fn progress(&self) -> SendProgress {
        let mut bytes_sent = 0u64;
        let mut bytes_total = 0u64;
        let mut items_done = 0;
        let mut waiting = false;
        let mut sending = false;
        let mut cancelled = false;
        let mut expired = false;
        for ticket in &self.tickets {
            let (delivery, served) = *ticket.progress.lock().unwrap();
            bytes_total = bytes_total.saturating_add(ticket.size);
            bytes_sent = bytes_sent.saturating_add(served);
            match delivery {
                Delivery::Waiting => waiting = true,
                Delivery::Sending => sending = true,
                Delivery::Delivered => items_done += 1,
                Delivery::Cancelled => cancelled = true,
                Delivery::Expired => expired = true,
            }
        }
        let state = if sending {
            SendState::Sending
        } else if waiting {
            SendState::Queued
        } else if expired {
            SendState::Expired
        } else if cancelled {
            SendState::Cancelled
        } else {
            SendState::Done
        };
        SendProgress {
            state,
            bytes_sent,
            bytes_total,
            items_done,
            items_total: self.tickets.len() as u32,
        }
    }
}

struct State {
    pending: Vec<Pending>,
    batches: VecDeque<Batch>,
    garbage: Vec<PathBuf>,
    known_phone: bool,
    last_seen: Option<u64>,
    waiters: usize,
    generation_seed: u64,
    device_generations: HashMap<String, u64>,
    revoked_epoch: u64,
    event_devices: HashSet<String>,
}

impl State {
    fn generation_for(&self, device_id: &str) -> u64 {
        self.device_generations
            .get(device_id)
            .copied()
            .unwrap_or(self.generation_seed)
    }

    fn bump_generation(&mut self, device_id: &str) {
        let entry = self
            .device_generations
            .entry(device_id.to_owned())
            .or_insert(self.generation_seed);
        *entry = entry.wrapping_add(1);
    }

    fn has_pending_for(&self, device_id: &str) -> bool {
        self.pending
            .iter()
            .any(|entry| entry.item.device_id == device_id)
    }
}

pub(crate) struct Outbox {
    dir: PathBuf,
    state: Mutex<State>,
    ready: Condvar,
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn new_id() -> String {
    let mut bytes = [0; 16];
    OsRng.fill_bytes(&mut bytes);
    format!("{:032x}", u128::from_be_bytes(bytes))
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn delete_copy(path: &Path) -> bool {
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(err) => err.kind() == io::ErrorKind::NotFound,
    }
}

impl Outbox {
    pub(crate) fn open(state_dir: &Path) -> Result<Self> {
        let dir = state_dir.join("outbox");
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        let mut items: Vec<Item> = match fs::read(dir.join("queue.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(err.into()),
        };
        if items.iter().any(|item| {
            !valid_id(&item.id)
                || item
                    .blob_id
                    .as_deref()
                    .is_some_and(|blob| !valid_id(blob))
        }) {
            bail!("Invalid phone outbox manifest");
        }
        items.sort_by_key(|item| item.created);
        let mut garbage = Vec::new();
        let live: HashSet<_> = items
            .iter()
            .filter(|item| item.kind == Kind::File)
            .map(Item::payload_stem)
            .collect();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".data")) else {
                continue;
            };
            // A crash during enqueue or after terminal state was committed can leave a copy.
            if valid_id(id) && !live.contains(id) {
                garbage.push(entry.path());
            }
        }
        let state = State {
            pending: items.into_iter().map(Pending::new).collect(),
            batches: VecDeque::new(),
            garbage,
            known_phone: dir.join("phone-seen").is_file(),
            last_seen: None,
            waiters: 0,
            generation_seed: OsRng.next_u64(),
            device_generations: HashMap::new(),
            revoked_epoch: 0,
            event_devices: HashSet::new(),
        };
        let outbox = Self {
            dir,
            state: Mutex::new(state),
            ready: Condvar::new(),
        };
        outbox.sweep(now_secs())?;
        Ok(outbox)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub(crate) fn record_seen(&self, now: u64) {
        let mut state = self.lock();
        if !state.known_phone {
            // Retry on the next request if the marker could not be written.
            state.known_phone = fs::write(self.dir.join("phone-seen"), []).is_ok();
        }
        state.last_seen = Some(now);
    }

    /// Clear the remembered phone presence when the last paired phone is unpaired.
    pub(crate) fn clear_phone_seen(&self) {
        let mut state = self.lock();
        state.known_phone = false;
        state.last_seen = None;
        let _ = fs::remove_file(self.dir.join("phone-seen"));
    }

    pub(crate) fn phone_at(&self, now: u64) -> Option<bool> {
        let state = self.lock();
        if !state.known_phone && state.last_seen.is_none() {
            return None;
        }
        Some(
            state
                .last_seen
                .is_some_and(|seen| now.saturating_sub(seen) < ONLINE_SECS),
        )
    }

    pub(crate) fn last_seen(&self) -> Option<u64> {
        self.lock().last_seen
    }

    /// Paired phone display name when reported by the phone (hook for WP-S2 `X-Cloudwind-Device-Name`).
    pub(crate) fn phone_name(&self) -> Option<String> {
        None
    }

    fn data_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.data"))
    }

    fn persist<'a>(&self, items: impl Iterator<Item = &'a Item>) -> Result<()> {
        let path = self.dir.join("queue.tmp");
        let mut file = BufWriter::new(File::create(&path)?);
        serde_json::to_writer(&mut file, &items.collect::<Vec<_>>())?;
        file.flush()?;
        file.get_ref().sync_all()?;
        drop(file);
        fs::rename(path, self.dir.join("queue.json"))?;
        Ok(())
    }

    fn copy_payload(&self, id: &str, mut source: impl Read) -> Result<u64> {
        let path = self.data_path(id);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let result = io::copy(&mut source, &mut file).and_then(|size| {
            file.sync_all()?;
            Ok(size)
        });
        drop(file);
        if result.is_err() {
            let _ = delete_copy(&path);
        }
        Ok(result?)
    }

    /// Migrate pre-upgrade unassigned items (`device_id == ""`) into per-device queues:
    /// - 0 paired phones: delete unassigned items & their `.data` copies so they cannot leak to a newly paired phone.
    /// - 1 paired phone: assign all unassigned items in place to that phone.
    /// - 2+ paired phones: fan out each unassigned item to all paired phones, sharing its `.data` blob.
    pub(crate) fn migrate_legacy_items(&self, paired_device_ids: &[String]) -> Result<usize> {
        let mut state = self.lock();
        if !state
            .pending
            .iter()
            .any(|entry| entry.item.device_id.is_empty())
        {
            return Ok(0);
        }

        let mut targets: Vec<String> = Vec::new();
        for id in paired_device_ids {
            if !id.is_empty() && !targets.contains(id) {
                targets.push(id.clone());
            }
        }

        if targets.is_empty() {
            let count = state
                .pending
                .iter()
                .filter(|entry| entry.item.device_id.is_empty())
                .count();
            self.remove(&mut state, Delivery::Cancelled, |item| {
                item.device_id.is_empty()
            })?;
            return Ok(count);
        }

        let mut migrated = 0usize;
        let mut next_pending = Vec::with_capacity(state.pending.len() + targets.len());
        for entry in state.pending.iter() {
            if !entry.item.device_id.is_empty() {
                next_pending.push(entry.clone());
                continue;
            }
            migrated += 1;
            if targets.len() == 1 {
                let mut item = entry.item.clone();
                item.device_id = targets[0].clone();
                next_pending.push(Pending::new(item));
            } else {
                let shared_blob = (entry.item.kind == Kind::File)
                    .then(|| entry.item.payload_stem().to_owned());
                for (idx, dev_id) in targets.iter().enumerate() {
                    let mut item = entry.item.clone();
                    if idx > 0 {
                        item.id = new_id();
                    }
                    item.device_id = dev_id.clone();
                    item.blob_id = shared_blob.clone();
                    next_pending.push(Pending::new(item));
                }
            }
        }
        next_pending.sort_by_key(|entry| entry.item.created);
        self.persist(next_pending.iter().map(|entry| &entry.item))?;
        state.pending = next_pending;
        for dev_id in &targets {
            state.bump_generation(dev_id);
        }
        self.ready.notify_all();
        Ok(migrated)
    }

    /// Delete all pending outbox items and unreferenced staged files for a revoked/unpaired phone,
    /// abort any in-flight downloads for that phone, and wake any parked long-polls immediately.
    pub(crate) fn purge_device(&self, device_id: &str) -> Result<usize> {
        let mut state = self.lock();
        let count = state
            .pending
            .iter()
            .filter(|entry| entry.item.device_id == device_id)
            .count();
        self.remove(&mut state, Delivery::Cancelled, |item| {
            item.device_id == device_id
        })?;
        state.device_generations.remove(device_id);
        state.revoked_epoch = state.revoked_epoch.wrapping_add(1);
        self.ready.notify_all();
        Ok(count)
    }

    fn prepare_shared(&self, outgoing: Outgoing, created: u64) -> Result<Item> {
        let id = new_id();
        let (kind, name, mime, text, size) = match outgoing {
            Outgoing::File { path, name, mime } => {
                let size = self.copy_payload(&id, File::open(path)?)?;
                let name = crate::sync::safe_name(&name);
                let mime = if mime.contains('/') && mime.bytes().all(|b| b.is_ascii_graphic()) {
                    mime
                } else {
                    "application/octet-stream".into()
                };
                (Kind::File, Some(name), Some(mime), None, size)
            }
            #[cfg(windows)]
            Outgoing::Png(bytes) => {
                let size = self.copy_payload(&id, bytes.as_slice())?;
                (
                    Kind::File,
                    Some("image.png".into()),
                    Some("image/png".into()),
                    None,
                    size,
                )
            }
            Outgoing::Text(text) | Outgoing::Link(text) if text.len() > INLINE_LIMIT => {
                let size = self.copy_payload(&id, text.as_bytes())?;
                (
                    Kind::File,
                    Some("message.txt".into()),
                    Some("text/plain".into()),
                    None,
                    size,
                )
            }
            Outgoing::Text(text) => (Kind::Text, None, None, Some(text), 0),
            Outgoing::Link(text) => (Kind::Link, None, None, Some(text), 0),
        };
        let size = text.as_ref().map_or(size, |text| text.len() as u64);
        Ok(Item {
            id,
            device_id: String::new(),
            blob_id: None,
            kind,
            name,
            size,
            mime,
            text,
            created,
        })
    }

    #[cfg(test)]
    pub(crate) fn event_waiters(&self) -> usize {
        self.lock().event_devices.len()
    }

    pub(crate) fn event(&self, device: &str, after: Option<u64>, wait: Duration) -> Option<u64> {
        let mut state = self.lock();
        if state.event_devices.len() >= EVENT_LIMIT || state.event_devices.contains(device) {
            return None;
        }
        state.event_devices.insert(device.to_owned());
        let start_revoked = state.revoked_epoch;
        let (mut state, _) = self
            .ready
            .wait_timeout_while(state, wait, |s| {
                after == Some(s.generation_for(device)) && s.revoked_epoch == start_revoked
            })
            .unwrap_or_else(|e| e.into_inner());
        state.event_devices.remove(device);
        Some(state.generation_for(device))
    }

    pub(crate) fn enqueue_for(&self, device_ids: &[String], items: Vec<Outgoing>) -> Result<String> {
        self.enqueue_for_at(device_ids, items, now_secs())
    }

    fn enqueue_for_at(
        &self,
        device_ids: &[String],
        items: Vec<Outgoing>,
        created: u64,
    ) -> Result<String> {
        if items.is_empty() {
            bail!("Nothing to send");
        }
        let mut targets: Vec<String> = Vec::with_capacity(device_ids.len());
        for dev in device_ids {
            if !dev.is_empty() && !targets.contains(dev) {
                targets.push(dev.clone());
            }
        }
        if targets.is_empty() {
            bail!("No target phone selected");
        }
        let mut staged_blobs: Vec<String> = Vec::new();
        let mut prepared = Vec::with_capacity(items.len() * targets.len());
        let result = (|| {
            for item in items {
                let template = self.prepare_shared(item, created)?;
                if template.kind == Kind::File {
                    staged_blobs.push(template.id.clone());
                }
                if targets.len() == 1 {
                    let mut single = template;
                    single.device_id = targets[0].clone();
                    prepared.push(Pending::new(single));
                } else {
                    let shared_blob = (template.kind == Kind::File).then(|| template.id.clone());
                    for (idx, dev_id) in targets.iter().enumerate() {
                        let mut per_dev = template.clone();
                        if idx > 0 {
                            per_dev.id = new_id();
                        }
                        per_dev.device_id = dev_id.clone();
                        per_dev.blob_id = shared_blob.clone();
                        prepared.push(Pending::new(per_dev));
                    }
                }
            }
            let mut state = self.lock();
            let mut ordered: Vec<_> = state
                .pending
                .iter()
                .chain(&prepared)
                .map(|entry| &entry.item)
                .collect();
            ordered.sort_by_key(|item| item.created);
            self.persist(ordered.into_iter())?;
            let id = new_id();
            let tickets = prepared.iter().map(|entry| entry.ticket.clone()).collect();
            state.pending.append(&mut prepared);
            state.pending.sort_by_key(|entry| entry.item.created);
            // Keep current batches and a bounded history for a Shelf status panel still showing one.
            let mut finished = 0;
            let mut i = state.batches.len();
            while i > 0 {
                i -= 1;
                if state.batches[i].progress().state.is_finished() {
                    finished += 1;
                    if finished > 128 {
                        state.batches.remove(i);
                    }
                }
            }
            state.batches.push_back(Batch {
                id: id.clone(),
                tickets,
            });
            for dev_id in &targets {
                state.bump_generation(dev_id);
            }
            self.ready.notify_all();
            staged_blobs.clear();
            Ok(id)
        })();
        for blob in staged_blobs {
            let _ = delete_copy(&self.data_path(&blob));
        }
        result
    }

    fn remove(
        &self,
        state: &mut State,
        delivery: Delivery,
        matches: impl Fn(&Item) -> bool,
    ) -> Result<bool> {
        if !state.pending.iter().any(|entry| matches(&entry.item)) {
            return Ok(false);
        }
        self.persist(
            state
                .pending
                .iter()
                .filter(|entry| !matches(&entry.item))
                .map(|entry| &entry.item),
        )?;
        let mut candidate_stems: Vec<String> = Vec::new();
        state.pending.retain(|entry| {
            if !matches(&entry.item) {
                return true;
            }
            let mut progress = entry.ticket.progress.lock().unwrap();
            progress.0 = delivery;
            if delivery == Delivery::Delivered {
                progress.1 = entry.item.size;
            }
            if entry.item.kind == Kind::File {
                candidate_stems.push(entry.item.payload_stem().to_owned());
            }
            false
        });
        let still_referenced: HashSet<&str> = state
            .pending
            .iter()
            .filter(|entry| entry.item.kind == Kind::File)
            .map(|entry| entry.item.payload_stem())
            .collect();
        let mut deleted_stems = HashSet::new();
        for stem in candidate_stems {
            if !still_referenced.contains(stem.as_str()) && deleted_stems.insert(stem.clone()) {
                let path = self.data_path(&stem);
                if !delete_copy(&path) {
                    state.garbage.push(path);
                }
            }
        }
        Ok(true)
    }

    pub(crate) fn sweep(&self, now: u64) -> Result<()> {
        let mut state = self.lock();
        state.garbage.retain(|path| !delete_copy(path));
        self.remove(&mut state, Delivery::Expired, |item| {
            now >= item.created.saturating_add(TTL)
        })?;
        Ok(())
    }

    pub(crate) fn ack(&self, device_id: &str, id: &str) -> Result<()> {
        self.sweep(now_secs())?;
        self.remove(&mut self.lock(), Delivery::Delivered, |item| {
            item.id == id && item.device_id == device_id
        })?;
        Ok(())
    }

    pub(crate) fn cancel_item(&self, id: &str) -> Result<()> {
        self.sweep(now_secs())?;
        self.remove(&mut self.lock(), Delivery::Cancelled, |item| item.id == id)?;
        Ok(())
    }

    pub(crate) fn progress(&self, id: &str) -> Option<SendProgress> {
        self.lock()
            .batches
            .iter()
            .find(|batch| batch.id == id)
            .map(Batch::progress)
    }

    pub(crate) fn cancel_batch(&self, id: &str) -> Result<bool> {
        self.sweep(now_secs())?;
        let mut state = self.lock();
        let Some(batch) = state.batches.iter().find(|batch| batch.id == id) else {
            return Ok(false);
        };
        let ids: HashSet<_> = batch
            .tickets
            .iter()
            .map(|ticket| ticket.id.clone())
            .collect();
        self.remove(&mut state, Delivery::Cancelled, |item| {
            ids.contains(&item.id)
        })
    }

    pub(crate) fn list(&self, device_id: &str, wait: Duration) -> Result<Listing> {
        self.sweep(now_secs())?;
        let mut state = self.lock();
        let start_revoked = state.revoked_epoch;
        if !wait.is_zero() && !state.has_pending_for(device_id) && state.waiters < POLL_LIMIT {
            state.waiters += 1;
            (state, _) = self
                .ready
                .wait_timeout_while(state, wait, |s| {
                    !s.has_pending_for(device_id) && s.revoked_epoch == start_revoked
                })
                .unwrap_or_else(|e| e.into_inner());
            state.waiters -= 1;
        }
        let mut items = Vec::new();
        let mut tickets = Vec::new();
        for entry in state
            .pending
            .iter()
            .filter(|entry| entry.item.device_id == device_id)
            .take(LIST_LIMIT)
        {
            items.push(entry.item.wire());
            tickets.push((entry.item.kind, entry.item.size, entry.ticket.clone()));
        }
        Ok(Listing {
            v: 1,
            items,
            tickets,
        })
    }

    #[cfg(test)]
    pub(crate) fn waiters(&self) -> usize {
        self.lock().waiters
    }

    pub(crate) fn summaries(&self) -> Result<Vec<Summary>> {
        self.sweep(now_secs())?;
        Ok(self
            .lock()
            .pending
            .iter()
            .map(|entry| {
                let (delivery, bytes) = *entry.ticket.progress.lock().unwrap();
                Summary {
                    id: entry.item.id.clone(),
                    device_id: entry.item.device_id.clone(),
                    kind: entry.item.kind,
                    name: entry.item.name.clone(),
                    size: entry.item.size,
                    bytes_served: (delivery == Delivery::Sending).then_some(bytes),
                    created: entry.item.created,
                }
            })
            .collect())
    }

    pub(crate) fn download(&self, device_id: &str, id: &str, range: Option<&str>) -> Result<Download> {
        self.sweep(now_secs())?;
        let state = self.lock();
        let Some(entry) = state
            .pending
            .iter()
            .find(|entry| entry.item.id == id && entry.item.device_id == device_id)
        else {
            return Ok(Download::Missing);
        };
        let size = entry.item.size;
        let offset = match range {
            None => 0,
            Some(header) => match header
                .strip_prefix("bytes=")
                .and_then(|s| s.strip_suffix('-'))
            {
                Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                    match n.parse::<u64>() {
                        Ok(n) if n < size => n,
                        _ => return Ok(Download::Unsatisfiable(size)),
                    }
                }
                _ => return Ok(Download::Unsatisfiable(size)),
            },
        };
        let reader: Box<dyn Read + Send> = if entry.item.kind == Kind::File {
            let mut file = match File::open(self.data_path(entry.item.payload_stem())) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Download::Missing),
                Err(err) => return Err(err.into()),
            };
            file.seek(SeekFrom::Start(offset))?;
            Box::new(file.take(size - offset))
        } else {
            let mut text = Cursor::new(entry.item.text.clone().unwrap_or_default().into_bytes());
            text.set_position(offset);
            Box::new(text)
        };
        let ticket = entry.ticket.clone();
        let mime = entry
            .item
            .mime
            .clone()
            .unwrap_or_else(|| "text/plain; charset=utf-8".into());
        drop(state);
        ticket.served(offset);
        let body = DownloadReader {
            reader,
            ticket,
            offset,
        };
        Ok(Download::Body {
            body,
            size,
            offset,
            mime,
        })
    }
}

pub(crate) struct DownloadReader {
    reader: Box<dyn Read + Send>,
    ticket: Arc<Ticket>,
    offset: u64,
}

impl Read for DownloadReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let delivery = self.ticket.progress.lock().unwrap().0;
        if matches!(delivery, Delivery::Cancelled | Delivery::Expired) {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Phone send ended",
            ));
        }
        let n = self.reader.read(buf)?;
        self.offset += n as u64;
        self.ticket.served(self.offset);
        Ok(n)
    }
}

pub(crate) enum Download {
    Missing,
    Unsatisfiable(u64),
    Body {
        body: DownloadReader,
        size: u64,
        offset: u64,
        mime: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{thread, time::Instant};

    fn file(path: &Path, name: &str) -> Outgoing {
        Outgoing::File {
            path: path.to_owned(),
            name: name.into(),
            mime: "image/jpeg".into(),
        }
    }

    fn dev(id: &str) -> Vec<String> {
        vec![id.to_owned()]
    }

    #[test]
    fn copies_survive_source_deletion_and_restart_and_expire_at_seven_days() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shelf-file");
        fs::write(&path, b"photo").unwrap();
        let created = now_secs();
        let outbox = Outbox::open(dir.path()).unwrap();
        outbox
            .enqueue_for_at(&dev("dev-a"), vec![file(&path, "photo.jpg")], created)
            .unwrap();
        let id = outbox.list("dev-a", Duration::ZERO).unwrap().items[0]
            .id
            .clone();
        let copy = outbox.data_path(&id);
        fs::remove_file(path).unwrap();
        drop(outbox);

        // Simulate a crash after a payload copy but before its manifest commit.
        let orphan = copy.with_file_name(format!("{}.data", "0".repeat(32)));
        fs::write(&orphan, b"orphan").unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        assert!(!orphan.exists());
        outbox.sweep(created + TTL - 1).unwrap();
        let Download::Body { mut body, .. } = outbox.download("dev-a", &id, None).unwrap() else {
            panic!("queued copy should survive");
        };
        let mut bytes = Vec::new();
        body.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"photo");
        drop(body);
        outbox.sweep(created + TTL).unwrap();
        assert!(!copy.exists());
        assert!(matches!(
            outbox.download("dev-a", &id, None).unwrap(),
            Download::Missing
        ));
        assert!(Outbox::open(dir.path())
            .unwrap()
            .list("dev-a", Duration::ZERO)
            .unwrap()
            .items
            .is_empty());
    }

    #[test]
    fn cancellation_ack_and_expiry_are_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shelf-file");
        fs::write(&path, b"photo").unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        let batch = outbox
            .enqueue_for(&dev("dev-a"), vec![file(&path, "a.jpg"), file(&path, "b.jpg")])
            .unwrap();
        let list = outbox.list("dev-a", Duration::ZERO).unwrap();
        let [a, b] = list.items.as_slice() else {
            panic!("two items expected")
        };
        outbox.ack("dev-a", &a.id).unwrap();
        outbox.ack("dev-a", &a.id).unwrap();
        assert!(!outbox.data_path(&a.id).exists());
        assert_eq!(outbox.progress(&batch).unwrap().items_done, 1);
        assert_eq!(outbox.progress(&batch).unwrap().state, SendState::Queued);
        let Download::Body { mut body, .. } = outbox.download("dev-a", &b.id, None).unwrap() else {
            panic!("queued copy should be readable");
        };
        let mut first_byte = [0; 1];
        body.read_exact(&mut first_byte).unwrap();
        assert!(outbox.cancel_batch(&batch).unwrap());
        assert!(!outbox.cancel_batch(&batch).unwrap());
        assert_eq!(
            body.read(&mut first_byte).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        drop(body);
        outbox.sweep(now_secs()).unwrap();
        assert!(!outbox.data_path(&b.id).exists());
        outbox.ack("dev-a", &b.id).unwrap();
        assert_eq!(outbox.progress(&batch).unwrap().state, SendState::Cancelled);
        assert!(matches!(
            outbox.download("dev-a", &b.id, None).unwrap(),
            Download::Missing
        ));

        let now = now_secs();
        let batch = outbox
            .enqueue_for_at(&dev("dev-a"), vec![Outgoing::Text("test".into())], now)
            .unwrap();
        outbox.sweep(now + TTL).unwrap();
        assert_eq!(outbox.progress(&batch).unwrap().state, SendState::Expired);
    }

    #[test]
    fn enqueue_is_all_or_nothing_if_a_file_disappears() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shelf-file");
        fs::write(&path, b"photo").unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        assert!(outbox
            .enqueue_for(
                &dev("dev-a"),
                vec![
                    file(&path, "ok.jpg"),
                    file(&dir.path().join("missing"), "gone.jpg")
                ],
            )
            .is_err());
        assert_eq!(fs::read_dir(&outbox.dir).unwrap().count(), 0);
        assert!(outbox.list("dev-a", Duration::ZERO).unwrap().items.is_empty());
    }

    #[test]
    fn wire_shape_order_limit_and_utf8_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source");
        fs::write(&path, b"123").unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        let now = now_secs();
        outbox
            .enqueue_for_at(
                &dev("dev-a"),
                vec![
                    Outgoing::Text("å🙂".into()),
                    Outgoing::Link("https://example.com".into()),
                ],
                now,
            )
            .unwrap();
        outbox
            .enqueue_for_at(&dev("dev-a"), vec![file(&path, "a/with\\bad\tname.jpg")], now - 1)
            .unwrap();
        let large = "å".repeat(INLINE_LIMIT / 2 + 1);
        outbox
            .enqueue_for_at(&dev("dev-a"), vec![Outgoing::Text(large.clone())], now)
            .unwrap();
        let listing = outbox.list("dev-a", Duration::ZERO).unwrap();
        let [photo, text, link, message] = listing.items.as_slice() else {
            panic!("four items expected")
        };
        assert!(listing.items.iter().all(|p| valid_id(&p.id)));
        assert_eq!(
            serde_json::to_value(&listing).unwrap(),
            json!({
                "v": 1, "items": [
                    {"id": photo.id, "kind": "file", "name": "bad_name.jpg", "size": 3, "mime": "image/jpeg", "text": null, "created": now - 1},
                    {"id": text.id, "kind": "text", "name": null, "size": 6, "mime": null, "text": "å🙂", "created": now},
                    {"id": link.id, "kind": "link", "name": null, "size": 19, "mime": null, "text": "https://example.com", "created": now},
                    {"id": message.id, "kind": "file", "name": "message.txt", "size": large.len(), "mime": "text/plain", "text": null, "created": now}
                ]
            })
        );
        assert_eq!(
            fs::read(outbox.data_path(&message.id)).unwrap(),
            large.as_bytes()
        );
        outbox
            .enqueue_for_at(
                &dev("dev-a"),
                (0..100).map(|i| Outgoing::Text(i.to_string())).collect(),
                now,
            )
            .unwrap();
        let listing = outbox.list("dev-a", Duration::ZERO).unwrap();
        assert_eq!(listing.items.len(), 100);
        assert_eq!(
            listing.items.last().unwrap().text.as_deref(),
            Some("95")
        );
    }

    #[test]
    fn phone_presence_uses_last_authenticated_checkin() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();
        assert_eq!(outbox.phone_at(100), None);
        outbox.record_seen(100);
        assert_eq!(outbox.phone_at(189), Some(true));
        assert_eq!(outbox.phone_at(190), Some(false));
        outbox.record_seen(220);
        assert_eq!(outbox.phone_at(220), Some(true));
        assert_eq!(Outbox::open(dir.path()).unwrap().phone_at(220), Some(false));
    }

    #[test]
    fn empty_poll_times_out_and_enqueue_wakes_a_waiter() {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Arc::new(Outbox::open(dir.path()).unwrap());
        let wait = Duration::from_millis(45);
        let start = Instant::now();
        assert!(outbox.list("dev-a", wait).unwrap().items.is_empty());
        assert!(start.elapsed() >= wait);

        let thread = {
            let outbox = outbox.clone();
            thread::spawn(move || outbox.list("dev-a", Duration::from_secs(5)).unwrap())
        };
        let start = Instant::now();
        while outbox.waiters() != 1 {
            assert!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(5));
        }
        // Enqueue for another device must NOT wake dev-a's list or give it dev-b's item.
        outbox
            .enqueue_for(&dev("dev-b"), vec![Outgoing::Text("for-b".into())])
            .unwrap();
        outbox
            .enqueue_for(&dev("dev-a"), vec![Outgoing::Text("wake".into())])
            .unwrap();
        let listing = thread.join().unwrap();
        assert_eq!(listing.items.len(), 1);
        assert_eq!(listing.items[0].text.as_deref(), Some("wake"));
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(outbox.waiters(), 0);
    }

    #[test]
    fn per_device_isolation_fanout_and_purge_on_unpair() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.bin");
        fs::write(&path, b"fanout-bytes").unwrap();
        let outbox = Outbox::open(dir.path()).unwrap();

        let targets = vec!["dev-a".to_string(), "dev-b".to_string()];
        let batch = outbox
            .enqueue_for(&targets, vec![file(&path, "shared.bin")])
            .unwrap();

        let list_a = outbox.list("dev-a", Duration::ZERO).unwrap();
        let list_b = outbox.list("dev-b", Duration::ZERO).unwrap();
        assert_eq!(list_a.items.len(), 1);
        assert_eq!(list_b.items.len(), 1);
        let id_a = list_a.items[0].id.clone();
        let id_b = list_b.items[0].id.clone();
        assert_ne!(id_a, id_b);

        // Only ONE .data blob should exist on disk for both phones.
        let data_files: Vec<_> = fs::read_dir(&outbox.dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".data"))
            .collect();
        assert_eq!(data_files.len(), 1);

        // Phone A cannot download or ack Phone B's item.
        assert!(matches!(
            outbox.download("dev-a", &id_b, None).unwrap(),
            Download::Missing
        ));
        outbox.ack("dev-a", &id_b).unwrap();
        assert_eq!(outbox.list("dev-b", Duration::ZERO).unwrap().items.len(), 1);

        // Phone A acks its own item: blob must STAY on disk for Phone B.
        outbox.ack("dev-a", &id_a).unwrap();
        assert!(outbox.list("dev-a", Duration::ZERO).unwrap().items.is_empty());
        assert_eq!(outbox.progress(&batch).unwrap().items_done, 1);
        assert_eq!(outbox.progress(&batch).unwrap().state, SendState::Queued);

        let Download::Body { mut body, .. } = outbox.download("dev-b", &id_b, None).unwrap() else {
            panic!("Phone B should still be able to download shared blob after Phone A acks");
        };
        let mut got = Vec::new();
        body.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"fanout-bytes");
        drop(body);

        // Unpairing/purging Phone B deletes its item and removes the shared .data blob.
        assert_eq!(outbox.purge_device("dev-b").unwrap(), 1);
        assert!(outbox.list("dev-b", Duration::ZERO).unwrap().items.is_empty());
        let data_files_after: Vec<_> = fs::read_dir(&outbox.dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".data"))
            .collect();
        assert!(data_files_after.is_empty());
    }

    #[test]
    fn migrates_legacy_unassigned_items_for_zero_one_and_multiple_phones() {
        let now = now_secs();
        let legacy_id = "1".repeat(32);
        let write_legacy = |root: &Path| {
            let dir = root.join("outbox");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(format!("{legacy_id}.data")), b"legacy-payload").unwrap();
            let manifest = json!([{
                "id": legacy_id,
                "kind": "file",
                "name": "old.bin",
                "size": 14,
                "mime": "application/octet-stream",
                "text": null,
                "created": now
            }]);
            fs::write(dir.join("queue.json"), manifest.to_string()).unwrap();
        };

        // Case 0: zero paired phones -> deletes legacy item and staged file so nothing leaks.
        {
            let dir = tempfile::tempdir().unwrap();
            write_legacy(dir.path());
            let outbox = Outbox::open(dir.path()).unwrap();
            assert_eq!(outbox.migrate_legacy_items(&[]).unwrap(), 1);
            assert!(outbox.summaries().unwrap().is_empty());
            assert!(!outbox.data_path(&legacy_id).exists());
        }

        // Case 1: one paired phone -> assigns in place keeping original ID and blob.
        {
            let dir = tempfile::tempdir().unwrap();
            write_legacy(dir.path());
            let outbox = Outbox::open(dir.path()).unwrap();
            assert_eq!(outbox.migrate_legacy_items(&dev("dev-only")).unwrap(), 1);
            let list = outbox.list("dev-only", Duration::ZERO).unwrap();
            assert_eq!(list.items.len(), 1);
            assert_eq!(list.items[0].id, legacy_id);
            let Download::Body { mut body, .. } =
                outbox.download("dev-only", &legacy_id, None).unwrap()
            else {
                panic!("migrated item should be downloadable");
            };
            let mut got = Vec::new();
            body.read_to_end(&mut got).unwrap();
            assert_eq!(got, b"legacy-payload");
        }

        // Case 2: multiple paired phones -> fans out to all phones sharing the original blob.
        {
            let dir = tempfile::tempdir().unwrap();
            write_legacy(dir.path());
            let outbox = Outbox::open(dir.path()).unwrap();
            let ids = vec!["dev-1".to_string(), "dev-2".to_string()];
            assert_eq!(outbox.migrate_legacy_items(&ids).unwrap(), 1);
            let l1 = outbox.list("dev-1", Duration::ZERO).unwrap();
            let l2 = outbox.list("dev-2", Duration::ZERO).unwrap();
            assert_eq!(l1.items.len(), 1);
            assert_eq!(l2.items.len(), 1);
            assert_ne!(l1.items[0].id, l2.items[0].id);
            outbox.ack("dev-1", &l1.items[0].id).unwrap();
            let Download::Body { mut body, .. } =
                outbox.download("dev-2", &l2.items[0].id, None).unwrap()
            else {
                panic!("second phone should still download after first acks");
            };
            let mut got = Vec::new();
            body.read_to_end(&mut got).unwrap();
            assert_eq!(got, b"legacy-payload");
            drop(body);
            outbox.ack("dev-2", &l2.items[0].id).unwrap();
            assert!(!outbox.data_path(&legacy_id).exists());
        }
    }
}
