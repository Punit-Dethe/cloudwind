use crate::{
    http::{Failure, Request, Response},
    protocol::{Offer, UploadTokens, MAX_INLINE_BYTES, REGISTER},
    AcceptPolicy, Decision, DeviceInfo, IncomingTransfer, OfferedFile, PeerInfo, ReceivePrompt,
    ReceiveSink, ReceivedFile, ReceivedText, ReceiverConfig,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{Read, Write},
    net::IpAddr,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{self, RecvTimeoutError},
        Arc, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

const PIN_REQUIRED: Failure = Failure(401, "PIN required or incorrect");
const TOO_MANY: Failure = Failure(429, "Too many requests");
const BAD_FILE: Failure = Failure(422, "File size or checksum does not match");
const METADATA_LIMIT: usize = 256 * 1024;

pub(crate) struct State {
    pub config: ReceiverConfig,
    pub device: DeviceInfo,
    pub sink: Arc<dyn ReceiveSink>,
    policy: Arc<dyn AcceptPolicy>,
    session: Mutex<Option<Session>>,
    requests: Mutex<RateLimit>,
    pins: Mutex<RateLimit>,
}

struct Session {
    id: String,
    sender: PeerInfo,
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
    last_activity: Instant,
    files: Option<BTreeMap<String, Grant>>,
}

struct Grant {
    file: OfferedFile,
    token: String,
    uploading: bool,
}

impl State {
    pub fn new(
        config: ReceiverConfig,
        device: DeviceInfo,
        policy: Arc<dyn AcceptPolicy>,
        sink: Arc<dyn ReceiveSink>,
    ) -> Self {
        Self {
            config,
            device,
            policy,
            sink,
            session: Mutex::new(None),
            requests: Mutex::new(RateLimit::new(300, 1200, Duration::from_secs(60))),
            pins: Mutex::new(RateLimit::new(8, 120, Duration::from_secs(60))),
        }
    }

    pub fn handle(&self, req: &mut Request<'_>, ip: IpAddr) -> Result<Response, Failure> {
        if !self
            .requests
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .allow(ip)
        {
            return Err(TOO_MANY);
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/api/localsend/v2/info") => Ok(Response::json(200, &self.device.response())),
            ("POST", REGISTER) => {
                let device = req.json(8 * 1024)?;
                let sender = self.peer(ip, req.fingerprint.clone(), device)?;
                self.sink.on_peer(sender);
                Ok(Response::json(200, &self.device.response()))
            }
            ("POST", "/api/localsend/v2/prepare-upload") => self.prepare(req, ip),
            ("POST", "/api/localsend/v2/upload") => self.upload(req, ip),
            ("POST", "/api/localsend/v2/cancel") => self.cancel(req, ip),
            _ => Err(Failure(404, "Endpoint not found")),
        }
    }

    pub fn peer(
        &self,
        ip: IpAddr,
        authenticated_fingerprint: Option<String>,
        device: DeviceInfo,
    ) -> Result<PeerInfo, Failure> {
        if !device.supported() {
            return Err(Failure::BAD_REQUEST);
        }
        if self
            .device
            .fingerprint
            .eq_ignore_ascii_case(&device.fingerprint)
            || authenticated_fingerprint
                .as_ref()
                .is_some_and(|actual| !actual.eq_ignore_ascii_case(&device.fingerprint))
        {
            return Err(Failure::FORBIDDEN);
        }
        Ok(PeerInfo {
            ip,
            device,
            authenticated_fingerprint,
        })
    }

    fn prepare(&self, req: &mut Request<'_>, ip: IpAddr) -> Result<Response, Failure> {
        {
            let mut pins = self.pins.lock().unwrap_or_else(|err| err.into_inner());
            if pins.blocked(ip) {
                return Err(TOO_MANY);
            }
            if !self.policy.pin_matches(req.param("pin")) {
                pins.record(ip);
                return Err(PIN_REQUIRED);
            }
        }
        // Check again when reserving the session after reading the metadata.
        if self.session().is_some() {
            return Err(Failure::BUSY);
        }
        let offer: Offer = req.json(METADATA_LIMIT)?;
        let sender = self.peer(ip, req.fingerprint.clone(), offer.info)?;
        let files = self.validate_offer(&offer.files)?;
        let inline = offer.files.values().next().and_then(|file| {
            file.preview.as_ref().filter(|text| {
                files.len() == 1
                    && file.is_text()
                    && file.size <= MAX_INLINE_BYTES as u64
                    && text.len() <= MAX_INLINE_BYTES
            })
        });
        let transfer = IncomingTransfer {
            sender,
            files,
            is_inline_text: inline.is_some(),
        };
        let pending = self.reserve(transfer.sender.clone())?;
        let decision = self.decide(&transfer, &pending.cancelled, req.stopping())?;
        let accepted: Vec<_> = transfer
            .files
            .into_iter()
            .filter(|file| match &decision {
                Decision::AcceptAll => true,
                Decision::AcceptOnly(ids) => ids.contains(&file.id),
                Decision::Reject => false,
            })
            .collect();
        if accepted.is_empty() {
            return Err(Failure::FORBIDDEN);
        }
        if let Some(text) = inline {
            let file = &accepted[0];
            let sha256 = format!("{:x}", Sha256::digest(text.as_bytes()));
            check_file(file, text.len() as u64, &sha256)?;
            self.ready_to_deliver(&pending.id, req.stopping())?;
            self.sink
                .on_text(ReceivedText {
                    text: text.clone(),
                    sha256,
                    sender: transfer.sender,
                })
                .map_err(|_| Failure::INTERNAL)?;
            return Ok(Response::empty(204));
        }
        pending.grant(accepted)
    }

    fn validate_offer(
        &self,
        files: &BTreeMap<String, crate::protocol::FileMetadata>,
    ) -> Result<Vec<OfferedFile>, Failure> {
        if files.is_empty() {
            return Err(Failure::BAD_REQUEST);
        }
        if files.len() > self.config.max_files {
            return Err(Failure::LIMIT);
        }
        let mut total = 0u64;
        for (id, file) in files {
            if id.is_empty()
                || id.len() > 256
                || id != &file.id
                || file.file_type.len() > 256
                || file.sha256.as_ref().is_some_and(|sha| !valid_digest(sha))
            {
                return Err(Failure::BAD_REQUEST);
            }
            total = total.checked_add(file.size).ok_or(Failure::LIMIT)?;
            if file.size > self.config.max_file_bytes || total > self.config.max_session_bytes {
                return Err(Failure::LIMIT);
            }
        }
        Ok(files.values().map(|file| file.offered_file()).collect())
    }

    fn decide(
        &self,
        transfer: &IncomingTransfer,
        cancelled: &AtomicBool,
        stop: &AtomicBool,
    ) -> Result<Decision, Failure> {
        if let Some(decision) = self.policy.decide(transfer) {
            return Ok(decision);
        }
        let deadline = Instant::now() + self.config.prompt_timeout;
        let (reply, answer) = mpsc::sync_channel(1);
        self.sink.on_prompt(ReceivePrompt {
            transfer: transfer.clone(),
            reply,
        });
        loop {
            if cancelled.load(Relaxed) || stop.load(Relaxed) {
                return Err(Failure::FORBIDDEN);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Failure::FORBIDDEN);
            }
            match answer.recv_timeout(remaining.min(Duration::from_millis(100))) {
                Ok(decision) => return Ok(decision),
                Err(RecvTimeoutError::Disconnected) => return Err(Failure::FORBIDDEN),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn reserve(&self, sender: PeerInfo) -> Result<Pending<'_>, Failure> {
        let mut slot = self.session();
        if slot.is_some() {
            return Err(Failure::BUSY);
        }
        let id = secret()?;
        let cancelled = Arc::new(AtomicBool::new(false));
        *slot = Some(Session {
            id: id.clone(),
            sender,
            cancelled: cancelled.clone(),
            deadline: Instant::now(),
            last_activity: Instant::now(),
            files: None,
        });
        Ok(Pending {
            state: self,
            id,
            cancelled,
        })
    }

    fn upload(&self, req: &mut Request<'_>, ip: IpAddr) -> Result<Response, Failure> {
        let id = req.param("sessionId").ok_or(Failure::BAD_REQUEST)?;
        let file_id = req.param("fileId").ok_or(Failure::BAD_REQUEST)?;
        let token = req.param("token").ok_or(Failure::BAD_REQUEST)?;
        let mut upload = self.claim(req, ip, id, file_id, token)?;
        if req
            .content_length()
            .is_some_and(|len| len != upload.file.size)
        {
            return Err(BAD_FILE);
        }
        req.body_deadline(upload.deadline);
        let staging =
            tempfile::tempdir_in(&self.config.staging_dir).map_err(|_| Failure::INTERNAL)?;
        let part = staging.path().join("upload.part");
        let verified = staging.path().join("verified");
        let mut file = fs::File::create_new(&part).map_err(|_| Failure::INTERNAL)?;
        let sha256 = upload.stream(req.body()?, &mut file)?;
        file.flush().map_err(|_| Failure::INTERNAL)?;
        drop(file);
        fs::rename(part, &verified).map_err(|_| Failure::INTERNAL)?;
        self.ready_to_deliver(&upload.id, req.stopping())?;
        self.sink
            .on_file(ReceivedFile {
                temp_path: verified,
                file_name: upload.file.file_name.clone(),
                size: upload.file.size,
                sha256,
                mime: upload.file.mime.clone(),
                sender: upload.sender.clone(),
            })
            .map_err(|_| Failure::INTERNAL)?;
        upload.delivered = true;
        Ok(Response::empty(200))
    }

    fn claim(
        &self,
        req: &Request<'_>,
        ip: IpAddr,
        id: &str,
        file_id: &str,
        token: &str,
    ) -> Result<Upload<'_>, Failure> {
        let mut slot = self.session();
        let session = slot
            .as_mut()
            .filter(|session| session.id == id)
            .ok_or(Failure::BUSY)?;
        if !session.sender.matches(req, ip) {
            return Err(Failure::FORBIDDEN);
        }
        let files = session.files.as_mut().ok_or(Failure::BUSY)?;
        let grant = files.get_mut(file_id).ok_or(Failure::FORBIDDEN)?;
        if !bool::from(grant.token.as_bytes().ct_eq(token.as_bytes())) {
            return Err(Failure::FORBIDDEN);
        }
        if grant.uploading {
            return Err(Failure::BUSY);
        }
        grant.uploading = true;
        Ok(Upload {
            state: self,
            id: session.id.clone(),
            file: grant.file.clone(),
            sender: session.sender.clone(),
            cancelled: session.cancelled.clone(),
            deadline: session.deadline,
            delivered: false,
        })
    }

    fn cancel(&self, req: &Request<'_>, ip: IpAddr) -> Result<Response, Failure> {
        let id = req.param("sessionId").ok_or(Failure::BAD_REQUEST);
        let mut slot = self.session();
        let session = slot.as_ref().ok_or(Failure::BUSY)?;
        if !session.sender.matches(req, ip) {
            return Err(Failure::FORBIDDEN);
        }
        match id {
            Ok(id) if id == session.id => {}
            Err(_)
                if session.files.is_none()
                    && req.fingerprint.is_some()
                    && !req.query.iter().any(|(key, _)| key == "sessionId") => {}
            Ok(_) => return Err(Failure::BUSY),
            Err(error) => return Err(error),
        }
        session.cancelled.store(true, Relaxed);
        *slot = None;
        Ok(Response::empty(200))
    }

    fn ready_to_deliver(&self, id: &str, stop: &AtomicBool) -> Result<(), Failure> {
        let slot = self.session();
        if stop.load(Relaxed) || slot.as_ref().is_none_or(|session| session.id != id) {
            return Err(Failure::BUSY);
        }
        Ok(())
    }

    fn session(&self) -> MutexGuard<'_, Option<Session>> {
        let mut slot = self.session.lock().unwrap_or_else(|err| err.into_inner());
        let now = Instant::now();
        if let Some(session) = slot.as_ref() {
            if let Some(files) = session.files.as_ref() {
                let idle = now.duration_since(session.last_activity)
                    >= self.config.session_idle_timeout
                    && !files.values().any(|grant| grant.uploading);
                if idle || now >= session.deadline {
                    session.cancelled.store(true, Relaxed);
                    *slot = None;
                }
            }
        }
        slot
    }
}

