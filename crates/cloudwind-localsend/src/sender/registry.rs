//! Known LocalSend peers, keyed by certificate fingerprint.

use crate::{receive::valid_digest, DeviceInfo, PeerInfo};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{mpsc, Mutex},
    time::{Duration, Instant},
};

/// A LocalSend device that can receive files from this PC over HTTPS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    /// Uppercase hex SHA-256 of the peer's TLS certificate. Stable device id.
    pub fingerprint: String,
    pub alias: String,
    pub device_model: Option<String>,
    /// LocalSend `deviceType`: `mobile`, `desktop`, `web`, `headless` or `server`.
    pub device_type: Option<String>,
    /// HTTPS address of the peer's LocalSend server.
    pub addr: SocketAddr,
    /// The peer proved possession of the certificate key during a TLS handshake with us.
    pub verified: bool,
    /// Seen within [`RegistryConfig::stale_after`].
    pub online: bool,
    pub last_seen: Instant,
}

impl Peer {
    /// Build a send target from device metadata. Returns `None` unless the device advertises
    /// HTTPS, a non-zero port and a SHA-256 fingerprint.
    pub fn from_device(ip: IpAddr, device: &DeviceInfo) -> Option<Self> {
        let port = device.port.filter(|port| *port != 0)?;
        if device.protocol.as_deref() != Some("https") || !valid_digest(&device.fingerprint) {
            return None;
        }
        Some(Self {
            fingerprint: device.fingerprint.to_ascii_uppercase(),
            alias: device.alias.clone(),
            device_model: device.device_model.clone(),
            device_type: device.device_type.clone(),
            addr: SocketAddr::new(ip, port),
            verified: false,
            online: true,
            last_seen: Instant::now(),
        })
    }

