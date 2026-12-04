//! Send-to-PC ("Save to PC" + "Quick Send") storage, promotion, and auto-expiry.
//!
//! Files sent via Send to PC stay completely separate from the Photo Library:
//!   - **Save to PC** (`DropMode::Save`) lands permanently in `<receive_dir>` (default `Downloads/Cloudwind`).
//!   - **Quick Send** (`DropMode::Quick`) lands in `<receive_dir>/Temp` so users can see and drag/drop
//!     files directly in File Explorer, and auto-deletes after the configured TTL unless promoted via **Save**.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    inbox::random_id,
    sync::{move_file, safe_name, unique_path},
};

pub const DEFAULT_QUICK_TTL_SECS: u64 = 24 * 3600;
pub const MIN_QUICK_TTL_SECS: u64 = 300;
pub const MAX_QUICK_TTL_SECS: u64 = 30 * 86_400;
pub const TEMP_SUBDIR: &str = "Temp";
const MAX_SAVED_HISTORY: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DropMode {
    Save,
    Quick,
}

impl DropMode {
    pub fn parse(s: Option<&str>) -> Option<Self> {
        match s.map(str::trim) {
            Some("save") => Some(Self::Save),
            Some("quick") => Some(Self::Quick),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Save => "save",
            Self::Quick => "quick",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DropItem {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
    pub mode: DropMode,
    /// `"direct"` or `"cloud"`.
    pub source: String,
    pub received_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_at: Option<u64>,
    /// Cloud inbox object ID when pulled from the cloud (prevents duplicates if receipt write retries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DropView {
    pub id: String,
    pub name: String,
    pub path: String,
    pub size: u64,
    pub mode: DropMode,
    pub source: String,
    pub received_at: u64,
    pub saved_at: Option<u64>,
    pub expires_at: Option<u64>,
    pub remaining_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DropsSnapshot {
    pub now: u64,
    pub receive_dir: String,
    pub temp_dir: String,
    pub quick_send_ttl_secs: u64,
    pub quick: Vec<DropView>,
    pub saved: Vec<DropView>,
}

/// Default received-files directory: `<Downloads>/Cloudwind`.
pub fn default_receive_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        return PathBuf::from(home).join("Downloads").join("Cloudwind");
    }
    PathBuf::from("Cloudwind-Received")
}

pub fn temp_dir_for(receive_dir: &Path) -> PathBuf {
    receive_dir.join(TEMP_SUBDIR)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn is_inside_temp_dir(path: &Path) -> bool {
    path.parent()
        .and_then(|p| p.file_name())
        .is_some_and(|n| n == TEMP_SUBDIR)
}

/// Notified after `DropStore` changes its index (SHELF_PLAN 4.3). The shelf bridge
/// (`shelf_bridge.rs`, `shelf` feature) implements this to mirror drops into `shelf.db`.
///
/// Calls happen **after** the store's lock is released and only after the change was applied, so
/// an observer may call back into the `DropStore`. Observers must not panic; errors are theirs to
/// log.
pub trait DropObserver: Send + Sync {
    /// A new file was placed (Save or Quick).
    fn placed(&self, item: &DropItem);
    /// A Quick Send file was promoted to Save (new path and name, `mode == Save`).
    fn promoted(&self, item: &DropItem);
    /// An item left the index: deleted, expired, found missing on disk, or pruned from the
    /// saved history (the file itself may still exist in that last case).
    fn removed(&self, id: &str);
}

/// Changes collected while the items lock is held, delivered afterwards.
enum DropEvent {
    Placed(DropItem),
    Promoted(DropItem),
    Removed(String),
}

pub struct DropStore {
    manifest_path: PathBuf,
    items: Mutex<Vec<DropItem>>,
    observer: RwLock<Option<Arc<dyn DropObserver>>>,
}

impl DropStore {
    pub fn load(state_dir: &Path) -> Result<Self> {
        fs::create_dir_all(state_dir)?;
        let manifest_path = state_dir.join("drops.json");
        let items: Vec<DropItem> = fs::read(&manifest_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Ok(Self {
            manifest_path,
            items: Mutex::new(items),
            observer: RwLock::new(None),
        })
    }

    /// Install the observer notified on place / promote / delete / sweep (replaces any previous).
    #[allow(dead_code)] // used by shelf_bridge; WP-M wires it into daemon()
    pub fn set_observer(&self, observer: Arc<dyn DropObserver>) {
        *self.observer.write().unwrap_or_else(|e| e.into_inner()) = Some(observer);
    }

    /// Remove the observer.
    #[allow(dead_code)] // used by shelf_bridge; WP-M wires it into daemon()
    pub fn clear_observer(&self) {
        *self.observer.write().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// A copy of every tracked item (newest first), e.g. to reconcile the shelf index on startup.
    #[allow(dead_code)] // used by shelf_bridge; WP-M wires it into daemon()
    pub fn items(&self) -> Vec<DropItem> {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Deliver collected events. Must be called without holding the items lock.
    fn notify(&self, events: Vec<DropEvent>) {
        if events.is_empty() {
            return;
        }
        let Some(obs) = self
            .observer
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        for ev in events {
            match ev {
                DropEvent::Placed(it) => obs.placed(&it),
                DropEvent::Promoted(it) => obs.promoted(&it),
                DropEvent::Removed(id) => obs.removed(&id),
            }
        }
    }

    fn persist(manifest_path: &Path, items: &[DropItem]) -> Result<()> {
        let data = serde_json::to_vec_pretty(items)?;
        let tmp = manifest_path.with_extension("json.tmp");
        fs::write(&tmp, &data)?;
        // Replace in one step. On Windows a rename onto a file someone holds open can fail; then
        // overwrite in place as before. (Overwriting every time and deleting the temp file cost about
        // 20 ms per received file when files arrived back to back, docs/LAN_SPEED.md.)
        if fs::rename(&tmp, manifest_path).is_err() {
            fs::write(manifest_path, &data)?;
            let _ = fs::remove_file(&tmp);
        }
        Ok(())
    }

    /// Place a verified temporary file into `<receive_dir>` (Save) or `<receive_dir>/Temp` (Quick).
    /// Unlike photo-library backup, Send to PC never skips a file based on `seen.txt`.
    pub fn place(
        &self,
        receive_dir: &Path,
        tmp: &Path,
        name: &str,
        mode: DropMode,
        source: &str,
        modified: Option<u64>,
        sha256: &str,
    ) -> Result<DropItem> {
        self.place_with_cloud_id(receive_dir, tmp, name, mode, source, modified, sha256, None)
    }

    /// Like [`place`], also recording an optional cloud object ID so a retried cloud pull
    /// (e.g. if `put_receipt` failed earlier) is idempotent and never stores a duplicate file.
    #[allow(clippy::too_many_arguments)]
    pub fn place_with_cloud_id(
        &self,
        receive_dir: &Path,
        tmp: &Path,
        name: &str,
        mode: DropMode,
        source: &str,
        modified: Option<u64>,
        sha256: &str,
        cloud_id: Option<&str>,
    ) -> Result<DropItem> {
        self.place_at(receive_dir, tmp, name, mode, source, modified, sha256, cloud_id, now_secs())
    }

    /// Returns the existing item if a cloud inbox object ID has already been placed into `DropStore`.
    pub fn find_cloud_id(&self, cloud_id: &str) -> Option<DropItem> {
        let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        items.iter().find(|it| it.cloud_id.as_deref() == Some(cloud_id)).cloned()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn place_at(
        &self,
        receive_dir: &Path,
        tmp: &Path,
        name: &str,
        mode: DropMode,
        source: &str,
        modified: Option<u64>,
        sha256: &str,
        cloud_id: Option<&str>,
        at: u64,
    ) -> Result<DropItem> {
        let mut events = Vec::new();
        let r = self.place_locked(
            receive_dir, tmp, name, mode, source, modified, sha256, cloud_id, at, &mut events,
        );
        self.notify(events);
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn place_locked(
        &self,
        receive_dir: &Path,
        tmp: &Path,
        name: &str,
        mode: DropMode,
        source: &str,
        modified: Option<u64>,
        sha256: &str,
        cloud_id: Option<&str>,
        at: u64,
        events: &mut Vec<DropEvent>,
    ) -> Result<DropItem> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cid) = cloud_id {
            if let Some(existing) = items.iter().find(|it| it.cloud_id.as_deref() == Some(cid)) {
                let _ = fs::remove_file(tmp);
                return Ok(existing.clone());
            }
        }
        let target_dir = match mode {
            DropMode::Save => receive_dir.to_path_buf(),
            DropMode::Quick => temp_dir_for(receive_dir),
        };
        fs::create_dir_all(&target_dir)?;

        let clean = safe_name(name);
        let dest = unique_path(&target_dir, &clean);
        move_file(tmp, &dest, sha256)?;
        if let Some(t) = modified {
            if let Ok(f) = File::options().write(true).open(&dest) {
                let _ = f.set_modified(UNIX_EPOCH + Duration::from_secs(t));
            }
        }
        let size = fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
        let final_name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(clean);

        let entry = DropItem {
            id: random_id(),
            name: final_name,
            path: dest,
            size,
            sha256: sha256.to_string(),
            mode,
            source: source.to_string(),
            received_at: at,
            saved_at: if mode == DropMode::Save { Some(at) } else { None },
            cloud_id: cloud_id.map(str::to_string),
        };
        items.insert(0, entry.clone());
        let pruned = prune_saved_history(&mut items);
        Self::persist(&self.manifest_path, &items)?;
        events.push(DropEvent::Placed(entry.clone()));
        events.extend(pruned.into_iter().map(DropEvent::Removed));
        Ok(entry)
    }

    /// Promote a Quick Send file out of `Temp` into the permanent `receive_dir`.
    pub fn promote(&self, id: &str, receive_dir: &Path) -> Result<DropItem> {
        self.promote_at(id, receive_dir, now_secs())
    }

    pub fn promote_at(&self, id: &str, receive_dir: &Path, at: u64) -> Result<DropItem> {
        let mut events = Vec::new();
        let r = self.promote_locked(id, receive_dir, at, &mut events);
        self.notify(events);
        r
    }

    fn promote_locked(
        &self,
        id: &str,
        receive_dir: &Path,
        at: u64,
        events: &mut Vec<DropEvent>,
    ) -> Result<DropItem> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let idx = items
            .iter()
            .position(|it| it.id == id)
            .context("file not found")?;
        if items[idx].mode == DropMode::Save {
            return Ok(items[idx].clone());
        }
        let src = items[idx].path.clone();
        if !src.exists() {
            let gone = items.remove(idx);
            let _ = Self::persist(&self.manifest_path, &items);
            events.push(DropEvent::Removed(gone.id));
            bail!("temporary file was already moved or deleted");
        }
        fs::create_dir_all(receive_dir)?;
        let dest = unique_path(receive_dir, &safe_name(&items[idx].name));
        let sha = items[idx].sha256.clone();
        move_file(&src, &dest, &sha)?;

        let final_name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| items[idx].name.clone());
        let mut promoted = items.remove(idx);
        promoted.mode = DropMode::Save;
        promoted.path = dest;
        promoted.name = final_name;
        promoted.saved_at = Some(at);

        // Place at the top so newly promoted files appear first in Saved.
        items.insert(0, promoted.clone());
        let pruned = prune_saved_history(&mut items);
        Self::persist(&self.manifest_path, &items)?;
        events.push(DropEvent::Promoted(promoted.clone()));
        events.extend(pruned.into_iter().map(DropEvent::Removed));
        Ok(promoted)
    }

    /// Immediately delete a Quick Send file from `Temp` and remove its tracking record.
    pub fn delete_quick(&self, id: &str) -> Result<bool> {
        let mut events = Vec::new();
        let r = self.delete_quick_locked(id, &mut events);
        self.notify(events);
        r
    }

    fn delete_quick_locked(&self, id: &str, events: &mut Vec<DropEvent>) -> Result<bool> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = items.iter().position(|it| it.id == id) else {
            return Ok(false);
        };
        if items[idx].mode != DropMode::Quick {
            bail!("only temporary Quick Send files can be deleted from Cloudwind");
        }
        let path = items[idx].path.clone();
        if path.exists() && is_inside_temp_dir(&path) {
            fs::remove_file(&path)?;
        }
        items.remove(idx);
        // The file is gone at this point, so the observer hears about it even if persisting fails.
        events.push(DropEvent::Removed(id.to_string()));
        Self::persist(&self.manifest_path, &items)?;
        Ok(true)
    }

    /// Look up the verified on-disk path for a tracked item (for Open / Show in Folder).
    pub fn existing_path(&self, id: &str) -> Result<PathBuf> {
        let mut events = Vec::new();
        let r = self.existing_path_locked(id, &mut events);
        self.notify(events);
        r
    }

    fn existing_path_locked(&self, id: &str, events: &mut Vec<DropEvent>) -> Result<PathBuf> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let idx = items
            .iter()
            .position(|it| it.id == id)
            .context("file not found")?;
        let path = items[idx].path.clone();
        if !path.exists() {
            items.remove(idx);
            let _ = Self::persist(&self.manifest_path, &items);
            events.push(DropEvent::Removed(id.to_string()));
            bail!("file no longer exists on disk");
        }
        Ok(path)
    }

    /// Delete expired Quick Send files still inside `Temp` and reconcile missing files from disk.
    /// Returns the number of expired files deleted from disk.
    pub fn sweep_expired(&self, ttl_secs: u64, now: u64) -> usize {
        let mut removed: Vec<String> = Vec::new();
        let deleted = {
            let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            let mut deleted = 0usize;

            items.retain(|it| {
                if !it.path.exists() {
                    removed.push(it.id.clone());
                    return false;
                }
                if it.mode == DropMode::Quick && now >= it.received_at.saturating_add(ttl_secs) {
                    if is_inside_temp_dir(&it.path) {
                        match fs::remove_file(&it.path) {
                            Ok(()) => {
                                deleted += 1;
                                removed.push(it.id.clone());
                                return false;
                            }
                            Err(_) => {
                                // Keep entry so we retry next tick (e.g. file currently open in a viewer on Windows).
                                return true;
                            }
                        }
                    }
                    removed.push(it.id.clone());
                    return false;
                }
                true
            });

            if !removed.is_empty() {
                let _ = Self::persist(&self.manifest_path, &items);
            }
            deleted
        };
        self.notify(removed.into_iter().map(DropEvent::Removed).collect());
        deleted
    }

    /// Fast count of active Quick Send files. Avoids disk `stat()` calls on every `/api/status`
    /// poll unless at least one Quick Send item has actually reached its expiry timestamp.
    pub fn quick_count(&self, ttl_secs: u64) -> usize {
        let now = now_secs();
        let needs_sweep = {
            let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            items
                .iter()
                .any(|it| it.mode == DropMode::Quick && now >= it.received_at.saturating_add(ttl_secs))
        };
        if needs_sweep {
            self.sweep_expired(ttl_secs, now);
        }
        let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        items.iter().filter(|it| it.mode == DropMode::Quick).count()
    }

    pub fn snapshot(&self, receive_dir: &Path, ttl_secs: u64) -> DropsSnapshot {
        self.snapshot_at(receive_dir, ttl_secs, now_secs())
    }

    pub fn snapshot_at(&self, receive_dir: &Path, ttl_secs: u64, now: u64) -> DropsSnapshot {
        self.sweep_expired(ttl_secs, now);
        let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let mut quick = Vec::new();
        let mut saved = Vec::new();

        for it in items.iter() {
            match it.mode {
                DropMode::Quick => {
                    let expires_at = it.received_at.saturating_add(ttl_secs);
                    let remaining_secs = expires_at.saturating_sub(now);
                    quick.push(DropView {
                        id: it.id.clone(),
                        name: it.name.clone(),
                        path: it.path.display().to_string(),
                        size: it.size,
                        mode: it.mode,
                        source: it.source.clone(),
                        received_at: it.received_at,
                        saved_at: it.saved_at,
                        expires_at: Some(expires_at),
                        remaining_secs: Some(remaining_secs),
                    });
                }
                DropMode::Save => {
                    saved.push(DropView {
                        id: it.id.clone(),
                        name: it.name.clone(),
                        path: it.path.display().to_string(),
                        size: it.size,
                        mode: it.mode,
                        source: it.source.clone(),
                        received_at: it.received_at,
                        saved_at: it.saved_at,
                        expires_at: None,
                        remaining_secs: None,
                    });
                }
            }
        }

        DropsSnapshot {
            now,
            receive_dir: receive_dir.display().to_string(),
            temp_dir: temp_dir_for(receive_dir).display().to_string(),
            quick_send_ttl_secs: ttl_secs,
            quick,
            saved,
        }
    }
}

/// Drop saved entries beyond the history limit (the files stay on disk). Returns the pruned ids.
fn prune_saved_history(items: &mut Vec<DropItem>) -> Vec<String> {
    let mut saved_seen = 0usize;
    let mut pruned = Vec::new();
    items.retain(|it| {
        if it.mode == DropMode::Save {
            saved_seen += 1;
            let keep = saved_seen <= MAX_SAVED_HISTORY;
            if !keep {
                pruned.push(it.id.clone());
            }
            keep
        } else {
            true
        }
    });
    pruned
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_tmp(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn places_save_in_root_and_quick_in_temp_subfolder() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Downloads").join("Cloudwind");
        let store = DropStore::load(&d.path().join("state")).unwrap();

        let t1 = write_tmp(d.path(), "t1", b"permanent doc");
        let saved = store
            .place_at(&recv, &t1, "report.pdf", DropMode::Save, "direct", Some(1_700_000_000), "aa", None, 1000)
            .unwrap();
        assert_eq!(saved.path, recv.join("report.pdf"));
        assert_eq!(fs::read(&saved.path).unwrap(), b"permanent doc");

        let t2 = write_tmp(d.path(), "t2", b"quick pic");
        let quick = store
            .place_at(&recv, &t2, "receipt.jpg", DropMode::Quick, "cloud", None, "bb", Some("cloud-1"), 1010)
            .unwrap();
        assert_eq!(quick.path, recv.join("Temp").join("receipt.jpg"));
        assert_eq!(fs::read(&quick.path).unwrap(), b"quick pic");

        // Re-placing the exact same cloud_id is idempotent (no duplicate file created).
        let t2_dup = write_tmp(d.path(), "t2dup", b"quick pic");
        let same = store
            .place_at(&recv, &t2_dup, "receipt.jpg", DropMode::Quick, "cloud", None, "bb", Some("cloud-1"), 1020)
            .unwrap();
        assert_eq!(same.id, quick.id);
        assert!(!recv.join("Temp").join("receipt (1).jpg").exists());

        // Reloading persists both.
        let reloaded = DropStore::load(&d.path().join("state")).unwrap();
        let snap = reloaded.snapshot_at(&recv, 3600, 1100);
        assert_eq!(snap.quick.len(), 1);
        assert_eq!(snap.saved.len(), 1);
        assert_eq!(snap.quick[0].expires_at, Some(1010 + 3600));
        assert_eq!(snap.quick[0].remaining_secs, Some(1010 + 3600 - 1100));
    }

    #[test]
    fn promote_moves_quick_file_out_of_temp_to_permanent_folder_at_top() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Cloudwind");
        let store = DropStore::load(&d.path().join("state")).unwrap();

        // Pre-existing file with same name in permanent folder triggers collision-safe rename.
        fs::create_dir_all(&recv).unwrap();
        fs::write(recv.join("notes.txt"), b"older").unwrap();

        let tmp = write_tmp(d.path(), "t", b"new notes");
        let quick = store
            .place_at(&recv, &tmp, "notes.txt", DropMode::Quick, "direct", None, "cc", None, 2000)
            .unwrap();
        // A newer saved file arrives after the quick send.
        let tmp_newer = write_tmp(d.path(), "tnew", b"newer saved");
        store
            .place_at(&recv, &tmp_newer, "other.pdf", DropMode::Save, "direct", None, "c2", None, 2200)
            .unwrap();
        assert!(recv.join("Temp").join("notes.txt").exists());

        let promoted = store.promote_at(&quick.id, &recv, 2500).unwrap();
        assert_eq!(promoted.mode, DropMode::Save);
        assert_eq!(promoted.path, recv.join("notes (1).txt"));
        assert!(!recv.join("Temp").join("notes.txt").exists());
        assert_eq!(fs::read(&promoted.path).unwrap(), b"new notes");

        // Newly promoted file appears first in Saved.
        let snap = store.snapshot_at(&recv, 3600, 2600);
        assert_eq!(snap.saved[0].id, promoted.id);

        // Sweeping far in the future never touches the promoted file.
        assert_eq!(store.sweep_expired(3600, 999_999), 0);
        assert!(promoted.path.exists());
    }

    #[test]
    fn sweep_deletes_only_expired_tracked_temp_files_and_respects_ttl_change() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Cloudwind");
        let store = DropStore::load(&d.path().join("state")).unwrap();

        let t1 = write_tmp(d.path(), "t1", b"expires soon");
        let q1 = store
            .place_at(&recv, &t1, "a.png", DropMode::Quick, "direct", None, "d1", None, 1000)
            .unwrap();

        let t2 = write_tmp(d.path(), "t2", b"newer");
        let q2 = store
            .place_at(&recv, &t2, "b.png", DropMode::Quick, "direct", None, "d2", None, 5000)
            .unwrap();

        // Manual file placed by the user directly in Temp must NEVER be auto-deleted.
        let manual = recv.join("Temp").join("my-manual-file.txt");
        fs::write(&manual, b"keep me").unwrap();

        // At t=4000 with 12h TTL (43200s): nothing expires.
        assert_eq!(store.sweep_expired(12 * 3600, 4000), 0);
        assert!(q1.path.exists() && q2.path.exists());

        // User shortens TTL to 1h (3600s): at t=5000, q1 (received 1000 -> expires 4600) is deleted, q2 stays.
        assert_eq!(store.sweep_expired(3600, 5000), 1);
        assert!(!q1.path.exists());
        assert!(q2.path.exists());
        assert!(manual.exists(), "untracked manual file in Temp must remain untouched");
    }