impl PeerInfo {
    fn matches(&self, req: &Request<'_>, ip: IpAddr) -> bool {
        self.ip == ip && self.authenticated_fingerprint == req.fingerprint
    }
}

struct Pending<'a> {
    state: &'a State,
    id: String,
    cancelled: Arc<AtomicBool>,
}

impl Pending<'_> {
    fn grant(self, accepted: Vec<OfferedFile>) -> Result<Response, Failure> {
        let mut tokens = BTreeMap::new();
        let mut grants = BTreeMap::new();
        for file in accepted {
            let token = secret()?;
            tokens.insert(file.id.clone(), token.clone());
            grants.insert(
                file.id.clone(),
                Grant {
                    file,
                    token,
                    uploading: false,
                },
            );
        }
        let mut slot = self.state.session();
        let session = slot
            .as_mut()
            .filter(|session| session.id == self.id)
            .ok_or(Failure::BUSY)?;
        session.files = Some(grants);
        session.last_activity = Instant::now();
        session.deadline = session.last_activity + self.state.config.max_transfer_duration;
        Ok(Response::json(
            200,
            &UploadTokens {
                session_id: self.id.clone(),
                files: tokens,
            },
        ))
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let mut slot = self.state.session();
        if slot
            .as_ref()
            .is_some_and(|session| session.id == self.id && session.files.is_none())
        {
            *slot = None;
        }
    }
}

