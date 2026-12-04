//! The Library's view of the agent's `/api/shelf/*` endpoints (see the agent's `web_shelf.rs`).

use std::{io::Read, time::Duration};

use anyhow::{anyhow, Result};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;

/// Transport to the agent. `HttpBackend` in the app; the screenshot example uses canned data.
pub trait Backend: Send + Sync + 'static {
    fn get(&self, path: &str) -> Result<Vec<u8>>;
    fn post(&self, path: &str, body: &Value) -> Result<Vec<u8>>;
    /// Block until the shelf revision differs from `since` (or a timeout); returns the revision.
    fn wait_events(&self, since: u64) -> Result<u64> {
        #[derive(Deserialize)]
        struct Rev {
            rev: u64,
        }
        Ok(serde_json::from_slice::<Rev>(&self.get(&format!("/api/shelf/events?since={since}&wait=25"))?)?.rev)
    }
}

pub fn get_json<T: DeserializeOwned>(b: &dyn Backend, path: &str) -> Result<T> {
    Ok(serde_json::from_slice(&b.get(path)?)?)
}

pub struct HttpBackend {
    base: String,
    agent: ureq::Agent,
}

const MAX_BODY: u64 = 40 * 1024 * 1024;

impl HttpBackend {
    pub fn new(base: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(2))
            // Long polls wait up to 25 s on the agent side.
            .timeout_read(Duration::from_secs(40))
            .timeout_write(Duration::from_secs(5))
            .build();
        Self { base: base.trim_end_matches('/').to_owned(), agent }
    }

    fn read(resp: std::result::Result<ureq::Response, ureq::Error>) -> Result<Vec<u8>> {
        match resp {
            Ok(r) => {
                let mut buf = Vec::new();
                r.into_reader().take(MAX_BODY).read_to_end(&mut buf)?;
                Ok(buf)
            }
            Err(ureq::Error::Status(code, r)) => {
                let msg = r
                    .into_json::<Value>()
                    .ok()
                    .and_then(|v| v["error"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| format!("HTTP {code}"));
                Err(anyhow!(ApiError { status: code, message: msg }))
            }
            Err(e) => Err(anyhow!(Offline(e.to_string()))),
        }
    }
}

impl Backend for HttpBackend {
    fn get(&self, path: &str) -> Result<Vec<u8>> {
        Self::read(self.agent.get(&format!("{}{path}", self.base)).call())
    }

    fn post(&self, path: &str, body: &Value) -> Result<Vec<u8>> {
        Self::read(self.agent.post(&format!("{}{path}", self.base)).send_json(body))
    }
}

/// The agent answered with an error status.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// The agent could not be reached.
#[derive(Debug)]
pub struct Offline(pub String);

impl std::fmt::Display for Offline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cloudwind is not running ({})", self.0)
    }
}

pub fn is_offline(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Offline>().is_some()
}

/// Text for a toast: the agent's message, or a short offline note.
pub fn error_text(e: &anyhow::Error) -> String {
    if is_offline(e) {
        "Cloudwind is not running".into()
    } else if let Some(api) = e.downcast_ref::<ApiError>() {
        api.message.clone()
    } else {
        "Something went wrong".into()
    }
}

/// Percent-encode a query value.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct Summary {
    pub id: String,
    pub kind: String,
    pub lane: String,
    pub created_at: u64,
    pub expires_at: Option<u64>,
    pub favorite: bool,
    pub category: Option<String>,
    pub text: String,
    pub size: u64,
    pub link_title: Option<String>,
    pub has_thumb: bool,
    pub mime: Option<String>,
    pub source_app: Option<String>,
    pub has_icon: bool,
    pub source_device: String,
}

#[derive(Deserialize, Debug)]
pub struct Page {
    pub total: usize,
    pub offset: usize,
    pub items: Vec<Summary>,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct Counts {
    pub history: u32,
    pub favorites: u32,
    pub all: u32,
    pub quick_send: u32,
}

#[derive(Deserialize, Debug, Clone)]
pub struct CategoryDto {
    pub id: String,
    pub name: String,
    pub count: u32,
    /// `false`: private, stays on this PC.
    #[serde(default = "yes")]
    pub shared: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct Overview {
    pub counts: Counts,
    pub categories: Vec<CategoryDto>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Detail {
    #[serde(flatten)]
    pub summary: Summary,
    pub full_text: String,
    pub truncated: bool,
    pub path: Option<String>,
    pub file_exists: bool,
    pub file_provenance: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct DeviceDto {
    pub id: String,
    pub alias: String,
    pub online: bool,
    pub can_send: bool,
}

#[cfg(test)]
mod tests {
    #[test]
    fn encodes_query() {
        assert_eq!(super::encode("a b/ü"), "a%20b%2F%C3%BC");
    }
}
