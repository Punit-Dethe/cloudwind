use std::{
    fs::{self, File},
    io::BufWriter,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use cloudwind_core::{decrypt, LibraryKey, DELIVERY_FILES};

use crate::{
    drops::{DropItem, DropMode, DropStore},
    inbox::{Inbox, Receipt},
    state::State,
};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub synced: Vec<PathBuf>,
    /// Non-media files backed up into `files_dir` pulled from the cloud inbox.
    pub synced_files: Vec<PathBuf>,
    /// Files delivered via Send to PC ("Save to PC" or "Quick Send") pulled from the cloud inbox.
    pub drops: Vec<DropItem>,
    /// Already had these bytes (same SHA-256): acknowledged without storing a second copy.
    pub duplicates: usize,
    /// Skipped this run because an earlier attempt failed and its backoff hasn't elapsed.
    pub backed_off: usize,
    pub failed: Vec<(String, String)>,
}

/// Default folder for non-media Files Backup: `<Documents>/Cloudwind`.
pub fn default_files_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        return PathBuf::from(home).join("Documents").join("Cloudwind");
    }
    PathBuf::from("Cloudwind-Files")
}

const MAX_NAME_BYTES: usize = 200;
const MAX_FOLDER_BYTES: usize = 100;
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1",
    "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// A single-level subfolder name safe on Windows/macOS/Linux (cannot traverse or create hidden dot-dirs
/// that LibrePhotos/Immich skip). Returns `None` when blank or invalid (places in library root).
pub fn safe_folder(folder: &str) -> Option<String> {
    // Reject traversal attempts by taking only the final non-empty segment after splitting on `/` or `\`.
    let seg = folder
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .next_back()?;
    let cleaned: String = seg
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    // Strip leading dots (avoids hidden `.folder` skipped by LibrePhotos/Immich) and Windows trailing dots/spaces.
    let mut s = cleaned.trim().trim_start_matches('.').trim_end_matches(['.', ' ']).trim().to_string();
    if s.is_empty() {
        return None;
    }
    let upper = s.to_ascii_uppercase();
    if RESERVED.contains(&upper.as_str()) {
        s = format!("_{s}");
    }
    if s.len() > MAX_FOLDER_BYTES {
        let mut cut = MAX_FOLDER_BYTES;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s = s.trim_end_matches(['.', ' ']).to_string();
    }
    if s.is_empty() { None } else { Some(s) }
}

/// A multi-level relative folder path safe on Windows/macOS/Linux (cannot traverse with `..`,
/// cannot use drive prefixes or hidden dot-dirs, caps depth at 12 segments and total relative
/// path length at 140 bytes so Windows `MAX_PATH` is never exceeded). Used for Files Backup
/// so nested document/project hierarchies are preserved on the PC.
pub fn safe_nested_folder(folder: &str) -> Option<PathBuf> {
    const MAX_DEPTH: usize = 12;
    const MAX_TOTAL_BYTES: usize = 140;
    const MAX_SEG_BYTES: usize = 48;
    let mut rel = PathBuf::new();
    let mut depth = 0usize;
    let mut total_bytes = 0usize;
    for raw in folder.split(['/', '\\']) {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
            continue;
        }
        if let Some(mut clean) = safe_folder(trimmed) {
            if depth > 0 && clean.len() > MAX_SEG_BYTES {
                let mut cut = MAX_SEG_BYTES;
                while !clean.is_char_boundary(cut) {
                    cut -= 1;
                }
                clean.truncate(cut);
                clean = clean.trim_end_matches(['.', ' ']).to_string();
                if clean.is_empty() {
                    continue;
                }
            }
            let added = clean.len() + usize::from(depth > 0);
            if depth > 0 && total_bytes + added > MAX_TOTAL_BYTES {
                break;
            }
            total_bytes += added;
            rel.push(clean);
            depth += 1;
            if depth >= MAX_DEPTH {
                break;
            }
        }
    }
    if depth == 0 { None } else { Some(rel) }
}