struct Upload<'a> {
    state: &'a State,
    id: String,
    file: OfferedFile,
    sender: PeerInfo,
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
    delivered: bool,
}

impl Upload<'_> {
    fn stream(&self, mut body: impl Read, mut file: impl Write) -> Result<String, Failure> {
        let mut sha = Sha256::new();
        let mut total = 0;
        let mut buf = [0; 32 * 1024];
        loop {
            if self.cancelled.load(Relaxed) || Instant::now() >= self.deadline {
                return Err(Failure::BUSY);
            }
            let limit = (self.file.size - total)
                .saturating_add(1)
                .min(buf.len() as u64) as usize;
            let count = body
                .read(&mut buf[..limit])
                .map_err(|_| Failure::BAD_REQUEST)?;
            if count == 0 {
                break;
            }
            total = total.checked_add(count as u64).ok_or(BAD_FILE)?;
            if total > self.file.size {
                return Err(BAD_FILE);
            }
            file.write_all(&buf[..count])
                .map_err(|_| Failure::INTERNAL)?;
            sha.update(&buf[..count]);
        }
        let sha256 = format!("{:x}", sha.finalize());
        check_file(&self.file, total, &sha256)?;
        Ok(sha256)
    }
}

impl Drop for Upload<'_> {
    fn drop(&mut self) {
        let mut slot = self.state.session();
        let Some(session) = slot.as_mut().filter(|session| session.id == self.id) else {
            return;
        };
        let Some(files) = session.files.as_mut() else {
            return;
        };
        session.last_activity = Instant::now();
        if self.delivered {
            files.remove(&self.file.id);
            if files.is_empty() {
                *slot = None;
            }
        } else if let Some(grant) = files.get_mut(&self.file.id) {
            grant.uploading = false;
        }
    }
}

