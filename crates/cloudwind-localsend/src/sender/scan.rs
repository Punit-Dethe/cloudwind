//! Active discovery: `POST /register` to every host of the local /24 networks.
//! Used when multicast is blocked (Windows firewall profiles, some routers).

use super::{read_limited, Shared};
use crate::{protocol::REGISTER, DeviceInfo, PeerInfo};
use if_addrs::IfAddr;
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

/// Subnet scan tuning.
#[derive(Debug, Clone)]
pub struct ScanConfig {
    /// Port probed on every host (LocalSend's default unless the peer changed it).
    pub port: u16,
    /// Concurrent probes.
    pub concurrency: usize,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    /// Probe exactly these addresses instead of the local /24 networks (tests, manual hosts).
    pub targets: Option<Vec<SocketAddr>>,
}

impl Default for ScanConfig {
    fn default() -> Self {
        Self {
            port: crate::DEFAULT_PORT,
            concurrency: 32,
            connect_timeout: Duration::from_millis(500),
            request_timeout: Duration::from_millis(1500),
            targets: None,
        }
    }
}

/// Hosts of every private IPv4 network this machine is on, at most a /24 around each address.
pub(crate) fn local_targets(bind: Ipv4Addr, port: u16) -> Vec<SocketAddr> {
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut networks: Vec<(Ipv4Addr, Ipv4Addr)> = interfaces
        .into_iter()
        .filter_map(|interface| match interface.addr {
            IfAddr::V4(addr)
                if (addr.ip.is_private() || addr.ip.is_link_local())
                    && (bind.is_unspecified() || addr.ip == bind) =>
            {
                Some((addr.ip, addr.netmask))
            }
            _ => None,
        })
        .collect();
    networks.sort();
    networks.dedup();
    networks.truncate(4);
    let own: Vec<_> = networks.iter().map(|(ip, _)| *ip).collect();
    let mut targets = Vec::new();
    for (ip, netmask) in networks {
        for host in subnet_hosts(ip, netmask) {
            if !own.contains(&host) {
                targets.push(SocketAddr::new(IpAddr::V4(host), port));
            }
        }
    }
    targets.dedup();
    targets
}

/// Host addresses in `ip`'s network, using a /24 when the real mask is wider.
pub(crate) fn subnet_hosts(ip: Ipv4Addr, netmask: Ipv4Addr) -> impl Iterator<Item = Ipv4Addr> {
    let mask = u32::from(netmask) | 0xFFFF_FF00;
    let network = u32::from(ip) & mask;
    let broadcast = network | !mask;
    (network + 1..broadcast).map(Ipv4Addr::from)
}

/// Probe all targets with bounded concurrency. Returns the number of LocalSend peers found
/// (this device excluded).
pub(crate) fn run(shared: &Arc<Shared>, config: &ScanConfig) -> usize {
    let targets = Arc::new(
        config
            .targets
            .clone()
            .unwrap_or_else(|| local_targets(shared.bind, config.port)),
    );
    let next = Arc::new(AtomicUsize::new(0));
    let found = Arc::new(AtomicUsize::new(0));
    let workers = config.concurrency.clamp(1, 64).min(targets.len());
    let handles: Vec<_> = (0..workers)
        .filter_map(|_| {
            let (shared, targets, next, found, config) = (
                shared.clone(),
                targets.clone(),
                next.clone(),
                found.clone(),
                config.clone(),
            );
            thread::Builder::new()
                .name("localsend-scan".into())
                .stack_size(256 * 1024)
                .spawn(move || loop {
                    let index = next.fetch_add(1, Relaxed);
                    let Some(addr) = targets.get(index) else {
                        break;
                    };
                    if let Some(peer) = probe(&shared, &config, *addr) {
                        let own = shared
                            .device
                            .fingerprint
                            .eq_ignore_ascii_case(&peer.device.fingerprint);
                        if !own {
                            found.fetch_add(1, Relaxed);
                            shared.registry.observe(&peer);
                        }
                    }
                })
                .ok()
        })
        .collect();
    for handle in handles {
        let _ = handle.join();
    }
    found.load(Relaxed)
}

fn probe(shared: &Shared, config: &ScanConfig, addr: SocketAddr) -> Option<PeerInfo> {
    let seen = Arc::new(Mutex::new(None));
    let tls = shared.identity.capturing_client_config(seen.clone()).ok()?;
    let agent = ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .max_idle_connections(0)
        .timeout_connect(config.connect_timeout)
        .timeout(config.request_timeout)
        .tls_config(tls)
        .build();
    let response = agent
        .post(&format!("https://{addr}{REGISTER}"))
        .set("Content-Type", "application/json")
        .send_bytes(&serde_json::to_vec(&shared.device).ok()?)
        .ok()?;
    if response.status() != 200 {
        return None;
    }
    let mut device: DeviceInfo = serde_json::from_slice(&read_limited(response, 8192)?).ok()?;
    let presented = seen.lock().ok()?.clone()?;
    // The register response must describe the certificate the server actually presented.
    if !device.supported() || !device.fingerprint.eq_ignore_ascii_case(&presented) {
        return None;
    }
    device.port = Some(addr.port());
    device.protocol = Some("https".into());
    Some(PeerInfo {
        ip: addr.ip(),
        device,
        authenticated_fingerprint: Some(presented),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnet_hosts_cover_a_24_and_never_wider() {
        let hosts: Vec<_> = subnet_hosts(
            Ipv4Addr::new(192, 168, 1, 37),
            Ipv4Addr::new(255, 255, 255, 0),
        )
        .collect();
        assert_eq!(hosts.len(), 254);
        assert_eq!(hosts[0], Ipv4Addr::new(192, 168, 1, 1));
        assert_eq!(hosts[253], Ipv4Addr::new(192, 168, 1, 254));
        let wide: Vec<_> =
            subnet_hosts(Ipv4Addr::new(10, 1, 2, 3), Ipv4Addr::new(255, 0, 0, 0)).collect();
        assert_eq!(wide.len(), 254);
        assert_eq!(wide[0], Ipv4Addr::new(10, 1, 2, 1));
        let narrow: Vec<_> = subnet_hosts(
            Ipv4Addr::new(10, 1, 2, 9),
            Ipv4Addr::new(255, 255, 255, 248),
        )
        .collect();
        assert_eq!(
            narrow,
            (9..15)
                .map(|h| Ipv4Addr::new(10, 1, 2, h))
                .collect::<Vec<_>>()
        );
    }
}
