//! [`SqliteStore`]: the persistent [`ItemStore`] (SHELF_PLAN 4.3, WP-F). Cargo feature `sqlite`.
//!
//! Layout (see [`SqliteStore::open_in_state_dir`]):
//! - `<state_dir>/shelf.db`: the metadata database (bundled SQLite, rollback journal, FTS5).
//! - `<state_dir>/shelf/`: the app-owned folder for files the shelf itself stores (clipboard
//!   images, category copies), and `<state_dir>/shelf/thumbs/` for cached thumbnails.
//!
//! Semantics match [`crate::fake::FakeStore`] (the reference implementation) exactly, except that
//! `Query::Search` uses an FTS5 trigram index for needles of 3+ characters (same case-insensitive
//! substring semantics; Unicode case folding is SQLite's rather than Rust's `to_lowercase`).
//! De-duplication and retention call the shared pure helpers ([`crate::find_duplicate`],
//! [`crate::items_to_expire`]), so the rules live in one place.
//!
//! # Files and crash safety
//! The store never writes item files itself during `insert`; producers place the file first and
//! insert the row afterwards. Contract for callers storing a file in the shelf folder:
//! **write to an exclusive staging file -> flush -> publish -> insert**. The producer
//! discards its candidate when inserting fails or deduplicates. Startup and idle maintenance
//! reclaim old, unreferenced files in Store-owned publication directories.
//!
//! Deleting an item (via `delete` or `sweep`) removes its payload file, thumbnail and link preview
//! image **only if** they resolve (after following symlinks and `..`) to a file strictly inside the
//! shelf folder and no other item still references the same path. Files anywhere else (for
//! example Quick Send files in `<receive_dir>/Temp`, which `DropStore` owns) are never touched.
//!
//! # Errors
//! Trait methods without a `Result` (`list`, `counts`, `get`, `categories`, `sweep`) return an
//! empty value if the database fails; mutations return `ShelfError::Other`.

mod library;
mod maintenance;
mod schema;
mod sync;
#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod tests;

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{channel, sync_channel, Receiver, Sender, SyncSender, TrySendError},
        Arc, Mutex, MutexGuard,
    },
};

use rusqlite::{params, Connection, OptionalExtension, Row, ToSql};

pub use schema::SCHEMA_VERSION;
pub use sync::{CreatedCategory, SyncCategory, SyncChanges, SyncItem, TOMBSTONE_RETENTION_MS};

use crate::{
    dedupe::{dedupe_key, DEDUPE_WINDOW_SECS},
    error::{Result, ShelfError},
    model::{
        Category, CategoryId, Item, ItemId, Kind, Lane, LinkMeta, NewItem, Origin, Payload,
        SourceApp,
    },
    retention::RetentionPolicy,
    store::{Counts, ItemStore, Query, ShelfEvent},
};

/// File name of the database inside the state directory.
pub const DB_FILE_NAME: &str = "shelf.db";
/// The app-owned folder (inside the state directory) for files the shelf stores itself.
pub const SHELF_DIR_NAME: &str = "shelf";
/// Thumbnail cache folder inside the shelf folder.
pub const THUMBS_DIR_NAME: &str = "thumbs";
/// Suffix of in-progress files written by [`SqliteStore::write_owned_file`].
pub const PART_SUFFIX: &str = ".part";

const BLOB_PREFIX: &str = ".cloudwind-blob-";
const GC_GRACE: std::time::Duration = std::time::Duration::from_secs(3600);
const GC_BATCH: usize = 64;
const RETENTION_BATCH: usize = 64;

const SEARCH_SEP: char = '\u{1f}';
const FTS_MIN_CHARS: usize = 3;

const COLS: &str = "id, kind, lane, ptype, text, file_path, file_name, file_size, mime, sha256, \
    origin_device, app_name, app_icon, created_at, expires_at, favorite, category, thumb, \
    link_present, link_title, link_image, link_fetched_at";

const ORDER_NEWEST: &str = "ORDER BY created_at DESC, COALESCE(refreshed_order, seq) DESC";

/// An event channel plus an optional hook run after events were sent on it.
type Subscriber = (EventSender, Option<Box<dyn Fn() + Send + Sync>>);

enum EventSender {
    All(Sender<ShelfEvent>),
    Bounded(SyncSender<ShelfEvent>, Arc<AtomicBool>),
}

impl EventSender {
    fn send(&self, event: ShelfEvent) -> bool {
        match self {
            Self::All(tx) => tx.send(event).is_ok(),
            Self::Bounded(tx, overflow) => match tx.try_send(event) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    overflow.store(true, Ordering::Release);
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            },
        }
    }
}

/// Item identity, source path and kind needed to generate a thumbnail.
pub type ThumbnailJob = (ItemId, PathBuf, Kind);

/// Persistent, thread-safe [`ItemStore`] backed by SQLite.
pub struct SqliteStore {
    conn: Mutex<Connection>,
    subscribers: Mutex<Vec<Subscriber>>,
    /// The shelf folder as given (for callers building paths).
    shelf_dir: PathBuf,
    /// Canonical shelf folder (for the "is this file ours?" check).
    shelf_dir_canon: PathBuf,
    /// Canonical database path (never deleted, even if it sits in the shelf folder).
    db_canon: Option<PathBuf>,
    fts: bool,
    gc_scan: Mutex<Option<(fs::ReadDir, fs::ReadDir)>>,
}

trait DbResult<T> {
    fn db(self) -> Result<T>;
}

impl<T> DbResult<T> for rusqlite::Result<T> {
    fn db(self) -> Result<T> {
        self.map_err(|e| ShelfError::Other(e.into()))
    }
}

/// `u64` <-> SQLite `INTEGER` by bit pattern (every value round-trips).
fn to_db(v: u64) -> i64 {
    v as i64
}

fn from_db(v: i64) -> u64 {
    v as u64
}

fn to_db_limit(v: usize) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn path_str(p: &Path) -> Result<&str> {
    p.to_str().ok_or_else(|| {
        ShelfError::InvalidInput(format!("path is not valid UTF-8: {}", p.display()))
    })
}

fn opt_path_str(p: Option<&PathBuf>) -> Result<Option<&str>> {
    p.map(|p| path_str(p)).transpose()
}

fn kind_from_str(s: &str) -> Option<Kind> {
    Kind::ALL.into_iter().find(|k| k.as_str() == s)
}

fn lane_from_str(s: &str) -> Option<Lane> {
    [Lane::QuickSend, Lane::Clipboard]
        .into_iter()
        .find(|l| l.as_str() == s)
}

fn bad_column(idx: usize, what: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        idx,
        rusqlite::types::Type::Text,
        format!("unknown {what}").into(),
    )
}