fn secret() -> Result<String, Failure> {
    let mut bytes = [0; 24];
    getrandom::fill(&mut bytes).map_err(|_| Failure::INTERNAL)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn check_file(file: &OfferedFile, size: u64, sha256: &str) -> Result<(), Failure> {
    if size != file.size
        || file
            .sha256
            .as_ref()
            .is_some_and(|expected| !expected.eq_ignore_ascii_case(sha256))
    {
        return Err(BAD_FILE);
    }
    Ok(())
}

pub(crate) fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) struct RateLimit {
    per_ip: u16,
    global: u16,
    interval: Duration,
    started: Instant,
    counts: HashMap<IpAddr, u16>,
    total: u16,
}

impl RateLimit {
    pub fn new(per_ip: u16, global: u16, interval: Duration) -> Self {
        Self {
            per_ip,
            global,
            interval,
            started: Instant::now(),
            counts: HashMap::new(),
            total: 0,
        }
    }

    pub fn allow(&mut self, ip: IpAddr) -> bool {
        if self.blocked(ip) {
            return false;
        }
        self.record(ip);
        true
    }

    fn blocked(&mut self, ip: IpAddr) -> bool {
        if self.started.elapsed() >= self.interval {
            self.started = Instant::now();
            self.counts.clear();
            self.total = 0;
        }
        self.total >= self.global
            || self
                .counts
                .get(&ip)
                .is_some_and(|count| *count >= self.per_ip)
    }

    fn record(&mut self, ip: IpAddr) {
        *self.counts.entry(ip).or_default() += 1;
        self.total += 1;
    }
}