    fn same_listing(&self, other: &Self) -> bool {
        self.alias == other.alias
            && self.device_model == other.device_model
            && self.device_type == other.device_type
            && self.addr == other.addr
            && self.online == other.online
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RegistryConfig {
    /// Report a peer as offline when it has not been seen for this long. LocalSend apps only
    /// announce on start and on manual refresh, so call [`crate::Sender::scan_now`] to refresh.
    pub stale_after: Duration,
    /// Forget a peer that has not been seen for this long.
    pub expire_after: Duration,
}

impl Default for RegistryConfig {
    fn default() -> Self {
        Self {
            stale_after: Duration::from_secs(10 * 60),
            expire_after: Duration::from_secs(60 * 60),
        }
    }
}

/// Peers learned from multicast announcements, `/register` calls and subnet scans.
/// Deduplicated by fingerprint; this device's own fingerprint is ignored.
pub struct PeerRegistry {
    own: String,
    config: RegistryConfig,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    peers: HashMap<String, Peer>,
    listeners: Vec<mpsc::Sender<()>>,
}

impl PeerRegistry {
    pub fn new(own_fingerprint: &str, config: RegistryConfig) -> Self {
        Self {
            own: own_fingerprint.to_ascii_uppercase(),
            config,
            inner: Mutex::default(),
        }
    }

    /// Current peers sorted by alias, online peers first.
    pub fn peers(&self) -> Vec<Peer> {
        self.prune();
        let inner = self.lock();
        let mut peers: Vec<_> = inner.peers.values().cloned().collect();
        peers.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| a.alias.to_lowercase().cmp(&b.alias.to_lowercase()))
                .then_with(|| a.fingerprint.cmp(&b.fingerprint))
        });
        peers
    }

    pub fn get(&self, fingerprint: &str) -> Option<Peer> {
        self.prune();
        self.lock()
            .peers
            .get(&fingerprint.to_ascii_uppercase())
            .cloned()
    }

    /// Receives `()` whenever the list returned by [`Self::peers`] changes (added, removed,
    /// renamed, moved, or online state flipped). Drop the receiver to unsubscribe.
    pub fn subscribe(&self) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        self.lock().listeners.push(tx);
        rx
    }

    /// Record a sighting. Returns whether the visible list changed.
    pub fn observe(&self, peer: &PeerInfo) -> bool {
        self.observe_at(peer, Instant::now())
    }

    /// Expire and mark stale peers. Returns whether the visible list changed.
    pub fn prune(&self) -> bool {
        self.prune_at(Instant::now())
    }

    pub(crate) fn observe_at(&self, info: &PeerInfo, now: Instant) -> bool {
        let Some(mut peer) = Peer::from_device(info.ip, &info.device) else {
            return false;
        };
        if peer.fingerprint == self.own {
            return false;
        }
        peer.verified = info
            .authenticated_fingerprint
            .as_ref()
            .is_some_and(|actual| actual.eq_ignore_ascii_case(&peer.fingerprint));
        peer.last_seen = now;
        let mut inner = self.lock();
        let changed = match inner.peers.get_mut(&peer.fingerprint) {
            Some(existing) => {
                let fresh =
                    now.saturating_duration_since(existing.last_seen) < self.config.stale_after;
                if existing.verified && !peer.verified && fresh && existing.addr != peer.addr {
                    // An unauthenticated claim must not redirect a verified device.
                    return false;
                }
                peer.verified |= existing.verified && existing.addr == peer.addr;
                let changed = !existing.same_listing(&peer);
                *existing = peer;
                changed
            }
            None => {
                inner.peers.insert(peer.fingerprint.clone(), peer);
                true
            }
        };
        if changed {
            inner.notify();
        }
        changed
    }

    pub(crate) fn prune_at(&self, now: Instant) -> bool {
        let mut inner = self.lock();
        let before = inner.peers.len();
        let RegistryConfig {
            stale_after,
            expire_after,
        } = self.config;
        inner
            .peers
            .retain(|_, peer| now.saturating_duration_since(peer.last_seen) < expire_after);
        let mut changed = inner.peers.len() != before;
        for peer in inner.peers.values_mut() {
            let online = now.saturating_duration_since(peer.last_seen) < stale_after;
            changed |= peer.online != online;
            peer.online = online;
        }
        if changed {
            inner.notify();
        }
        changed
    }

    /// Refresh `last_seen` after a successful exchange with a known peer.
    pub(crate) fn touch(&self, fingerprint: &str) {
        let mut inner = self.lock();
        let Some(peer) = inner.peers.get_mut(&fingerprint.to_ascii_uppercase()) else {
            return;
        };
        peer.last_seen = Instant::now();
        if !peer.online {
            peer.online = true;
            inner.notify();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|err| err.into_inner())
    }
}

impl Inner {
    fn notify(&mut self) {
        self.listeners.retain(|listener| listener.send(()).is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Announcement;
    use std::net::Ipv4Addr;

    const OWN: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const PHONE: &str = "b1b2b3b4b5b6b7b8b9b0b1b2b3b4b5b6b7b8b9b0b1b2b3b4b5b6b7b8b9b0b1b2";

    fn registry() -> PeerRegistry {
        PeerRegistry::new(
            &OWN.to_lowercase(),
            RegistryConfig {
                stale_after: Duration::from_secs(60),
                expire_after: Duration::from_secs(300),
            },
        )
    }

    fn announced(json: &str, ip: [u8; 4]) -> PeerInfo {
        let message: Announcement = serde_json::from_str(json).unwrap();
        PeerInfo {
            ip: IpAddr::V4(Ipv4Addr::from(ip)),
            device: message.device,
            authenticated_fingerprint: None,
        }
    }

    fn phone(ip: [u8; 4]) -> PeerInfo {
        announced(
            &format!(
                r#"{{"alias":"Pixel","version":"2.1","deviceModel":"Google","deviceType":"mobile",
                "fingerprint":"{PHONE}","port":53317,"protocol":"https","download":false,"announce":true}}"#
            ),
            ip,
        )
    }

