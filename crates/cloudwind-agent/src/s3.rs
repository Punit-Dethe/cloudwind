//! Direct S3-compatible bucket inbox over HTTPS with AWS Signature Version 4.
//!
//! Works with any S3-compatible object storage provider: AWS S3, Cloudflare R2,
//! Backblaze B2, MinIO, Wasabi, DigitalOcean Spaces, Oracle Object Storage,
//! Hetzner Object Storage, Garage, Ceph RGW, etc.
//!
//! Bucket key layout (under optional normalized `prefix`, e.g. `""` or `"cloudwind/"`):
//!   - `{prefix}o/{id}`          Encrypted `.cwnd` payload (32-hex random object ID)
//!   - `{prefix}r/{id}`          Tiny sync receipt `{"synced_at": <unix_secs>}` (never leaks plaintext hashes/names)
//!   - `{prefix}meta/lan_hint`   Encrypted PC LAN address hint (same format as Worker `/v1/lan`)
//!   - `{prefix}meta/phone_seen` Phone heartbeat timestamp for `phone_last_seen` health

use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, Context, Result};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    inbox::{Inbox, Receipt},
    remote::{Health, PART_SIZE, SINGLE_MAX},
};

pub const DEFAULT_CAP_BYTES: u64 = 8 * 1024 * 1024 * 1024; // 8 GiB (matches Worker)
pub const DEFAULT_GRACE_DAYS: u64 = 7;
const SOFT_FRACTION_NUM: u64 = 6;
const SOFT_FRACTION_DEN: u64 = 10;
const STALE_UPLOAD_SECS: u64 = 24 * 3600;
const MAX_ATTEMPTS: u32 = 6;
const MAX_LIST_PAGES: usize = 50;

fn default_path_style() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct S3Cfg {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    #[serde(default = "default_path_style")]
    pub path_style: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grace_days: Option<u64>,
}

impl S3Cfg {
    pub fn normalized_prefix(&self) -> String {
        normalize_prefix(self.prefix.as_deref())
    }

    pub fn effective_cap_bytes(&self) -> u64 {
        self.cap_bytes.filter(|&b| b > 0).unwrap_or(DEFAULT_CAP_BYTES)
    }

    pub fn effective_grace_days(&self) -> u64 {
        self.grace_days.unwrap_or(DEFAULT_GRACE_DAYS)
    }

    pub fn display_host(&self) -> String {
        let ep = self.endpoint.trim().trim_end_matches('/');
        let host = ep
            .strip_prefix("https://")
            .or_else(|| ep.strip_prefix("http://"))
            .unwrap_or(ep)
            .split('/')
            .next()
            .unwrap_or(ep);
        format!("{} · {}", self.bucket, host)
    }

    pub fn validate(&self) -> Result<()> {
        let ep = self.endpoint.trim();
        if !(ep.starts_with("https://") || ep.starts_with("http://")) {
            bail!("S3 endpoint must start with https:// or http://");
        }
        parse_endpoint(ep)?;
        if self.bucket.trim().is_empty() {
            bail!("S3 bucket name cannot be empty");
        }
        if self.bucket.contains('/') || self.bucket.contains(' ') {
            bail!("S3 bucket name cannot contain slashes or spaces");
        }
        if self.region.trim().is_empty() {
            bail!("S3 region cannot be empty (use \"auto\" for R2 or e.g. \"us-east-1\")");
        }
        if self.access_key_id.trim().is_empty() {
            bail!("S3 access key ID cannot be empty");
        }
        if self.secret_access_key.trim().is_empty() {
            bail!("S3 secret access key cannot be empty");
        }
        Ok(())
    }
}

pub fn normalize_prefix(raw: Option<&str>) -> String {
    let trimmed = raw.unwrap_or("").trim().trim_matches('/');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}/")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedEndpoint {
    scheme: String,
    authority: String,
    base_path: String,
}