    #[test]
    fn delete_quick_removes_temp_file_but_refuses_saved_file() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Cloudwind");
        let store = DropStore::load(&d.path().join("state")).unwrap();

        let tq = write_tmp(d.path(), "tq", b"temp");
        let q = store
            .place_at(&recv, &tq, "tmp.pdf", DropMode::Quick, "direct", None, "e1", None, 1000)
            .unwrap();
        let ts = write_tmp(d.path(), "ts", b"perm");
        let s = store
            .place_at(&recv, &ts, "perm.pdf", DropMode::Save, "direct", None, "e2", None, 1000)
            .unwrap();

        assert!(store.delete_quick(&q.id).unwrap());
        assert!(!q.path.exists());
        assert!(store.delete_quick(&s.id).is_err());
        assert!(s.path.exists());
    }

    #[derive(Default)]
    struct Recorder(Mutex<Vec<String>>);

    impl DropObserver for Recorder {
        fn placed(&self, item: &DropItem) {
            self.0.lock().unwrap().push(format!("placed {} {}", item.name, item.mode.as_str()));
        }
        fn promoted(&self, item: &DropItem) {
            self.0.lock().unwrap().push(format!("promoted {} {}", item.name, item.mode.as_str()));
        }
        fn removed(&self, id: &str) {
            self.0.lock().unwrap().push(format!("removed {id}"));
        }
    }

    impl Recorder {
        fn take(&self) -> Vec<String> {
            std::mem::take(&mut *self.0.lock().unwrap())
        }
    }

    #[test]
    fn observer_sees_place_promote_delete_sweep_and_prune() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Cloudwind");
        let store = DropStore::load(&d.path().join("state")).unwrap();
        let rec = Arc::new(Recorder::default());
        store.set_observer(rec.clone());

        let q = store
            .place_at(&recv, &write_tmp(d.path(), "a", b"a"), "a.png", DropMode::Quick, "direct", None, "s1", Some("c1"), 1000)
            .unwrap();
        // Idempotent cloud re-place: no event.
        store
            .place_at(&recv, &write_tmp(d.path(), "a2", b"a"), "a.png", DropMode::Quick, "cloud", None, "s1", Some("c1"), 1001)
            .unwrap();
        assert_eq!(rec.take(), ["placed a.png quick"]);

        let p = store.promote_at(&q.id, &recv, 1100).unwrap();
        assert_eq!(rec.take(), ["promoted a.png save"]);
        store.promote_at(&p.id, &recv, 1200).unwrap(); // already saved: no event
        assert!(rec.take().is_empty());

        let q2 = store
            .place_at(&recv, &write_tmp(d.path(), "b", b"b"), "b.png", DropMode::Quick, "direct", None, "s2", None, 1000)
            .unwrap();
        let q3 = store
            .place_at(&recv, &write_tmp(d.path(), "c", b"c"), "c.png", DropMode::Quick, "direct", None, "s3", None, 5000)
            .unwrap();
        rec.take();
        assert!(store.delete_quick(&q2.id).unwrap());
        assert!(!store.delete_quick(&q2.id).unwrap());
        assert_eq!(rec.take(), [format!("removed {}", q2.id)]);

        // Expiry and a file that vanished from disk both notify.
        fs::remove_file(&p.path).unwrap();
        assert_eq!(store.sweep_expired(3600, 9000), 1);
        let mut got = rec.take();
        got.sort();
        let mut want = vec![format!("removed {}", p.id), format!("removed {}", q3.id)];
        want.sort();
        assert_eq!(got, want);
        assert_eq!(store.sweep_expired(3600, 9000), 0);
        assert!(rec.take().is_empty());

        // Missing file found by existing_path / promote.
        let q4 = store
            .place_at(&recv, &write_tmp(d.path(), "d", b"d"), "d.png", DropMode::Quick, "direct", None, "s4", None, 9000)
            .unwrap();
        fs::remove_file(&q4.path).unwrap();
        assert!(store.promote_at(&q4.id, &recv, 9001).is_err());
        let q5 = store
            .place_at(&recv, &write_tmp(d.path(), "e", b"e"), "e.png", DropMode::Save, "direct", None, "s5", None, 9000)
            .unwrap();
        fs::remove_file(&q5.path).unwrap();
        assert!(store.existing_path(&q5.id).is_err());
        assert_eq!(
            rec.take(),
            [
                "placed d.png quick".to_string(),
                format!("removed {}", q4.id),
                "placed e.png save".to_string(),
                format!("removed {}", q5.id),
            ]
        );

        // Saved-history pruning notifies for the entry that falls off (its file stays).
        let first = store
            .place_at(&recv, &write_tmp(d.path(), "s0", b"0"), "s0.txt", DropMode::Save, "direct", None, "h0", None, 10_000)
            .unwrap();
        for i in 1..MAX_SAVED_HISTORY {
            let t = write_tmp(d.path(), &format!("s{i}"), b"x");
            store
                .place_at(&recv, &t, &format!("s{i}.txt"), DropMode::Save, "direct", None, "h", None, 10_000 + i as u64)
                .unwrap();
        }
        rec.take();
        store
            .place_at(&recv, &write_tmp(d.path(), "last", b"x"), "last.txt", DropMode::Save, "direct", None, "h", None, 20_000)
            .unwrap();
        assert_eq!(rec.take(), ["placed last.txt save".to_string(), format!("removed {}", first.id)]);
        assert!(first.path.exists());

        store.clear_observer();
        store
            .place_at(&recv, &write_tmp(d.path(), "z", b"z"), "z.png", DropMode::Quick, "direct", None, "z", None, 1)
            .unwrap();
        assert!(rec.take().is_empty());
        assert!(store.items().iter().any(|it| it.name == "z.png"));
    }
}
