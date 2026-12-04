//! In-process Shelf actions and Quick Send transfer routing.

use std::{
    path::PathBuf,
    sync::{mpsc, Arc, Mutex, MutexGuard},
};

use cloudwind_localsend::{OutgoingItem, SendId, SendState as LocalSendState, Sender};
use cloudwind_shelf_core::{
    detect_kind, CategoryId, Device, DeviceId, DeviceType, ItemId, ItemStore, Kind, Lane, Payload,
    Result, SendHandle, SendProgress, SendState, ShelfApi, ShelfError, ShelfSettings,
};

use crate::{
    drops::DropStore,
    outbox::{self, Outgoing, PHONE_ID},
    runtime::{open_target, reveal_in_folder, Runtime},
    shelf_bridge::ShelfBridge,
};

const OUTBOX_HANDLE: &str = "outbox:";

fn summarize_outgoing(items: &[Outgoing]) -> String {
    match items {
        [] => "Transfer".into(),
        [Outgoing::File { name, .. }] => name.clone(),
        #[cfg(windows)]
        [Outgoing::Png(_)] => "Image".into(),
        [Outgoing::Link(_)] => "Link".into(),
        [Outgoing::Text(_)] => "Text message".into(),
        many => format!("{} items", many.len()),
    }
}

pub(crate) struct AgentShelfApi {
    runtime: Arc<Runtime>,
    drops: Arc<DropStore>,
    bridge: Arc<ShelfBridge>,
    sending: Mutex<Sending>,
}

#[derive(Default)]
struct Sending {
    sender: Option<Sender>,
    generation: u64,
    active: Vec<SendId>,
    tracked: Vec<TrackedSend>,
    subscribers: Vec<mpsc::SyncSender<()>>,
}

struct TrackedSend {
    handle: String,
    device_id: String,
    device_alias: String,
    label: String,
    started_at: u64,
}

#[derive(serde::Serialize, Clone, Debug)]
pub(crate) struct TransferSnapshot {
    pub handle: String,
    pub device_id: String,
    pub device_alias: String,
    pub label: String,
    pub started_at: u64,
    pub progress: SendProgress,
}

impl AgentShelfApi {
    pub(crate) fn new(
        runtime: Arc<Runtime>,
        drops: Arc<DropStore>,
        bridge: Arc<ShelfBridge>,
    ) -> Self {
        Self {
            runtime,
            drops,
            bridge,
            sending: Mutex::default(),
        }
    }

    fn sending(&self) -> MutexGuard<'_, Sending> {
        self.sending.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub(crate) fn set_sender(&self, sender: Option<Sender>) {
        let mut sending = self.sending();
        if let Some(previous) = sending.sender.take() {
            for id in sending.active.drain(..) {
                previous.cancel(id);
            }
        }
        sending.generation += 1;
        sending.sender = sender;
        drop(sending);
        self.notify_devices();
    }

    pub(crate) fn notify_devices(&self) {
        self.sending()
            .subscribers
            .retain(|tx| !matches!(tx.try_send(()), Err(mpsc::TrySendError::Disconnected(_))));
    }

    pub(crate) fn scan_now(&self) {
        if self.runtime.localsend_enabled() {
            if let Some(sender) = &self.sending().sender {
                sender.scan_now();
            }
        }
    }

    pub(crate) fn send_transfers(&self) -> Vec<TransferSnapshot> {
        let tracked: Vec<(String, String, String, String, u64)> = {
            let sending = self.sending();
            sending
                .tracked
                .iter()
                .map(|t| {
                    (
                        t.handle.clone(),
                        t.device_id.clone(),
                        t.device_alias.clone(),
                        t.label.clone(),
                        t.started_at,
                    )
                })
                .collect()
        };
        tracked
            .into_iter()
            .map(|(handle, device_id, device_alias, label, started_at)| {
                let progress = self.send_progress(&SendHandle(handle.clone()));
                TransferSnapshot {
                    handle,
                    device_id,
                    device_alias,
                    label,
                    started_at,
                    progress,
                }
            })
            .collect()
    }