fn row_to_item(r: &Row<'_>) -> rusqlite::Result<Item> {
    row_to_item_at(r, 0)
}

/// Decode an item whose columns (`COLS` order) start at index `o`.
fn row_to_item_at(r: &Row<'_>, o: usize) -> rusqlite::Result<Item> {
    let kind: String = r.get(o + 1)?;
    let lane: String = r.get(o + 2)?;
    let ptype: String = r.get(o + 3)?;
    let text: Option<String> = r.get(o + 4)?;
    let payload = match ptype.as_str() {
        "file" => Payload::File {
            path: PathBuf::from(r.get::<_, Option<String>>(o + 5)?.unwrap_or_default()),
            name: r.get::<_, Option<String>>(o + 6)?.unwrap_or_default(),
            size: from_db(r.get::<_, Option<i64>>(o + 7)?.unwrap_or(0)),
            mime: r.get::<_, Option<String>>(o + 8)?.unwrap_or_default(),
            sha256: r.get(o + 9)?,
        },
        "text" => Payload::Text(text.unwrap_or_default()),
        "url" => Payload::Url(text.unwrap_or_default()),
        "hex" => Payload::Hex(text.unwrap_or_default()),
        _ => return Err(bad_column(o + 3, "payload type")),
    };
    let origin_device: String = r.get(o + 10)?;
    let app_name: Option<String> = r.get(o + 11)?;
    let link_present: bool = r.get(o + 18)?;
    Ok(Item {
        id: ItemId(r.get(o)?),
        kind: kind_from_str(&kind).ok_or_else(|| bad_column(o + 1, "kind"))?,
        lane: lane_from_str(&lane).ok_or_else(|| bad_column(o + 2, "lane"))?,
        payload,
        origin: Origin {
            device: if origin_device == "localsend" {
                "LAN".into()
            } else {
                origin_device
            },
            app: app_name
                .map(|name| -> rusqlite::Result<SourceApp> {
                    Ok(SourceApp {
                        name,
                        icon_png: r.get(o + 12)?,
                    })
                })
                .transpose()?,
        },
        created_at: from_db(r.get(o + 13)?),
        expires_at: r.get::<_, Option<i64>>(o + 14)?.map(from_db),
        favorite: r.get(o + 15)?,
        category: r.get::<_, Option<String>>(o + 16)?.map(CategoryId),
        thumb: r.get::<_, Option<String>>(o + 17)?.map(PathBuf::from),
        link_meta: if link_present {
            Some(LinkMeta {
                title: r.get(o + 19)?,
                image: r.get::<_, Option<String>>(o + 20)?.map(PathBuf::from),
                fetched_at: from_db(r.get::<_, Option<i64>>(o + 21)?.unwrap_or(0)),
            })
        } else {
            None
        },
    })
}

/// Lowercased searchable text, mirroring `store::search_matches` field by field.
fn search_body(it: &Item) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(4);
    parts.push(match &it.payload {
        Payload::Text(s) | Payload::Url(s) | Payload::Hex(s) => s,
        Payload::File { name, .. } => name,
    });
    if let Some(t) = it.link_meta.as_ref().and_then(|m| m.title.as_deref()) {
        parts.push(t);
    }
    if let Some(a) = &it.origin.app {
        parts.push(&a.name);
    }
    parts.push(&it.origin.device);
    parts.join(&SEARCH_SEP.to_string()).to_lowercase()
}

/// An FTS5 phrase query matching `needle` literally.
fn fts_phrase(needle: &str) -> String {
    format!("\"{}\"", needle.replace('"', "\"\""))
}

/// The SQL values of an item's columns (everything except `seq`, `id`, `dedupe_key`,
/// `external_id`).
struct Cols<'a> {
    ptype: &'static str,
    text: Option<&'a str>,
    file_path: Option<&'a str>,
    file_name: Option<&'a str>,
    file_size: Option<i64>,
    mime: Option<&'a str>,
    sha256: Option<&'a str>,
    thumb: Option<&'a str>,
    link_image: Option<&'a str>,
}

impl<'a> Cols<'a> {
    fn of(it: &'a Item) -> Result<Self> {
        let mut c = Cols {
            ptype: "text",
            text: None,
            file_path: None,
            file_name: None,
            file_size: None,
            mime: None,
            sha256: None,
            thumb: opt_path_str(it.thumb.as_ref())?,
            link_image: opt_path_str(it.link_meta.as_ref().and_then(|m| m.image.as_ref()))?,
        };
        match &it.payload {
            Payload::File {
                path,
                name,
                size,
                mime,
                sha256,
            } => {
                c.ptype = "file";
                c.file_path = Some(path_str(path)?);
                c.file_name = Some(name);
                c.file_size = Some(to_db(*size));
                c.mime = Some(mime);
                c.sha256 = sha256.as_deref();
            }
            Payload::Text(s) => c.text = Some(s),
            Payload::Url(s) => {
                c.ptype = "url";
                c.text = Some(s);
            }
            Payload::Hex(s) => {
                c.ptype = "hex";
                c.text = Some(s);
            }
        }
        Ok(c)
    }
}

impl SqliteStore {
    /// Open (or create) `<state_dir>/shelf.db` with the shelf folder `<state_dir>/shelf/`.
    pub fn open_in_state_dir(state_dir: &Path) -> Result<Self> {
        Self::open(
            &state_dir.join(DB_FILE_NAME),
            &state_dir.join(SHELF_DIR_NAME),
        )
    }