    #[test]
    fn announcement_becomes_a_peer_and_duplicates_dedupe_by_fingerprint() {
        let registry = registry();
        let changes = registry.subscribe();
        let now = Instant::now();
        assert!(registry.observe_at(&phone([192, 168, 1, 20]), now));
        assert!(!registry.observe_at(&phone([192, 168, 1, 20]), now));
        let peers = registry.peers();
        assert_eq!(peers.len(), 1);
        let peer = &peers[0];
        assert_eq!(peer.fingerprint, PHONE.to_ascii_uppercase());
        assert_eq!(peer.alias, "Pixel");
        assert_eq!(peer.device_model.as_deref(), Some("Google"));
        assert_eq!(peer.device_type.as_deref(), Some("mobile"));
        assert_eq!(peer.addr, "192.168.1.20:53317".parse().unwrap());
        assert!(peer.online && !peer.verified);
        assert_eq!(changes.try_iter().count(), 1);

        // Renamed device with uppercase fingerprint is the same entry.
        let mut renamed = phone([192, 168, 1, 21]);
        renamed.device.alias = "Pixel 8".into();
        renamed.device.fingerprint = PHONE.to_ascii_uppercase();
        assert!(registry.observe_at(&renamed, now));
        assert_eq!(registry.peers().len(), 1);
        assert_eq!(registry.get(PHONE).unwrap().alias, "Pixel 8");
        assert_eq!(changes.try_iter().count(), 1);
    }

    #[test]
    fn ignores_self_http_and_malformed_fingerprints() {
        let registry = registry();
        let mut own = phone([10, 0, 0, 2]);
        own.device.fingerprint = OWN.into();
        assert!(!registry.observe_at(&own, Instant::now()));
        let http = announced(
            &format!(
                r#"{{"alias":"Old","version":"2.0","fingerprint":"{PHONE}","port":53317,"protocol":"http"}}"#
            ),
            [10, 0, 0, 3],
        );
        assert!(!registry.observe(&http));
        let mut short = phone([10, 0, 0, 4]);
        short.device.fingerprint = "random-http-id".into();
        assert!(!registry.observe(&short));
        let mut portless = phone([10, 0, 0, 5]);
        portless.device.port = None;
        assert!(!registry.observe(&portless));
        assert!(registry.peers().is_empty());
    }

    #[test]
    fn stale_peers_go_offline_then_expire() {
        let registry = registry();
        let changes = registry.subscribe();
        let start = Instant::now();
        registry.observe_at(&phone([192, 168, 1, 20]), start);
        changes.try_iter().count();
        assert!(!registry.prune_at(start + Duration::from_secs(30)));
        assert!(registry.prune_at(start + Duration::from_secs(61)));
        assert!(!registry.lock().peers[&PHONE.to_ascii_uppercase()].online);
        assert_eq!(changes.try_iter().count(), 1);
        // Seen again: back online.
        assert!(registry.observe_at(&phone([192, 168, 1, 20]), start + Duration::from_secs(90)));
        assert!(registry.prune_at(start + Duration::from_secs(400)));
        assert!(registry.lock().peers.is_empty());
    }

    #[test]
    fn unverified_claims_cannot_move_a_fresh_verified_peer() {
        let registry = registry();
        let now = Instant::now();
        let mut verified = phone([192, 168, 1, 20]);
        verified.authenticated_fingerprint = Some(PHONE.to_ascii_uppercase());
        registry.observe_at(&verified, now);
        assert!(!registry.observe_at(&phone([192, 168, 1, 66]), now));
        let peer = registry.get(PHONE).unwrap();
        assert!(peer.verified);
        assert_eq!(peer.addr.ip(), IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)));
        // Same address, unauthenticated refresh keeps the verified flag.
        registry.observe_at(&phone([192, 168, 1, 20]), now);
        assert!(registry.get(PHONE).unwrap().verified);
        // Once stale, a new address is accepted.
        assert!(registry.observe_at(&phone([192, 168, 1, 66]), now + Duration::from_secs(61)));
        assert!(!registry.get(PHONE).unwrap().verified);
    }
}
