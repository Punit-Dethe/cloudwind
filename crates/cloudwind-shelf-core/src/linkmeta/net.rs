//! Network side of link previews: the SSRF guard (public-address check applied *after* DNS
//! resolution, inside the connection path so DNS rebinding cannot slip past it) and the
//! `ureq`-backed [`HttpClient`].

use std::error::Error as _;
use std::fmt;
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use super::{LinkError, LinkPreviewConfig};

/// The one User-Agent sent with every request. Generic on purpose: it names no user, machine,
/// app or version.
pub const USER_AGENT: &str = "Mozilla/5.0 (compatible; LinkPreview/1.0)";

/// One GET request (redirects are *not* followed by the client; the pipeline does that).
#[derive(Debug, Clone)]
pub struct HttpRequest<'a> {
    pub url: &'a url::Url,
    /// Value of the `Accept` header.
    pub accept: &'static str,
    /// Time left for the whole request, including reading the body.
    pub timeout: Duration,
}

/// A response with any status (3xx, 4xx and 5xx included). The body is read lazily.
pub struct HttpResponse {
    pub status: u16,
    pub location: Option<String>,
    /// Lower-cased media type without parameters (`text/html`), if the header was present.
    pub content_type: Option<String>,
    pub content_length: Option<u64>,
    pub body: Box<dyn Read + Send>,
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("location", &self.location)
            .field("content_type", &self.content_type)
            .field("content_length", &self.content_length)
            .finish_non_exhaustive()
    }
}

/// A minimal HTTP client: one GET, no redirects, no cookies. Implementations that do real
/// network I/O must refuse non-public targets after DNS resolution (see [`GuardedResolver`])
/// unless explicitly configured otherwise.
pub trait HttpClient: Send + Sync {
    fn get(&self, req: &HttpRequest<'_>) -> Result<HttpResponse, LinkError>;
}

/// DNS lookup function: `"host:port"` (IPv6 hosts in brackets) to socket addresses.
pub type LookupFn = Arc<dyn Fn(&str) -> io::Result<Vec<SocketAddr>> + Send + Sync>;

/// The system resolver.
pub fn system_lookup() -> LookupFn {
    Arc::new(|netloc: &str| netloc.to_socket_addrs().map(|a| a.collect()))
}

/// Marker error inside the `io::Error` a [`GuardedResolver`] returns for a refused target, so
/// the client can report [`LinkError::BlockedTarget`] instead of a generic DNS failure.
#[derive(Debug)]
pub struct NonPublicTarget;

impl fmt::Display for NonPublicTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("refusing non-public target")
    }
}

impl std::error::Error for NonPublicTarget {}

fn blocked() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, NonPublicTarget)
}

/// Resolves a host and, when guarding, refuses it if the name is `localhost`-like or **any**
/// resolved address is non-public (see [`is_public_ip`]).
#[derive(Clone)]
pub struct GuardedResolver {
    lookup: LookupFn,
    guard: bool,
}

impl GuardedResolver {
    /// `guard = false` disables the public-address check (loopback tests only).
    pub fn new(lookup: LookupFn, guard: bool) -> Self {
        Self { lookup, guard }
    }

    pub fn resolve_checked(&self, netloc: &str) -> io::Result<Vec<SocketAddr>> {
        if self.guard && is_blocked_host_name(netloc_host(netloc)) {
            return Err(blocked());
        }
        let addrs = (self.lookup)(netloc)?;
        if addrs.is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no addresses"));
        }
        if self.guard && addrs.iter().any(|a| !is_public_ip(a.ip())) {
            return Err(blocked());
        }
        Ok(addrs)
    }
}

impl ureq::Resolver for GuardedResolver {
    fn resolve(&self, netloc: &str) -> io::Result<Vec<SocketAddr>> {
        self.resolve_checked(netloc)
    }
}

/// Host part of `"host:port"` / `"[v6]:port"`.
fn netloc_host(netloc: &str) -> &str {
    let host = match netloc.rsplit_once(':') {
        Some((h, p)) if p.bytes().all(|c| c.is_ascii_digit()) => h,
        _ => netloc,
    };
    host.trim_start_matches('[').trim_end_matches(']')
}

/// `localhost`, `*.localhost` (with or without a trailing dot), or an empty host.
pub fn is_blocked_host_name(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    h.is_empty() || h == "localhost" || h.ends_with(".localhost")
}