fn parse_endpoint(raw: &str) -> Result<ParsedEndpoint> {
    let trimmed = raw.trim().trim_end_matches('/');
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else {
        bail!("S3 endpoint must start with https:// or http://");
    };
    if rest.is_empty() {
        bail!("S3 endpoint host is missing");
    }
    let (authority, base_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].trim_end_matches('/')),
        None => (rest, ""),
    };
    if authority.is_empty() {
        bail!("S3 endpoint host is missing");
    }
    Ok(ParsedEndpoint {
        scheme: scheme.to_string(),
        authority: authority.to_string(),
        base_path: base_path.to_string(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Object {
    pub key: String,
    pub size: u64,
    pub last_modified: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3MultipartUpload {
    pub key: String,
    pub upload_id: String,
    pub initiated: u64,
}

pub struct S3Inbox {
    cfg: S3Cfg,
    endpoint: ParsedEndpoint,
    prefix: String,
    agent: ureq::Agent,
    pub backoff: Duration,
    last_maintenance_at: Mutex<u64>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl S3Inbox {
    pub fn new(cfg: S3Cfg) -> Result<Self> {
        let agent = ureq::AgentBuilder::new()
            .try_proxy_from_env(true)
            .max_idle_connections(1)
            .max_idle_connections_per_host(1)
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(60))
            .timeout_write(Duration::from_secs(60))
            .build();
        Self::with_agent(cfg, agent)
    }

    pub fn with_agent(cfg: S3Cfg, agent: ureq::Agent) -> Result<Self> {
        cfg.validate()?;
        let endpoint = parse_endpoint(&cfg.endpoint)?;
        let prefix = cfg.normalized_prefix();
        Ok(Self {
            cfg,
            endpoint,
            prefix,
            agent,
            backoff: Duration::from_secs(1),
            last_maintenance_at: Mutex::new(0),
        })
    }

    fn obj_key(&self, id: &str) -> String {
        format!("{}o/{id}", self.prefix)
    }

    fn receipt_key(&self, id: &str) -> String {
        format!("{}r/{id}", self.prefix)
    }

    fn lan_hint_key(&self) -> String {
        format!("{}meta/lan_hint", self.prefix)
    }

    fn phone_seen_key(&self) -> String {
        format!("{}meta/phone_seen", self.prefix)
    }

    fn build_target(&self, key: &str) -> (String, String, String) {
        let (host, raw_path) = if self.cfg.path_style {
            let p = if key.is_empty() {
                format!("{}/{}", self.endpoint.base_path, self.cfg.bucket)
            } else {
                format!("{}/{}/{}", self.endpoint.base_path, self.cfg.bucket, key.trim_start_matches('/'))
            };
            (self.endpoint.authority.clone(), p)
        } else {
            let host = format!("{}.{}", self.cfg.bucket, self.endpoint.authority);
            let p = if key.is_empty() {
                if self.endpoint.base_path.is_empty() {
                    "/".to_string()
                } else {
                    self.endpoint.base_path.clone()
                }
            } else {
                format!("{}/{}", self.endpoint.base_path, key.trim_start_matches('/'))
            };
            (host, p)
        };
        let canonical_uri = encode_uri_path(&raw_path);
        let url = format!("{}://{}{}", self.endpoint.scheme, host, canonical_uri);
        (host, canonical_uri, url)
    }

    fn signed_req(
        &self,
        method: &str,
        key: &str,
        query: &[(&str, &str)],
        payload_sha256: &str,
    ) -> ureq::Request {
        let (host, canonical_uri, base_url) = self.build_target(key);
        let canonical_query = canonical_query_string(query);
        let full_url = if canonical_query.is_empty() {
            base_url
        } else {
            format!("{base_url}?{canonical_query}")
        };
        let signed = sign_v4(
            method,
            &canonical_uri,
            &canonical_query,
            &host,
            payload_sha256,
            now_secs(),
            &self.cfg.region,
            &self.cfg.access_key_id,
            &self.cfg.secret_access_key,
        );
        self.agent
            .request(method, &full_url)
            .set("host", &host)
            .set("x-amz-date", &signed.amz_date)
            .set("x-amz-content-sha256", payload_sha256)
            .set("authorization", &signed.authorization)
    }

    /// Verify bucket reachability and credentials with a minimal read-only ListObjectsV2 call.
    pub fn check_access(&self) -> Result<()> {
        let query = [
            ("list-type", "2"),
            ("max-keys", "1"),
            ("prefix", self.prefix.as_str()),
        ];
        match self.signed_req("GET", "", &query, EMPTY_SHA256).call() {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(code, resp)) => {
                let body = resp.into_string().unwrap_or_default();
                Err(s3_http_error("checking S3 bucket access", code, &body))
            }
            Err(e) => Err(anyhow!("could not reach S3 endpoint: {e}")),
        }
    }

    fn list_objects(&self, full_prefix: &str) -> Result<Vec<S3Object>> {
        let mut all = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let mut query: Vec<(&str, &str)> = vec![("list-type", "2"), ("prefix", full_prefix)];
            if let Some(ref t) = token {
                query.push(("continuation-token", t.as_str()));
            }
            let resp = match self.signed_req("GET", "", &query, EMPTY_SHA256).call() {
                Ok(r) => r,
                Err(ureq::Error::Status(code, r)) => {
                    let body = r.into_string().unwrap_or_default();
                    return Err(s3_http_error("listing S3 bucket", code, &body));
                }
                Err(e) => return Err(anyhow!("listing S3 bucket failed: {e}")),
            };
            let xml = resp.into_string().context("reading S3 list response")?;
            let (page, next_token) = parse_list_objects_v2(&xml);
            all.extend(page);
            match next_token {
                Some(t) if !t.is_empty() => token = Some(t),
                _ => break,
            }
        }
        Ok(all)
    }

    fn list_multipart_uploads(&self, full_prefix: &str) -> Result<Vec<S3MultipartUpload>> {
        let query = [("prefix", full_prefix), ("uploads", "")];
        let resp = match self.signed_req("GET", "", &query, EMPTY_SHA256).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                return Err(s3_http_error("listing multipart uploads", code, &body));
            }
            Err(e) => return Err(anyhow!("listing multipart uploads failed: {e}")),
        };
        let xml = resp.into_string().context("reading multipart list response")?;
        Ok(parse_list_multipart_uploads(&xml))
    }

    fn delete_object(&self, key: &str) -> Result<()> {
        match self.signed_req("DELETE", key, &[], EMPTY_SHA256).call() {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(404, _)) => Ok(()),
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                Err(s3_http_error("deleting S3 object", code, &body))
            }
            Err(e) => Err(anyhow!("deleting S3 object failed: {e}")),
        }
    }

    fn abort_multipart(&self, key: &str, upload_id: &str) -> Result<()> {
        let query = [("uploadId", upload_id)];
        match self.signed_req("DELETE", key, &query, EMPTY_SHA256).call() {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(404, _)) => Ok(()),
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                Err(s3_http_error("aborting multipart upload", code, &body))
            }
            Err(e) => Err(anyhow!("aborting multipart upload failed: {e}")),
        }
    }

    fn put_bytes(&self, key: &str, bytes: &[u8], content_type: &str) -> Result<()> {
        let sha = sha256_hex(bytes);
        match self
            .signed_req("PUT", key, &[], &sha)
            .set("content-type", content_type)
            .set("content-length", &bytes.len().to_string())
            .send_bytes(bytes)
        {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                Err(s3_http_error("uploading to S3", code, &body))
            }
            Err(e) => Err(anyhow!("uploading to S3 failed: {e}")),
        }
    }

    fn extract_id<'a>(&self, key: &'a str, sub: &str) -> Option<&'a str> {
        let full = format!("{}{sub}/", self.prefix);
        let id = key.strip_prefix(&full)?;
        if valid_id(id) { Some(id) } else { None }
    }

    pub fn health(&self) -> Result<Health> {
        let objs = self.list_objects(&self.prefix)?;
        let o_prefix = format!("{}o/", self.prefix);
        let r_prefix = format!("{}r/", self.prefix);
        let phone_key = self.phone_seen_key();

        let mut receipts: HashSet<String> = HashSet::new();
        let mut phone_last_seen: Option<u64> = None;
        for o in &objs {
            if let Some(id) = o.key.strip_prefix(&r_prefix) {
                if valid_id(id) {
                    receipts.insert(id.to_string());
                }
            } else if o.key == phone_key && o.last_modified > 0 {
                phone_last_seen = Some(o.last_modified);
            }
        }

        let mut pending_count = 0u64;
        let mut pending_bytes = 0u64;
        let mut inbox_bytes = 0u64;
        for o in &objs {
            if let Some(id) = o.key.strip_prefix(&o_prefix) {
                if valid_id(id) {
                    inbox_bytes = inbox_bytes.saturating_add(o.size);
                    if !receipts.contains(id) {
                        pending_count += 1;
                        pending_bytes = pending_bytes.saturating_add(o.size);
                    }
                }
            }
        }

        Ok(Health {
            phone_last_seen,
            pending_count,
            pending_bytes,
            inbox_bytes,
            cap_bytes: self.cfg.effective_cap_bytes(),
            now: now_secs(),
        })
    }

    /// Publish the encrypted LAN address hint to `{prefix}meta/lan_hint`.
    pub fn put_lan_hint(&self, payload: &str) -> Result<()> {
        self.put_bytes(&self.lan_hint_key(), payload.as_bytes(), "text/plain; charset=utf-8")
            .context("publishing LAN hint to S3")
    }

    /// Purge synced copies past `grace_days`, evict oldest synced copies if usage exceeds 60% soft cap,
    /// and abort abandoned multipart uploads older than 24 hours. Unsynced objects are NEVER deleted.
    /// Throttled to run at most once every 10 minutes unless forced via `run_maintenance_at`.
    pub fn maybe_maintain(&self) -> Result<usize> {
        let now = now_secs();
        {
            let last = *self.last_maintenance_at.lock().unwrap_or_else(|e| e.into_inner());
            if now.saturating_sub(last) < 600 {
                return Ok(0);
            }
        }
        let purged = self.run_maintenance_at(now)?;
        *self.last_maintenance_at.lock().unwrap_or_else(|e| e.into_inner()) = now;
        Ok(purged)
    }

    pub fn run_maintenance_at(&self, now: u64) -> Result<usize> {
        let objs = self.list_objects(&self.prefix)?;
        let o_prefix = format!("{}o/", self.prefix);
        let r_prefix = format!("{}r/", self.prefix);

        let mut receipts: HashMap<String, u64> = HashMap::new();
        for o in &objs {
            if let Some(id) = o.key.strip_prefix(&r_prefix) {
                if valid_id(id) {
                    receipts.insert(id.to_string(), o.last_modified);
                }
            }
        }

        let grace_secs = self.cfg.effective_grace_days().saturating_mul(86_400);
        let cap = self.cfg.effective_cap_bytes();
        let soft = cap.saturating_mul(SOFT_FRACTION_NUM) / SOFT_FRACTION_DEN;

        let mut total_bytes = 0u64;
        let mut synced_objs: Vec<(String, u64, u64)> = Vec::new(); // (key, size, synced_at)
        for o in &objs {
            if let Some(id) = o.key.strip_prefix(&o_prefix) {
                if valid_id(id) {
                    total_bytes = total_bytes.saturating_add(o.size);
                    if let Some(&synced_at) = receipts.get(id) {
                        synced_objs.push((o.key.clone(), o.size, synced_at));
                    }
                }
            }
        }

        // Oldest synced first.
        synced_objs.sort_by_key(|x| x.2);

        let mut purged = 0usize;
        for (key, size, synced_at) in synced_objs {
            let past_grace = synced_at > 0 && now.saturating_sub(synced_at) > grace_secs;
            let over_soft = total_bytes > soft;
            if past_grace || over_soft {
                if self.delete_object(&key).is_ok() {
                    total_bytes = total_bytes.saturating_sub(size);
                    purged += 1;
                }
            }
        }

        // Best-effort abort of abandoned multipart uploads older than 24h.
        if let Ok(uploads) = self.list_multipart_uploads(&o_prefix) {
            for u in uploads {
                if u.initiated > 0 && now.saturating_sub(u.initiated) > STALE_UPLOAD_SECS {
                    let _ = self.abort_multipart(&u.key, &u.upload_id);
                }
            }
        }

        Ok(purged)
    }

    /// Upload an encrypted file as the phone would (used by `cloudwind upload` and tests).
    pub fn upload(&self, id: &str, file: &Path) -> Result<()> {
        if !valid_id(id) {
            bail!("bad object id: {id}");
        }
        let key = self.obj_key(id);
        let size = file.metadata()?.len();
        if size <= SINGLE_MAX {
            let sha = sha256_file_range(file, 0, size)?;
            let f = File::open(file)?;
            match self
                .signed_req("PUT", &key, &[], &sha)
                .set("content-type", "application/octet-stream")
                .set("content-length", &size.to_string())
                .send(f)
            {
                Ok(_) => return Ok(()),
                Err(ureq::Error::Status(code, r)) => {
                    let body = r.into_string().unwrap_or_default();
                    return Err(s3_http_error("uploading object to S3", code, &body));
                }
                Err(e) => return Err(anyhow!("uploading object to S3 failed: {e}")),
            }
        }

        // Multipart upload for large files (> 64 MiB), fixed 8 MiB parts.
        let init_resp = match self.signed_req("POST", &key, &[("uploads", "")], EMPTY_SHA256).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                return Err(s3_http_error("starting S3 multipart upload", code, &body));
            }
            Err(e) => return Err(anyhow!("starting S3 multipart upload failed: {e}")),
        };
        let init_xml = init_resp.into_string()?;
        let upload_id = xml_tag_text(&init_xml, "UploadId")
            .filter(|s| !s.is_empty())
            .context("S3 CreateMultipartUpload returned no UploadId")?;

        let mut f = File::open(file)?;
        let mut parts: Vec<(u32, String)> = Vec::new();
        let (mut part_num, mut off) = (1u32, 0u64);
        while off < size {
            let len = PART_SIZE.min(size - off);
            let sha = sha256_file_range(file, off, len)?;
            f.seek(SeekFrom::Start(off))?;
            let pn_str = part_num.to_string();
            let query = [("partNumber", pn_str.as_str()), ("uploadId", upload_id.as_str())];
            let resp = match self
                .signed_req("PUT", &key, &query, &sha)
                .set("content-length", &len.to_string())
                .send((&mut f).take(len))
            {
                Ok(r) => r,
                Err(e) => {
                    let _ = self.abort_multipart(&key, &upload_id);
                    return Err(anyhow!("S3 upload part {part_num} failed: {e}"));
                }
            };
            let etag = resp
                .header("etag")
                .context("S3 UploadPart missing ETag header")?
                .to_string();
            parts.push((part_num, etag));
            part_num += 1;
            off += len;
        }

        let mut xml_body = String::from("<CompleteMultipartUpload>");
        for (n, etag) in &parts {
            xml_body.push_str("<Part><PartNumber>");
            xml_body.push_str(&n.to_string());
            xml_body.push_str("</PartNumber><ETag>");
            xml_body.push_str(&xml_escape(etag));
            xml_body.push_str("</ETag></Part>");
        }
        xml_body.push_str("</CompleteMultipartUpload>");
        let sha = sha256_hex(xml_body.as_bytes());
        match self
            .signed_req("POST", &key, &[("uploadId", upload_id.as_str())], &sha)
            .set("content-type", "application/xml")
            .set("content-length", &xml_body.len().to_string())
            .send_bytes(xml_body.as_bytes())
        {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(code, r)) => {
                let body = r.into_string().unwrap_or_default();
                Err(s3_http_error("completing S3 multipart upload", code, &body))
            }
            Err(e) => Err(anyhow!("completing S3 multipart upload failed: {e}")),
        }
    }
}

