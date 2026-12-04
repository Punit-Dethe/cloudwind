//! Sending from this PC to LocalSend peers: peer registry, subnet scan and upload jobs.
//!
//! Every outgoing HTTPS connection presents this device's LocalSend certificate and pins the
//! peer's certificate to the fingerprint it was discovered with, so a different device at the
//! same address cannot receive the files.

mod registry;
mod scan;

pub use registry::{Peer, PeerRegistry, RegistryConfig};
pub use scan::ScanConfig;

use crate::{
    identity::Identity,
    protocol::{safe_name, MAX_INLINE_BYTES},
    DeviceInfo,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    error::Error as _,
    fmt, fs,
    io::{self, Read},
    net::Ipv4Addr,
    path::PathBuf,
    str::FromStr,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
        mpsc::{self, RecvTimeoutError},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const API: &str = "/api/localsend/v2";
const FINISHED_JOBS_KEPT: usize = 64;

/// Session id and upload token per accepted file id.
type Accepted = (String, BTreeMap<String, String>);

/// One thing to send. Files go as uploads; text goes as a LocalSend message when it is the only
/// item (and at most 16 KiB), otherwise as a `.txt` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutgoingItem {
    File {
        /// Read locally; never sent to the peer.
        path: PathBuf,
        /// Name shown to the receiver. Directory components are stripped. Empty: use the path's
        /// file name.
        name: String,
        /// MIME type, e.g. `image/jpeg`. Empty: `application/octet-stream`.
        mime: String,
    },
    /// File contents already held in memory, such as a dropped bitmap encoded as PNG.
    Bytes {
        bytes: Arc<[u8]>,
        name: String,
        mime: String,
    },
    Text(String),
}

/// Identifies one outgoing transfer. Formats as and parses from a decimal string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SendId(pub u64);

impl fmt::Display for SendId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for SendId {
    type Err = std::num::ParseIntError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.parse().map(Self)
    }
}

/// Mirrors `cloudwind_shelf_core::SendState`, plus [`SendState::NeedsPin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendState {
    /// Reading and hashing local files; the peer has not been contacted.
    Pending,
    /// Offer sent; waiting for the receiver to accept.
    AwaitingAccept,
    /// The receiver requires a PIN (or the last one was wrong). Call [`Sender::provide_pin`].
    NeedsPin,
    Sending,
    Done,
    /// The receiver declined.
    Rejected,
    Cancelled,
    Failed(String),
}

impl SendState {
    pub fn is_finished(&self) -> bool {
        matches!(
            self,
            Self::Done | Self::Rejected | Self::Cancelled | Self::Failed(_)
        )
    }
}

/// Mirrors `cloudwind_shelf_core::SendProgress`. Totals cover the files the receiver accepted
/// once it has answered, and every offered item before that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendProgress {
    pub state: SendState,
    pub bytes_sent: u64,
    pub bytes_total: u64,
    pub items_done: u32,
    pub items_total: u32,
}

#[derive(Debug, Clone)]
pub struct SenderConfig {
    /// Concurrent `/upload` requests per transfer.
    pub parallel_uploads: usize,
    pub connect_timeout: Duration,
    /// How long the receiver may take to accept or reject an offer.
    pub accept_timeout: Duration,
    /// How long a transfer waits in [`SendState::NeedsPin`].
    pub pin_timeout: Duration,
    /// Per read/write while uploading, and for the receiver's final upload response.
    pub io_timeout: Duration,
    pub scan: ScanConfig,
    /// Testing aid: pause after each uploaded chunk.
    #[doc(hidden)]
    pub upload_chunk_delay: Duration,
}

impl Default for SenderConfig {
    fn default() -> Self {
        Self {
            parallel_uploads: 2,
            connect_timeout: Duration::from_secs(5),
            accept_timeout: Duration::from_secs(5 * 60),
            pin_timeout: Duration::from_secs(5 * 60),
            io_timeout: Duration::from_secs(60),
            scan: ScanConfig::default(),
            upload_chunk_delay: Duration::ZERO,
        }
    }
}