/// Whether an address is a normal, globally routable unicast address. Refused: unspecified,
/// loopback, RFC 1918 private, link-local, CGNAT (100.64/10), multicast, broadcast, reserved
/// and documentation ranges, benchmarking (198.18/15), IETF (192.0.0/24); for IPv6 also unique
/// local (fc00::/7), link-local (fe80::/10), site-local (fec0::/10), discard (100::/64),
/// Teredo (2001::/32), and IPv4-mapped/compatible/NAT64/6to4 forms of any refused IPv4.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..128).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224)
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let embedded_v4 =
        |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    if ip.is_unspecified() || ip.is_loopback() {
        return false;
    }
    // IPv4-mapped ::ffff:a.b.c.d and IPv4-compatible ::a.b.c.d
    if s[..5] == [0; 5] && (s[5] == 0xffff || s[5] == 0) {
        return is_public_v4(embedded_v4(s[6], s[7]));
    }
    // NAT64 well-known prefix 64:ff9b::/96
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0; 4] {
        return is_public_v4(embedded_v4(s[6], s[7]));
    }
    // 6to4 2002:AABB:CCDD::/48
    if s[0] == 0x2002 {
        return is_public_v4(embedded_v4(s[1], s[2]));
    }
    !((s[0] & 0xff00) == 0xff00          // multicast
        || (s[0] & 0xfe00) == 0xfc00     // unique local
        || (s[0] & 0xffc0) == 0xfe80     // link-local
        || (s[0] & 0xffc0) == 0xfec0     // site-local (deprecated)
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || (s[0] == 0x2001 && s[1] == 0)  // Teredo
        || (s[0] == 0x0100 && s[1..4] == [0; 3])) // discard-only
}

/// The production client: `ureq` with a connect timeout, no redirects, no cookies, no proxy
/// from the environment, a fixed User-Agent and the SSRF-guarded resolver.
pub struct UreqClient {
    agent: ureq::Agent,
}

impl UreqClient {
    /// Uses the system resolver; the guard is on unless `cfg.allow_non_public_targets`.
    pub fn new(cfg: &LinkPreviewConfig) -> Self {
        Self::with_lookup(cfg, system_lookup())
    }

    pub fn with_lookup(cfg: &LinkPreviewConfig, lookup: LookupFn) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(cfg.connect_timeout)
            .timeout(cfg.page_timeout)
            .redirects(0)
            .user_agent(USER_AGENT)
            .resolver(GuardedResolver::new(lookup, !cfg.allow_non_public_targets))
            .build();
        Self { agent }
    }
}

impl HttpClient for UreqClient {
    fn get(&self, req: &HttpRequest<'_>) -> Result<HttpResponse, LinkError> {
        let call = self
            .agent
            .request_url("GET", req.url)
            .timeout(req.timeout)
            .set("Accept", req.accept)
            .call();
        let resp = match call {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(ureq::Error::Transport(t)) => return Err(classify_transport(&t)),
        };
        let content_type = resp
            .header("content-type")
            .map(|_| resp.content_type().trim().to_ascii_lowercase());
        Ok(HttpResponse {
            status: resp.status(),
            location: resp.header("location").map(str::to_owned),
            content_type,
            content_length: resp
                .header("content-length")
                .and_then(|v| v.trim().parse().ok()),
            body: Box::new(resp.into_reader()),
        })
    }
}

/// Map a transport error to a [`LinkError`] without carrying the URL (ureq's `Display` for
/// the whole error includes it; links are user data).
fn classify_transport(t: &ureq::Transport) -> LinkError {
    let mut src: Option<&(dyn std::error::Error + 'static)> = t.source();
    while let Some(e) = src {
        if e.is::<NonPublicTarget>() {
            return LinkError::BlockedTarget;
        }
        if let Some(io) = e.downcast_ref::<io::Error>() {
            if io
                .get_ref()
                .is_some_and(|inner| inner.is::<NonPublicTarget>())
            {
                return LinkError::BlockedTarget;
            }
            if matches!(
                io.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) {
                return LinkError::Timeout;
            }
        }
        src = e.source();
    }
    match t.kind() {
        ureq::ErrorKind::InvalidUrl | ureq::ErrorKind::UnknownScheme => LinkError::InvalidUrl,
        kind => LinkError::Network(kind.to_string()),
    }
}

/// Map a body read error.
pub(crate) fn classify_io(e: &io::Error) -> LinkError {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => LinkError::Timeout,
        k => LinkError::Network(format!("read: {k}")),
    }
}