impl Inbox for S3Inbox {
    fn pending(&self) -> Result<Vec<String>> {
        let objs = self.list_objects(&format!("{}o/", self.prefix))?;
        let rcpts = self.list_objects(&format!("{}r/", self.prefix))?;
        let synced: HashSet<&str> = rcpts
            .iter()
            .filter_map(|o| self.extract_id(&o.key, "r"))
            .collect();
        let mut pending: Vec<(u64, String)> = objs
            .iter()
            .filter_map(|o| {
                let id = self.extract_id(&o.key, "o")?;
                if synced.contains(id) {
                    None
                } else {
                    Some((o.last_modified, id.to_string()))
                }
            })
            .collect();
        pending.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        Ok(pending.into_iter().map(|(_, id)| id).collect())
    }

    fn fetch(&self, id: &str, dest: &Path) -> Result<()> {
        let key = self.obj_key(id);
        let mut attempt = 0u32;
        loop {
            let have = dest.metadata().map(|m| m.len()).unwrap_or(0);
            let mut req = self.signed_req("GET", &key, &[], EMPTY_SHA256);
            if have > 0 {
                req = req.set("range", &format!("bytes={have}-"));
            }
            let outcome: Result<()> = match req.call() {
                Ok(resp) => {
                    let resumed = resp.status() == 206;
                    let want: Option<u64> = resp.header("content-length").and_then(|v| v.parse().ok());
                    let mut f = if resumed {
                        OpenOptions::new().append(true).open(dest)?
                    } else {
                        File::create(dest)?
                    };
                    match std::io::copy(&mut resp.into_reader(), &mut f) {
                        Ok(n) if want.map_or(true, |w| w == n) => return Ok(()),
                        Ok(n) => Err(anyhow!("short S3 download ({n} of {want:?} bytes)")),
                        Err(e) => Err(e.into()),
                    }
                }
                Err(ureq::Error::Status(416, _)) if have > 0 => {
                    let _ = std::fs::remove_file(dest);
                    Err(anyhow!("stale partial S3 download"))
                }
                Err(ureq::Error::Status(429, _)) | Err(ureq::Error::Status(503, _)) => {
                    Err(anyhow!("S3 rate limited / busy"))
                }
                Err(ureq::Error::Status(code, _)) if code >= 500 => {
                    Err(anyhow!("S3 server error {code}"))
                }
                Err(ureq::Error::Status(code, r)) => {
                    let body = r.into_string().unwrap_or_default();
                    return Err(s3_http_error("downloading from S3", code, &body));
                }
                Err(e @ ureq::Error::Transport(_)) => Err(e.into()),
            };
            attempt += 1;
            if attempt >= MAX_ATTEMPTS {
                return outcome.context("S3 download kept failing");
            }
            std::thread::sleep(self.backoff * 2u32.pow(attempt - 1).min(30));
        }
    }