/// A file name that is safe on Windows, macOS and Linux and can't escape the library folder.
pub fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    // Windows silently strips trailing dots and spaces, which would make `a.jpg.` collide with `a.jpg`.
    let mut s = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    if s.is_empty() {
        return "file".into();
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        s = format!("_{s}");
    }
    if s.len() > MAX_NAME_BYTES {
        let (stem, ext) = match s.rsplit_once('.') {
            Some((st, e)) if !st.is_empty() && e.len() <= 16 => (st.to_string(), format!(".{e}")),
            _ => (s.clone(), String::new()),
        };
        let mut cut = MAX_NAME_BYTES.saturating_sub(ext.len());
        while !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        s = format!("{}{}", &stem[..cut], ext);
    }
    s
}

/// Pick a path in `dir` that doesn't exist yet: `a.jpg`, `a (1).jpg`, ...
pub(crate) fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (1..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|p| !p.exists())
        .unwrap()
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Pull everything pending: download (resumable), decrypt, verify the hash, move into place,
/// then write a receipt. A file is never visible in `library` until it verifies.
#[allow(dead_code)]
pub fn run(inbox: &dyn Inbox, key: &LibraryKey, library: &Path, state: &State, organize_by_folder: bool) -> Result<Report> {
    run_with_routes(inbox, key, library, None, state, organize_by_folder, None)
}

/// Like [`run`], also routing non-media Files Backup (`delivery = "files"`) into `files_dir`
/// and Send-to-PC (`delivery = "save" | "quick"`) into `drops` (`receive_dir` and `temp_dir`).
pub fn run_with_routes(
    inbox: &dyn Inbox,
    key: &LibraryKey,
    library: &Path,
    files_dir: Option<&Path>,
    state: &State,
    organize_by_folder: bool,
    drops: Option<(&DropStore, &Path, &Path)>,
) -> Result<Report> {
    fs::create_dir_all(library)?;
    let mut report = Report::default();
    for id in inbox.pending()? {
        if !state.due(&id, now()) {
            report.backed_off += 1;
            continue;
        }
        match pull_one(inbox, key, library, files_dir, state, &id, organize_by_folder, drops) {
            Ok(Pulled::Library(Some(p))) => {
                state.clear_failure(&id);
                report.synced.push(p);
            }
            Ok(Pulled::Files(Some(p))) => {
                state.clear_failure(&id);
                report.synced_files.push(p);
            }
            Ok(Pulled::Library(None)) | Ok(Pulled::Files(None)) => {
                state.clear_failure(&id);
                report.duplicates += 1;
            }
            Ok(Pulled::Drop(item)) => {
                state.clear_failure(&id);
                report.drops.push(item);
            }
            Err(e) => {
                state.record_failure(&id, now());
                report.failed.push((id, format!("{e:#}")));
            }
        }
    }
    Ok(report)
}

/// Move a verified file into the library (optionally inside a clean 1-level subfolder). Both routes
/// (cloud pull and direct LAN) end here, so the hash claim makes sure exactly one copy is stored even
/// if both deliver the same bytes at once. `Ok(None)` means it was a duplicate and `tmp` was discarded.
pub fn place(
    library: &Path,
    state: &State,
    tmp: &Path,
    name: &str,
    folder: Option<&str>,
    organize_by_folder: bool,
    modified: Option<u64>,
    sha256: &str,
) -> Result<Option<PathBuf>> {
    place_into(library, state, tmp, name, folder, organize_by_folder, modified, sha256, false)
}

/// Same as [`place`], but for non-media Files Backup: lands in `files_dir` (with the same optional
/// 1-level subfolder layout) and deduplicates via `seen_files.txt`.
pub fn place_file(
    files_dir: &Path,
    state: &State,
    tmp: &Path,
    name: &str,
    folder: Option<&str>,
    organize_by_folder: bool,
    modified: Option<u64>,
    sha256: &str,
) -> Result<Option<PathBuf>> {
    place_into(files_dir, state, tmp, name, folder, organize_by_folder, modified, sha256, true)
}

