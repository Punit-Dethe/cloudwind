//! A blocking LocalSend v2 HTTPS receiver and sender with IPv4 multicast discovery and an
//! opt-in subnet scan.

mod discovery;
mod http;
mod identity;
mod protocol;
mod receive;
mod sender;

use std::{
    collections::{BTreeSet, HashSet},
    fs, io,
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener},
    path::PathBuf,
    sync::{atomic::AtomicBool, mpsc::SyncSender, Arc},
    thread::JoinHandle,
    time::Duration,
};

pub use protocol::{safe_name, DeviceInfo, OfferedFile};
pub use sender::{
    OutgoingItem, Peer, PeerRegistry, RegistryConfig, ScanConfig, SendId, SendProgress, SendState,
    Sender, SenderConfig,
};

pub const DEFAULT_PORT: u16 = 53317;
pub const DEFAULT_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug, Clone, Copy)]
pub struct DiscoveryConfig {
    pub group: Ipv4Addr,
    pub port: u16,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            group: DEFAULT_GROUP,
            port: DEFAULT_PORT,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReceiverConfig {
    pub bind: Ipv4Addr,
    pub port: u16,
    pub alias: String,
    pub identity_path: PathBuf,
    pub staging_dir: PathBuf,
    /// Set to `None` for a listener that sends no discovery packets.
    pub discovery: Option<DiscoveryConfig>,
    pub prompt_timeout: Duration,
    pub session_idle_timeout: Duration,
    pub max_transfer_duration: Duration,
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub max_session_bytes: u64,
    /// Outgoing transfers and subnet scan settings for [`Receiver::sender`].
    pub sender: SenderConfig,
    /// Peer liveness for [`Receiver::peers`].
    pub registry: RegistryConfig,
}

impl ReceiverConfig {
    pub fn new(identity_path: impl Into<PathBuf>, staging_dir: impl Into<PathBuf>) -> Self {
        Self {
            bind: Ipv4Addr::UNSPECIFIED,
            port: DEFAULT_PORT,
            alias: "Cloudwind Shelf".into(),
            identity_path: identity_path.into(),
            staging_dir: staging_dir.into(),
            discovery: Some(DiscoveryConfig::default()),
            prompt_timeout: Duration::from_secs(60),
            session_idle_timeout: Duration::from_secs(120),
            max_transfer_duration: Duration::from_secs(30 * 60),
            max_files: 128,
            max_file_bytes: 4 * 1024 * 1024 * 1024,
            max_session_bytes: 8 * 1024 * 1024 * 1024,
            sender: SenderConfig::default(),
            registry: RegistryConfig::default(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PeerInfo {
    pub ip: IpAddr,
    pub device: DeviceInfo,
    /// SHA-256 of the leaf certificate whose private key the peer proved it held during TLS.
    pub authenticated_fingerprint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct IncomingTransfer {
    pub sender: PeerInfo,
    pub files: Vec<OfferedFile>,
    pub is_inline_text: bool,
}

#[derive(Debug)]
pub enum Decision {
    AcceptAll,
    AcceptOnly(BTreeSet<String>),
    Reject,
}

pub struct ReceivePrompt {
    pub transfer: IncomingTransfer,
    /// Send a decision before the configured deadline. Dropping this sender rejects the offer.
    pub reply: SyncSender<Decision>,
}

pub trait AcceptPolicy: Send + Sync + 'static {
    fn pin_matches(&self, _pin: Option<&str>) -> bool {
        true
    }

    /// Return `None` to send a prompt to the sink.
    fn decide(&self, transfer: &IncomingTransfer) -> Option<Decision>;
}

/// Prompts for unknown senders. A claimed fingerprint alone never grants trusted status.
#[derive(Default)]
pub struct PromptPolicy {
    trusted: HashSet<String>,
    pin: Option<String>,
}

impl PromptPolicy {
    pub fn new(trusted: impl IntoIterator<Item = String>, pin: Option<String>) -> Self {
        Self {
            trusted: trusted
                .into_iter()
                .map(|fingerprint| fingerprint.to_ascii_uppercase())
                .collect(),
            pin,
        }
    }
}

impl AcceptPolicy for PromptPolicy {
    fn pin_matches(&self, pin: Option<&str>) -> bool {
        use subtle::ConstantTimeEq;
        self.pin.as_ref().is_none_or(|expected| {
            pin.is_some_and(|pin| bool::from(pin.as_bytes().ct_eq(expected.as_bytes())))
        })
    }

    fn decide(&self, transfer: &IncomingTransfer) -> Option<Decision> {
        transfer
            .sender
            .authenticated_fingerprint
            .as_ref()
            .filter(|fingerprint| self.trusted.contains(*fingerprint))
            .map(|_| Decision::AcceptAll)
    }
}

#[derive(Debug)]
pub struct ReceivedFile {
    /// Move or copy this verified file before returning from `on_file`.
    pub temp_path: PathBuf,
    pub file_name: String,
    pub size: u64,
    pub sha256: String,
    pub mime: String,
    pub sender: PeerInfo,
}

#[derive(Debug)]
pub struct ReceivedText {
    pub text: String,
    pub sha256: String,
    pub sender: PeerInfo,
}

/// Callbacks run on receiver threads and may overlap. Prompt and peer callbacks should enqueue
/// work and return immediately. A successful file or text callback acknowledges delivery.
pub trait ReceiveSink: Send + Sync + 'static {
    fn on_file(&self, file: ReceivedFile) -> io::Result<()>;
    fn on_text(&self, text: ReceivedText) -> io::Result<()>;
    fn on_prompt(&self, prompt: ReceivePrompt);
    fn on_peer(&self, _peer: PeerInfo) {}
}

/// Forwards to the caller's sink and records every peer sighting in the registry.
struct RecordingSink {
    inner: Arc<dyn ReceiveSink>,
    registry: Arc<PeerRegistry>,
}

impl ReceiveSink for RecordingSink {
    fn on_file(&self, file: ReceivedFile) -> io::Result<()> {
        self.inner.on_file(file)
    }

    fn on_text(&self, text: ReceivedText) -> io::Result<()> {
        self.inner.on_text(text)
    }

    fn on_prompt(&self, prompt: ReceivePrompt) {
        self.inner.on_prompt(prompt)
    }

    fn on_peer(&self, peer: PeerInfo) {
        self.registry.observe(&peer);
        self.inner.on_peer(peer)
    }
}

/// Keeps the HTTPS listener and discovery alive. Dropping it stops accepting work.
pub struct Receiver {
    addr: SocketAddr,
    device: DeviceInfo,
    identity: Arc<identity::Identity>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    sender: Sender,
}

impl Receiver {
    pub fn start(
        config: ReceiverConfig,
        policy: Arc<dyn AcceptPolicy>,
        sink: Arc<dyn ReceiveSink>,
    ) -> Result<Self> {
        if config.alias.is_empty()
            || config.alias.len() > 256
            || config.alias.chars().any(char::is_control)
        {
            return Err(
                io::Error::new(io::ErrorKind::InvalidInput, "invalid LocalSend alias").into(),
            );
        }
        let identity = Arc::new(identity::Identity::load_or_create(&config.identity_path)?);
        fs::create_dir_all(&config.staging_dir)?;
        let listener = match TcpListener::bind((config.bind, config.port)) {
            Err(err) if err.kind() == io::ErrorKind::AddrInUse => {
                TcpListener::bind((config.bind, 0))?
            }
            result => result?,
        };
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let device = DeviceInfo::local(config.alias.clone(), identity.fingerprint(), addr.port());
        let discovery = config
            .discovery
            .map(|settings| discovery::Discovery::bind(settings, config.bind))
            .transpose()?;
        let stop = Arc::new(AtomicBool::new(false));
        let registry = Arc::new(PeerRegistry::new(&device.fingerprint, config.registry));
        let sender = Sender::new(
            identity.clone(),
            device.clone(),
            config.bind,
            registry.clone(),
            config.sender.clone(),
        );
        let sink: Arc<dyn ReceiveSink> = Arc::new(RecordingSink {
            inner: sink,
            registry: registry.clone(),
        });
        let state = Arc::new(receive::State::new(config, device.clone(), policy, sink));
        let mut receiver = Self {
            addr,
            device,
            identity,
            stop,
            threads: Vec::new(),
            sender,
        };
        receiver.threads.push(http::start(
            listener,
            receiver.identity.server_config()?,
            state.clone(),
            receiver.stop.clone(),
        )?);
        if let Some(discovery) = discovery {
            receiver.threads.push(discovery.start(
                state,
                receiver.identity.clone(),
                registry,
                receiver.stop.clone(),
            )?);
        }
        Ok(receiver)
    }

    /// Outgoing transfers and subnet scanning with this receiver's identity.
    pub fn sender(&self) -> Sender {
        self.sender.clone()
    }

    /// Peers seen through multicast, `/register` and subnet scans (self excluded).
    pub fn peers(&self) -> &Arc<PeerRegistry> {
        self.sender.registry()
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn device(&self) -> &DeviceInfo {
        &self.device
    }

    pub fn certificate_der(&self) -> &[u8] {
        self.identity.cert.as_ref()
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}