    pub(crate) fn dismiss_transfer(&self, handle: &str) -> bool {
        let mut sending = self.sending();
        let before = sending.tracked.len();
        sending.tracked.retain(|t| t.handle != handle);
        sending.tracked.len() != before
    }

    pub(crate) fn send_items(
        &self,
        dev: &DeviceId,
        items: Vec<Outgoing>,
    ) -> Result<SendHandle> {
        if items.is_empty() {
            return Err(ShelfError::InvalidInput("Nothing to send".into()));
        }
        if dev.0 == PHONE_ID {
            let outbox = self.runtime.outbox.get()
                .filter(|outbox| outbox.phone_at(outbox::now_secs()).is_some())
                .ok_or_else(|| ShelfError::DeviceNotFound(dev.0.clone()))?;
            let id = outbox.enqueue(items)?;
            return Ok(SendHandle(format!("{OUTBOX_HANDLE}{id}")));
        }
        let _settings = self.runtime.lock_settings();
        if !self.runtime.localsend_enabled() {
            return Err(ShelfError::Unsupported(
                "Turn on LocalSend in Shelf settings".into(),
            ));
        }
        let mut sending = self.sending();
        let sender = sending
            .sender
            .clone()
            .ok_or_else(|| ShelfError::Unsupported("LocalSend is unavailable".into()))?;
        let peer = sender
            .peers()
            .into_iter()
            .find(|peer| peer.online && peer.fingerprint == dev.0)
            .ok_or_else(|| ShelfError::DeviceNotFound(dev.0.clone()))?;
        let label = summarize_outgoing(&items);
        let items = items
            .into_iter()
            .map(|item| match item {
                Outgoing::File { path, name, mime } => OutgoingItem::File { path, name, mime },
                #[cfg(windows)]
                Outgoing::Png(bytes) => OutgoingItem::Bytes {
                    bytes: bytes.into(),
                    name: "image.png".into(),
                    mime: "image/png".into(),
                },
                Outgoing::Link(text) | Outgoing::Text(text) => OutgoingItem::Text(text),
            })
            .collect();
        let id = sender.send(&peer, items);
        sending
            .active
            .retain(|id| sender.progress(*id).is_some_and(|p| !p.state.is_finished()));
        sending.active.push(id);
        let handle = format!("{}:{id}", sending.generation);
        sending.tracked.push(TrackedSend {
            handle: handle.clone(),
            device_id: peer.fingerprint.clone(),
            device_alias: peer.alias.clone(),
            label,
            started_at: outbox::now_secs(),
        });
        if sending.tracked.len() > 24 {
            let overflow = sending.tracked.len() - 24;
            sending.tracked.drain(0..overflow);
        }
        Ok(SendHandle(handle))
    }

    pub(crate) fn phone_online(&self) -> Option<bool> {
        self.runtime.outbox.get()?.phone_at(outbox::now_secs())
    }

    fn with_transfer<T>(
        &self,
        handle: &SendHandle,
        f: impl FnOnce(&Sender, SendId) -> T,
    ) -> Option<T> {
        let (generation, id) = handle.0.split_once(':')?;
        let sending = self.sending();
        if generation.parse::<u64>().ok()? != sending.generation {
            return None;
        }
        Some(f(sending.sender.as_ref()?, id.parse().ok()?))
    }

    /// Where a file item's bytes are now (Quick Send files move when saved). `None` for text items.
    pub(crate) fn item_file_path(&self, id: &ItemId) -> Option<PathBuf> {
        match self.store().get(id)?.payload {
            Payload::File { path, .. } => self.file_path(id, path),
            _ => None,
        }
    }

    pub(crate) fn file_path(&self, id: &ItemId, path: PathBuf) -> Option<PathBuf> {
        match self.bridge.drop_id_for(id) {
            Some(drop_id) => self.drops.existing_path(&drop_id).ok(),
            None => Some(path),
        }
    }
    fn promote_quick_send(&self, id: &ItemId) -> Result<()> {
        if let Some(drop_id) = self.bridge.drop_id_for(id) {
            self.drops.promote(&drop_id, &self.runtime.receive_dir())?;
            return Ok(());
        }
        let store = self.bridge.store();
        let item = store
            .get(id)
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if item.lane != Lane::QuickSend {
            return Err(ShelfError::InvalidInput(
                "only Quick Send items can be saved".into(),
            ));
        }
        if item.expires_at.is_some() {
            store.set_expires_at(id, None)?;
        }
        Ok(())
    }