fn place_into(
    root: &Path,
    state: &State,
    tmp: &Path,
    name: &str,
    folder: Option<&str>,
    organize_by_folder: bool,
    modified: Option<u64>,
    sha256: &str,
    is_files_backup: bool,
) -> Result<Option<PathBuf>> {
    // Choosing a free name and moving into it must be one step: otherwise a cloud pull and a direct
    // arrival with the same file name could pick the same path and one would replace the other.
    static PLACING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = PLACING.lock().unwrap_or_else(|e| e.into_inner());
    let claimed = if is_files_backup {
        state.claim_file(sha256)?
    } else {
        state.claim(sha256)?
    };
    if !claimed {
        let _ = fs::remove_file(tmp);
        return Ok(None);
    }
    let unclaim = || {
        if is_files_backup {
            state.unclaim_file(sha256);
        } else {
            state.unclaim(sha256);
        }
    };
    let target_dir = if organize_by_folder {
        let sub_path: Option<PathBuf> = if is_files_backup {
            folder.and_then(safe_nested_folder)
        } else {
            folder.and_then(safe_folder).map(PathBuf::from)
        };
        match sub_path {
            Some(sub) => {
                let d = root.join(sub);
                if let Err(e) = fs::create_dir_all(&d) {
                    unclaim();
                    return Err(e.into());
                }
                d
            }
            None => {
                if let Err(e) = fs::create_dir_all(root) {
                    unclaim();
                    return Err(e.into());
                }
                root.to_path_buf()
            }
        }
    } else {
        if let Err(e) = fs::create_dir_all(root) {
            unclaim();
            return Err(e.into());
        }
        root.to_path_buf()
    };
    let dest = unique_path(&target_dir, &safe_name(name));
    if let Err(e) = move_file(tmp, &dest, sha256) {
        unclaim();
        return Err(e);
    }
    if let Some(t) = modified {
        if let Ok(f) = File::options().write(true).open(&dest) {
            let _ = f.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(t));
        }
    }
    Ok(Some(dest))
}

/// Rename when possible (same drive); otherwise copy to a hidden name on the library's drive, then rename,
/// so a photo app never sees a half-copied file.
pub(crate) fn move_file(from: &Path, to: &Path, sha256: &str) -> Result<()> {
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let staging = to.with_file_name(format!(".cloudwind-incoming-{sha256}.tmp"));
    fs::copy(from, &staging)?;
    if let Err(e) = fs::rename(&staging, to) {
        let _ = fs::remove_file(&staging);
        return Err(e.into());
    }
    let _ = fs::remove_file(from);
    Ok(())
}

enum Pulled {
    Library(Option<PathBuf>),
    Files(Option<PathBuf>),
    Drop(DropItem),
}

