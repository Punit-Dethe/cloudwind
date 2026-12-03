//! In-process Shelf actions shared by the backend and the future Slint window.

use std::{path::PathBuf, sync::Arc};

use cloudwind_shelf_core::{
    detect_kind, Device, DeviceId, ItemId, ItemStore, Kind, Lane, Payload, Result, SendHandle,
    SendProgress, SendState, ShelfApi, ShelfError, ShelfSettings,
};

use crate::{
    drops::DropStore,
    runtime::{open_target, reveal_in_folder, Runtime},
    shelf_bridge::ShelfBridge,
};

pub(crate) struct AgentShelfApi {
    runtime: Arc<Runtime>,
    drops: Arc<DropStore>,
    bridge: Arc<ShelfBridge>,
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
        }
    }

    // WP-M2 wires the Slint Delete action here so bridged files go through DropStore.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn delete(&self, id: &ItemId) -> Result<()> {
        if let Some(drop_id) = self.bridge.drop_id_for(id) {
            self.drops.delete_quick(&drop_id)?;
            Ok(())
        } else {
            self.bridge.store().delete(id)
        }
    }

    // WP-M2 wires the Slint Save action here. Quick Send text stays in the store.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn promote(&self, id: &ItemId) -> Result<()> {
        let _settings = self.runtime.lock_settings();
        if let Some(drop_id) = self.bridge.drop_id_for(id) {
            self.drops.promote(&drop_id, &self.runtime.receive_dir())?;
            return Ok(());
        }
        let store = self.bridge.store();
        let mut item = store
            .get(id)
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if item.lane != Lane::QuickSend {
            return Err(ShelfError::InvalidInput(
                "only Quick Send items can be saved".into(),
            ));
        }
        if item.expires_at.take().is_some() {
            store.update_item(&item)?;
        }
        Ok(())
    }

    fn file_path(&self, id: &ItemId, path: PathBuf) -> Option<PathBuf> {
        match self.bridge.drop_id_for(id) {
            Some(drop_id) => self.drops.existing_path(&drop_id).ok(),
            None => Some(path),
        }
    }
}

impl ShelfApi for AgentShelfApi {
    fn store(&self) -> Arc<dyn ItemStore> {
        self.bridge.store().clone()
    }

    fn devices(&self) -> Vec<Device> {
        // TODO(WP-H): return the sender's discovered and paired devices.
        Vec::new()
    }

    fn send_to_device(&self, _dev: &DeviceId, _items: &[ItemId]) -> Result<SendHandle> {
        Err(ShelfError::Unsupported("sending from the Shelf".into()))
    }

    fn send_progress(&self, _handle: &SendHandle) -> SendProgress {
        SendProgress {
            state: SendState::Failed("Sending from the Shelf is unavailable".into()),
            bytes_sent: 0,
            bytes_total: 0,
            items_done: 0,
            items_total: 0,
        }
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
            Err(ShelfError::Unsupported(_))
        ));
    }
}