    fn categorize(&self, id: &ItemId, category: Option<CategoryId>) -> Result<()> {
        let store = self.bridge.store();
        if let Some(category) = &category {
            if !store.categories().iter().any(|entry| &entry.id == category) {
                return Err(ShelfError::CategoryNotFound(category.0.clone()));
            }
            if store
                .get(id)
                .is_some_and(|item| item.lane == Lane::QuickSend && item.expires_at.is_some())
            {
                self.promote_quick_send(id)?;
            }
        }
        store.set_category(id, category)
    }

    #[cfg(windows)]
    pub(crate) fn save_drop(
        &self,
        input: &cloudwind_shelf_core::capture::CaptureInput,
        category: Option<CategoryId>,
    ) -> Result<()> {
        use cloudwind_shelf_core::capture::{execute_capture, CaptureOutcome, CapturePolicy};

        let _settings = self.runtime.lock_settings();
        let store = self.bridge.store().as_ref();
        if let Some(category) = &category {
            if !store.categories().iter().any(|entry| &entry.id == category) {
                return Err(ShelfError::CategoryNotFound(category.0.clone()));
            }
        }
        let policy = CapturePolicy {
            enabled: true,
            ..Default::default()
        };
        let CaptureOutcome::Stored(items) = execute_capture(
            store,
            store,
            input,
            &policy,
            cloudwind_shelf_core::now_secs(),
        )?
        else {
            return Err(ShelfError::InvalidInput(
                "Drop a file, image, link or text".into(),
            ));
        };
        if let Some(category) = category {
            for entry in items {
                self.categorize(&entry.item.id, Some(category.clone()))?;
            }
        }
        Ok(())
    }
}

impl ShelfApi for AgentShelfApi {
    fn store(&self) -> Arc<dyn ItemStore> {
        self.bridge.store().clone()
    }

    fn delete(&self, id: &ItemId) -> Result<()> {
        let _settings = self.runtime.lock_settings();
        if let Some(drop_id) = self.bridge.drop_id_for(id) {
            self.drops.delete_quick(&drop_id)?;
            Ok(())
        } else {
            self.bridge.store().delete(id)
        }
    }

    fn promote(&self, id: &ItemId) -> Result<()> {
        let _settings = self.runtime.lock_settings();
        self.promote_quick_send(id)
    }

    fn set_category(&self, id: &ItemId, category: Option<CategoryId>) -> Result<()> {
        let _settings = self.runtime.lock_settings();
        self.categorize(id, category)
    }

    fn category_shared(&self, id: &CategoryId) -> Option<bool> {
        self.bridge.store().category_shared(id)
    }

    fn set_category_shared(&self, id: &CategoryId, shared: bool) -> Result<()> {
        self.bridge.store().set_category_shared(id, shared)
    }

    fn delete_category(&self, id: &CategoryId) -> Result<()> {
        let _settings = self.runtime.lock_settings();
        match self.bridge.store().delete_category(id)? {
            true => Ok(()),
            false => Err(ShelfError::CategoryNotFound(id.0.clone())),
        }
    }