/// Handle for discovery and outgoing transfers. Cheap to clone; obtain it from
/// [`crate::Receiver::sender`] so it shares the receiver's identity and peer list.
#[derive(Clone)]
pub struct Sender(Arc<Shared>);

pub(crate) struct Shared {
    identity: Arc<Identity>,
    device: DeviceInfo,
    bind: Ipv4Addr,
    registry: Arc<PeerRegistry>,
    config: SenderConfig,
    jobs: Mutex<Jobs>,
    scanning: AtomicBool,
}

#[derive(Default)]
struct Jobs {
    next: u64,
    jobs: HashMap<u64, Arc<Job>>,
}

impl Sender {
    pub(crate) fn new(
        identity: Arc<Identity>,
        device: DeviceInfo,
        bind: Ipv4Addr,
        registry: Arc<PeerRegistry>,
        config: SenderConfig,
    ) -> Self {
        Self(Arc::new(Shared {
            identity,
            device,
            bind,
            registry,
            config,
            jobs: Mutex::default(),
            scanning: AtomicBool::new(false),
        }))
    }

    pub fn registry(&self) -> &Arc<PeerRegistry> {
        &self.0.registry
    }

    /// Shortcut for `registry().peers()`.
    pub fn peers(&self) -> Vec<Peer> {
        self.0.registry.peers()
    }

    /// Shortcut for `registry().subscribe()`.
    pub fn subscribe(&self) -> mpsc::Receiver<()> {
        self.0.registry.subscribe()
    }

    /// Start a background subnet scan with the configured settings. Returns `false` if a scan
    /// is already running. Results arrive through the registry and its change notifications.
    pub fn scan_now(&self) -> bool {
        if self.0.scanning.swap(true, Relaxed) {
            return false;
        }
        let shared = self.0.clone();
        let spawned = thread::Builder::new()
            .name("localsend-scan-main".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                scan::run(&shared, &shared.config.scan);
                shared.scanning.store(false, Relaxed);
            });
        if spawned.is_err() {
            self.0.scanning.store(false, Relaxed);
        }
        spawned.is_ok()
    }

    /// Blocking scan with explicit settings. Returns how many peers answered.
    pub fn scan(&self, config: &ScanConfig) -> usize {
        scan::run(&self.0, config)
    }

    /// Send to a peer from the registry by fingerprint.
    pub fn send_to(&self, fingerprint: &str, items: Vec<OutgoingItem>) -> Option<SendId> {
        let peer = self.0.registry.get(fingerprint)?;
        Some(self.send(&peer, items))
    }

    /// Start a transfer on a background thread. Poll [`Self::progress`].
    pub fn send(&self, peer: &Peer, items: Vec<OutgoingItem>) -> SendId {
        let (pin_tx, pins) = mpsc::channel();
        let job = {
            let mut jobs = self.0.lock_jobs();
            jobs.next += 1;
            let job = Arc::new(Job {
                id: jobs.next,
                peer: peer.clone(),
                state: Mutex::new(SendState::Pending),
                bytes_sent: AtomicU64::new(0),
                bytes_total: AtomicU64::new(0),
                items_done: AtomicU32::new(0),
                items_total: AtomicU32::new(items.len().try_into().unwrap_or(u32::MAX)),
                cancelled: AtomicBool::new(false),
                pin: Mutex::new(pin_tx),
                finished_at: Mutex::new(None),
            });
            prune_jobs(&mut jobs.jobs);
            jobs.jobs.insert(job.id, job.clone());
            job
        };
        let id = SendId(job.id);
        let shared = self.0.clone();
        let spawned = thread::Builder::new()
            .name("localsend-send".into())
            .stack_size(512 * 1024)
            .spawn({
                let job = job.clone();
                move || {
                    let state = Transfer {
                        shared: &shared,
                        job: &job,
                        pins: Mutex::new(pins),
                    }
                    .run(items);
                    job.finish(state);
                }
            });
        if let Err(err) = spawned {
            job.finish(SendState::Failed(format!(
                "Could not start the transfer: {err}"
            )));
        }
        id
    }

    pub fn progress(&self, id: SendId) -> Option<SendProgress> {
        let job = self.0.lock_jobs().jobs.get(&id.0).cloned()?;
        Some(job.progress())
    }

    /// Answer [`SendState::NeedsPin`]. Returns `false` if the transfer is not waiting for a PIN.
    pub fn provide_pin(&self, id: SendId, pin: impl Into<String>) -> bool {
        let Some(job) = self.0.lock_jobs().jobs.get(&id.0).cloned() else {
            return false;
        };
        if *job.lock_state() != SendState::NeedsPin {
            return false;
        }
        let sent = job
            .pin
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .send(pin.into())
            .is_ok();
        sent
    }

    /// Cancel a running transfer. The state becomes `Cancelled` immediately; the receiver is
    /// told in the background. Returns `false` if the transfer is unknown or already finished.
    pub fn cancel(&self, id: SendId) -> bool {
        let Some(job) = self.0.lock_jobs().jobs.get(&id.0).cloned() else {
            return false;
        };
        let previous = {
            let mut state = job.lock_state();
            if state.is_finished() {
                return false;
            }
            std::mem::replace(&mut *state, SendState::Cancelled)
        };
        job.cancelled.store(true, Relaxed);
        *job.finished_at
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = Some(Instant::now());
        if previous == SendState::AwaitingAccept {
            // The offer has no session id yet. LocalSend receivers that support it drop the
            // pending prompt when the authenticated sender cancels without one.
            let shared = self.0.clone();
            let _ = thread::Builder::new()
                .name("localsend-cancel".into())
                .stack_size(256 * 1024)
                .spawn(move || shared.post_cancel(&job.peer, None));
        }
        true
    }
}