    /// Open (or create) the database at `db_path`; `shelf_dir` is the app-owned file folder
    /// (created if missing, together with its `thumbs/` subfolder). Runs migrations.
    pub fn open(db_path: &Path, shelf_dir: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path).db()?;
        let db_canon = fs::canonicalize(db_path).ok();
        Self::with_connection(conn, shelf_dir, db_canon)
    }

    /// An in-memory database (tests, previews). Files are still owned under `shelf_dir`.
    pub fn open_in_memory(shelf_dir: &Path) -> Result<Self> {
        Self::with_connection(Connection::open_in_memory().db()?, shelf_dir, None)
    }

    fn with_connection(
        mut conn: Connection,
        shelf_dir: &Path,
        db_canon: Option<PathBuf>,
    ) -> Result<Self> {
        fs::create_dir_all(shelf_dir.join(THUMBS_DIR_NAME))?;
        let shelf_dir_canon = fs::canonicalize(shelf_dir)?;
        conn.busy_timeout(std::time::Duration::from_secs(5)).db()?;
        conn.pragma_update(None, "foreign_keys", true).db()?;
        // WAL with synchronous=NORMAL: a commit no longer fsyncs a rollback journal and the database
        // several times (about 4 ms per received file on Windows, docs/LAN_SPEED.md). Still crash-safe;
        // a power cut can lose only the last commits. In-memory databases answer "memory" and stay so.
        if schema::user_version(&conn).db()? == 0 {
            conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")
                .db()?;
        }
        let _ =
            conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0));
        conn.pragma_update(None, "synchronous", "NORMAL").db()?;
        let fts = schema::migrate(&mut conn)?;
        sync::ensure_triggers(&mut conn).db()?;
        let store = Self {
            conn: Mutex::new(conn),
            subscribers: Mutex::new(Vec::new()),
            shelf_dir: shelf_dir.to_path_buf(),
            shelf_dir_canon,
            db_canon,
            fts,
            gc_scan: Mutex::new(None),
        };
        if let Err(err) = store.collect_orphan_blobs(GC_GRACE) {
            eprintln!("warning: shelf blob cleanup deferred: {err}");
        }
        Ok(store)
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Deliver events to every live subscriber. Called while the connection lock is held so
    /// events from concurrent mutations arrive in commit order.
    fn emit(&self, events: impl IntoIterator<Item = ShelfEvent>) {
        let mut subs = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        let mut sent = false;
        for ev in events {
            subs.retain(|(tx, _)| tx.send(ev.clone()));
            sent = true;
        }
        if sent {
            subs.iter()
                .filter_map(|(_, wake)| wake.as_ref())
                .for_each(|wake| wake());
        }
    }

    /// Like [`ItemStore::subscribe`], and `wake` runs after each batch of events is sent, so a
    /// thread that blocks on something other than the channel (a condvar, a message queue) can
    /// sleep until there is work. `wake` runs under the store's locks: keep it short and
    /// non-blocking, and do not call back into the store.
    pub fn subscribe_with_wake(
        &self,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Receiver<ShelfEvent> {
        let (tx, rx) = channel();
        self.subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((EventSender::All(tx), Some(Box::new(wake))));
        rx
    }

    /// A bounded stream for recoverable background work. A full stream sets the overflow flag
    /// so the consumer can reconstruct work from the database.
    pub fn subscribe_bounded_with_wake(
        &self,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> (Receiver<ShelfEvent>, Arc<AtomicBool>) {
        let (tx, rx) = sync_channel(256);
        let overflow = Arc::new(AtomicBool::new(false));
        self.subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((
                EventSender::Bounded(tx, overflow.clone()),
                Some(Box::new(wake)),
            ));
        (rx, overflow)
    }

    /// Page file metadata and return jobs whose cached PNG is absent. The cursor advances
    /// across cached entries as well, so recovery also reaches older missing thumbnails.
    pub fn pending_thumbnail_jobs(
        &self,
        after: i64,
    ) -> Result<(Option<i64>, Vec<ThumbnailJob>)> {
        let limit = 16;
        let page = {
            let conn = self.lock();
            let mut stmt = conn
                .prepare(
                    "SELECT seq, id, file_path, kind, thumb FROM items
                     WHERE seq > ?1 AND file_path IS NOT NULL
                       AND length(CAST(file_path AS BLOB)) <= 131072
                       AND (thumb IS NULL OR length(CAST(thumb AS BLOB)) <= 131072)
                     ORDER BY seq LIMIT ?2",
                )
                .db()?;
            let rows = stmt
                .query_map(params![after, limit], |row| {
                    let kind: String = row.get(3)?;
                    Ok((
                        row.get(0)?,
                        ItemId(row.get(1)?),
                        PathBuf::from(row.get::<_, String>(2)?),
                        kind_from_str(&kind).unwrap_or(Kind::File),
                        row.get::<_, Option<String>>(4)?.map(PathBuf::from),
                    ))
                })
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()?
        };
        let next = page.last().filter(|_| page.len() == limit).map(|row| row.0);
        let jobs = page
            .into_iter()
            .filter(|(_, _, _, _, thumb)| !thumb.as_ref().is_some_and(|path| path.is_file()))
            .map(|(_, id, path, kind, _)| (id, path, kind))
            .collect();
        Ok((next, jobs))
    }

    /// The app-owned shelf folder (as passed to `open`).
    pub fn shelf_dir(&self) -> &Path {
        &self.shelf_dir
    }

    /// Where thumbnails are cached (`<shelf>/thumbs/`).
    pub fn thumbs_dir(&self) -> PathBuf {
        self.shelf_dir.join(THUMBS_DIR_NAME)
    }

    /// Whether `Query::Search` uses the FTS5 index (otherwise the `instr()` fallback).
    pub fn fts_enabled(&self) -> bool {
        self.fts
    }

    /// Number of stored items.
    pub fn len(&self) -> usize {
        self.lock()
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get::<_, i64>(0))
            .map(|n| n as usize)
            .unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Publish a file under an exclusive, unique directory, preserving its basename.
    pub fn write_owned_file(&self, file_name: &str, data: &[u8], thumb: bool) -> Result<PathBuf> {
        let dir = if thumb {
            self.thumbs_dir()
        } else {
            self.shelf_dir.clone()
        };
        self.publish_blob(&dir, file_name, |file| {
            file.write_all(data)?;
            Ok(())
        })
        .map(|(path, ())| path)
    }

    fn publish_blob<T>(
        &self,
        root: &Path,
        file_name: &str,
        write: impl FnOnce(&mut fs::File) -> Result<T>,
    ) -> Result<(PathBuf, T)> {
        let dir = tempfile::Builder::new()
            .prefix(BLOB_PREFIX)
            .tempdir_in(root)?;
        let mut staging = tempfile::Builder::new()
            .suffix(PART_SUFFIX)
            .tempfile_in(dir.path())?;
        let value = write(staging.as_file_mut())?;
        staging.as_file().sync_all()?;
        let path = dir.path().join(clean_file_name(file_name));
        staging.persist_noclobber(&path).map_err(|err| err.error)?;
        let _ = dir.keep();
        Ok((path, value))
    }

    /// Discard a candidate from a failed or deduplicated publication.
    pub fn discard_blob(&self, path: &Path) {
        remove_blob(path);
    }

    /// Scan a bounded number of entries per call. Retain the cursor so large stores
    /// progress across idle ticks without collecting a directory listing in memory.
    fn collect_orphan_blobs(&self, grace: std::time::Duration) -> Result<()> {
        let mut scan = self.gc_scan.lock().unwrap_or_else(|err| err.into_inner());
        if scan.is_none() {
            *scan = Some((
                fs::read_dir(&self.shelf_dir)?,
                fs::read_dir(self.thumbs_dir())?,
            ));
        }
        let (payloads, previews) = scan.as_mut().expect("scan initialized");
        let conn = self.lock();
        // Resolve references before touching disk. The unique directory identity remains
        // the same when a row uses a relative path.
        let mut candidates = std::collections::HashMap::new();
        for _ in 0..GC_BATCH {
            let Some(entry) = payloads.next().or_else(|| previews.next()) else {
                *scan = None;
                break;
            };
            let entry = entry?;
            if !entry.file_name().to_string_lossy().starts_with(BLOB_PREFIX)
                || !entry.file_type()?.is_dir()
                || !entry
                    .metadata()?
                    .modified()?
                    .elapsed()
                    .is_ok_and(|age| age >= grace)
            {
                continue;
            }
            candidates.insert(
                entry.file_name().to_string_lossy().to_ascii_lowercase(),
                entry.path(),
            );
        }
        if candidates.is_empty() {
            return Ok(());
        }
        // One query for the entire candidate batch, and no deletion after a failed read.
        let mut stmt = conn.prepare("SELECT file_path, thumb, link_image FROM items
                                      WHERE file_path IS NOT NULL OR thumb IS NOT NULL OR link_image IS NOT NULL").db()?;
        let mut rows = stmt.query([]).db()?;
        while let Some(row) = rows.next().db()? {
            if candidates.is_empty() {
                return Ok(());
            }
            for idx in 0..3 {
                if let Some(path) = row.get::<_, Option<String>>(idx).db()? {
                    let path = Path::new(&path);
                    let protected = path.ancestors().skip(1).filter_map(Path::file_name).any(|name| {
                        candidates.remove(&name.to_string_lossy().to_ascii_lowercase()).is_some()
                    });
                    if !protected {
                        if let Ok(resolved) = fs::canonicalize(path) {
                            for name in resolved.ancestors().skip(1).filter_map(Path::file_name) {
                                candidates.remove(&name.to_string_lossy().to_ascii_lowercase());
                            }
                        }
                    }
                }
            }
        }
        for path in candidates.into_values() {
            let _ = fs::remove_dir_all(path);
        }
        Ok(())
    }

    /// Read a `meta` value (integrators may keep small markers here, e.g. one-time imports).
    pub fn meta(&self, key: &str) -> Option<String> {
        schema::get_meta(&self.lock(), key).ok().flatten()
    }

    /// Write a `meta` value. Keys starting with `"shelf."` are reserved for the store itself.
    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        schema::set_meta(&self.lock(), key, value).db()
    }

    /// Insert an item linked to an outside record (`external_id`, unique). Idempotent: if the
    /// external id is already linked, returns the existing item and `false` without emitting.
    /// Unlike [`ItemStore::insert`] this does **not** de-duplicate by content (the outside record
    /// is the identity, e.g. one `DropStore` file = one item).
    pub fn insert_external(&self, external_id: &str, item: NewItem) -> Result<(Item, bool)> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        if let Some(existing) = query_one(&tx, "WHERE external_id = ?1", &[&external_id])? {
            return Ok((existing, false));
        }
        check_category(&tx, &item.category)?;
        let stored = insert_row(&tx, item, Some(external_id))?;
        tx.commit().db()?;
        self.emit([
            ShelfEvent::Added(stored.id.clone()),
            ShelfEvent::CountsChanged,
        ]);
        Ok((stored, true))
    }

    /// The item linked to `external_id`, if any.
    pub fn find_external(&self, external_id: &str) -> Option<Item> {
        self.try_find_external(external_id).ok().flatten()
    }

    pub fn try_find_external(&self, external_id: &str) -> Result<Option<Item>> {
        query_one(&self.lock(), "WHERE external_id = ?1", &[&external_id])
    }

    /// External identities only, with read errors surfaced to reconcilers.
    pub fn external_ids(&self, prefix: &str) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT external_id FROM items WHERE external_id IS NOT NULL
             AND substr(external_id, 1, ?1) = ?2",
            )
            .db()?;
        let rows = stmt
            .query_map(params![prefix.chars().count(), prefix], |row| row.get(0))
            .db()?;
        rows.collect::<rusqlite::Result<Vec<_>>>().db()
    }

    /// The external id linked to an item, if any.
    pub fn external_id_of(&self, id: &ItemId) -> Option<String> {
        self.lock()
            .query_row(
                "SELECT external_id FROM items WHERE id = ?1",
                [&id.0],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
            .flatten()
    }

    /// All items whose external id starts with `prefix`, with their external ids.
    pub fn external_items(&self, prefix: &str) -> Vec<(String, Item)> {
        let conn = self.lock();
        let sql = format!(
            "SELECT external_id, {COLS} FROM items WHERE substr(external_id, 1, ?1) = ?2 ORDER BY seq"
        );
        let run = || -> rusqlite::Result<Vec<(String, Item)>> {
            let mut st = conn.prepare(&sql)?;
            let rows = st.query_map(params![prefix.chars().count() as i64, prefix], |r| {
                let ext: String = r.get(0)?;
                Ok((ext, row_to_item_at(r, 1)?))
            })?;
            Ok(rows.filter_map(|r| r.ok()).collect())
        };
        run().unwrap_or_default()
    }

    /// Delete the item linked to `external_id` (same file rules as `delete`). Returns whether an
    /// item was removed.
    pub fn delete_external(&self, external_id: &str) -> Result<bool> {
        let Some(item) = self.try_find_external(external_id)? else {
            return Ok(false);
        };
        match self.delete(&item.id) {
            Ok(()) => Ok(true),
            Err(ShelfError::ItemNotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Replace every stored field of an existing item (kind, lane, payload, origin, times,
    /// favorite, category, thumbnail, link preview) except its id. Emits `Changed` and
    /// `CountsChanged`. Used by the DropStore bridge (promote) and for link previews (WP-J).
    pub fn update_item(&self, item: &Item) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        check_category(&tx, &item.category)?;
        let c = Cols::of(item)?;
        let link = item.link_meta.as_ref();
        let n = tx
            .execute(
                "UPDATE items SET kind=?2, lane=?3, ptype=?4, text=?5, file_path=?6, file_name=?7,
                    file_size=?8, mime=?9, sha256=?10, origin_device=?11, app_name=?12, app_icon=?13,
                    created_at=?14, expires_at=?15, favorite=?16, category=?17, thumb=?18,
                    link_present=?19, link_title=?20, link_image=?21, link_fetched_at=?22,
                    dedupe_key=?23, search_body=?24, is_code=?25,
                    thumb_bytes=?26, link_image_bytes=?27
                 WHERE id=?1",
                params![
                    item.id.0,
                    item.kind.as_str(),
                    item.lane.as_str(),
                    c.ptype,
                    c.text,
                    c.file_path,
                    c.file_name,
                    c.file_size,
                    c.mime,
                    c.sha256,
                    item.origin.device,
                    item.origin.app.as_ref().map(|a| &a.name),
                    item.origin.app.as_ref().and_then(|a| a.icon_png.as_ref()),
                    to_db(item.created_at),
                    item.expires_at.map(to_db),
                    item.favorite,
                    item.category.as_ref().map(|c| &c.0),
                    c.thumb,
                    link.is_some(),
                    link.and_then(|m| m.title.as_ref()),
                    c.link_image,
                    link.map(|m| to_db(m.fetched_at)),
                    dedupe_key(&item.payload),
                    search_body(item),
                    library::payload_is_code(&item.payload),
                    self.preview_size(item.thumb.as_deref()),
                    self.preview_size(link.and_then(|m| m.image.as_deref())),
                ],
            )
            .db()?;
        if n == 0 {
            return Err(ShelfError::ItemNotFound(item.id.0.clone()));
        }
        tx.commit().db()?;
        self.emit([
            ShelfEvent::Changed(item.id.clone()),
            ShelfEvent::CountsChanged,
        ]);
        Ok(())
    }

    /// Insert or update an item linked to `external_id` atomically under one lock. On update,
    /// replaces only the externally-owned fields (`kind`, `lane`, `payload`, `origin`,
    /// `created_at`, `expires_at`) and preserves user/background fields (`favorite`, `category`,
    /// `thumb`, `link_meta`). Emits nothing if nothing changed.
    pub fn upsert_external(&self, external_id: &str, item: NewItem) -> Result<Item> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let Some(existing) = query_one(&tx, "WHERE external_id = ?1", &[&external_id])? else {
            check_category(&tx, &item.category)?;
            let stored = insert_row(&tx, item, Some(external_id))?;
            tx.commit().db()?;
            self.emit([
                ShelfEvent::Added(stored.id.clone()),
                ShelfEvent::CountsChanged,
            ]);
            return Ok(stored);
        };
        let updated = Item {
            kind: item.kind,
            lane: item.lane,
            payload: item.payload,
            origin: item.origin,
            created_at: item.created_at,
            expires_at: item.expires_at,
            ..existing.clone()
        };
        if updated == existing {
            return Ok(existing);
        }
        let c = Cols::of(&updated)?;
        tx.execute(
            "UPDATE items SET kind=?2, lane=?3, ptype=?4, text=?5, file_path=?6, file_name=?7,
                file_size=?8, mime=?9, sha256=?10, origin_device=?11, app_name=?12, app_icon=?13,
                created_at=?14, expires_at=?15, dedupe_key=?16, search_body=?17, is_code=?18
             WHERE id=?1",
            params![
                updated.id.0,
                updated.kind.as_str(),
                updated.lane.as_str(),
                c.ptype,
                c.text,
                c.file_path,
                c.file_name,
                c.file_size,
                c.mime,
                c.sha256,
                updated.origin.device,
                updated.origin.app.as_ref().map(|a| &a.name),
                updated.origin.app.as_ref().and_then(|a| a.icon_png.as_ref()),
                to_db(updated.created_at),
                updated.expires_at.map(to_db),
                dedupe_key(&updated.payload),
                search_body(&updated),
                library::payload_is_code(&updated.payload),
            ],
        )
        .db()?;
        tx.commit().db()?;
        if updated.lane != existing.lane {
            self.emit([
                ShelfEvent::Changed(updated.id.clone()),
                ShelfEvent::CountsChanged,
            ]);
        } else {
            self.emit([ShelfEvent::Changed(updated.id.clone())]);
        }
        Ok(updated)
    }

    /// Replace an item's link preview (WP-J). Updates only the link preview and search columns
    /// atomically under the store lock so concurrent changes to other fields are preserved.
    /// Emits `Changed`.
    pub fn set_link_meta(&self, id: &ItemId, meta: Option<LinkMeta>) -> Result<()> {
        let _ = opt_path_str(meta.as_ref().and_then(|m| m.image.as_ref()))?;
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let mut item = query_one(&tx, "WHERE id = ?1", &[&id.0])?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        item.link_meta = meta;
        let link = item.link_meta.as_ref();
        let link_image = opt_path_str(link.and_then(|m| m.image.as_ref()))?;
        let body = search_body(&item);
        tx.execute(
            "UPDATE items SET link_present=?2, link_title=?3, link_image=?4,
                link_fetched_at=?5, search_body=?6, link_image_bytes=?7
             WHERE id=?1",
            params![
                id.0,
                link.is_some(),
                link.and_then(|m| m.title.as_ref()),
                link_image,
                link.map(|m| to_db(m.fetched_at)),
                body,
                self.preview_size(link.and_then(|m| m.image.as_deref())),
            ],
        )
        .db()?;
        tx.commit().db()?;
        self.emit([ShelfEvent::Changed(id.clone())]);
        Ok(())
    }

    /// Update only an item's `expires_at` timestamp (for promoting Quick Send items without
    /// clobbering concurrent changes to other columns). Emits `Changed`.
    pub fn set_expires_at(&self, id: &ItemId, expires_at: Option<u64>) -> Result<()> {
        let conn = self.lock();
        let n = conn
            .execute(
                "UPDATE items SET expires_at = ?1 WHERE id = ?2",
                params![expires_at.map(to_db), id.0],
            )
            .db()?;
        if n == 0 {
            return Err(ShelfError::ItemNotFound(id.0.clone()));
        }
        self.emit([ShelfEvent::Changed(id.clone())]);
        Ok(())
    }

    /// Recompute `expires_at` for every unsaved (`expires_at IS NOT NULL`) Quick Send item
    /// atomically in one transaction, touching only the `expires_at` column. Returns how many
    /// items changed and emits `Changed` for each.
    pub fn update_quick_send_expiry(&self, compute: impl Fn(u64) -> u64) -> Result<usize> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let rows: Vec<(String, i64, i64)> = {
            let mut st = tx
                .prepare(
                    "SELECT id, created_at, expires_at FROM items
                     WHERE lane = ?1 AND expires_at IS NOT NULL",
                )
                .db()?;
            let mapped = st
                .query_map([Lane::QuickSend.as_str()], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .db()?;
            mapped.collect::<rusqlite::Result<Vec<_>>>().db()?
        };
        let mut changed = Vec::new();
        {
            let mut st = tx
                .prepare("UPDATE items SET expires_at = ?1 WHERE id = ?2")
                .db()?;
            for (id, created_at, old_expires_at) in rows {
                let new_expires_at = compute(from_db(created_at));
                if from_db(old_expires_at) != new_expires_at {
                    st.execute(params![to_db(new_expires_at), &id]).db()?;
                    changed.push(ItemId(id));
                }
            }
        }
        tx.commit().db()?;
        let count = changed.len();
        if count > 0 {
            self.emit(changed.into_iter().map(ShelfEvent::Changed));
        }
        Ok(count)
    }

    /// Whether `path` resolves to a regular file strictly inside the shelf folder; returns the
    /// resolved path to delete.
    fn owned_file(&self, path: &Path) -> Option<PathBuf> {
        let canon = fs::canonicalize(path).ok()?;
        if canon == self.shelf_dir_canon || !canon.starts_with(&self.shelf_dir_canon) {
            return None;
        }
        if self.db_canon.as_ref() == Some(&canon) {
            return None;
        }
        fs::metadata(&canon).ok().filter(|m| m.is_file())?;
        Some(canon)
    }

    /// Classify shelf-local stored paths and in-place references, including missing files.
    pub fn file_provenance(&self, path: &Path) -> crate::model::FileProvenance {
        use crate::model::FileProvenance;
        if self.owned_file(path).is_some() || (!path.exists() && path.starts_with(&self.shelf_dir))
        {
            FileProvenance::Owned
        } else {
            FileProvenance::Referenced
        }
    }

    /// Remove the owned files of items that were just deleted (rows already gone), unless a
    /// remaining item still references the same path. Errors are ignored (best effort; a file
    /// open in a viewer on Windows stays behind).
    fn remove_owned_files(&self, conn: &Connection, removed: &[Item]) {
        for it in removed {
            let mut paths: Vec<&Path> = Vec::with_capacity(3);
            if let Payload::File { path, .. } = &it.payload {
                paths.push(path);
            }
            if let Some(t) = &it.thumb {
                paths.push(t);
            }
            if let Some(img) = it.link_meta.as_ref().and_then(|m| m.image.as_ref()) {
                paths.push(img);
            }
            self.remove_owned_paths(conn, paths);
        }
    }

    fn remove_owned_paths<'a>(&self, conn: &Connection, paths: impl IntoIterator<Item = &'a Path>) {
        for p in paths {
            let Some(s) = p.to_str() else { continue };
            let still_used = conn
                .query_row(
                    "SELECT 1 FROM items WHERE file_path = ?1 OR thumb = ?1 OR link_image = ?1 LIMIT 1",
                    [s],
                    |_| Ok(()),
                )
                .optional()
                .map(|o| o.is_some())
                .unwrap_or(true);
            if !still_used {
                if let Some(canon) = self.owned_file(p) {
                    remove_blob(&canon);
                }
            }
        }
    }

    fn try_list(&self, q: &Query, limit: usize, offset: usize) -> rusqlite::Result<Vec<Item>> {
        let conn = self.lock();
        let (filter, arg): (&str, Option<Box<dyn ToSql>>) = match q {
            Query::All => ("", None),
            Query::Lane(l) => ("WHERE lane = ?3", Some(Box::new(l.as_str()))),
            Query::Category(c) => ("WHERE category = ?3", Some(Box::new(c.0.clone()))),
            Query::Favorites => ("WHERE favorite = 1", None),
            Query::Search(needle) => {
                let n = needle.trim().to_lowercase();
                if n.is_empty() {
                    ("", None)
                } else if self.fts && n.chars().count() >= FTS_MIN_CHARS {
                    (
                        "WHERE seq IN (SELECT rowid FROM items_fts WHERE items_fts MATCH ?3)",
                        Some(Box::new(fts_phrase(&n))),
                    )
                } else {
                    ("WHERE instr(search_body, ?3) > 0", Some(Box::new(n)))
                }
            }
        };
        let sql = format!("SELECT {COLS} FROM items {filter} {ORDER_NEWEST} LIMIT ?1 OFFSET ?2");
        let mut st = conn.prepare(&sql)?;
        let limit = to_db_limit(limit);
        let offset = to_db_limit(offset);
        let rows = match &arg {
            Some(a) => st
                .query_map(params![limit, offset, a], row_to_item)?
                .collect::<Vec<_>>(),
            None => st
                .query_map(params![limit, offset], row_to_item)?
                .collect::<Vec<_>>(),
        };
        // Skip rows that fail to decode (e.g. written by a newer build) instead of failing all.
        Ok(rows.into_iter().filter_map(|r| r.ok()).collect())
    }

    fn try_counts(&self) -> rusqlite::Result<Counts> {
        let conn = self.lock();
        let mut c = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(lane = 'quick_send'), 0),
                    COALESCE(SUM(lane = 'clipboard'), 0), COALESCE(SUM(favorite), 0)
             FROM items",
            [],
            |r| {
                Ok(Counts {
                    all: r.get::<_, i64>(0)? as u32,
                    quick_send: r.get::<_, i64>(1)? as u32,
                    clipboard: r.get::<_, i64>(2)? as u32,
                    favorites: r.get::<_, i64>(3)? as u32,
                    ..Default::default()
                })
            },
        )?;
        let mut st = conn.prepare(
            "SELECT c.id, COUNT(i.seq) FROM categories c
             LEFT JOIN items i ON i.category = c.id GROUP BY c.id",
        )?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (id, n) = row?;
            c.by_category.insert(CategoryId(id), n as u32);
        }
        Ok(c)
    }

    fn try_sweep(&self, now: u64, policy: &RetentionPolicy) -> Result<usize> {
        let policy = &policy.normalized();
        let mut total = 0;
        loop {
            let n = self.sweep_batch(now, policy)?;
            total += n;
            if n < RETENTION_BATCH {
                break;
            }
        }
        loop {
            let n = self.sweep_payload_budget(policy.clipboard_max_bytes)?;
            total += n;
            if n < RETENTION_BATCH {
                return Ok(total);
            }
        }
    }

    fn sweep_batch(&self, now: u64, policy: &RetentionPolicy) -> Result<usize> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let age_cutoff = if policy.clipboard_max_age_secs == 0 {
            Some(i64::MAX)
        } else {
            now.checked_sub(policy.clipboard_max_age_secs)
                .map(|t| t.min(i64::MAX as u64) as i64)
        };
        let now = to_db(now);
        let gone = {
            let mut stmt = tx.prepare(
                "WITH cutoff AS (
                    SELECT created_at, id FROM items
                    WHERE lane = 'clipboard' AND favorite = 0 AND category IS NULL
                        AND (expires_at IS NULL OR NOT ((expires_at BETWEEN 0 AND ?5)
                            OR (?1 < 0 AND expires_at BETWEEN ?6 AND ?1)))
                    ORDER BY created_at DESC, id DESC LIMIT 1 OFFSET ?2
                 ), evictions AS (
                    SELECT seq FROM items
                    WHERE favorite = 0 AND category IS NULL AND expires_at IS NOT NULL
                        AND ((expires_at BETWEEN 0 AND ?5) OR (?1 < 0 AND expires_at BETWEEN ?6 AND ?1))
                        AND (external_id IS NULL OR external_id NOT LIKE 'drop:%')
                    ORDER BY seq LIMIT ?4
                 ), history AS (
                    SELECT seq FROM items
                    WHERE lane = 'clipboard' AND favorite = 0 AND category IS NULL
                        AND (created_at <= ?3 OR (created_at, id) <= (SELECT created_at, id FROM cutoff))
                    ORDER BY created_at, id LIMIT ?4
                 )
                 SELECT id, file_path, thumb, link_image FROM (
                    SELECT id, file_path, thumb, link_image, seq AS sort_time, 0 AS phase
                    FROM items WHERE seq IN (SELECT seq FROM evictions)
                    UNION ALL
                    SELECT id, file_path, thumb, link_image, created_at, 1
                    FROM items WHERE seq IN (SELECT seq FROM history)
                        AND seq NOT IN (SELECT seq FROM evictions)
                 ) ORDER BY phase, sort_time, id LIMIT ?4"
            ).db()?;
            let rows = stmt
                .query_map(
                    params![
                        now,
                        to_db_limit(policy.clipboard_max_items),
                        age_cutoff,
                        RETENTION_BATCH,
                        if now < 0 { i64::MAX } else { now },
                        i64::MIN
                    ],
                    read_eviction,
                )
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()?
        };
        let count = Self::delete_evictions(tx, &gone)?;
        self.finish_evictions(&conn, gone);
        Ok(count)
    }

    fn delete_evictions(tx: rusqlite::Transaction<'_>, gone: &[Eviction]) -> Result<usize> {
        if gone.is_empty() {
            return Ok(0);
        }
        {
            let mut stmt = tx.prepare("DELETE FROM items WHERE id = ?1").db()?;
            for (id, _) in gone {
                stmt.execute([&id.0]).db()?;
            }
        }
        tx.commit().db()?;
        Ok(gone.len())
    }

    fn finish_evictions(&self, conn: &Connection, gone: Vec<Eviction>) {
        if gone.is_empty() {
            return;
        }
        for (_, paths) in &gone {
            self.remove_owned_paths(conn, paths.iter().flatten().map(PathBuf::as_path));
        }
        self.emit(
            gone.into_iter()
                .map(|(id, _)| ShelfEvent::Removed(id))
                .chain([ShelfEvent::CountsChanged]),
        );
    }
}

