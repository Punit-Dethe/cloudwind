//! Unified cloud inbox backend (`Cloudflare Worker` or any `S3-compatible` bucket),
//! plus a thread-safe hot-swappable holder (`DynamicCloud`) so users can switch or remove
//! cloud providers from the desktop Settings UI without restarting the daemon.

use std::{
    collections::HashSet,
    path::Path,
    sync::{Arc, RwLock},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::{
    inbox::{Inbox, Receipt},
    lan::CloudLink,
    remote::{Health, RemoteInbox},
    s3::{S3Cfg, S3Inbox, DEFAULT_CAP_BYTES, DEFAULT_GRACE_DAYS},
};

#[derive(Clone)]
pub enum CloudClient {
    Worker(Arc<RemoteInbox>),
    S3(Arc<S3Inbox>),
}

impl CloudClient {
    pub fn health(&self) -> Result<Health> {
        match self {
            Self::Worker(w) => w.health(),
            Self::S3(s) => s.health(),
        }
    }

    pub fn put_lan_hint(&self, payload: &str) -> Result<()> {
        match self {
            Self::Worker(w) => w.put_lan_hint(payload),
            Self::S3(s) => s.put_lan_hint(payload),
        }
    }

    pub fn maybe_maintain(&self) -> Result<usize> {
        match self {
            Self::Worker(_) => Ok(0),
            Self::S3(s) => s.maybe_maintain(),
        }
    }

    pub fn is_s3(&self) -> bool {
        matches!(self, Self::S3(_))
    }
}

impl Inbox for CloudClient {
    fn pending(&self) -> Result<Vec<String>> {
        match self {
            Self::Worker(w) => w.pending(),
            Self::S3(s) => s.pending(),
        }
    }

    fn fetch(&self, id: &str, dest: &Path) -> Result<()> {
        match self {
            Self::Worker(w) => w.fetch(id, dest),
            Self::S3(s) => s.fetch(id, dest),
        }
    }

    fn put_receipt(&self, id: &str, receipt: &Receipt) -> Result<()> {
        match self {
            Self::Worker(w) => w.put_receipt(id, receipt),
            Self::S3(s) => s.put_receipt(id, receipt),
        }
    }
}

impl CloudLink for CloudClient {
    fn pending_ids(&self) -> Result<HashSet<String>> {
        match self {
            Self::Worker(w) => w.pending_ids(),
            Self::S3(s) => s.pending_ids(),
        }
    }

    fn mark_synced(&self, id: &str) -> Result<()> {
        match self {
            Self::Worker(w) => w.mark_synced(id),
            Self::S3(s) => s.mark_synced(id),
        }
    }
}

/// Thread-safe, live-swappable cloud client shared between the LAN receiver and sync loop.
pub struct DynamicCloud {
    inner: RwLock<Option<CloudClient>>,
}

impl DynamicCloud {
    pub fn new(initial: Option<CloudClient>) -> Self {
        Self {
            inner: RwLock::new(initial),
        }
    }

    pub fn get(&self) -> Option<CloudClient> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set(&self, next: Option<CloudClient>) {
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = next;
    }
}

impl CloudLink for DynamicCloud {
    fn pending_ids(&self) -> Result<HashSet<String>> {
        match self.get() {
            Some(c) => c.pending_ids(),
            None => Ok(HashSet::new()),
        }
    }

    fn mark_synced(&self, id: &str) -> Result<()> {
        match self.get() {
            Some(c) => c.mark_synced(id),
            None => Ok(()),
        }
    }
}

/// Non-secret summary of the active cloud storage provider for `/api/status` and `/api/settings`.
#[derive(Serialize, Clone, Debug, Default)]
pub struct CloudSummary {
    /// `"cloudflare"`, `"s3"`, `"local"`, or `"none"`.
    pub kind: String,
    pub label: String,
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_url: Option<String>,
    pub has_worker_agent_token: bool,
    pub has_worker_phone_token: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub s3_endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub s3_region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub s3_bucket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub s3_access_key_id: Option<String>,
    pub has_s3_secret: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub s3_prefix: Option<String>,
    pub s3_path_style: bool,
    pub s3_cap_bytes: u64,
    pub s3_grace_days: u64,
}

impl CloudSummary {
    pub fn none() -> Self {
        Self {
            kind: "none".into(),
            label: "Not configured".into(),
            host: String::new(),
            s3_path_style: true,
            s3_cap_bytes: DEFAULT_CAP_BYTES,
            s3_grace_days: DEFAULT_GRACE_DAYS,
            ..Default::default()
        }
    }

    pub fn local(path: &Path) -> Self {
        Self {
            kind: "local".into(),
            label: "Local folder".into(),
            host: path.display().to_string(),
            s3_path_style: true,
            s3_cap_bytes: DEFAULT_CAP_BYTES,
            s3_grace_days: DEFAULT_GRACE_DAYS,
            ..Default::default()
        }
    }

    pub fn cloudflare(url: &str, has_agent: bool, has_phone: bool) -> Self {
        let host = url
            .trim()
            .trim_end_matches('/')
            .strip_prefix("https://")
            .or_else(|| url.trim().strip_prefix("http://"))
            .unwrap_or(url)
            .split('/')
            .next()
            .unwrap_or(url)
            .to_string();
        Self {
            kind: "cloudflare".into(),
            label: "Cloudflare Worker".into(),
            host,
            worker_url: Some(url.to_string()),
            has_worker_agent_token: has_agent,
            has_worker_phone_token: has_phone,
            s3_path_style: true,
            s3_cap_bytes: DEFAULT_CAP_BYTES,
            s3_grace_days: DEFAULT_GRACE_DAYS,
            ..Default::default()
        }
    }

    pub fn s3(cfg: &S3Cfg) -> Self {
        Self {
            kind: "s3".into(),
            label: "S3-Compatible".into(),
            host: cfg.display_host(),
            s3_endpoint: Some(cfg.endpoint.clone()),
            s3_region: Some(cfg.region.clone()),
            s3_bucket: Some(cfg.bucket.clone()),
            s3_access_key_id: Some(cfg.access_key_id.clone()),
            has_s3_secret: !cfg.secret_access_key.is_empty(),
            s3_prefix: cfg.prefix.clone(),
            s3_path_style: cfg.path_style,
            s3_cap_bytes: cfg.effective_cap_bytes(),
            s3_grace_days: cfg.effective_grace_days(),
            ..Default::default()
        }
    }
}

fn default_true() -> bool {
    true
}

/// Request body for `POST /api/cloud` and `POST /api/cloud/test`.
#[derive(Deserialize, Debug)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum CloudConfigReq {
    #[serde(alias = "worker")]
    Cloudflare {
        url: String,
        #[serde(default)]
        agent_token: Option<String>,
        #[serde(default)]
        phone_token: Option<String>,
    },
    S3 {
        endpoint: String,
        region: String,
        bucket: String,
        access_key_id: String,
        #[serde(default)]
        secret_access_key: Option<String>,
        #[serde(default)]
        prefix: Option<String>,
        #[serde(default = "default_true")]
        path_style: bool,
        #[serde(default)]
        cap_bytes: Option<u64>,
        #[serde(default)]
        grace_days: Option<u64>,
    },
}