impl Shared {
    fn lock_jobs(&self) -> std::sync::MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn agent(&self, peer: &Peer, read_timeout: Duration) -> Result<ureq::Agent, SendState> {
        let tls = self
            .identity
            .client_config(peer.fingerprint.clone())
            .map_err(|err| SendState::Failed(format!("TLS setup failed: {err}")))?;
        Ok(ureq::AgentBuilder::new()
            .try_proxy_from_env(false)
            .redirects(0)
            .max_idle_connections(0)
            .timeout_connect(self.config.connect_timeout)
            .timeout_read(read_timeout)
            .timeout_write(self.config.io_timeout)
            .tls_config(tls)
            .build())
    }

    fn post_cancel(&self, peer: &Peer, session: Option<&str>) {
        let Ok(agent) = self.agent(peer, Duration::from_secs(3)) else {
            return;
        };
        let query = session
            .map(|id| {
                form_urlencoded::Serializer::new(String::from("?"))
                    .append_pair("sessionId", id)
                    .finish()
            })
            .unwrap_or_default();
        let _ = agent
            .post(&format!("https://{}{API}/cancel{query}", peer.addr))
            .send_bytes(&[]);
    }
}

fn prune_jobs(jobs: &mut HashMap<u64, Arc<Job>>) {
    let mut finished: Vec<(Instant, u64)> = jobs
        .values()
        .filter_map(|job| {
            let at = *job
                .finished_at
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            at.map(|at| (at, job.id))
        })
        .collect();
    if finished.len() < FINISHED_JOBS_KEPT {
        return;
    }
    finished.sort();
    for (_, id) in &finished[..finished.len() + 1 - FINISHED_JOBS_KEPT] {
        jobs.remove(id);
    }
}

struct Job {
    id: u64,
    peer: Peer,
    state: Mutex<SendState>,
    bytes_sent: AtomicU64,
    bytes_total: AtomicU64,
    items_done: AtomicU32,
    items_total: AtomicU32,
    cancelled: AtomicBool,
    pin: Mutex<mpsc::Sender<String>>,
    finished_at: Mutex<Option<Instant>>,
}

impl Job {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, SendState> {
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn set(&self, next: SendState) {
        let mut state = self.lock_state();
        if !state.is_finished() {
            *state = next;
        }
    }

