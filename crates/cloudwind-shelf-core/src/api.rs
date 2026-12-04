//! [`ShelfApi`]: what the shelf UI needs from the rest of the agent. Implemented by the agent
//! (WP-M) and by `fake::FakeShelfApi` for UI work.

use std::{
    fmt,
    sync::{mpsc::Receiver, Arc},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::Result,
    model::{CategoryId, ItemId},
    retention::RetentionPolicy,
    store::ItemStore,
};

/// Default global hotkey (SHELF_PLAN 11.2).
pub const DEFAULT_HOTKEY: &str = "Ctrl+Shift+V";
/// Default dwell time before resting at the top-center edge opens the shelf.
pub const DEFAULT_HOVER_OPEN_DELAY_MS: u32 = 220;
/// Lower bound for the top-center hover dwell delay (avoids accidental fast passes).
pub const MIN_HOVER_OPEN_DELAY_MS: u32 = 80;
/// Upper bound for the top-center hover dwell delay.
pub const MAX_HOVER_OPEN_DELAY_MS: u32 = 1000;

/// Clamp a user-supplied hover-open dwell delay into the supported range.
pub fn clamp_hover_open_delay_ms(ms: u32) -> u32 {
    ms.clamp(MIN_HOVER_OPEN_DELAY_MS, MAX_HOVER_OPEN_DELAY_MS)
}

/// Identifies a send target. For LocalSend peers this is the certificate fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceId(pub String);

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Device type, mirroring LocalSend's `deviceType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DeviceType {
    Mobile,
    #[default]
    Desktop,
    Web,
    Headless,
    Server,
}

/// A paired or discovered send target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: DeviceId,
    /// Display name (LocalSend alias), e.g. "Pixel 8".
    pub alias: String,
    pub device_type: DeviceType,
    /// Model string if known, e.g. "Google Pixel 8".
    pub model: Option<String>,
    /// Currently reachable on the network.
    pub online: bool,
    /// A paired target that accepts sends for later pickup.
    #[serde(default)]
    pub queues_offline: bool,
    /// In the user's trusted list (auto-accepts in both directions).
    pub trusted: bool,
}

impl Device {
    pub fn can_send(&self) -> bool {
        self.online || self.queues_offline
    }
}

/// Handle to one outgoing transfer started by [`ShelfApi::send_to_device`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SendHandle(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum SendState {
    /// About to contact the peer.
    Pending,
    /// Stored locally, waiting for the phone to check in.
    Queued,
    /// Waiting for the receiver to accept.
    AwaitingAccept,
    /// The receiver requires a PIN or rejected the previous PIN.
    NeedsPin,
    Sending,
    Done,
    /// The receiver declined.
    Rejected,
    Cancelled,
    Expired,
    Failed(String),
}

impl SendState {
    pub fn is_finished(&self) -> bool {
        matches!(
            self,
            SendState::Done | SendState::Rejected | SendState::Cancelled | SendState::Expired | SendState::Failed(_)
        )
    }
}

/// Progress of one outgoing transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendProgress {
    pub state: SendState,
    pub bytes_sent: u64,
    pub bytes_total: u64,
    pub items_done: u32,
    pub items_total: u32,
}

impl SendProgress {
    /// 0.0 ..= 1.0 (1.0 when there is nothing to send).
    pub fn fraction(&self) -> f32 {
        if self.bytes_total == 0 {
            1.0
        } else {
            (self.bytes_sent as f64 / self.bytes_total as f64).clamp(0.0, 1.0) as f32
        }
    }
}

/// A device the user trusts (stored by fingerprint).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub id: DeviceId,
    pub alias: String,
}

/// Screen edge used by the Shelf hot zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ShelfEdge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

/// Shelf settings, persisted in the agent's existing config (SHELF_PLAN 5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShelfSettings {
    /// Master switch for the shelf.
    pub enabled: bool,
    /// Global hotkey spec, e.g. `"Ctrl+Shift+V"` (parsed by the platform crate).
    pub hotkey: String,
    /// Open the shelf when a drag enters the configured screen edge.
    pub hot_zone_enabled: bool,
    pub hot_zone_edge: ShelfEdge,
    /// Open the shelf in normal mode when the pointer rests at the top center of a monitor.
    pub hover_open_enabled: bool,
    /// How long the pointer must rest at the top center before opening, in milliseconds.
    pub hover_open_delay_ms: u32,
    /// Reveal the shelf when an item arrives from another device.
    pub auto_reveal: bool,
    /// Capture the PC clipboard into the Clipboard lane. Off until the user opts in (privacy).
    pub clipboard_capture: bool,
    pub retention: RetentionPolicy,
    /// Fetch link titles / preview images (outbound requests; opt-in only).
    pub link_preview_opt_in: bool,
    /// Listen for LocalSend transfers and announce on the local network.
    pub localsend_enabled: bool,
    pub localsend_pin: Option<String>,
    pub trusted_devices: Vec<TrustedDevice>,
}