    fn put_receipt(&self, id: &str, r: &Receipt) -> Result<()> {
        let ts = if r.synced_at > 0 { r.synced_at } else { now_secs() };
        let body = format!(r#"{{"synced_at":{ts}}}"#);
        self.put_bytes(&self.receipt_key(id), body.as_bytes(), "application/json")
            .context("writing S3 sync receipt")
    }
}

impl Inbox for std::sync::Arc<S3Inbox> {
    fn pending(&self) -> Result<Vec<String>> {
        (**self).pending()
    }
    fn fetch(&self, id: &str, dest: &Path) -> Result<()> {
        (**self).fetch(id, dest)
    }
    fn put_receipt(&self, id: &str, r: &Receipt) -> Result<()> {
        (**self).put_receipt(id, r)
    }
}

impl crate::lan::CloudLink for S3Inbox {
    fn pending_ids(&self) -> Result<HashSet<String>> {
        Ok(Inbox::pending(self)?.into_iter().collect())
    }
    fn mark_synced(&self, id: &str) -> Result<()> {
        self.put_receipt(id, &Receipt { sha256: String::new(), synced_at: now_secs() })
    }
}

// ==================== AWS Signature Version 4 ====================

const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

struct SigV4Headers {
    amz_date: String,
    authorization: String,
}

#[allow(clippy::too_many_arguments)]
fn sign_v4(
    method: &str,
    canonical_uri: &str,
    canonical_query: &str,
    host: &str,
    payload_sha256: &str,
    unix_secs: u64,
    region: &str,
    access_key_id: &str,
    secret_access_key: &str,
) -> SigV4Headers {
    let (amz_date, date_stamp) = format_amz_date(unix_secs);
    let canonical_headers = format!(
        "host:{host}\nx-amz-content-sha256:{payload_sha256}\nx-amz-date:{amz_date}\n"
    );
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_sha256}"
    );
    let credential_scope = format!("{date_stamp}/{region}/s3/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let k_secret = format!("AWS4{secret_access_key}");
    let k_date = hmac_sha256(k_secret.as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let sig = hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access_key_id}/{credential_scope}, SignedHeaders={signed_headers}, Signature={sig}"
    );
    SigV4Headers {
        amz_date,
        authorization,
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex_lower(&h.finalize())
}