    fn finish(&self, next: SendState) {
        let mut state = self.lock_state();
        if !state.is_finished() {
            *state = next;
            *self
                .finished_at
                .lock()
                .unwrap_or_else(|err| err.into_inner()) = Some(Instant::now());
        }
    }

    fn progress(&self) -> SendProgress {
        SendProgress {
            state: self.lock_state().clone(),
            bytes_sent: self.bytes_sent.load(Relaxed),
            bytes_total: self.bytes_total.load(Relaxed),
            items_done: self.items_done.load(Relaxed),
            items_total: self.items_total.load(Relaxed),
        }
    }

    fn cancelled(&self) -> bool {
        self.cancelled.load(Relaxed)
    }
}

enum Source {
    File(PathBuf),
    Bytes(Arc<[u8]>),
}

struct Outgoing {
    id: String,
    name: String,
    mime: String,
    size: u64,
    sha256: String,
    preview: Option<String>,
    source: Source,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FileDto<'a> {
    id: &'a str,
    file_name: &'a str,
    size: u64,
    file_type: &'a str,
    sha256: &'a str,
    preview: Option<&'a str>,
}

#[derive(Serialize)]
struct PrepareRequest<'a> {
    info: &'a DeviceInfo,
    files: BTreeMap<&'a str, FileDto<'a>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrepareResponse {
    session_id: String,
    files: BTreeMap<String, String>,
}

struct Transfer<'a> {
    shared: &'a Shared,
    job: &'a Job,
    pins: Mutex<mpsc::Receiver<String>>,
}