impl Default for ShelfSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            hotkey: DEFAULT_HOTKEY.to_owned(),
            hot_zone_enabled: true,
            hot_zone_edge: ShelfEdge::Top,
            hover_open_enabled: true,
            hover_open_delay_ms: DEFAULT_HOVER_OPEN_DELAY_MS,
            auto_reveal: true,
            clipboard_capture: false,
            retention: RetentionPolicy::default(),
            link_preview_opt_in: false,
            localsend_enabled: false,
            localsend_pin: None,
            trusted_devices: Vec::new(),
        }
    }
}

/// Everything the UI needs from the agent. The UI never talks to the OS or the network directly
/// except through this trait and the platform crate.
pub trait ShelfApi: Send + Sync {
    fn store(&self) -> Arc<dyn ItemStore>;
    /// Paired / discovered send targets.
    fn devices(&self) -> Vec<Device>;
    /// Notification that the device list or availability should be read again.
    fn subscribe_devices(&self) -> Receiver<()>;
    fn send_to_device(&self, dev: &DeviceId, items: &[ItemId]) -> Result<SendHandle>;
    fn send_progress(&self, h: &SendHandle) -> SendProgress;
    fn cancel_send(&self, h: &SendHandle) -> Result<()>;
    fn provide_pin(&self, h: &SendHandle, pin: String) -> Result<()>;
    /// Save a Quick Send item permanently.
    fn promote(&self, id: &ItemId) -> Result<()>;
    /// Remove an item through the backend that owns its payload.
    fn delete(&self, id: &ItemId) -> Result<()>;
    fn set_category(&self, id: &ItemId, category: Option<CategoryId>) -> Result<()> {
        self.store().set_category(id, category)
    }
    /// Whether a category is shared with the paired phone (`docs/SHELF_SYNC.md`); `None` if
    /// unknown or the implementation has no sync.
    fn category_shared(&self, _id: &CategoryId) -> Option<bool> {
        None
    }
    /// Share a category with the paired phone (the default) or make it private (PC only).
    fn set_category_shared(&self, _id: &CategoryId, _shared: bool) -> Result<()> {
        Err(crate::ShelfError::Unsupported("shared categories".into()))
    }
    /// Delete a category. Its items are kept and become uncategorized.
    fn delete_category(&self, _id: &CategoryId) -> Result<()> {
        Err(crate::ShelfError::Unsupported("deleting categories".into()))
    }
    fn settings(&self) -> ShelfSettings;
    /// Open the item with its default app (files) or browser (links).
    fn open(&self, id: &ItemId);
    /// Show the item's file in Explorer.
    fn reveal(&self, id: &ItemId);
    /// Text / URL / hex as text; files as a file list (CF_HDROP on Windows).
    fn copy_to_clipboard(&self, id: &ItemId);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_defaults_and_partial_deserialize() {
        let s = ShelfSettings::default();
        assert!(s.enabled && s.hot_zone_enabled && s.hover_open_enabled && s.auto_reveal);
        assert_eq!(s.hover_open_delay_ms, DEFAULT_HOVER_OPEN_DELAY_MS);
        assert_eq!(clamp_hover_open_delay_ms(0), MIN_HOVER_OPEN_DELAY_MS);
        assert_eq!(clamp_hover_open_delay_ms(220), 220);
        assert_eq!(clamp_hover_open_delay_ms(9_999), MAX_HOVER_OPEN_DELAY_MS);
        assert!(!s.clipboard_capture && !s.link_preview_opt_in);
        assert_eq!(s.hotkey, "Ctrl+Shift+V");
        assert_eq!(s.retention.clipboard_max_items, 500);
        let p: ShelfSettings = serde_json::from_str(
            r#"{"hotkey":"Alt+Space","retention":{"clipboard_max_items":10}}"#,
        )
        .unwrap();
        assert_eq!(p.hotkey, "Alt+Space");
        assert_eq!(p.retention.clipboard_max_items, 10);
        assert_eq!(p.retention.clipboard_max_age_secs, 15 * 86_400);
        assert!(p.enabled);
        assert!(p.hover_open_enabled);
        assert_eq!(p.hover_open_delay_ms, DEFAULT_HOVER_OPEN_DELAY_MS);
        assert_eq!(p.hot_zone_edge, ShelfEdge::Top);
        assert!(!p.localsend_enabled);
        assert_eq!(p.localsend_pin, None);
    }

    #[test]
    fn progress_fraction() {
        let mut p = SendProgress {
            state: SendState::Sending,
            bytes_sent: 5,
            bytes_total: 10,
            items_done: 0,
            items_total: 1,
        };
        assert_eq!(p.fraction(), 0.5);
        p.bytes_total = 0;
        assert_eq!(p.fraction(), 1.0);
        assert!(SendState::Failed("x".into()).is_finished());
        assert!(!SendState::Sending.is_finished());
    }
}