fn sha256_file_range(path: &Path, offset: u64, len: u64) -> Result<String> {
    let mut f = File::open(path)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut left = len;
    while left > 0 {
        let want = (buf.len() as u64).min(left) as usize;
        let n = f.read(&mut buf[..want])?;
        if n == 0 {
            bail!("file shorter than expected while hashing");
        }
        h.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(hex_lower(&h.finalize()))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
}

fn uri_encode(s: &str, encode_slash: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if is_unreserved(b) || (!encode_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn encode_uri_path(path: &str) -> String {
    let normalized = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    uri_encode(&normalized, false)
}

fn canonical_query_string(params: &[(&str, &str)]) -> String {
    if params.is_empty() {
        return String::new();
    }
    let mut encoded: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| (uri_encode(k, true), uri_encode(v, true)))
        .collect();
    encoded.sort();
    encoded
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Convert Unix epoch seconds to UTC `(YYYYMMDDTHHMMSSZ, YYYYMMDD)` using Howard Hinnant's civil calendar algorithm.
pub(crate) fn format_amz_date(unix_secs: u64) -> (String, String) {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }

    let date_stamp = format!("{y:04}{m:02}{d:02}");
    let amz_date = format!("{date_stamp}T{hour:02}{min:02}{sec:02}Z");
    (amz_date, date_stamp)
}

/// Parse an ISO-8601 UTC timestamp like `2026-12-03T18:50:38.000Z` into Unix epoch seconds.
pub(crate) fn parse_iso8601_utc(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.len() < 19 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let m: u32 = s.get(5..7)?.parse().ok()?;
    let d: u32 = s.get(8..10)?.parse().ok()?;
    let hh: u64 = s.get(11..13)?.parse().ok()?;
    let mm: u64 = s.get(14..16)?.parse().ok()?;
    let ss: u64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = (y_adj - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hh * 3600 + mm * 60 + ss)
}

// ==================== Minimal S3 XML Helpers ====================

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn xml_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(idx) = rest.find('&') {
        out.push_str(&rest[..idx]);
        rest = &rest[idx + 1..];
        if let Some(end) = rest.find(';') {
            let ent = &rest[..end];
            match ent {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    if let Some(ch) = u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32) {
                        out.push(ch);
                    }
                }
                _ if ent.starts_with('#') => {
                    if let Some(ch) = ent[1..].parse::<u32>().ok().and_then(char::from_u32) {
                        out.push(ch);
                    }
                }
                _ => {
                    out.push('&');
                    out.push_str(ent);
                    out.push(';');
                }
            }
            rest = &rest[end + 1..];
        } else {
            out.push('&');
            break;
        }
    }
    out.push_str(rest);
    out
}