#[allow(clippy::too_many_arguments)]
fn pull_one(
    inbox: &dyn Inbox,
    key: &LibraryKey,
    library: &Path,
    files_dir: Option<&Path>,
    state: &State,
    id: &str,
    organize_by_folder: bool,
    drops: Option<(&DropStore, &Path, &Path)>,
) -> Result<Pulled> {
    // If a previous run placed this cloud drop but crashed before `put_receipt`, acknowledge without re-downloading.
    if let Some((store, _, _)) = drops {
        if let Some(existing) = store.find_cloud_id(id) {
            inbox.put_receipt(id, &Receipt { sha256: existing.sha256.clone(), synced_at: now() })?;
            return Ok(Pulled::Drop(existing));
        }
    }

    let dl = state.tmp_path(id);
    inbox.fetch(id, &dl)?;

    let tmp = state.tmp_path(id).with_extension("plain");
    let decrypted = (|| {
        let out = BufWriter::new(File::create(&tmp)?);
        Ok::<_, anyhow::Error>(decrypt(key, File::open(&dl)?, out)?)
    })();
    let meta = match decrypted {
        Ok(m) => m,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            let _ = fs::remove_file(&dl); // corrupt or wrong key: next attempt downloads fresh
            return Err(e);
        }
    };

    let result = if let (Some(mode), Some((store, recv_dir, temp_dir))) = (DropMode::parse(meta.delivery.as_deref()), drops) {
        let item = store.place_with_cloud_id(recv_dir, temp_dir, &tmp, &meta.name, mode, "cloud", meta.modified, &meta.sha256, Some(id))?;
        Pulled::Drop(item)
    } else if meta.delivery.as_deref() == Some(DELIVERY_FILES) {
        let target = files_dir.map(PathBuf::from).unwrap_or_else(default_files_dir);
        let stored = place_file(&target, state, &tmp, &meta.name, meta.folder.as_deref(), organize_by_folder, meta.modified, &meta.sha256)?;
        Pulled::Files(stored)
    } else {
        let stored = place(library, state, &tmp, &meta.name, meta.folder.as_deref(), organize_by_folder, meta.modified, &meta.sha256)?;
        Pulled::Library(stored)
    };
    let _ = fs::remove_file(&dl);
    inbox.put_receipt(id, &Receipt { sha256: meta.sha256, synced_at: now() })?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::DirInbox;
    use cloudwind_core::{encrypt, encrypt_in_folder};

    fn upload(inbox: &DirInbox, key: &LibraryKey, name: &str, data: &[u8]) -> String {
        let mut ct = Vec::new();
        encrypt(key, name, Some(1_700_000_000), || Ok(data), &mut ct).unwrap();
        inbox.put(&ct).unwrap()
    }

    fn upload_in(inbox: &DirInbox, key: &LibraryKey, name: &str, folder: &str, data: &[u8]) -> String {
        let mut ct = Vec::new();
        encrypt_in_folder(key, name, Some(folder), Some(1_700_000_000), || Ok(data), &mut ct).unwrap();
        inbox.put(&ct).unwrap()
    }

    struct Env {
        _d: tempfile::TempDir,
        inbox: DirInbox,
        lib: PathBuf,
        state: State,
    }
    fn env() -> Env {
        let d = tempfile::tempdir().unwrap();
        let inbox = DirInbox { root: d.path().join("inbox") };
        let state = State::load(&d.path().join("state")).unwrap();
        Env { lib: d.path().join("photos"), inbox, state, _d: d }
    }

    #[test]
    fn syncs_verifies_and_is_idempotent() {
        let e = env();
        let key = LibraryKey::generate();
        let id = upload(&e.inbox, &key, "IMG_1.jpg", b"pixels");
        upload(&e.inbox, &key, "IMG_1.jpg", b"other pixels"); // same name, different file

        let r = run(&e.inbox, &key, &e.lib, &e.state, true).unwrap();
        assert_eq!(r.synced.len(), 2);
        assert!(r.failed.is_empty());
        let total = fs::read(e.lib.join("IMG_1.jpg")).unwrap().len() + fs::read(e.lib.join("IMG_1 (1).jpg")).unwrap().len();
        assert_eq!(total, 6 + 12);
        assert!(e.inbox.root.join(format!("{id}.synced.json")).exists());

        assert_eq!(run(&e.inbox, &key, &e.lib, &e.state, true).unwrap(), Report::default());
    }

    #[test]
    fn organizes_into_clean_subfolders_when_enabled() {
        let e = env();
        let key = LibraryKey::generate();
        upload_in(&e.inbox, &key, "IMG_1.jpg", "Camera", b"cam");
        upload_in(&e.inbox, &key, "WA_1.jpg", "WhatsApp", b"wa-pic");
        upload_in(&e.inbox, &key, "WA_2.mp4", "WhatsApp", b"wa-vid");

        let r = run(&e.inbox, &key, &e.lib, &e.state, true).unwrap();
        assert_eq!(r.synced.len(), 3);
        assert!(e.lib.join("Camera").join("IMG_1.jpg").exists());
        assert!(e.lib.join("WhatsApp").join("WA_1.jpg").exists());
        assert!(e.lib.join("WhatsApp").join("WA_2.mp4").exists());

        // When organize_by_folder is false, files land flat in the root.
        upload_in(&e.inbox, &key, "FLAT.jpg", "WhatsApp", b"flat-pic");
        let r2 = run(&e.inbox, &key, &e.lib, &e.state, false).unwrap();
        assert_eq!(r2.synced.len(), 1);
        assert!(e.lib.join("FLAT.jpg").exists());
    }

    #[test]
    fn same_bytes_uploaded_twice_are_stored_once_but_both_acknowledged() {
        let e = env();
        let key = LibraryKey::generate();
        // A re-paired phone or an overlapping "back up older photos" uploads the same photo again.
        let a = upload(&e.inbox, &key, "IMG_7.jpg", b"same pixels");
        let b = upload(&e.inbox, &key, "IMG_7.jpg", b"same pixels");
        let r = run(&e.inbox, &key, &e.lib, &e.state, true).unwrap();
        assert_eq!((r.synced.len(), r.duplicates), (1, 1));
        let stored: Vec<_> = fs::read_dir(&e.lib).unwrap().collect();
        assert_eq!(stored.len(), 1);
        for id in [a, b] {
            assert!(e.inbox.root.join(format!("{id}.synced.json")).exists(), "both are confirmed so the phone can delete");
        }
        // Remembered across runs, too.
        let c = upload(&e.inbox, &key, "IMG_7 copy.jpg", b"same pixels");
        let again = State::load(&e._d.path().join("state")).unwrap();
        let r = run(&e.inbox, &key, &e.lib, &again, true).unwrap();
        assert_eq!((r.synced.len(), r.duplicates), (0, 1));
        assert!(e.inbox.root.join(format!("{c}.synced.json")).exists());
    }

    #[test]
    fn bad_file_leaves_nothing_behind_and_backs_off() {
        let e = env();
        let id = upload(&e.inbox, &LibraryKey::generate(), "a.jpg", b"x");
        let r = run(&e.inbox, &LibraryKey::generate(), &e.lib, &e.state, true).unwrap();
        assert_eq!(r.failed.len(), 1);
        assert!(fs::read_dir(&e.lib).unwrap().next().is_none());
        assert!(!e.inbox.root.join(format!("{id}.synced.json")).exists());
        assert!(!e.state.tmp_path(&id).exists(), "corrupt download is discarded");

        // Immediately re-running must not hammer the same object.
        let r = run(&e.inbox, &LibraryKey::generate(), &e.lib, &e.state, true).unwrap();
        assert_eq!((r.failed.len(), r.backed_off), (0, 1));
    }

    #[test]
    fn names_and_folders_are_safe_on_every_platform() {
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("..\\x.jpg"), "x.jpg");
        assert_eq!(safe_name(".."), "file");
        assert_eq!(safe_name(""), "file");
        assert_eq!(safe_name("a:b*c?.jpg"), "a_b_c_.jpg");
        assert_eq!(safe_name("photo.jpg. "), "photo.jpg");
        assert_eq!(safe_name("CON.jpg"), "_CON.jpg");
        assert_eq!(safe_name("nul"), "_nul");
        assert_eq!(safe_name("Concert.jpg"), "Concert.jpg");
        assert_eq!(safe_name(".hidden"), ".hidden");
        let long = format!("{}.mp4", "é".repeat(300));
        let s = safe_name(&long);
        assert!(s.len() <= MAX_NAME_BYTES && s.ends_with(".mp4"));
        assert!(std::str::from_utf8(s.as_bytes()).is_ok());

        assert_eq!(safe_folder("WhatsApp").as_deref(), Some("WhatsApp"));
        assert_eq!(safe_folder("WhatsApp Images").as_deref(), Some("WhatsApp Images"));
        assert_eq!(safe_folder("../../etc/WhatsApp").as_deref(), Some("WhatsApp"));
        assert_eq!(safe_folder(".."), None);
        assert_eq!(safe_folder(".hidden").as_deref(), Some("hidden"));
        assert_eq!(safe_folder("CON").as_deref(), Some("_CON"));
        assert_eq!(safe_folder("Work: 2026?").as_deref(), Some("Work_ 2026_"));
        assert_eq!(safe_folder("   "), None);

        assert_eq!(
            safe_nested_folder("Documents/Work/2026/Taxes"),
            Some(PathBuf::from("Documents").join("Work").join("2026").join("Taxes"))
        );
        assert_eq!(
            safe_nested_folder("../../Documents/CON/.hidden/Sub:1"),
            Some(PathBuf::from("Documents").join("_CON").join("hidden").join("Sub_1"))
        );
        assert_eq!(safe_nested_folder("../.."), None);
        let deep_long = (0..12).map(|i| format!("Folder_{i}_{}", "x".repeat(40))).collect::<Vec<_>>().join("/");
        let capped = safe_nested_folder(&deep_long).unwrap();
        assert!(capped.to_string_lossy().len() <= 140, "nested path must stay safely under Windows MAX_PATH");
    }

    #[test]
    fn cloud_drops_route_to_receive_dir_and_temp_without_photo_dedup() {
        use cloudwind_core::{encrypt_with_delivery, DELIVERY_QUICK, DELIVERY_SAVE};

        let e = env();
        let key = LibraryKey::generate();
        let recv = e._d.path().join("Downloads").join("Cloudwind");
        let temp = e._d.path().join("CustomTemp");
        let drops = DropStore::load(&e._d.path().join("state")).unwrap();

        // First back up a photo so its hash is in `seen.txt`.
        upload(&e.inbox, &key, "pic.jpg", b"same bytes");
        let r0 = run_with_routes(&e.inbox, &key, &e.lib, None, &e.state, true, Some((&drops, &recv, &temp))).unwrap();
        assert_eq!(r0.synced.len(), 1);
        assert!(r0.drops.is_empty());

        // Now send the exact same bytes via Save to PC and Quick Send through the cloud.
        let mut ct_save = Vec::new();
        encrypt_with_delivery(&key, "pic.jpg", None, Some(DELIVERY_SAVE), None, || Ok(&b"same bytes"[..]), &mut ct_save).unwrap();
        let id_save = e.inbox.put(&ct_save).unwrap();

        let mut ct_quick = Vec::new();
        encrypt_with_delivery(&key, "note.pdf", None, Some(DELIVERY_QUICK), None, || Ok(&b"temp pdf"[..]), &mut ct_quick).unwrap();
        let id_quick = e.inbox.put(&ct_quick).unwrap();

        let files_dir = e._d.path().join("Documents").join("Cloudwind");
        let mut ct_doc = Vec::new();
        encrypt_with_delivery(&key, "tax.pdf", Some("Documents/Work/2026"), Some(DELIVERY_FILES), None, || Ok(&b"pdf data"[..]), &mut ct_doc).unwrap();
        let id_doc = e.inbox.put(&ct_doc).unwrap();

        let r1 = run_with_routes(&e.inbox, &key, &e.lib, Some(&files_dir), &e.state, true, Some((&drops, &recv, &temp))).unwrap();
        assert!(r1.synced.is_empty());
        assert_eq!(r1.synced_files.len(), 1);
        assert_eq!(r1.drops.len(), 2);
        assert!(recv.join("pic.jpg").exists());
        assert!(temp.join("note.pdf").exists());
        assert!(files_dir.join("Documents").join("Work").join("2026").join("tax.pdf").exists());
        assert!(e.inbox.root.join(format!("{id_save}.synced.json")).exists());
        assert!(e.inbox.root.join(format!("{id_quick}.synced.json")).exists());
        assert!(e.inbox.root.join(format!("{id_doc}.synced.json")).exists());
    }
}
