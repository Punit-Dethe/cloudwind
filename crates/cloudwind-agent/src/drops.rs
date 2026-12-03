//! Send-to-PC ("Save to PC" + "Quick Send") storage, promotion, and auto-expiry.
//!
//! Files sent via Send to PC stay completely separate from the Photo Library:
//!   - **Save to PC** (`DropMode::Save`) lands permanently in `<receive_dir>` (default `Downloads/Cloudwind`).
//!   - **Quick Send** (`DropMode::Quick`) lands in `<temp_dir>` (default `<receive_dir>/Temp`) so users can see
//!     and drag/drop files directly in File Explorer, and auto-deletes after the configured TTL unless promoted via **Save**.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::Mutex,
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
    /// Temporary root folder the Quick Send item was placed into (allows safe cleanup even if `temp_dir` changes later).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_root: Option<PathBuf>,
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

/// Compare two folder paths for equality (case-insensitive & slash-normalized on Windows).
pub fn same_dir_path(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return ca == cb;
    }
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('/', "\\");
        let trimmed = s.trim_end_matches('\\');
        #[cfg(windows)]
        {
            trimmed.to_ascii_lowercase()
        }
        #[cfg(not(windows))]
        {
            trimmed.to_string()
        }
    };
    norm(a) == norm(b)
}

fn can_delete_quick(it: &DropItem, receive_dir: &Path, current_temp_dir: &Path) -> bool {
    if it.mode != DropMode::Quick {
        return false;
    }
    let Some(parent) = it.path.parent() else {
        return false;
    };
    if same_dir_path(parent, receive_dir) {
        return false;
    }
    same_dir_path(parent, current_temp_dir)
        || it.temp_root.as_deref().is_some_and(|r| same_dir_path(parent, r))
        || is_inside_temp_dir(&it.path)
}

