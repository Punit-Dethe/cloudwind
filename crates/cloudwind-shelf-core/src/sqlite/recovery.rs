//! Retention for corruption recovery artifacts in the agent's state directory.

use std::{collections::HashMap, fs, io, path::Path, time::Duration};

use super::{
    append_os_suffix, run_quick_check, DbResult, Result, SqliteStore, BLOB_PREFIX, DB_FILE_NAME,
    GC_BATCH, THUMBS_DIR_NAME, UNIX_EPOCH,
};

const MAX_SETS: usize = 3;
const MAX_AGE_SECS: u64 = 30 * 24 * 3600;

struct Backup {
    name: String,
    timestamp: u64,
    sequence: u32,
}

impl Backup {
    fn parse(name: String) -> Option<Self> {
        let stamp = name.strip_prefix("shelf.corrupt-")?.strip_suffix(".db")?;
        let (timestamp, sequence) = stamp.split_once('-').unwrap_or((stamp, "0"));
        let (timestamp, sequence) = (timestamp.parse().ok()?, sequence.parse().ok()?);
        Some(Self {
            name,
            timestamp,
            sequence,
        })
    }
}

impl SqliteStore {
    /// Run once at agent startup, before starting any shelf workers.
    pub fn prune_startup_recovery_sets(&self, state_dir: &Path) -> Result<()> {
        let (sets, blobs) = self.prune_recovery_sets(state_dir, crate::now_secs())?;
        if sets > 0 || blobs > 0 {
            eprintln!(
                "shelf recovery cleanup removed {sets} backup sets and {blobs} blob directories"
            );
        }
        Ok(())
    }

    fn prune_recovery_sets(&self, state_dir: &Path, now: u64) -> Result<(usize, usize)> {
        let health = self.health();
        if !health.is_ok() || health.recovered_backup.is_some() || health.wal_warning.is_some() {
            return Ok((0, 0));
        }
        if self.db_canon.is_none()
            || self.db_canon != fs::canonicalize(state_dir.join(DB_FILE_NAME)).ok()
        {
            return Ok((0, 0));
        }

        let mut backups = Vec::new();
        for entry in fs::read_dir(state_dir)? {
            let entry = entry?;
            if let Ok(name) = entry.file_name().into_string() {
                if let Some(backup) = Backup::parse(name) {
                    if entry.file_type()?.is_file() {
                        backups.push(backup);
                    }
                }
            }
        }
        backups.sort_unstable_by_key(|b| std::cmp::Reverse((b.timestamp, b.sequence)));
        let keep = backups
            .iter()
            .take(MAX_SETS)
            .enumerate()
            .take_while(|(i, b)| *i == 0 || now.saturating_sub(b.timestamp) <= MAX_AGE_SECS)
            .count();
        if keep == backups.len() {
            return Ok((0, 0));
        }
        let obsolete = &backups[keep..];

        let mut conn = self.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .db()?;
        self.observe(run_quick_check(&tx), false)?;

        // Old versions kept blobs in place, with no per-backup manifest. Assign
        // directories by modification time to the first recovery strictly after
        // that time. Retain ambiguous directories when recovery stamps tie.
        let cutoff = obsolete
            .iter()
            .find(|b| b.timestamp < backups[keep - 1].timestamp)
            .and_then(|b| UNIX_EPOCH.checked_add(Duration::from_secs(b.timestamp)));
        let mut blobs = 0;
        if let Some(cutoff) = cutoff {
            let mut candidates = HashMap::new();
            for relative in ["", THUMBS_DIR_NAME] {
                let root = self.shelf_dir.join(relative);
                let canonical_root = self.shelf_dir_canon.join(relative);
                if fs::canonicalize(&root)? != canonical_root {
                    continue;
                }
                for entry in fs::read_dir(root)? {
                    let entry = entry?;
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with(BLOB_PREFIX)
                        && entry.file_type()?.is_dir()
                        && entry.metadata()?.modified()? < cutoff
                        && fs::canonicalize(entry.path())? == canonical_root.join(&*name)
                    {
                        candidates.insert(name.to_ascii_lowercase(), entry.path());
                        if candidates.len() == GC_BATCH {
                            blobs += remove_unreferenced(&tx, &mut candidates)?;
                        }
                    }
                }
                blobs += remove_unreferenced(&tx, &mut candidates)?;
            }
        }

        // Keep the backup DB as the set's marker until its companions have
        // been removed, so a failed cleanup can retry on the next startup.
        for backup in obsolete {
            let path = state_dir.join(&backup.name);
            for suffix in ["-wal", "-shm", "-journal", ""] {
                match fs::remove_file(append_os_suffix(&path, suffix)) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
        }
        Ok((obsolete.len(), blobs))
    }
}

fn remove_unreferenced(
    conn: &rusqlite::Connection,
    candidates: &mut HashMap<String, std::path::PathBuf>,
) -> Result<usize> {
    if candidates.is_empty() {
        return Ok(0);
    }
    SqliteStore::exclude_referenced_blobs(conn, candidates)?;
    let count = candidates.len();
    for (_, path) in candidates.drain() {
        fs::remove_dir_all(path)?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ItemStore, Lane, NewItem, Origin};
    use std::path::PathBuf;

    fn backup(state: &Path, stamp: &str) -> Vec<PathBuf> {
        let path = state.join(format!("shelf.corrupt-{stamp}.db"));
        ["", "-wal", "-shm", "-journal"]
            .into_iter()
            .map(|suffix| {
                let file = append_os_suffix(&path, suffix);
                fs::write(&file, b"recovery artifact").unwrap();
                file
            })
            .collect()
    }

    #[test]
    fn recovery_count_cap_uses_numeric_timestamp_and_sequence() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
        let removed = [backup(dir.path(), "999"), backup(dir.path(), "1000-2")];
        let kept = ["1000-10", "1001", "1002"].map(|stamp| backup(dir.path(), stamp));

        assert_eq!(store.prune_recovery_sets(dir.path(), 1002).unwrap(), (2, 0));
        assert!(removed.iter().flatten().all(|path| !path.exists()));
        assert!(kept.iter().flatten().all(|path| path.is_file()));
    }