impl Transfer<'_> {
    fn run(&self, items: Vec<OutgoingItem>) -> SendState {
        if items.is_empty() {
            return SendState::Failed("Nothing to send".into());
        }
        let files = match self.prepare_items(items) {
            Ok(files) => files,
            Err(state) => return state,
        };
        let (session, accepted) = match self.offer(&files) {
            Ok(Some(answer)) => answer,
            Ok(None) => {
                self.job.items_done.store(files.len() as u32, Relaxed);
                return SendState::Done;
            }
            Err(state) => return state,
        };
        let accepted: Vec<_> = files
            .into_iter()
            .filter_map(|file| accepted.get(&file.id).cloned().map(|token| (file, token)))
            .collect();
        self.job.items_total.store(accepted.len() as u32, Relaxed);
        self.job
            .bytes_total
            .store(accepted.iter().map(|(file, _)| file.size).sum(), Relaxed);
        self.job.set(SendState::Sending);
        let result = self.upload_all(&session, accepted);
        if self.job.cancelled() || result != SendState::Done {
            self.shared.post_cancel(&self.job.peer, Some(&session));
        }
        result
    }

    fn prepare_items(&self, items: Vec<OutgoingItem>) -> Result<Vec<Outgoing>, SendState> {
        let single = items.len() == 1;
        let mut total = 0u64;
        let mut sources = Vec::with_capacity(items.len());
        for item in &items {
            if let OutgoingItem::File { path, .. } = item {
                let meta = fs::metadata(path).map_err(|err| {
                    SendState::Failed(format!("Cannot read {}: {err}", display_name(path)))
                })?;
                if !meta.is_file() {
                    return Err(SendState::Failed(format!(
                        "{} is not a file",
                        display_name(path)
                    )));
                }
                total += meta.len();
            }
        }
        self.job.bytes_total.store(total, Relaxed);
        let mut names = HashMap::<String, u32>::new();
        for item in items {
            if self.job.cancelled() {
                return Err(SendState::Cancelled);
            }
            let id = random_id().map_err(|err| SendState::Failed(err.to_string()))?;
            let outgoing = match item {
                OutgoingItem::File { path, name, mime } => {
                    let name = if name.trim().is_empty() {
                        path.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    } else {
                        name
                    };
                    let (size, sha256) = self.hash_file(&path)?;
                    Outgoing {
                        id,
                        name: safe_name(&name),
                        mime: if mime.trim().is_empty() {
                            "application/octet-stream".into()
                        } else {
                            mime
                        },
                        size,
                        sha256,
                        preview: None,
                        source: Source::File(path),
                    }
                }
                OutgoingItem::Bytes { bytes, name, mime } => {
                    let size = bytes.len() as u64;
                    self.job.bytes_total.fetch_add(size, Relaxed);
                    Outgoing {
                        id,
                        name: safe_name(&name),
                        mime,
                        size,
                        sha256: format!("{:x}", Sha256::digest(&bytes)),
                        preview: None,
                        source: Source::Bytes(bytes),
                    }
                }
                OutgoingItem::Text(text) => {
                    let bytes: Arc<[u8]> = text.as_bytes().into();
                    let inline = single && bytes.len() <= MAX_INLINE_BYTES;
                    self.job
                        .bytes_total
                        .fetch_add(if inline { 0 } else { bytes.len() as u64 }, Relaxed);
                    let count = names.entry("message".into()).or_default();
                    *count += 1;
                    Outgoing {
                        id,
                        name: if *count == 1 {
                            "message.txt".into()
                        } else {
                            format!("message ({count}).txt")
                        },
                        // LocalSend's own message type; see docs/LOCALSEND_NOTES.md.
                        mime: if inline { "text" } else { "text/plain" }.into(),
                        size: bytes.len() as u64,
                        sha256: format!("{:x}", Sha256::digest(&bytes)),
                        preview: inline.then_some(text),
                        source: Source::Bytes(bytes),
                    }
                }
            };
            sources.push(outgoing);
        }
        Ok(sources)
    }

    fn hash_file(&self, path: &std::path::Path) -> Result<(u64, String), SendState> {
        let failed = |err: io::Error| {
            SendState::Failed(format!("Cannot read {}: {err}", display_name(path)))
        };
        let mut file = fs::File::open(path).map_err(failed)?;
        let mut sha = Sha256::new();
        let mut size = 0u64;
        let mut buf = vec![0; 64 * 1024];
        loop {
            if self.job.cancelled() {
                return Err(SendState::Cancelled);
            }
            let count = file.read(&mut buf).map_err(failed)?;
            if count == 0 {
                break;
            }
            size += count as u64;
            sha.update(&buf[..count]);
        }
        Ok((size, format!("{:x}", sha.finalize())))
    }

    /// `Ok(None)`: the receiver needs no uploads (message delivered or nothing selected).
    fn offer(&self, files: &[Outgoing]) -> Result<Option<Accepted>, SendState> {
        let body = serde_json::to_vec(&PrepareRequest {
            info: &self.shared.device,
            files: files
                .iter()
                .map(|file| {
                    (
                        file.id.as_str(),
                        FileDto {
                            id: &file.id,
                            file_name: &file.name,
                            size: file.size,
                            file_type: &file.mime,
                            sha256: &file.sha256,
                            preview: file.preview.as_deref(),
                        },
                    )
                })
                .collect(),
        })
        .map_err(|err| SendState::Failed(err.to_string()))?;
        let agent = self
            .shared
            .agent(&self.job.peer, self.shared.config.accept_timeout)?;
        let peer = &self.job.peer;
        let mut pin: Option<String> = None;
        loop {
            if self.job.cancelled() {
                return Err(SendState::Cancelled);
            }
            self.job.set(SendState::AwaitingAccept);
            let query = pin
                .as_ref()
                .map(|pin| {
                    form_urlencoded::Serializer::new(String::from("?"))
                        .append_pair("pin", pin)
                        .finish()
                })
                .unwrap_or_default();
            let result = agent
                .post(&format!("https://{}{API}/prepare-upload{query}", peer.addr))
                .set("Content-Type", "application/json")
                .send_bytes(&body);
            if !matches!(result, Err(ureq::Error::Transport(_))) {
                self.shared.registry.touch(&peer.fingerprint);
            }
            let cancelled = self.job.cancelled();
            match result {
                Ok(response) if response.status() == 204 => {
                    return if cancelled {
                        Err(SendState::Cancelled)
                    } else {
                        Ok(None)
                    };
                }
                Ok(response) => {
                    let body = read_limited(response, 1024 * 1024).ok_or_else(|| {
                        SendState::Failed(format!("{} sent an unreadable answer", peer.alias))
                    })?;
                    let answer: PrepareResponse = serde_json::from_slice(&body).map_err(|_| {
                        SendState::Failed(format!("{} sent an invalid answer", peer.alias))
                    })?;
                    if cancelled {
                        self.shared.post_cancel(peer, Some(&answer.session_id));
                        return Err(SendState::Cancelled);
                    }
                    if answer.files.is_empty() {
                        return Ok(None);
                    }
                    return Ok(Some((answer.session_id, answer.files)));
                }
                Err(_) if cancelled => return Err(SendState::Cancelled),
                Err(ureq::Error::Status(401, _)) => {
                    self.job.set(SendState::NeedsPin);
                    pin = Some(self.wait_for_pin()?);
                }
                Err(ureq::Error::Status(403, _)) => return Err(SendState::Rejected),
                Err(err) => return Err(describe(err, peer, Phase::Offer)),
            }
        }
    }

    fn wait_for_pin(&self) -> Result<String, SendState> {
        let deadline = Instant::now() + self.shared.config.pin_timeout;
        loop {
            if self.job.cancelled() {
                return Err(SendState::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(SendState::Failed(format!(
                    "{} requires a PIN and none was entered",
                    self.job.peer.alias
                )));
            }
            match self
                .pins
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .recv_timeout(remaining.min(Duration::from_millis(100)))
            {
                Ok(pin) => return Ok(pin),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(SendState::Cancelled),
            }
        }
    }

    fn upload_all(&self, session: &str, files: Vec<(Outgoing, String)>) -> SendState {
        let queue = Mutex::new(VecDeque::from(files));
        let failure = Mutex::new(None::<SendState>);
        let abort = AtomicBool::new(false);
        let agent = match self
            .shared
            .agent(&self.job.peer, self.shared.config.io_timeout)
        {
            Ok(agent) => agent,
            Err(state) => return state,
        };
        let workers = self.shared.config.parallel_uploads.clamp(1, 8);
        thread::scope(|scope| {
            for _ in 0..workers {
                let spawned = thread::Builder::new()
                    .name("localsend-upload".into())
                    .stack_size(256 * 1024)
                    .spawn_scoped(scope, || loop {
                        if abort.load(Relaxed) || self.job.cancelled() {
                            break;
                        }
                        let Some((file, token)) = queue
                            .lock()
                            .unwrap_or_else(|err| err.into_inner())
                            .pop_front()
                        else {
                            break;
                        };
                        match self.upload(&agent, session, &file, &token, &abort) {
                            Ok(()) => {
                                self.job.items_done.fetch_add(1, Relaxed);
                            }
                            Err(state) => {
                                abort.store(true, Relaxed);
                                failure
                                    .lock()
                                    .unwrap_or_else(|err| err.into_inner())
                                    .get_or_insert(state);
                                break;
                            }
                        }
                    });
                if let Err(err) = spawned {
                    abort.store(true, Relaxed);
                    failure
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .get_or_insert(SendState::Failed(err.to_string()));
                }
            }
        });
        if self.job.cancelled() {
            return SendState::Cancelled;
        }
        failure
            .into_inner()
            .unwrap_or_else(|err| err.into_inner())
            .unwrap_or(SendState::Done)
    }

    fn upload(
        &self,
        agent: &ureq::Agent,
        session: &str,
        file: &Outgoing,
        token: &str,
        abort: &AtomicBool,
    ) -> Result<(), SendState> {
        let peer = &self.job.peer;
        let source: Box<dyn Read + Send> = match &file.source {
            Source::File(path) => Box::new(fs::File::open(path).map_err(|err| {
                SendState::Failed(format!("Cannot read {}: {err}", display_name(path)))
            })?),
            Source::Bytes(bytes) => Box::new(io::Cursor::new(bytes.clone())),
        };
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("sessionId", session)
            .append_pair("fileId", &file.id)
            .append_pair("token", token)
            .finish();
        let counted = Counting {
            inner: source.take(file.size),
            job: self.job,
            abort,
            delay: self.shared.config.upload_chunk_delay,
        };
        let result = agent
            .post(&format!("https://{}{API}/upload?{query}", peer.addr))
            .set("Content-Type", "application/octet-stream")
            .set("Content-Length", &file.size.to_string())
            .send(counted);
        if self.job.cancelled() {
            return Err(SendState::Cancelled);
        }
        match result {
            Ok(_) => Ok(()),
            Err(err) => Err(describe(err, peer, Phase::Upload)),
        }
    }
}