type Eviction = (ItemId, [Option<PathBuf>; 3]);

fn read_eviction(row: &Row<'_>) -> rusqlite::Result<Eviction> {
    Ok((
        ItemId(row.get(0)?),
        [
            row.get::<_, Option<String>>(1)?.map(PathBuf::from),
            row.get::<_, Option<String>>(2)?.map(PathBuf::from),
            row.get::<_, Option<String>>(3)?.map(PathBuf::from),
        ],
    ))
}

fn check_category(conn: &Connection, c: &Option<CategoryId>) -> Result<()> {
    if let Some(c) = c {
        let known = conn
            .query_row("SELECT 1 FROM categories WHERE id = ?1", [&c.0], |_| Ok(()))
            .optional()
            .db()?
            .is_some();
        if !known {
            return Err(ShelfError::CategoryNotFound(c.0.clone()));
        }
    }
    Ok(())
}

fn query_many(conn: &Connection, filter_and_order: &str, args: &[&dyn ToSql]) -> Result<Vec<Item>> {
    let sql = format!("SELECT {COLS} FROM items {filter_and_order}");
    let mut st = conn.prepare(&sql).db()?;
    let rows = st.query_map(args, row_to_item).db()?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

fn query_one(conn: &Connection, filter: &str, args: &[&dyn ToSql]) -> Result<Option<Item>> {
    Ok(query_many(conn, &format!("{filter} LIMIT 1"), args)?
        .into_iter()
        .next())
}

/// Allocate a monotonic order for insertions and History refreshes.
fn next_order(conn: &Connection) -> Result<i64> {
    let next: i64 = schema::get_meta(conn, schema::META_NEXT_SEQ)
        .db()?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
        .max(
            conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM items", [], |r| {
                r.get::<_, i64>(0)
            })
            .db()?,
        )
        + 1;
    schema::set_meta(conn, schema::META_NEXT_SEQ, &next.to_string()).db()?;
    Ok(next)
}

