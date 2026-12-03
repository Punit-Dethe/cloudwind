use crate::{
    identity::Identity,
    protocol::{Announcement, REGISTER},
    receive::{valid_digest, RateLimit, State},
    DeviceInfo, DiscoveryConfig, PeerInfo, PeerRegistry,
};
use if_addrs::IfAddr;
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use std::{
    collections::BTreeMap,
    io::{self, Read},
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{self, RecvTimeoutError},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const DATAGRAM_LIMIT: usize = 1536;
const REGISTER_TIMEOUT: Duration = Duration::from_millis(1500);
// Marks silent peers offline and expires them, notifying registry subscribers.
const PRUNE_INTERVAL: Duration = Duration::from_secs(5);

pub(crate) struct Discovery {
    socket: UdpSocket,
    target: SocketAddrV4,
    bind: Ipv4Addr,
    interfaces: BTreeMap<Ipv4Addr, Ipv4Addr>,
}

impl Discovery {
    pub fn bind(config: DiscoveryConfig, bind: Ipv4Addr) -> io::Result<Self> {
        if !config.group.is_multicast() || config.port == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid LocalSend multicast address",
            ));
        }
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        socket.set_reuse_address(true)?;
        #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
        socket.set_reuse_port(true)?;
        socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, config.port)).into())?;
        socket.set_multicast_loop_v4(true)?;
        socket.set_multicast_ttl_v4(1)?;
        socket.set_read_timeout(Some(Duration::from_millis(100)))?;
        Ok(Self {
            socket: socket.into(),
            target: SocketAddrV4::new(config.group, config.port),
            bind,
            interfaces: BTreeMap::new(),
        })
    }

    pub fn start(
        self,
        state: Arc<State>,
        identity: Arc<Identity>,
        registry: Arc<PeerRegistry>,
        stop: Arc<AtomicBool>,
    ) -> io::Result<JoinHandle<()>> {
        let (requests, queued) = mpsc::sync_channel::<PeerInfo>(8);
        let (fallback, replies) = mpsc::sync_channel(8);
        let (worker_state, worker_stop) = (state.clone(), stop.clone());
        let worker = thread::Builder::new()
            .name("localsend-register".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                while !worker_stop.load(Relaxed) {
                    match queued.recv_timeout(Duration::from_millis(100)) {
                        Ok(peer) => match register(&worker_state, &identity, &peer) {
                            Some(verified) => worker_state.sink.on_peer(verified),
                            None => {
                                worker_state.sink.on_peer(peer);
                                let _ = fallback.try_send(());
                            }
                        },
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })?;
        thread::Builder::new()
            .name("localsend-multicast".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                self.listen(&state, &registry, &stop, &requests, &replies);
                drop(requests);
                let _ = worker.join();
            })
    }

    fn listen(
        mut self,
        state: &State,
        registry: &PeerRegistry,
        stop: &AtomicBool,
        requests: &mpsc::SyncSender<PeerInfo>,
        replies: &mpsc::Receiver<()>,
    ) {
        let started = Instant::now();
        let mut refresh = started;
        let mut prune = started + PRUNE_INTERVAL;
        let mut announce_at = [
            Duration::ZERO,
            Duration::from_millis(300),
            Duration::from_secs(1),
        ]
        .into_iter()
        .map(|delay| started + delay)
        .peekable();
        let mut rate = RateLimit::new(8, 40, Duration::from_secs(10));
        let mut bytes = [0; DATAGRAM_LIMIT + 1];
        while !stop.load(Relaxed) {
            let now = Instant::now();
            let mut changed = false;
            if now >= refresh {
                changed = self.refresh_interfaces().unwrap_or(false);
                refresh =
                    now + Duration::from_secs(if self.interfaces.is_empty() { 5 } else { 30 });
            }
            if now >= prune {
                registry.prune();
                prune = now + PRUNE_INTERVAL;
            }
            let burst = announce_at.next_if(|deadline| now >= *deadline).is_some();
            if changed || burst {
                self.send(&state.device, true);
            }
            if replies.try_iter().count() > 0 {
                self.send(&state.device, false);
            }

            let Ok((len, SocketAddr::V4(remote))) = self.socket.recv_from(&mut bytes) else {
                continue;
            };
            let ip = *remote.ip();
            if len > DATAGRAM_LIMIT || !self.is_on_link(ip) {
                continue;
            }
            let Ok(message) = serde_json::from_slice::<Announcement>(&bytes[..len]) else {
                continue;
            };
            let Ok(peer) = state.peer(IpAddr::V4(ip), None, message.device) else {
                continue;
            };
            if peer.device.port.is_none_or(|port| port == 0)
                || !matches!(peer.device.protocol.as_deref(), Some("https" | "http"))
                || !rate.allow(peer.ip)
            {
                continue;
            }
            if message.announce {
                if let Err(mpsc::TrySendError::Full(peer)) = requests.try_send(peer) {
                    state.sink.on_peer(peer);
                    self.send(&state.device, false);
                }
            } else {
                state.sink.on_peer(peer);
            }
        }
    }

    fn refresh_interfaces(&mut self) -> io::Result<bool> {
        let mut current: BTreeMap<_, _> = if_addrs::get_if_addrs()?
            .into_iter()
            .filter_map(|interface| match interface.addr {
                IfAddr::V4(addr)
                    if (!addr.ip.is_loopback() && self.bind.is_unspecified())
                        || addr.ip == self.bind =>
                {
                    Some((addr.ip, addr.netmask))
                }
                _ => None,
            })
            .collect();
        self.interfaces.retain(|ip, _| {
            if current.contains_key(ip) {
                true
            } else {
                let _ = self.socket.leave_multicast_v4(self.target.ip(), ip);
                false
            }
        });
        current.retain(|ip, _| {
            self.interfaces.contains_key(ip)
                || self.socket.join_multicast_v4(self.target.ip(), ip).is_ok()
        });
        let changed = self.interfaces != current;
        self.interfaces = current;
        Ok(changed)
    }

    fn is_on_link(&self, peer: Ipv4Addr) -> bool {
        !peer.is_unspecified()
            && !peer.is_multicast()
            && !peer.is_broadcast()
            && self.interfaces.iter().any(|(local, mask)| {
                !mask.is_unspecified()
                    && (u32::from(*local) & u32::from(*mask))
                        == (u32::from(peer) & u32::from(*mask))
            })
    }

    fn send(&self, device: &DeviceInfo, announce: bool) {
        let bytes = serde_json::to_vec(&Announcement {
            device: device.clone(),
            announce,
        })
        .expect("serializable multicast announcement");
        for interface in self.interfaces.keys() {
            if SockRef::from(&self.socket)
                .set_multicast_if_v4(interface)
                .is_ok()
            {
                let _ = self.socket.send_to(&bytes, self.target);
            }
        }
    }
}