/// Streams a body while counting progress; fails the request when the job is cancelled.
struct Counting<'a, R> {
    inner: R,
    job: &'a Job,
    abort: &'a AtomicBool,
    delay: Duration,
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.job.cancelled() || self.abort.load(Relaxed) {
            // Not `Interrupted`: io::copy would retry that forever.
            return Err(io::Error::other("transfer cancelled"));
        }
        let count = self.inner.read(buf)?;
        self.job.bytes_sent.fetch_add(count as u64, Relaxed);
        if count > 0 && !self.delay.is_zero() {
            thread::sleep(self.delay);
        }
        Ok(count)
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Offer,
    Upload,
}

fn describe(err: ureq::Error, peer: &Peer, phase: Phase) -> SendState {
    let alias = &peer.alias;
    let message = match err {
        ureq::Error::Status(code, _) => match (phase, code) {
            (_, 403) => return SendState::Rejected,
            (Phase::Offer, 409) => format!("{alias} is busy with another transfer"),
            (Phase::Upload, 409) => format!("{alias} ended the transfer"),
            (_, 429) => format!("{alias} is limiting requests; try again in a minute"),
            (_, 413) => format!("{alias} does not accept transfers this large"),
            (_, 422) => "A file changed while it was being sent".into(),
            (_, 400) => format!("{alias} rejected the request as invalid"),
            (_, 404) => format!("{alias} does not support LocalSend v2 uploads"),
            (_, 500..=599) => format!("{alias} could not store the transfer (HTTP {code})"),
            _ => format!("{alias} answered with HTTP {code}"),
        },
        ureq::Error::Transport(transport) => {
            if is_certificate_mismatch(&transport) {
                format!(
                    "{alias} presented a different certificate than the one it was discovered \
                     with (expected fingerprint {}). Refusing to send.",
                    peer.fingerprint
                )
            } else {
                format!("Could not reach {alias} at {}: {transport}", peer.addr)
            }
        }
    };
    SendState::Failed(message)
}