/// Allocate a globally unique item id, with the insertion order as its prefix.
fn next_id(conn: &Connection) -> Result<(i64, ItemId)> {
    let next = next_order(conn)?;
    let suffix = sync::id_suffix(conn).db()?;
    Ok((next, ItemId(format!("it-{next:012}-{suffix}"))))
}

fn insert_row(conn: &Connection, n: NewItem, external_id: Option<&str>) -> Result<Item> {
    let (seq, id) = next_id(conn)?;
    let item = Item::from_new(id, n);
    let c = Cols::of(&item)?;
    conn.execute(
        "INSERT INTO items (seq, id, kind, lane, ptype, text, file_path, file_name, file_size, mime,
            sha256, origin_device, app_name, app_icon, created_at, expires_at, favorite, category,
            thumb, link_present, link_title, link_image, link_fetched_at, dedupe_key, search_body,
            external_id, is_code)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
            ?19, 0, NULL, NULL, NULL, ?20, ?21, ?22, ?23)",
        params![
            seq,
            item.id.0,
            item.kind.as_str(),
            item.lane.as_str(),
            c.ptype,
            c.text,
            c.file_path,
            c.file_name,
            c.file_size,
            c.mime,
            c.sha256,
            item.origin.device,
            item.origin.app.as_ref().map(|a| &a.name),
            item.origin.app.as_ref().and_then(|a| a.icon_png.as_ref()),
            to_db(item.created_at),
            item.expires_at.map(to_db),
            item.favorite,
            item.category.as_ref().map(|c| &c.0),
            c.thumb,
            dedupe_key(&item.payload),
            search_body(&item),
            external_id,
            library::payload_is_code(&item.payload),
        ],
    )
    .db()?;
    Ok(item)
}