pub struct DropStore {
    manifest_path: PathBuf,
    items: Mutex<Vec<DropItem>>,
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
        })
    }

    fn persist(manifest_path: &Path, items: &[DropItem]) -> Result<()> {
        let data = serde_json::to_vec_pretty(items)?;
        let tmp = manifest_path.with_extension("json.tmp");
        fs::write(&tmp, &data)?;
        #[cfg(windows)]
        {
            fs::write(manifest_path, &data)?;
            let _ = fs::remove_file(&tmp);
        }
        #[cfg(not(windows))]
        {
            fs::rename(&tmp, manifest_path)?;
        }
        Ok(())
    }

    /// Place a verified temporary file into `<receive_dir>` (Save) or `<temp_dir>` (Quick).
    /// Unlike photo-library backup, Send to PC never skips a file based on `seen.txt`.
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        &self,
        receive_dir: &Path,
        temp_dir: &Path,
        tmp: &Path,
        name: &str,
        mode: DropMode,
        source: &str,
        modified: Option<u64>,
        sha256: &str,
    ) -> Result<DropItem> {
        self.place_with_cloud_id(receive_dir, temp_dir, tmp, name, mode, source, modified, sha256, None)
    }

    /// Like [`place`], also recording an optional cloud object ID so a retried cloud pull
    /// (e.g. if `put_receipt` failed earlier) is idempotent and never stores a duplicate file.
    #[allow(clippy::too_many_arguments)]
    pub fn place_with_cloud_id(
        &self,
        receive_dir: &Path,
        temp_dir: &Path,
        tmp: &Path,
        name: &str,
        mode: DropMode,
        source: &str,
        modified: Option<u64>,
        sha256: &str,
        cloud_id: Option<&str>,
    ) -> Result<DropItem> {
        self.place_at(receive_dir, temp_dir, tmp, name, mode, source, modified, sha256, cloud_id, now_secs())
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
        temp_dir: &Path,
        tmp: &Path,
        name: &str,
        mode: DropMode,
        source: &str,
        modified: Option<u64>,
        sha256: &str,
        cloud_id: Option<&str>,
        at: u64,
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
            DropMode::Quick => temp_dir.to_path_buf(),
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
            temp_root: if mode == DropMode::Quick { Some(target_dir) } else { None },
        };
        items.insert(0, entry.clone());
        prune_saved_history(&mut items);
        Self::persist(&self.manifest_path, &items)?;
        Ok(entry)
    }

    /// Promote a Quick Send file out of `Temp` into the permanent `receive_dir`.
    pub fn promote(&self, id: &str, receive_dir: &Path) -> Result<DropItem> {
        self.promote_at(id, receive_dir, now_secs())
    }

    pub fn promote_at(&self, id: &str, receive_dir: &Path, at: u64) -> Result<DropItem> {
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
            items.remove(idx);
            let _ = Self::persist(&self.manifest_path, &items);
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
        promoted.temp_root = None;

        // Place at the top so newly promoted files appear first in Saved.
        items.insert(0, promoted.clone());
        prune_saved_history(&mut items);
        Self::persist(&self.manifest_path, &items)?;
        Ok(promoted)
    }

    /// Immediately delete a Quick Send file from its temporary folder and remove its tracking record.
    pub fn delete_quick(&self, id: &str, receive_dir: &Path, temp_dir: &Path) -> Result<bool> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = items.iter().position(|it| it.id == id) else {
            return Ok(false);
        };
        if items[idx].mode != DropMode::Quick {
            bail!("only temporary Quick Send files can be deleted from Cloudwind");
        }
        let path = items[idx].path.clone();
        if path.exists() && can_delete_quick(&items[idx], receive_dir, temp_dir) {
            fs::remove_file(&path)?;
        }
        items.remove(idx);
        Self::persist(&self.manifest_path, &items)?;
        Ok(true)
    }

    /// Look up the verified on-disk path for a tracked item (for Open / Show in Folder).
    pub fn existing_path(&self, id: &str) -> Result<PathBuf> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let idx = items
            .iter()
            .position(|it| it.id == id)
            .context("file not found")?;
        let path = items[idx].path.clone();
        if !path.exists() {
            items.remove(idx);
            let _ = Self::persist(&self.manifest_path, &items);
            bail!("file no longer exists on disk");
        }
        Ok(path)
    }

    /// Delete expired Quick Send files still inside their temporary folder and reconcile missing files from disk.
    /// Returns the number of expired files deleted from disk.
    pub fn sweep_expired(&self, receive_dir: &Path, temp_dir: &Path, ttl_secs: u64, now: u64) -> usize {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        let mut deleted = 0usize;
        let mut changed = false;

        items.retain(|it| {
            if !it.path.exists() {
                changed = true;
                return false;
            }
            if it.mode == DropMode::Quick && now >= it.received_at.saturating_add(ttl_secs) {
                if can_delete_quick(it, receive_dir, temp_dir) {
                    match fs::remove_file(&it.path) {
                        Ok(()) => {
                            deleted += 1;
                            changed = true;
                            return false;
                        }
                        Err(_) => {
                            // Keep entry so we retry next tick (e.g. file currently open in a viewer on Windows).
                            return true;
                        }
                    }
                }
                changed = true;
                return false;
            }
            true
        });

        if changed {
            let _ = Self::persist(&self.manifest_path, &items);
        }
        deleted
    }

    /// Fast count of active Quick Send files. Avoids disk `stat()` calls on every `/api/status`
    /// poll unless at least one Quick Send item has actually reached its expiry timestamp.
    pub fn quick_count(&self, receive_dir: &Path, temp_dir: &Path, ttl_secs: u64) -> usize {
        let now = now_secs();
        let needs_sweep = {
            let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            items
                .iter()
                .any(|it| it.mode == DropMode::Quick && now >= it.received_at.saturating_add(ttl_secs))
        };
        if needs_sweep {
            self.sweep_expired(receive_dir, temp_dir, ttl_secs, now);
        }
        let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        items.iter().filter(|it| it.mode == DropMode::Quick).count()
    }

    pub fn snapshot(&self, receive_dir: &Path, temp_dir: &Path, ttl_secs: u64) -> DropsSnapshot {
        self.snapshot_at(receive_dir, temp_dir, ttl_secs, now_secs())
    }

    pub fn snapshot_at(&self, receive_dir: &Path, temp_dir: &Path, ttl_secs: u64, now: u64) -> DropsSnapshot {
        self.sweep_expired(receive_dir, temp_dir, ttl_secs, now);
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
            temp_dir: temp_dir.display().to_string(),
            quick_send_ttl_secs: ttl_secs,
            quick,
            saved,
        }
    }
}