fn register(state: &State, identity: &Identity, peer: &PeerInfo) -> Option<PeerInfo> {
    let protocol = peer.device.protocol.as_deref()?;
    let mut builder = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout(REGISTER_TIMEOUT)
        .max_idle_connections(0);
    let authenticated_fingerprint = if protocol == "https" {
        if !valid_digest(&peer.device.fingerprint) {
            return None;
        }
        let fingerprint = peer.device.fingerprint.to_ascii_uppercase();
        builder = builder.tls_config(identity.client_config(fingerprint.clone()).ok()?);
        Some(fingerprint)
    } else {
        None
    };
    let address = SocketAddr::new(peer.ip, peer.device.port?);
    let response = builder
        .build()
        .post(&format!("{protocol}://{address}{REGISTER}"))
        .set("Content-Type", "application/json")
        .send_bytes(&serde_json::to_vec(&state.device).ok()?)
        .ok()?;
    if response.status() != 200 {
        return None;
    }
    let mut body = Vec::new();
    response
        .into_reader()
        .take(8193)
        .read_to_end(&mut body)
        .ok()?;
    if body.len() > 8192 {
        return None;
    }
    let mut device: DeviceInfo = serde_json::from_slice(&body).ok()?;
    device.port = peer.device.port;
    device.protocol = peer.device.protocol.clone();
    state.peer(peer.ip, authenticated_fingerprint, device).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        PromptPolicy, ReceivePrompt, ReceiveSink, ReceivedFile, ReceivedText, Receiver,
        ReceiverConfig,
    };
    use std::sync::Mutex;

    #[derive(Default)]
    struct Sink(Mutex<Vec<PeerInfo>>);

    impl ReceiveSink for Sink {
        fn on_file(&self, _: ReceivedFile) -> io::Result<()> {
            unreachable!()
        }

        fn on_text(&self, _: ReceivedText) -> io::Result<()> {
            unreachable!()
        }

        fn on_prompt(&self, _: ReceivePrompt) {
            unreachable!()
        }

        fn on_peer(&self, peer: PeerInfo) {
            self.0.lock().unwrap().push(peer);
        }
    }

    #[test]
    fn unicast_registration_pins_peer_and_presents_local_identity() {
        let dir = tempfile::tempdir().unwrap();
        let mut config =
            ReceiverConfig::new(dir.path().join("peer.pem"), dir.path().join("staging"));
        config.bind = Ipv4Addr::LOCALHOST;
        config.port = 0;
        config.discovery = None;
        let policy = Arc::new(PromptPolicy::default());
        let sink = Arc::new(Sink::default());
        let peer = Receiver::start(config.clone(), policy.clone(), sink.clone()).unwrap();
        let identity = Identity::load_or_create(&dir.path().join("local.pem")).unwrap();
        let local = DeviceInfo::local("Local".into(), identity.fingerprint(), 53317);
        let state = State::new(config, local, policy, sink.clone());
        let mut announced = PeerInfo {
            ip: peer.addr().ip(),
            device: peer.device().clone(),
            authenticated_fingerprint: None,
        };
        let registered = register(&state, &identity, &announced).unwrap();
        assert_eq!(
            registered.authenticated_fingerprint.as_deref(),
            Some(peer.device().fingerprint.as_str())
        );
        let seen = sink.0.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(
            seen[0].authenticated_fingerprint.as_deref(),
            Some(state.device.fingerprint.as_str())
        );
        drop(seen);
        announced.device.fingerprint = "0".repeat(64);
        assert!(register(&state, &identity, &announced).is_none());
    }
}
