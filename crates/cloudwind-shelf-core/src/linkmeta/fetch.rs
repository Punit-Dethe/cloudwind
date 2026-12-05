//! The fetch pipeline: page (with manual, rule-checked redirects) -> metadata -> preview image.

use std::io::Read;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use url::{Host, Url};

use super::html::{self, find_ci};
use super::net::{classify_io, is_blocked_host_name, is_public_ip, HttpClient, HttpRequest};
use super::{ImageWriter, LinkError, LinkPreviewConfig};

const ACCEPT_HTML: &str = "text/html,application/xhtml+xml;q=0.9,*/*;q=0.1";
const ACCEPT_IMAGE: &str = "image/avif,image/webp,image/png,image/jpeg,image/gif,image/*;q=0.8";

/// What one fetch produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fetched {
    pub title: Option<String>,
    pub image: Option<PathBuf>,
    /// Why the preview image is missing although the page named one (debug logging only).
    pub image_error: Option<LinkError>,
}

/// Parse and validate a link: `http`/`https` only, a host, no embedded credentials, and (when
/// the guard is on) no `localhost`-like name or non-public IP literal.
pub fn check_url(raw: &str, cfg: &LinkPreviewConfig) -> Result<Url, LinkError> {
    let url = Url::parse(raw.trim()).map_err(|_| LinkError::InvalidUrl)?;
    check_parsed(&url, cfg)?;
    Ok(url)
}

fn check_parsed(url: &Url, cfg: &LinkPreviewConfig) -> Result<(), LinkError> {
    match url.scheme() {
        "http" | "https" => {}
        _ => return Err(LinkError::UnsupportedScheme),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(LinkError::InvalidUrl);
    }
    let host = url.host().ok_or(LinkError::InvalidUrl)?;
    if cfg.allow_non_public_targets {
        return Ok(());
    }
    let public = match host {
        Host::Domain(d) => !is_blocked_host_name(d),
        Host::Ipv4(ip) => is_public_ip(IpAddr::V4(ip)),
        Host::Ipv6(ip) => is_public_ip(IpAddr::V6(ip)),
    };
    if public {
        Ok(())
    } else {
        Err(LinkError::BlockedTarget)
    }
}

/// GET `start`, following at most `cfg.max_redirects` redirects. Every hop is re-checked with
/// [`check_parsed`] (the client re-checks resolved addresses), and an `https` -> `http` hop is
/// refused. Returns the final URL and its 2xx response.
fn get_following(
    client: &dyn HttpClient,
    cfg: &LinkPreviewConfig,
    start: Url,
    accept: &'static str,
    budget: Duration,
) -> Result<(Url, super::net::HttpResponse), LinkError> {
    let deadline = Instant::now() + budget;
    let mut url = start;
    let mut hops = 0u32;
    loop {
        check_parsed(&url, cfg)?;
        let timeout = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(LinkError::Timeout)?;
        let resp = client.get(&HttpRequest {
            url: &url,
            accept,
            timeout,
        })?;
        match resp.status {
            200..=299 => return Ok((url, resp)),
            300..=399 => {
                let Some(loc) = resp.location.as_deref() else {
                    return Err(LinkError::HttpStatus(resp.status));
                };
                hops += 1;
                if hops > cfg.max_redirects {
                    return Err(LinkError::TooManyRedirects);
                }
                let next = url.join(loc.trim()).map_err(|_| LinkError::BadRedirect)?;
                if url.scheme() == "https" && next.scheme() != "https" {
                    return Err(LinkError::InsecureRedirect);
                }
                url = next;
            }
            s => return Err(LinkError::HttpStatus(s)),
        }
    }
}

/// Read at most `cap` bytes of HTML, stopping early once `</head` has arrived.
fn read_html(body: &mut dyn Read, cap: usize) -> Result<Vec<u8>, LinkError> {
    let mut buf = Vec::with_capacity(16 * 1024);
    let mut chunk = [0u8; 8 * 1024];
    while buf.len() < cap {
        let want = chunk.len().min(cap - buf.len());
        let n = match body.read(&mut chunk[..want]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                // Whatever arrived before a timeout is still useful.
                if buf.is_empty() {
                    return Err(classify_io(&e));
                }
                break;
            }
        };
        let scan_from = buf.len().saturating_sub(6);
        buf.extend_from_slice(&chunk[..n]);
        if find_ci(&buf, scan_from, b"</head").is_some() {
            break;
        }
    }
    Ok(buf)
}