fn prune_saved_history(items: &mut Vec<DropItem>) {
    let mut saved_seen = 0usize;
    items.retain(|it| {
        if it.mode == DropMode::Save {
            saved_seen += 1;
            saved_seen <= MAX_SAVED_HISTORY
        } else {
            true
        }
    });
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
        let temp = temp_dir_for(&recv);
        let store = DropStore::load(&d.path().join("state")).unwrap();

        let t1 = write_tmp(d.path(), "t1", b"permanent doc");
        let saved = store
            .place_at(&recv, &temp, &t1, "report.pdf", DropMode::Save, "direct", Some(1_700_000_000), "aa", None, 1000)
            .unwrap();
        assert_eq!(saved.path, recv.join("report.pdf"));
        assert_eq!(fs::read(&saved.path).unwrap(), b"permanent doc");

        let t2 = write_tmp(d.path(), "t2", b"quick pic");
        let quick = store
            .place_at(&recv, &temp, &t2, "receipt.jpg", DropMode::Quick, "cloud", None, "bb", Some("cloud-1"), 1010)
            .unwrap();
        assert_eq!(quick.path, recv.join("Temp").join("receipt.jpg"));
        assert_eq!(fs::read(&quick.path).unwrap(), b"quick pic");

        // Re-placing the exact same cloud_id is idempotent (no duplicate file created).
        let t2_dup = write_tmp(d.path(), "t2dup", b"quick pic");
        let same = store
            .place_at(&recv, &temp, &t2_dup, "receipt.jpg", DropMode::Quick, "cloud", None, "bb", Some("cloud-1"), 1020)
            .unwrap();
        assert_eq!(same.id, quick.id);
        assert!(!recv.join("Temp").join("receipt (1).jpg").exists());

        // Reloading persists both.
        let reloaded = DropStore::load(&d.path().join("state")).unwrap();
        let snap = reloaded.snapshot_at(&recv, &temp, 3600, 1100);
        assert_eq!(snap.quick.len(), 1);
        assert_eq!(snap.saved.len(), 1);
        assert_eq!(snap.quick[0].expires_at, Some(1010 + 3600));
        assert_eq!(snap.quick[0].remaining_secs, Some(1010 + 3600 - 1100));
    }

    #[test]
    fn custom_temp_dir_places_promotes_deletes_and_expires_cleanly() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Downloads").join("Cloudwind");
        let custom_temp = d.path().join("ScratchPad");
        let store = DropStore::load(&d.path().join("state")).unwrap();

        let t1 = write_tmp(d.path(), "t1", b"scratch quick");
        let q1 = store
            .place_at(&recv, &custom_temp, &t1, "draft.txt", DropMode::Quick, "direct", None, "aa", None, 1000)
            .unwrap();
        assert_eq!(q1.path, custom_temp.join("draft.txt"));
        assert_eq!(q1.temp_root, Some(custom_temp.clone()));

        // Untracked manual file in custom_temp must never be deleted.
        let manual = custom_temp.join("keep-me.txt");
        fs::write(&manual, b"mine").unwrap();

        // Even after switching temp_dir to another folder, q1 still expires safely.
        let other_temp = d.path().join("OtherTemp");
        assert_eq!(store.sweep_expired(&recv, &other_temp, 3600, 5000), 1);
        assert!(!q1.path.exists());
        assert!(manual.exists());

        // Placing another file in custom_temp can be manually deleted or promoted.
        let t2 = write_tmp(d.path(), "t2", b"to delete");
        let q2 = store
            .place_at(&recv, &custom_temp, &t2, "del.txt", DropMode::Quick, "direct", None, "bb", None, 5100)
            .unwrap();
        assert!(store.delete_quick(&q2.id, &recv, &custom_temp).unwrap());
        assert!(!q2.path.exists());

        let t3 = write_tmp(d.path(), "t3", b"to promote");
        let q3 = store
            .place_at(&recv, &custom_temp, &t3, "keep.pdf", DropMode::Quick, "direct", None, "cc", None, 5200)
            .unwrap();
        let promoted = store.promote_at(&q3.id, &recv, 5300).unwrap();
        assert_eq!(promoted.path, recv.join("keep.pdf"));
        assert!(!custom_temp.join("keep.pdf").exists());
    }

    #[test]
    fn promote_moves_quick_file_out_of_temp_to_permanent_folder_at_top() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Cloudwind");
        let temp = temp_dir_for(&recv);
        let store = DropStore::load(&d.path().join("state")).unwrap();

        // Pre-existing file with same name in permanent folder triggers collision-safe rename.
        fs::create_dir_all(&recv).unwrap();
        fs::write(recv.join("notes.txt"), b"older").unwrap();

        let tmp = write_tmp(d.path(), "t", b"new notes");
        let quick = store
            .place_at(&recv, &temp, &tmp, "notes.txt", DropMode::Quick, "direct", None, "cc", None, 2000)
            .unwrap();
        // A newer saved file arrives after the quick send.
        let tmp_newer = write_tmp(d.path(), "tnew", b"newer saved");
        store
            .place_at(&recv, &temp, &tmp_newer, "other.pdf", DropMode::Save, "direct", None, "c2", None, 2200)
            .unwrap();
        assert!(recv.join("Temp").join("notes.txt").exists());

        let promoted = store.promote_at(&quick.id, &recv, 2500).unwrap();
        assert_eq!(promoted.mode, DropMode::Save);
        assert_eq!(promoted.path, recv.join("notes (1).txt"));
        assert!(!recv.join("Temp").join("notes.txt").exists());
        assert_eq!(fs::read(&promoted.path).unwrap(), b"new notes");

        // Newly promoted file appears first in Saved.
        let snap = store.snapshot_at(&recv, &temp, 3600, 2600);
        assert_eq!(snap.saved[0].id, promoted.id);

        // Sweeping far in the future never touches the promoted file.
        assert_eq!(store.sweep_expired(&recv, &temp, 3600, 999_999), 0);
        assert!(promoted.path.exists());
    }

    #[test]
    fn sweep_deletes_only_expired_tracked_temp_files_and_respects_ttl_change() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Cloudwind");
        let temp = temp_dir_for(&recv);
        let store = DropStore::load(&d.path().join("state")).unwrap();

        let t1 = write_tmp(d.path(), "t1", b"expires soon");
        let q1 = store
            .place_at(&recv, &temp, &t1, "a.png", DropMode::Quick, "direct", None, "d1", None, 1000)
            .unwrap();

        let t2 = write_tmp(d.path(), "t2", b"newer");
        let q2 = store
            .place_at(&recv, &temp, &t2, "b.png", DropMode::Quick, "direct", None, "d2", None, 5000)
            .unwrap();

        // Manual file placed by the user directly in Temp must NEVER be auto-deleted.
        let manual = recv.join("Temp").join("my-manual-file.txt");
        fs::write(&manual, b"keep me").unwrap();

        // At t=4000 with 12h TTL (43200s): nothing expires.
        assert_eq!(store.sweep_expired(&recv, &temp, 12 * 3600, 4000), 0);
        assert!(q1.path.exists() && q2.path.exists());

        // User shortens TTL to 1h (3600s): at t=5000, q1 (received 1000 -> expires 4600) is deleted, q2 stays.
        assert_eq!(store.sweep_expired(&recv, &temp, 3600, 5000), 1);
        assert!(!q1.path.exists());
        assert!(q2.path.exists());
        assert!(manual.exists(), "untracked manual file in Temp must remain untouched");
    }

    #[test]
    fn delete_quick_removes_temp_file_but_refuses_saved_file() {
        let d = tempfile::tempdir().unwrap();
        let recv = d.path().join("Cloudwind");
        let temp = temp_dir_for(&recv);
        let store = DropStore::load(&d.path().join("state")).unwrap();

        let tq = write_tmp(d.path(), "tq", b"temp");
        let q = store
            .place_at(&recv, &temp, &tq, "tmp.pdf", DropMode::Quick, "direct", None, "e1", None, 1000)
            .unwrap();
        let ts = write_tmp(d.path(), "ts", b"perm");
        let s = store
            .place_at(&recv, &temp, &ts, "perm.pdf", DropMode::Save, "direct", None, "e2", None, 1000)
            .unwrap();

        assert!(store.delete_quick(&q.id, &recv, &temp).unwrap());
        assert!(!q.path.exists());
        assert!(store.delete_quick(&s.id, &recv, &temp).is_err());
        assert!(s.path.exists());
    }
}
