//! Client for the agent's local API (the same 127.0.0.1 endpoints the web dashboard uses).
//! The agent stays the single owner of the shelf database and settings; this app only reads
//! and asks for changes through the API.

use anyhow::{Context, Result};
use serde::{de::DeserializeOwned, Serialize};

#[derive(Clone, Debug)]
pub struct Api {
    base: String,
}

impl Api {
    pub fn new(base: impl Into<String>) -> Self {
        Self { base: base.into().trim_end_matches('/').to_string() }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        ureq::get(&format!("{}{path}", self.base))
            .call()
            .with_context(|| format!("GET {path}"))?
            .into_json()
            .with_context(|| format!("decoding {path}"))
    }

    pub fn post<B: Serialize, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T> {
        ureq::post(&format!("{}{path}", self.base))
            .send_json(body)
            .with_context(|| format!("POST {path}"))?
            .into_json()
            .with_context(|| format!("decoding {path}"))
    }
}