    #[test]
    fn recovery_age_cap_keeps_the_most_recent_even_when_all_are_old() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
        let recent = store
            .write_owned_file("new.txt", b"newest set", false)
            .unwrap();
        let timestamp = crate::now_secs();
        let latest = timestamp + 60;
        let older = backup(dir.path(), &(timestamp - 60).to_string());
        let newest = backup(dir.path(), &latest.to_string());

        assert_eq!(
            store
                .prune_recovery_sets(dir.path(), latest + MAX_AGE_SECS)
                .unwrap(),
            (1, 0)
        );
        assert_eq!(
            store
                .prune_recovery_sets(dir.path(), latest + 1 + MAX_AGE_SECS)
                .unwrap(),
            (0, 0)
        );
        assert!(older.iter().all(|path| !path.exists()));
        assert!(newest.iter().all(|path| path.is_file()));
        assert_eq!(fs::read(recent).unwrap(), b"newest set");
    }

    #[test]
    fn recovery_pruning_removes_old_unreferenced_blobs_and_preserves_live_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
        let orphan = store.write_owned_file("old.txt", b"orphan", false).unwrap();
        let preview = store
            .write_owned_file("preview.png", b"orphan", true)
            .unwrap();
        let payload = store.write_owned_file("live.txt", b"live", false).unwrap();
        let thumb = store.write_owned_file("live.png", b"live", true).unwrap();
        let mut item = NewItem::from_file(
            Lane::Clipboard,
            payload.clone(),
            4,
            "text/plain",
            None,
            Origin::pc(None),
            10,
        );
        item.thumb = Some(thumb.clone());
        let item = store.insert(item).unwrap();
        let timestamp = crate::now_secs() + 60;
        let last = timestamp + 2;
        let stamp = (timestamp - 1).to_string();
        let _ = backup(dir.path(), &stamp);
        let _ = backup(dir.path(), &last.to_string());
        let live_db = dir.path().join(DB_FILE_NAME);
        let live_files = ["", "-wal", "-shm"].map(|suffix| append_os_suffix(&live_db, suffix));

        assert_eq!(
            store
                .prune_recovery_sets(dir.path(), timestamp + MAX_AGE_SECS)
                .unwrap(),
            (1, 2),
        );
        assert!(!orphan.parent().unwrap().exists());
        assert!(!preview.parent().unwrap().exists());
        assert!(live_files.iter().all(|path| path.is_file()));
        assert_eq!(fs::read(payload).unwrap(), b"live");
        assert_eq!(fs::read(thumb).unwrap(), b"live");
        assert_eq!(store.try_get_item(&item.id).unwrap(), Some(item));
    }
}