/// Extract inner contents of every `<tag ...>...</tag>` (or `<ns:tag ...>...</ns:tag>`) block.
fn xml_blocks<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let bytes = xml.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        let Some(lt) = xml[pos..].find('<') else { break };
        let start = pos + lt;
        let Some(gt_rel) = xml[start..].find('>') else { break };
        let open_end = start + gt_rel;
        let header = xml[start + 1..open_end].trim();
        if header.starts_with('/') || header.starts_with('?') || header.starts_with('!') || header.ends_with('/') {
            pos = open_end + 1;
            continue;
        }
        let name_full = header.split_whitespace().next().unwrap_or("");
        let local_name = name_full.rsplit(':').next().unwrap_or(name_full);
        if local_name == tag {
            let close_pat = format!("</{name_full}>");
            if let Some(close_rel) = xml[open_end + 1..].find(&close_pat) {
                let inner_start = open_end + 1;
                let inner_end = inner_start + close_rel;
                out.push(&xml[inner_start..inner_end]);
                pos = inner_end + close_pat.len();
                continue;
            }
        }
        pos = open_end + 1;
    }
    out
}

fn xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    xml_blocks(xml, tag).into_iter().next().map(xml_unescape)
}

fn parse_list_objects_v2(xml: &str) -> (Vec<S3Object>, Option<String>) {
    let mut objects = Vec::new();
    for block in xml_blocks(xml, "Contents") {
        let Some(key) = xml_tag_text(block, "Key") else { continue };
        let size = xml_tag_text(block, "Size")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let last_modified = xml_tag_text(block, "LastModified")
            .and_then(|s| parse_iso8601_utc(&s))
            .unwrap_or(0);
        objects.push(S3Object {
            key,
            size,
            last_modified,
        });
    }
    let truncated = xml_tag_text(xml, "IsTruncated")
        .map(|s| s.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let next = if truncated {
        xml_tag_text(xml, "NextContinuationToken").filter(|s| !s.is_empty())
    } else {
        None
    };
    (objects, next)
}

fn parse_list_multipart_uploads(xml: &str) -> Vec<S3MultipartUpload> {
    let mut uploads = Vec::new();
    for block in xml_blocks(xml, "Upload") {
        let Some(key) = xml_tag_text(block, "Key") else { continue };
        let Some(upload_id) = xml_tag_text(block, "UploadId") else { continue };
        let initiated = xml_tag_text(block, "Initiated")
            .and_then(|s| parse_iso8601_utc(&s))
            .unwrap_or(0);
        uploads.push(S3MultipartUpload {
            key,
            upload_id,
            initiated,
        });
    }
    uploads
}

fn s3_http_error(action: &str, code: u16, body: &str) -> anyhow::Error {
    let s3_code = xml_tag_text(body, "Code");
    let s3_msg = xml_tag_text(body, "Message");
    match (s3_code, s3_msg) {
        (Some(c), Some(m)) => anyhow!("{action} failed (HTTP {code}, {c}: {m})"),
        (Some(c), None) => anyhow!("{action} failed (HTTP {code}, {c})"),
        _ => anyhow!("{action} failed (HTTP {code})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
    };

    #[test]
    fn sigv4_matches_aws_official_get_object_vector() {
        // Official AWS S3 SigV4 documentation example:
        // GET /test.txt, host examplebucket.s3.amazonaws.com, region us-east-1,
        // time 2013-05-24T00:00:00Z (1369353600), empty payload.
        let ts = parse_iso8601_utc("2013-05-24T00:00:00Z").unwrap();
        assert_eq!(ts, 1_369_353_600);
        let (amz, stamp) = format_amz_date(ts);
        assert_eq!(amz, "20130524T000000Z");
        assert_eq!(stamp, "20130524");

        // Official AWS SigV4 GetBucketLifecycle / ListObjects style vector with host, x-amz-content-sha256, x-amz-date:
        // Example from AWS S3 SigV4 "GET Bucket (List Objects)" spec:
        // GET /?max-keys=2&prefix=J, host examplebucket.s3.amazonaws.com, 20130524T000000Z
        // AKIAIOSFODNN7EXAMPLE / wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY
        let q = canonical_query_string(&[("prefix", "J"), ("max-keys", "2")]);
        assert_eq!(q, "max-keys=2&prefix=J");
        let signed = sign_v4(
            "GET",
            "/",
            &q,
            "examplebucket.s3.amazonaws.com",
            EMPTY_SHA256,
            ts,
            "us-east-1",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        );
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
        );
    }

    #[test]
    fn xml_and_timestamp_parsing_handles_entities_and_pagination() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <IsTruncated>true</IsTruncated>
  <NextContinuationToken>tok&amp;1</NextContinuationToken>
  <Contents>
    <Key>cw/o/0123456789abcdef0123456789abcdef</Key>
    <LastModified>2026-12-03T12:34:56.000Z</LastModified>
    <Size>4096</Size>
  </Contents>
</ListBucketResult>"#;
        let (objs, next) = parse_list_objects_v2(xml);
        assert_eq!(objs.len(), 1);
        assert_eq!(objs[0].key, "cw/o/0123456789abcdef0123456789abcdef");
        assert_eq!(objs[0].size, 4096);
        assert_eq!(objs[0].last_modified, parse_iso8601_utc("2026-12-03T12:34:56Z").unwrap());
        assert_eq!(next.as_deref(), Some("tok&1"));
    }

    struct MockS3 {
        objects: Mutex<HashMap<String, (Vec<u8>, u64)>>, // key -> (bytes, last_modified)
        cut_first_get: Mutex<bool>,
    }

    fn spawn_mock_s3(cut_first_get: bool) -> (String, Arc<MockS3>) {
        let state = Arc::new(MockS3 {
            objects: Mutex::new(HashMap::new()),
            cut_first_get: Mutex::new(cut_first_get),
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let st = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                    continue;
                }
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let raw_target = parts.next().unwrap_or("/").to_string();
                let (path, query) = raw_target.split_once('?').unwrap_or((&raw_target, ""));

                let mut content_len = 0usize;
                let mut range_start: Option<usize> = None;
                let mut has_auth = false;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        } else if k.eq_ignore_ascii_case("range") {
                            if let Some(r) = v.trim().strip_prefix("bytes=") {
                                range_start = r.trim_end_matches('-').parse().ok();
                            }
                        } else if k.eq_ignore_ascii_case("authorization") {
                            has_auth = v.trim().starts_with("AWS4-HMAC-SHA256 ");
                        }
                    }
                }
                let mut body = vec![0u8; content_len];
                if content_len > 0 {
                    let _ = reader.read_exact(&mut body);
                }

                if !has_auth {
                    let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    continue;
                }

                // Path style: /<bucket>/<key...>
                let trimmed = path.trim_start_matches('/');
                let key = trimmed.split_once('/').map(|(_, k)| k).unwrap_or("");
                let qp: HashMap<String, String> = query
                    .split('&')
                    .filter(|p| !p.is_empty())
                    .map(|p| {
                        let (k, v) = p.split_once('=').unwrap_or((p, ""));
                        (k.to_string(), v.replace("%2F", "/").replace("%2f", "/"))
                    })
                    .collect();

                match method.as_str() {
                    "GET" if key.is_empty() && qp.contains_key("uploads") => {
                        let xml = "<ListMultipartUploadsResult></ListMultipartUploadsResult>";
                        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", xml.len());
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(xml.as_bytes());
                    }
                    "GET" if key.is_empty() => {
                        let pfx = qp.get("prefix").map(String::as_str).unwrap_or("");
                        let map = st.objects.lock().unwrap();
                        let mut xml = String::from("<ListBucketResult><IsTruncated>false</IsTruncated>");
                        for (k, (data, ts)) in map.iter() {
                            if k.starts_with(pfx) {
                                let (iso_compact, _) = format_amz_date(*ts);
                                let iso = format!(
                                    "{}-{}-{}T{}:{}:{}.000Z",
                                    &iso_compact[0..4],
                                    &iso_compact[4..6],
                                    &iso_compact[6..8],
                                    &iso_compact[9..11],
                                    &iso_compact[11..13],
                                    &iso_compact[13..15],
                                );
                                xml.push_str(&format!(
                                    "<Contents><Key>{}</Key><LastModified>{iso}</LastModified><Size>{}</Size></Contents>",
                                    xml_escape(k),
                                    data.len()
                                ));
                            }
                        }
                        xml.push_str("</ListBucketResult>");
                        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", xml.len());
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(xml.as_bytes());
                    }
                    "PUT" => {
                        st.objects.lock().unwrap().insert(key.to_string(), (body, now_secs()));
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nETag: \"abc\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                    "DELETE" => {
                        st.objects.lock().unwrap().remove(key);
                        let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                    "GET" => {
                        let found = st.objects.lock().unwrap().get(key).cloned();
                        match found {
                            Some((data, _)) => {
                                let start = range_start.unwrap_or(0);
                                if start >= data.len() && start > 0 {
                                    let _ = stream.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                                    continue;
                                }
                                let slice = &data[start..];
                                let status = if start > 0 { "206 Partial Content" } else { "200 OK" };
                                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", slice.len());
                                let _ = stream.write_all(head.as_bytes());
                                let mut cut = st.cut_first_get.lock().unwrap();
                                if *cut && slice.len() > 10 {
                                    *cut = false;
                                    let _ = stream.write_all(&slice[..slice.len() / 2]);
                                } else {
                                    let _ = stream.write_all(slice);
                                }
                            }
                            None => {
                                let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                            }
                        }
                    }
                    _ => {
                        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                }
            }
        });
        (endpoint, state)
    }

    #[test]
    fn s3_inbox_end_to_end_upload_pending_resumable_fetch_receipt_health_and_eviction() {
        let (endpoint, mock) = spawn_mock_s3(true);
        let cfg = S3Cfg {
            endpoint,
            region: "auto".into(),
            bucket: "cloudwind-test".into(),
            access_key_id: "AKIA_TEST".into(),
            secret_access_key: "SECRET_TEST".into(),
            prefix: Some("cw".into()),
            path_style: true,
            cap_bytes: Some(100_000),
            grace_days: Some(7),
        };
        let mut inbox = S3Inbox::with_agent(cfg, ureq::AgentBuilder::new().build()).unwrap();
        inbox.backoff = Duration::from_millis(1);

        inbox.check_access().unwrap();

        let d = tempfile::tempdir().unwrap();
        let id1 = "a".repeat(32);
        let id2 = "b".repeat(32);
        let data1: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
        let data2: Vec<u8> = (0..40_000u32).map(|i| (i % 241) as u8).collect();
        let f1 = d.path().join("f1.cwnd");
        let f2 = d.path().join("f2.cwnd");
        std::fs::write(&f1, &data1).unwrap();
        std::fs::write(&f2, &data2).unwrap();

        inbox.upload(&id1, &f1).unwrap();
        inbox.upload(&id2, &f2).unwrap();
        assert_eq!(inbox.pending().unwrap().len(), 2);

        // Fetch id1: first GET is cut in half by mock server, second resumes via Range header!
        let dest = d.path().join("dl1.cwnd");
        inbox.fetch(&id1, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data1);

        // Mark id1 synced -> pending drops to [id2], health shows 1 pending & 90_000 inbox bytes.
        inbox.put_receipt(&id1, &Receipt { sha256: "ignored".into(), synced_at: 1000 }).unwrap();
        assert_eq!(inbox.pending().unwrap(), vec![id2.clone()]);

        // Publish LAN hint & simulate phone heartbeat.
        inbox.put_lan_hint("encrypted-lan-hint").unwrap();
        mock.objects.lock().unwrap().insert("cw/meta/phone_seen".into(), (b"1000".to_vec(), 1_750_000_000));

        let h = inbox.health().unwrap();
        assert_eq!(h.pending_count, 1);
        assert_eq!(h.pending_bytes, 40_000);
        assert_eq!(h.inbox_bytes, 90_000);
        assert_eq!(h.cap_bytes, 100_000);
        assert_eq!(h.phone_last_seen, Some(1_750_000_000));

        // Maintenance: inbox_bytes (90_000) > soft cap (60_000) -> evicts synced id1, NEVER touches unsynced id2!
        let purged = inbox.run_maintenance_at(now_secs()).unwrap();
        assert_eq!(purged, 1);
        assert!(!mock.objects.lock().unwrap().contains_key(&format!("cw/o/{id1}")));
        assert!(mock.objects.lock().unwrap().contains_key(&format!("cw/r/{id1}")), "receipt stays for phone confirmation");
        assert!(mock.objects.lock().unwrap().contains_key(&format!("cw/o/{id2}")), "unsynced object is never evicted");
    }
}