/// Keep only the final path component and drop characters Windows rejects.
fn clean_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    // Windows strips trailing dots and spaces.
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']).trim();
    if trimmed.is_empty() {
        return "item".to_owned();
    }
    // Windows device names (`CON.png` would open the console device, not a file).
    let stem = trimmed.split('.').next().unwrap_or("").to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        format!("_{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

fn remove_blob(path: &Path) {
    let _ = fs::remove_file(path);
    if let Some(dir) = path.parent().filter(|dir| {
        dir.file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(BLOB_PREFIX))
    }) {
        let _ = fs::remove_dir(dir);
    }
}

impl ItemStore for SqliteStore {
    fn list(&self, q: &Query, limit: usize, offset: usize) -> Vec<Item> {
        self.try_list(q, limit, offset).unwrap_or_default()
    }

    fn counts(&self) -> Counts {
        self.try_counts().unwrap_or_default()
    }

    fn get(&self, id: &ItemId) -> Option<Item> {
        query_one(&self.lock(), "WHERE id = ?1", &[&id.0])
            .ok()
            .flatten()
    }

    fn insert_with_status(&self, item: NewItem, refresh_history: bool) -> Result<(Item, bool)> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        check_category(&tx, &item.category)?;
        if let Some(key) = dedupe_key(&item.payload) {
            let name = match &item.payload {
                Payload::File { name, .. } => Some(name.as_str()),
                _ => None,
            };
            let lo = to_db(item.created_at.saturating_sub(DEDUPE_WINDOW_SECS));
            let hi = to_db(item.created_at.saturating_add(DEDUPE_WINDOW_SECS));
            // Re-copying something already in uncategorized History moves it to the top at any
            // age (Ditto/CopyQ/Maccy behaviour); everything else only dedupes within the window.
            let history =
                refresh_history && item.lane == Lane::Clipboard && item.category.is_none();
            // Signed storage wraps once within the u64 time domain.
            let time = if history {
                "?6 = ?6 AND ?7 = ?7 ORDER BY created_at DESC, seq DESC"
            } else if lo <= hi {
                "created_at BETWEEN ?6 AND ?7 ORDER BY seq"
            } else {
                "(created_at >= ?6 OR created_at <= ?7) ORDER BY seq"
            };
            if let Some(mut dup) = query_one(
                &tx,
                &format!(
                    "WHERE dedupe_key = ?1 AND lane = ?2 AND category IS ?3
                          AND origin_device = ?4 AND file_name IS ?5 AND {time}"
                ),
                &[
                    &key,
                    &item.lane.as_str(),
                    &item.category.as_ref().map(|c| &c.0),
                    &item.origin.device,
                    &name,
                    &lo,
                    &hi,
                ],
            )? {
                if refresh_history
                    && item.lane == Lane::Clipboard
                    && item.category.is_none()
                    && item.created_at >= dup.created_at
                {
                    dup.created_at = item.created_at;
                    let order = next_order(&tx)?;
                    tx.execute(
                        "UPDATE items SET created_at = ?1, refreshed_order = ?2 WHERE id = ?3",
                        params![to_db(dup.created_at), order, dup.id.0],
                    )
                    .db()?;
                    tx.commit().db()?;
                    self.emit([ShelfEvent::Changed(dup.id.clone())]);
                }
                return Ok((dup, false));
            }
        }
        let stored = insert_row(&tx, item, None)?;
        tx.commit().db()?;
        self.emit([
            ShelfEvent::Added(stored.id.clone()),
            ShelfEvent::CountsChanged,
        ]);
        Ok((stored, true))
    }

    fn set_category(&self, id: &ItemId, c: Option<CategoryId>) -> Result<()> {
        let conn = self.lock();
        check_category(&conn, &c)?;
        let n = conn
            .execute(
                "UPDATE items SET category = ?1 WHERE id = ?2",
                params![c.as_ref().map(|c| &c.0), id.0],
            )
            .db()?;
        if n == 0 {
            return Err(ShelfError::ItemNotFound(id.0.clone()));
        }
        self.emit([ShelfEvent::Changed(id.clone()), ShelfEvent::CountsChanged]);
        Ok(())
    }

    fn set_favorite(&self, id: &ItemId, fav: bool) -> Result<()> {
        let conn = self.lock();
        let n = conn
            .execute(
                "UPDATE items SET favorite = ?1 WHERE id = ?2",
                params![fav, id.0],
            )
            .db()?;
        if n == 0 {
            return Err(ShelfError::ItemNotFound(id.0.clone()));
        }
        self.emit([ShelfEvent::Changed(id.clone()), ShelfEvent::CountsChanged]);
        Ok(())
    }

    fn set_thumb(&self, id: &ItemId, thumb: Option<&Path>) -> Result<()> {
        let bytes = self.preview_size(thumb);
        let thumb = thumb.map(path_str).transpose()?;
        let conn = self.lock();
        let n = conn
            .execute(
                "UPDATE items SET thumb = ?1, thumb_bytes = ?3 WHERE id = ?2",
                params![thumb, id.0, bytes],
            )
            .db()?;
        if n == 0 {
            return Err(ShelfError::ItemNotFound(id.0.clone()));
        }
        self.emit([ShelfEvent::Changed(id.clone())]);
        Ok(())
    }

    fn delete(&self, id: &ItemId) -> Result<()> {
        let conn = self.lock();
        let item = query_one(&conn, "WHERE id = ?1", &[&id.0])?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        conn.execute("DELETE FROM items WHERE id = ?1", [&id.0])
            .db()?;
        self.remove_owned_files(&conn, std::slice::from_ref(&item));
        self.emit([ShelfEvent::Removed(id.clone()), ShelfEvent::CountsChanged]);
        Ok(())
    }

    fn categories(&self) -> Vec<Category> {
        let conn = self.lock();
        let run = || -> rusqlite::Result<Vec<Category>> {
            let mut st =
                conn.prepare("SELECT id, name, position FROM categories ORDER BY position, name")?;
            let rows = st.query_map([], |r| {
                Ok(Category {
                    id: CategoryId(r.get(0)?),
                    name: r.get(1)?,
                    position: r.get::<_, i64>(2)? as u32,
                })
            })?;
            rows.collect()
        };
        run().unwrap_or_default()
    }

    fn upsert_category(&self, c: Category) -> Result<()> {
        if c.name.trim().is_empty() {
            return Err(ShelfError::InvalidInput("category name is empty".into()));
        }
        let conn = self.lock();
        conn.execute(
            "INSERT INTO categories (id, name, position) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, position = excluded.position",
            params![c.id.0, c.name, i64::from(c.position)],
        )
        .db()?;
        self.emit([ShelfEvent::CountsChanged]);
        Ok(())
    }

    fn sweep(&self, now: u64, policy: &RetentionPolicy) -> usize {
        match self.try_sweep(now, policy) {
            Ok(removed) => removed,
            Err(err) => {
                eprintln!("warning: shelf retention deferred: {err}");
                0
            }
        }
    }

    fn subscribe(&self) -> Receiver<ShelfEvent> {
        let (tx, rx) = channel();
        self.subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((EventSender::All(tx), None));
        rx
    }
}