    fn devices(&self) -> Vec<Device> {
        let settings = self.settings();
        let mut devices = Vec::new();
        if let Some(online) = self.phone_online() {
            let alias = self
                .runtime
                .paired_devices()
                .and_then(|pd| pd.primary_name())
                .or_else(|| self.bridge.store().meta(crate::shelf_sync::DEVICE_NAME_META))
                .unwrap_or_else(|| "Your phone (Cloudwind)".into());
            devices.push(Device {
                id: DeviceId(PHONE_ID.into()),
                alias,
                device_type: DeviceType::Mobile,
                model: None,
                online,
                queues_offline: true,
                trusted: true,
            });
        }
        if !settings.localsend_enabled {
            return devices;
        }
        let Some(sender) = self.sending().sender.clone() else {
            return devices;
        };
        devices.extend(sender
            .peers()
            .into_iter()
            .map(|peer| {
                let id = DeviceId(peer.fingerprint);
                let trusted = settings
                    .trusted_devices
                    .iter()
                    .any(|device| device.id.0.eq_ignore_ascii_case(&id.0));
                Device {
                    id,
                    alias: peer.alias,
                    device_type: match peer
                        .device_type
                        .as_deref()
                        .map(str::to_ascii_lowercase)
                        .as_deref()
                    {
                        Some("mobile") => DeviceType::Mobile,
                        Some("web") => DeviceType::Web,
                        Some("headless") => DeviceType::Headless,
                        Some("server") => DeviceType::Server,
                        _ => DeviceType::Desktop,
                    },
                    model: peer.device_model,
                    online: peer.online,
                    queues_offline: false,
                    trusted,
                }
            }));
        devices
    }

