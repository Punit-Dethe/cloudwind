//! In-process Shelf actions and Quick Send transfer routing.

use std::{
    path::PathBuf,
    sync::{mpsc, Arc, Mutex},
};

use cloudwind_shelf_core::{
    detect_kind, CategoryId, Device, DeviceId, DeviceType, ItemId, ItemStore, Kind, Lane, Payload,
    Result, SendHandle, SendProgress, SendState, ShelfApi, ShelfError, ShelfSettings,
};

use crate::{
    drops::DropStore,
    outbox::{self, Outgoing, ALL_PHONES_ID, LEGACY_TARGET_ID},
    paired_devices::LEGACY_DEVICE_ID,
    runtime::{open_target, reveal_in_folder, Runtime},
    shelf_bridge::ShelfBridge,
};

const OUTBOX_HANDLE: &str = "outbox:";

pub(crate) struct AgentShelfApi {
    runtime: Arc<Runtime>,
    drops: Arc<DropStore>,
    bridge: Arc<ShelfBridge>,
    device_subscribers: Mutex<Vec<mpsc::SyncSender<()>>>,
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
            device_subscribers: Mutex::default(),
        }
    }

    pub(crate) fn notify_devices(&self) {
        self.device_subscribers
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .retain(|tx| !matches!(tx.try_send(()), Err(mpsc::TrySendError::Disconnected(_))));
    }

    fn resolve_target_devices(&self, dev: &DeviceId) -> Result<Vec<String>> {
        if let Some(pd) = self.runtime.paired_devices() {
            let records = pd.list();
            if records.is_empty() {
                return Err(ShelfError::DeviceNotFound(dev.0.clone()));
            }
            if dev.0 == ALL_PHONES_ID {
                return Ok(records.into_iter().map(|d| d.id).collect());
            }
            if dev.0 == LEGACY_TARGET_ID && records.len() == 1 {
                return Ok(vec![records[0].id.clone()]);
            }
            if records.iter().any(|d| d.id == dev.0) {
                return Ok(vec![dev.0.clone()]);
            }
            return Err(ShelfError::DeviceNotFound(dev.0.clone()));
        }
        let has_phone = self
            .runtime
            .outbox
            .get()
            .is_some_and(|outbox| outbox.phone_at(outbox::now_secs()).is_some());
        if has_phone
            && (dev.0 == LEGACY_DEVICE_ID || dev.0 == LEGACY_TARGET_ID || dev.0 == ALL_PHONES_ID)
        {
            return Ok(vec![LEGACY_DEVICE_ID.to_string()]);
        }
        Err(ShelfError::DeviceNotFound(dev.0.clone()))
    }

    pub(crate) fn send_items(
        &self,
        dev: &DeviceId,
        items: Vec<Outgoing>,
    ) -> Result<SendHandle> {
        if items.is_empty() {
            return Err(ShelfError::InvalidInput("Nothing to send".into()));
        }
        let targets = self.resolve_target_devices(dev)?;
        let outbox = self
            .runtime
            .outbox
            .get()
            .ok_or_else(|| ShelfError::DeviceNotFound(dev.0.clone()))?;
        let id = outbox.enqueue_for(&targets, items)?;
        Ok(SendHandle(format!("{OUTBOX_HANDLE}{id}")))
    }

    pub(crate) fn phone_presence_signature(&self) -> Vec<(String, bool)> {
        let now = outbox::now_secs();
        if let Some(pd) = self.runtime.paired_devices() {
            return pd
                .list()
                .into_iter()
                .map(|d| (d.id.clone(), d.is_online(now)))
                .collect();
        }
        self.runtime
            .outbox
            .get()
            .and_then(|o| o.phone_at(now))
            .map(|online| vec![(LEGACY_DEVICE_ID.to_string(), online)])
            .unwrap_or_default()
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
        let now = outbox::now_secs();
        let mut devices = Vec::new();
        if let Some(pd) = self.runtime.paired_devices() {
            let records = pd.list();
            for rec in &records {
                devices.push(Device {
                    id: DeviceId(rec.id.clone()),
                    alias: rec.display_name(),
                    device_type: DeviceType::Mobile,
                    online: rec.is_online(now),
                    queues_offline: true,
                });
            }
            if records.len() >= 2 {
                devices.push(Device {
                    id: DeviceId(ALL_PHONES_ID.into()),
                    alias: "All paired phones".into(),
                    device_type: DeviceType::Mobile,
                    online: records.iter().any(|r| r.is_online(now)),
                    queues_offline: true,
                });
            }
            return devices;
        }
        if let Some(online) = self
            .runtime
            .outbox
            .get()
            .and_then(|outbox| outbox.phone_at(now))
        {
            let alias = self
                .bridge
                .store()
                .meta(crate::shelf_sync::DEVICE_NAME_META)
                .unwrap_or_else(|| "Your phone (Cloudwind)".into());
            devices.push(Device {
                id: DeviceId(LEGACY_DEVICE_ID.into()),
                alias,
                device_type: DeviceType::Mobile,
                online,
                queues_offline: true,
            });
        }
        devices
    }

    fn subscribe_devices(&self) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.device_subscribers
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .push(tx);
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
        SendProgress {
            state: SendState::Failed("The transfer is no longer available".into()),
            bytes_sent: 0,
            bytes_total: 0,
            items_done: 0,
            items_total: 0,
        }
    }

    fn cancel_send(&self, handle: &SendHandle) -> Result<()> {
        if let Some(id) = handle.0.strip_prefix(OUTBOX_HANDLE) {
            if let Some(outbox) = self.runtime.outbox.get() {
                if outbox.cancel_batch(id)? {
                    return Ok(());
                }
            }
        }
        Err(ShelfError::InvalidInput("No active transfer".into()))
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
            Err(ShelfError::DeviceNotFound(id)) if id == "test"
        ));
    }
}