/// Read a whole body, failing with [`LinkError::TooLarge`] past `cap` bytes.
fn read_capped(body: &mut dyn Read, cap: usize) -> Result<Vec<u8>, LinkError> {
    let mut buf = Vec::new();
    body.take(cap as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| classify_io(&e))?;
    if buf.len() > cap {
        return Err(LinkError::TooLarge);
    }
    Ok(buf)
}

fn is_html_type(ct: Option<&str>) -> bool {
    // No Content-Type at all: assume HTML (common on small servers).
    ct.is_none_or(|t| t == "text/html" || t == "application/xhtml+xml")
}

/// File extension for a supported image, sniffed from its first bytes (the Content-Type alone
/// is not trusted). SVG is deliberately unsupported (it can carry scripts and external refs).
pub fn sniff_image_ext(data: &[u8]) -> Option<&'static str> {
    let starts = |p: &[u8]| data.starts_with(p);
    if starts(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if starts(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if starts(b"GIF87a") || starts(b"GIF89a") {
        Some("gif")
    } else if data.len() >= 12 && starts(b"RIFF") && &data[8..12] == b"WEBP" {
        Some("webp")
    } else if starts(b"BM") && data.len() > 14 {
        Some("bmp")
    } else if starts(&[0, 0, 1, 0]) {
        Some("ico")
    } else if data.len() >= 12
        && &data[4..8] == b"ftyp"
        && matches!(&data[8..12], b"avif" | b"avis")
    {
        Some("avif")
    } else {
        None
    }
}

/// Run the whole pipeline for one link. `cancelled` is polled between steps so a kill switch
/// stops work (and, importantly, the image write) promptly.
pub(crate) fn fetch_link(
    client: &dyn HttpClient,
    cfg: &LinkPreviewConfig,
    writer: &ImageWriter,
    file_stem: &str,
    raw_url: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<Fetched, LinkError> {
    let start = check_url(raw_url, cfg)?;
    let (page_url, mut resp) = get_following(client, cfg, start, ACCEPT_HTML, cfg.page_timeout)?;
    if !is_html_type(resp.content_type.as_deref()) {
        return Err(LinkError::UnsupportedContentType(
            resp.content_type.clone().unwrap_or_default(),
        ));
    }
    let bytes = read_html(&mut resp.body, cfg.max_html_bytes)?;
    drop(resp);
    if cancelled() {
        return Err(LinkError::Cancelled);
    }
    let meta = html::extract(&bytes);
    let title = meta.best_title().map(str::to_owned);

    let mut out = Fetched {
        title,
        image: None,
        image_error: None,
    };
    if !cfg.fetch_images {
        return Ok(out);
    }
    let Some(img_ref) = meta.best_image().or(meta.icon.as_deref()) else {
        return Ok(out);
    };
    let base = meta
        .base_href
        .as_deref()
        .and_then(|b| page_url.join(b).ok())
        .filter(|b| matches!(b.scheme(), "http" | "https"))
        .unwrap_or_else(|| page_url.clone());
    match fetch_image(
        client, cfg, writer, file_stem, &base, &page_url, img_ref, cancelled,
    ) {
        Ok(p) => out.image = Some(p),
        Err(LinkError::Cancelled) => return Err(LinkError::Cancelled),
        Err(e) => out.image_error = Some(e),
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn fetch_image(
    client: &dyn HttpClient,
    cfg: &LinkPreviewConfig,
    writer: &ImageWriter,
    file_stem: &str,
    base: &Url,
    page_url: &Url,
    img_ref: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<PathBuf, LinkError> {
    let img_url = base.join(img_ref).map_err(|_| LinkError::InvalidUrl)?;
    // Same rule as redirects: an https page never leads to a plain-http fetch.
    if page_url.scheme() == "https" && img_url.scheme() == "http" {
        return Err(LinkError::InsecureRedirect);
    }
    let (_, mut resp) = get_following(client, cfg, img_url, ACCEPT_IMAGE, cfg.image_timeout)?;
    let ct = resp.content_type.clone().unwrap_or_default();
    if !ct.starts_with("image/") || ct.starts_with("image/svg") {
        return Err(LinkError::UnsupportedContentType(ct));
    }
    if resp
        .content_length
        .is_some_and(|n| n > cfg.max_image_bytes as u64)
    {
        return Err(LinkError::TooLarge);
    }
    let data = read_capped(&mut resp.body, cfg.max_image_bytes)?;
    drop(resp);
    let ext = sniff_image_ext(&data).ok_or(LinkError::UnsupportedContentType(ct))?;
    if cancelled() {
        return Err(LinkError::Cancelled);
    }
    writer(&format!("{file_stem}.{ext}"), &data).map_err(|e| LinkError::Write(e.to_string()))
}