fn is_certificate_mismatch(transport: &ureq::Transport) -> bool {
    fn rustls_mismatch(err: &(dyn std::error::Error + 'static)) -> bool {
        matches!(
            err.downcast_ref::<rustls::Error>(),
            Some(rustls::Error::InvalidCertificate(_))
        )
    }
    let mut source: Option<&(dyn std::error::Error + 'static)> = transport.source();
    while let Some(err) = source {
        if rustls_mismatch(err) {
            return true;
        }
        if let Some(inner) = err.downcast_ref::<io::Error>().and_then(io::Error::get_ref) {
            if rustls_mismatch(inner) {
                return true;
            }
        }
        source = err.source();
    }
    let text = transport.to_string();
    text.contains("ApplicationVerificationFailure") || text.contains("invalid peer certificate")
}

pub(crate) fn read_limited(response: ureq::Response, limit: u64) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    response
        .into_reader()
        .take(limit + 1)
        .read_to_end(&mut body)
        .ok()?;
    (body.len() as u64 <= limit).then_some(body)
}

fn random_id() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// File name only, so errors and logs never carry the user's directory layout off the PC.
fn display_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_ids_round_trip_as_strings() {
        let id = SendId(42);
        assert_eq!(id.to_string().parse::<SendId>().unwrap(), id);
    }

    #[test]
    fn finished_states() {
        assert!(SendState::Failed("x".into()).is_finished());
        assert!(!SendState::NeedsPin.is_finished());
        assert!(!SendState::AwaitingAccept.is_finished());
    }
}