    fn subscribe_devices(&self) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.sending().subscribers.push(tx);
        rx
    }

    fn send_to_device(&self, dev: &DeviceId, items: &[ItemId]) -> Result<SendHandle> {
        let store = self.store();
        let items = items
            .iter()
            .map(|id| {
                let item = store
                    .get(id)
                    .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
                Ok(match item.payload {
                    Payload::File {
                        path, name, mime, ..
                    } => Outgoing::File {
                        path: self
                            .file_path(id, path)
                            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?,
                        name,
                        mime,
                    },
                    Payload::Url(url) => Outgoing::Link(url),
                    Payload::Text(text) | Payload::Hex(text) => Outgoing::Text(text),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        self.send_items(dev, items)
    }

    fn send_progress(&self, handle: &SendHandle) -> SendProgress {
        if let Some(id) = handle.0.strip_prefix(OUTBOX_HANDLE) {
            if let Some(progress) = self.runtime.outbox.get().and_then(|outbox| outbox.progress(id)) {
                return progress;
            }
        }
        let Some(progress) = self.with_transfer(handle, Sender::progress).flatten() else {
            return SendProgress {
                state: SendState::Failed("The transfer is no longer available".into()),
                bytes_sent: 0,
                bytes_total: 0,
                items_done: 0,
                items_total: 0,
            };
        };
        SendProgress {
            state: match progress.state {
                LocalSendState::Pending => SendState::Pending,
                LocalSendState::AwaitingAccept => SendState::AwaitingAccept,
                LocalSendState::NeedsPin => SendState::NeedsPin,
                LocalSendState::Sending => SendState::Sending,
                LocalSendState::Done => SendState::Done,
                LocalSendState::Rejected => SendState::Rejected,
                LocalSendState::Cancelled => SendState::Cancelled,
                LocalSendState::Failed(error) => SendState::Failed(error),
            },
            bytes_sent: progress.bytes_sent,
            bytes_total: progress.bytes_total,
            items_done: progress.items_done,
            items_total: progress.items_total,
        }
    }

    fn cancel_send(&self, handle: &SendHandle) -> Result<()> {
        if let Some(id) = handle.0.strip_prefix(OUTBOX_HANDLE) {
            if let Some(outbox) = self.runtime.outbox.get() {
                if outbox.cancel_batch(id)? {
                    return Ok(());
                }
            }
            return Err(ShelfError::InvalidInput("No active transfer".into()));
        }
        self.with_transfer(handle, Sender::cancel)
            .filter(|cancelled| *cancelled)
            .map(|_| ())
            .ok_or_else(|| ShelfError::InvalidInput("No active transfer".into()))
    }

    fn provide_pin(&self, handle: &SendHandle, pin: String) -> Result<()> {
        if pin.is_empty() {
            return Err(ShelfError::InvalidInput("Enter the receiver's PIN".into()));
        }
        self.with_transfer(handle, |sender, id| sender.provide_pin(id, pin))
            .filter(|sent| *sent)
            .map(|_| ())
            .ok_or_else(|| ShelfError::InvalidInput("The transfer is not waiting for a PIN".into()))
    }

    fn settings(&self) -> ShelfSettings {
        self.runtime.shelf_settings()
    }

    fn open(&self, id: &ItemId) {
        if let Some(item) = self.store().get(id) {
            match item.payload {
                Payload::File { path, .. } => {
                    if let Some(path) = self.file_path(id, path) {
                        open_target(&path.to_string_lossy());
                    }
                }
                Payload::Url(url) if detect_kind(&url) == Kind::Link => open_target(url.trim()),
                _ => {}
            }
        }
    }

    fn reveal(&self, id: &ItemId) {
        if let Some(Payload::File { path, .. }) = self.store().get(id).map(|item| item.payload) {
            if let Some(path) = self.file_path(id, path) {
                reveal_in_folder(&path);
            }
        }
    }

    fn copy_to_clipboard(&self, id: &ItemId) {
        let Some(item) = self.store().get(id) else {
            return;
        };
        let result = match item.payload {
            Payload::File { path, .. } => match self.file_path(id, path) {
                Some(path) => cloudwind_platform::set_clipboard_files(&[path]),
                None => return,
            },
            Payload::Text(text) | Payload::Url(text) | Payload::Hex(text) => {
                cloudwind_platform::set_clipboard_text(&text)
            }
        };
        if let Err(err) = result {
            self.runtime
                .record_error(format!("Shelf could not copy to the clipboard: {err}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drops::DropMode;
    use cloudwind_shelf_core::{now_secs, sqlite::SqliteStore, NewItem, Origin};

    #[test]
    fn actions_route_file_changes_through_drop_store_and_text_changes_through_sqlite() {
        let dir = tempfile::tempdir().unwrap();
        let recv = dir.path().join("received");
        let runtime = Arc::new(Runtime::new(
            None,
            dir.path().join("photos"),
            dir.path().join("files"),
            recv.clone(),
            3600,
            0,
            0,
            60,
            true,
            String::new(),
            None,
            None,
            String::new(),
        ));
        let store = Arc::new(SqliteStore::open_in_state_dir(dir.path()).unwrap());
        let drops = Arc::new(DropStore::load(dir.path()).unwrap());
        let bridge = Arc::new(ShelfBridge::new(store, 3600));
        drops.set_observer(bridge.clone());
        let api = AgentShelfApi::new(runtime, drops.clone(), bridge.clone());
        let mut files = ["delete.txt", "save.txt"].map(|name| {
            let source = dir.path().join(name);
            std::fs::write(&source, name).unwrap();
            let drop = drops
                .place(&recv, &source, name, DropMode::Quick, "direct", None, "")
                .unwrap();
            let item = bridge.item_for_drop(&drop.id).unwrap();
            (drop, item)
        });
        let [(deleted, deleted_item), (saved, saved_item)] = &mut files;
        api.delete(&deleted_item.id).unwrap();
        assert!(!deleted.path.exists());
        assert!(api.store().get(&deleted_item.id).is_none());
        assert!(drops.existing_path(&deleted.id).is_err());
        api.promote(&saved_item.id).unwrap();
        assert!(!saved.path.exists());
        assert_eq!(
            drops.existing_path(&saved.id).unwrap(),
            recv.join("save.txt")
        );
        assert_eq!(api.store().get(&saved_item.id).unwrap().expires_at, None);
        assert!(api.delete(&saved_item.id).is_err());
        assert!(recv.join("save.txt").is_file());

        let now = now_secs();
        let text = api
            .store()
            .insert(
                NewItem::from_text(Lane::QuickSend, "#abc", Origin::device("Phone"), now)
                    .expiring_at(Some(now + api.settings().retention.quick_send_ttl_secs)),
            )
            .unwrap();
        api.promote(&text.id).unwrap();
        assert_eq!(api.store().get(&text.id).unwrap().expires_at, None);
        api.delete(&text.id).unwrap();
        assert!(api.store().get(&text.id).is_none());
        assert!(api.devices().is_empty());
        assert!(matches!(
            api.send_to_device(&DeviceId("test".into()), &[]),
            Err(ShelfError::InvalidInput(_))
        ));
        assert!(matches!(
            api.send_items(
                &DeviceId("test".into()),
                vec![Outgoing::Text("hello".into())]
            ),
            Err(ShelfError::Unsupported(_))
        ));
    }
}
