//! Tests for the shared-category sync layer (`sync.rs`).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
    thread,
};

use super::*;

fn mem(dir: &Path) -> SqliteStore {
    SqliteStore::open_in_memory(&dir.join("shelf")).unwrap()
}

fn cat(id: &str, name: &str, pos: u32) -> Category {
    Category {
        id: id.into(),
        name: name.into(),
        position: pos,
    }
}

fn text_in(text: &str, c: Option<&str>) -> NewItem {
    NewItem::from_text(Lane::Clipboard, text, Origin::pc(None), crate::now_secs())
        .in_category(c.map(CategoryId::from))
}

/// A phone-side mirror that applies pages exactly as the contract says.
#[derive(Default, Debug)]
struct Mirror {
    cursor: Option<String>,
    cats: BTreeMap<String, String>,
    items: BTreeMap<String, (String, bool)>,
}

impl Mirror {
    fn apply(&mut self, p: &SyncChanges) {
        if p.full {
            self.cats.clear();
            self.items.clear();
        }
        // No id may appear twice in one page.
        let mut seen = BTreeSet::new();
        for id in p
            .categories
            .iter()
            .map(|c| format!("c{}", c.id))
            .chain(p.deleted_categories.iter().map(|c| format!("c{c}")))
            .chain(p.items.iter().map(|i| format!("i{}", i.item.id)))
            .chain(p.deleted_items.iter().map(|i| format!("i{i}")))
        {
            assert!(seen.insert(id.clone()), "duplicate {id} in one page");
        }
        for c in &p.deleted_categories {
            self.cats.remove(&c.0);
        }
        for i in &p.deleted_items {
            self.items.remove(&i.0);
        }
        for c in &p.categories {
            self.cats.insert(c.id.0.clone(), c.name.clone());
        }
        for i in &p.items {
            let c = i.item.category.clone().unwrap().0;
            assert!(self.cats.contains_key(&c), "item before its category");
            self.items.insert(i.item.id.0.clone(), (c, i.item.favorite));
        }
        self.cursor = Some(p.cursor.clone());
    }

    /// Pull until `more` is false; returns the number of pages.
    fn pull(&mut self, s: &SqliteStore, limit: usize) -> usize {
        let mut pages = 0;
        loop {
            let p = s.sync_changes(self.cursor.as_deref(), limit).unwrap();
            self.apply(&p);
            pages += 1;
            if !p.more {
                return pages;
            }
        }
    }

    fn truth(s: &SqliteStore) -> Mirror {
        let mut m = Mirror::default();
        m.pull(s, 100_000);
        m
    }

    fn same(&self, other: &Mirror) -> bool {
        self.cats == other.cats && self.items == other.items
    }
}

#[test]
fn full_snapshot_has_only_shared_categories_and_their_items() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    s.upsert_category(cat("a", "A", 0)).unwrap();
    s.upsert_category(cat("p", "Private", 1)).unwrap();
    s.set_category_shared(&"p".into(), false).unwrap();
    let a1 = s.insert(text_in("one", Some("a"))).unwrap();
    s.insert(text_in("secret", Some("p"))).unwrap();
    s.insert(text_in("history", None)).unwrap();

    let p = s.sync_changes(None, 500).unwrap();
    assert!(p.full && !p.more);
    assert_eq!(p.categories.len(), 1);
    assert_eq!(p.categories[0].id.0, "a");
    assert!(p.categories[0].shared && p.categories[0].updated_ms > 0);
    assert_eq!(p.items.len(), 1);
    assert_eq!(p.items[0].item.id, a1.id);
    assert!(p.items[0].updated_ms > 0);
    assert!(p.deleted_items.is_empty() && p.deleted_categories.is_empty());
    // Nothing new: an empty delta with the same cursor.
    let q = s.sync_changes(Some(&p.cursor), 500).unwrap();
    assert!(q.is_empty() && !q.full);
    assert_eq!(q.cursor, p.cursor);
    assert_eq!(s.sync_cursor(), p.cursor);
}

#[test]
fn deltas_report_adds_changes_moves_and_deletes() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    s.upsert_category(cat("a", "A", 0)).unwrap();
    s.upsert_category(cat("b", "B", 1)).unwrap();
    s.upsert_category(cat("p", "P", 2)).unwrap();
    s.set_category_shared(&"p".into(), false).unwrap();
    let mut m = Mirror::default();
    m.pull(&s, 500);

    // History noise never shows up (not even as a delete).
    let h = s.insert(text_in("clip", None)).unwrap();
    s.set_favorite(&h.id, true).unwrap();
    let q = s.sync_changes(m.cursor.as_deref(), 500).unwrap();
    assert!(q.is_empty(), "{q:?}");

    let x = s.insert(text_in("x", Some("a"))).unwrap();
    let y = s.insert(text_in("y", Some("a"))).unwrap();
    m.pull(&s, 500);
    assert_eq!(m.items.len(), 2);

    s.set_favorite(&x.id, true).unwrap();
    s.set_category(&y.id, Some("b".into())).unwrap();
    let q = s.sync_changes(m.cursor.as_deref(), 500).unwrap();
    assert_eq!(q.items.len(), 2);
    m.apply(&q);
    assert_eq!(m.items[&x.id.0], ("a".into(), true));
    assert_eq!(m.items[&y.id.0].0, "b");

    // Into a private category / back to History = deleted for the phone.
    s.set_category(&x.id, Some("p".into())).unwrap();
    s.set_category(&y.id, None).unwrap();
    let q = s.sync_changes(m.cursor.as_deref(), 500).unwrap();
    assert!(q.items.is_empty());
    assert_eq!(q.deleted_items.len(), 2);
    m.apply(&q);
    assert!(m.items.is_empty());

    // Changes inside a private category are silent; moving back re-announces.
    s.set_favorite(&x.id, false).unwrap();
    assert!(s.sync_changes(m.cursor.as_deref(), 500).unwrap().is_empty());
    s.set_category(&x.id, Some("a".into())).unwrap();
    m.pull(&s, 500);
    assert_eq!(m.items.len(), 1);

    // A real delete leaves a tombstone.
    s.delete(&x.id).unwrap();
    let q = s.sync_changes(m.cursor.as_deref(), 500).unwrap();
    assert_eq!(q.deleted_items, vec![x.id.clone()]);
    m.apply(&q);
    assert!(m.same(&Mirror::truth(&s)));
}

#[test]
fn private_transitions_remove_and_restore_category_and_items() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    s.upsert_category(cat("a", "A", 0)).unwrap();
    for i in 0..3 {
        s.insert(text_in(&format!("t{i}"), Some("a"))).unwrap();
    }
    let mut m = Mirror::default();
    m.pull(&s, 500);
    assert_eq!((m.cats.len(), m.items.len()), (1, 3));

    s.set_category_shared(&"a".into(), false).unwrap();
    assert_eq!(s.category_shared(&"a".into()), Some(false));
    let q = s.sync_changes(m.cursor.as_deref(), 500).unwrap();
    assert_eq!(q.deleted_categories, vec![CategoryId::from("a")]);
    assert_eq!(q.deleted_items.len(), 3);
    m.apply(&q);
    assert!(m.cats.is_empty() && m.items.is_empty());

    // Renaming a private category is not announced.
    s.update_category(&"a".into(), Some("Renamed"), None).unwrap();
    assert!(s.sync_changes(m.cursor.as_deref(), 500).unwrap().is_empty());

    s.set_category_shared(&"a".into(), true).unwrap();
    // Small pages: the category must still arrive before its items.
    m.pull(&s, 1);
    assert_eq!(m.cats["a"], "Renamed");
    assert_eq!(m.items.len(), 3);
    assert!(m.same(&Mirror::truth(&s)));
    assert!(matches!(
        s.set_category_shared(&"nope".into(), false),
        Err(ShelfError::CategoryNotFound(_))
    ));
}

#[test]
fn category_create_is_idempotent_and_delete_keeps_items_uncategorized() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    s.upsert_category(cat("a", "A", 4)).unwrap();
    let c1 = s.sync_create_category("cid-1", " Phone ", Some("#00FF00")).unwrap();
    assert!(c1.created);
    assert!(c1.category.id.0.starts_with("cat-") && c1.category.id.0.len() == 20);
    assert_eq!(c1.category.name, "Phone");
    assert_eq!(c1.category.position, 5);
    assert_eq!(c1.category.color.as_deref(), Some("#00FF00"));
    let c2 = s.sync_create_category("cid-1", "Other", None).unwrap();
    assert!(!c2.created);
    assert_eq!(c2.category.id, c1.category.id);
    assert_eq!(s.categories().len(), 2);
    assert!(s.sync_create_category("cid-2", "  ", None).is_err());

    let cid = c1.category.id.clone();
    let it = s.insert(text_in("keep me", Some(cid.as_str()))).unwrap();
    let mut m = Mirror::default();
    m.pull(&s, 500);
    assert!(m.items.contains_key(&it.id.0));

    let updated = s
        .update_category(&cid, Some("New"), Some(None))
        .unwrap();
    assert_eq!((updated.name.as_str(), updated.color), ("New", None));

    assert!(s.delete_category(&cid).unwrap());
    assert!(!s.delete_category(&cid).unwrap());
    let kept = s.get(&it.id).unwrap();
    assert_eq!(kept.category, None, "items are kept, uncategorized");
    let q = s.sync_changes(m.cursor.as_deref(), 500).unwrap();
    assert_eq!(q.deleted_categories, vec![cid.clone()]);
    assert_eq!(q.deleted_items, vec![it.id.clone()]);
    m.apply(&q);
    assert!(m.same(&Mirror::truth(&s)));
    // The client id of a deleted category is gone with it: a late retry creates a new one.
    let again = s.sync_create_category("cid-1", "Phone", None).unwrap();
    assert!(again.created && again.category.id != cid);
}

#[test]
fn recreated_category_id_wins_over_its_tombstone() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    s.upsert_category(cat("a", "A", 0)).unwrap();
    let mut m = Mirror::default();
    m.pull(&s, 500);
    s.delete_category(&"a".into()).unwrap();
    s.upsert_category(cat("a", "A again", 0)).unwrap();
    let q = s.sync_changes(m.cursor.as_deref(), 500).unwrap();
    assert!(q.deleted_categories.is_empty(), "{q:?}");
    m.apply(&q);
    assert_eq!(m.cats["a"], "A again");
}

#[test]
fn unknown_stale_or_pruned_cursors_get_a_full_snapshot() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    s.upsert_category(cat("a", "A", 0)).unwrap();
    let x = s.insert(text_in("x", Some("a"))).unwrap();
    let start = s.sync_cursor();
    for bad in ["", "garbage", "0000.1", "x.y"] {
        assert!(s.sync_changes(Some(bad), 500).unwrap().full, "{bad}");
    }
    let (epoch, rev) = start.split_once('.').unwrap();
    let future = format!("{epoch}.{}", rev.parse::<u64>().unwrap() + 10);
    assert!(s.sync_changes(Some(&future), 500).unwrap().full);
    assert!(!s.sync_changes(Some(&start), 500).unwrap().full);

    // Another database has another epoch.
    let other = mem(&d.path().join("other"));
    assert_ne!(other.sync_cursor().split('.').next(), Some(epoch));

    s.delete(&x.id).unwrap();
    assert_eq!(
        s.sync_changes(Some(&start), 500).unwrap().deleted_items,
        vec![x.id.clone()]
    );
    // Prune everything: the old cursor is now behind the floor.
    assert_eq!(s.sync_prune_tombstones(u64::MAX / 2).unwrap(), 1);
    let p = s.sync_changes(Some(&start), 500).unwrap();
    assert!(p.full && p.deleted_items.is_empty());
    // The current cursor still works.
    assert!(!s.sync_changes(Some(&s.sync_cursor()), 500).unwrap().full);
}

#[test]
fn paging_never_misses_or_duplicates() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    s.upsert_category(cat("a", "A", 0)).unwrap();
    s.upsert_category(cat("b", "B", 1)).unwrap();
    let ids: Vec<ItemId> = (0..25)
        .map(|i| {
            s.insert(text_in(&format!("t{i}"), Some(if i % 2 == 0 { "a" } else { "b" })))
                .unwrap()
                .id
        })
        .collect();
    let mut m = Mirror::default();
    let pages = m.pull(&s, 7);
    assert_eq!(pages, 4);
    assert_eq!(m.items.len(), 25);
    for id in ids.iter().take(10) {
        s.delete(id).unwrap();
    }
    s.set_category_shared(&"b".into(), false).unwrap();
    m.pull(&s, 3);
    assert!(m.same(&Mirror::truth(&s)));
}

#[test]
fn concurrent_writers_and_a_pulling_reader_converge() {
    let d = tempfile::tempdir().unwrap();
    let s = Arc::new(mem(d.path()));
    for (i, c) in ["a", "b", "c"].into_iter().enumerate() {
        s.upsert_category(cat(c, c, i as u32)).unwrap();
    }
    let writers: Vec<_> = (0..4)
        .map(|w| {
            let s = s.clone();
            thread::spawn(move || {
                let mut mine = Vec::new();
                for i in 0..60 {
                    let c = ["a", "b", "c"][(w + i) % 3];
                    let it = s
                        .insert(text_in(&format!("w{w}-{i}"), Some(c)))
                        .unwrap();
                    mine.push(it.id.clone());
                    match i % 5 {
                        1 => s.set_favorite(&it.id, true).unwrap(),
                        2 => s.set_category(&it.id, Some("b".into())).unwrap(),
                        3 => s.delete(&mine.remove(0)).unwrap(),
                        4 => s.set_category(&it.id, None).unwrap(),
                        _ => {}
                    }
                    if w == 0 && i % 20 == 10 {
                        let shared = i % 40 != 10;
                        s.set_category_shared(&"c".into(), shared).unwrap();
                    }
                }
            })
        })
        .collect();
    let mut m = Mirror::default();
    let mut rounds = 0;
    while writers.iter().any(|w| !w.is_finished()) {
        m.pull(&s, 13);
        rounds += 1;
    }
    for w in writers {
        w.join().unwrap();
    }
    m.pull(&s, 13);
    assert!(rounds > 0);
    let truth = Mirror::truth(&s);
    assert!(m.same(&truth), "mirror diverged:\n{m:?}\nvs\n{truth:?}");
    // The truth equals the store's own view of shared items.
    let shared: BTreeSet<String> = s
        .sync_categories()
        .into_iter()
        .filter(|c| c.shared)
        .map(|c| c.id.0)
        .collect();
    let expect: BTreeSet<String> = s
        .list(&Query::All, 10_000, 0)
        .into_iter()
        .filter(|it| it.category.as_ref().is_some_and(|c| shared.contains(&c.0)))
        .map(|it| it.id.0)
        .collect();
    assert_eq!(truth.items.keys().cloned().collect::<BTreeSet<_>>(), expect);
}

#[test]
fn migrates_a_v2_database_with_categories_and_items() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join(DB_FILE_NAME);
    {
        let mut conn = Connection::open(&db).unwrap();
        schema::migrate_to(&mut conn, 2).unwrap();
        conn.execute_batch(
            "INSERT INTO categories VALUES ('p', 'Prompts', 1), ('c', 'Colors', 0);
             INSERT INTO items (seq, id, kind, lane, ptype, text, origin_device, created_at,
                                favorite, category, search_body)
             VALUES (3, 'it-000000000003', 'text', 'clipboard', 'text', 'A', 'pc', 1000, 0, 'p', 'a'),
                    (4, 'it-000000000004', 'text', 'clipboard', 'text', 'B', 'pc', 1001, 1, 'c', 'b'),
                    (5, 'it-000000000005', 'text', 'clipboard', 'text', 'C', 'pc', 1002, 0, NULL, 'c');",
        )
        .unwrap();
    }
    let s = SqliteStore::open(&db, &d.path().join(SHELF_DIR_NAME)).unwrap();
    assert_eq!(schema::user_version(&s.lock()).unwrap(), 3);
    assert!(s.sync_categories().iter().all(|c| c.shared && c.color.is_none()));
    let p = s.sync_changes(None, 500).unwrap();
    // Categories by position, old ids preserved, updated = created time.
    assert_eq!(
        p.categories.iter().map(|c| c.id.0.as_str()).collect::<Vec<_>>(),
        ["c", "p"]
    );
    let items: Vec<(&str, u64)> = p
        .items
        .iter()
        .map(|i| (i.item.id.0.as_str(), i.updated_ms))
        .collect();
    assert_eq!(
        items,
        [("it-000000000003", 1_000_000), ("it-000000000004", 1_001_000)]
    );
    assert!(p.cursor.ends_with(".4"), "{}", p.cursor);
    // Triggers work on the migrated database and new ids sort after old ones.
    let n = s.insert(text_in("new", Some("p"))).unwrap();
    assert!(n.id.0.as_str() > "it-000000000005");
    let q = s.sync_changes(Some(&p.cursor), 500).unwrap();
    assert_eq!(q.items.len(), 1);
    // Reopening does not migrate again or change the epoch.
    let cur = s.sync_cursor();
    drop(s);
    let s = SqliteStore::open(&db, &d.path().join(SHELF_DIR_NAME)).unwrap();
    assert_eq!(s.sync_cursor(), cur);
}

#[test]
fn ids_are_unique_across_databases() {
    let d = tempfile::tempdir().unwrap();
    let a = mem(&d.path().join("a"));
    let b = mem(&d.path().join("b"));
    let x = a.insert(text_in("same", None)).unwrap();
    let y = b.insert(text_in("same", None)).unwrap();
    assert_ne!(x.id, y.id);
    let x2 = a.insert(text_in("other", None)).unwrap();
    assert!(x2.id > x.id, "string order = insertion order");
}

#[test]
fn streamed_owned_files_check_their_length() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    let data = vec![7u8; 100_000];
    let (path, sha) = s
        .write_owned_file_from("a/../photo.jpg", &mut &data[..], data.len() as u64)
        .unwrap();
    assert_eq!(path.file_name().unwrap(), "photo.jpg");
    assert_eq!(fs::read(&path).unwrap(), data);
    assert_eq!(sha.len(), 64);
    assert!(s
        .write_owned_file_from("short.bin", &mut &data[..10], 11)
        .is_err());
    assert!(s
        .write_owned_file_from("long.bin", &mut &data[..12], 11)
        .is_err());
    let names: Vec<_> = fs::read_dir(s.shelf_dir())
        .unwrap()
        .flatten()
        .filter(|e| e.file_type().unwrap().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["photo.jpg"], "failed writes leave nothing behind");
}

#[test]
fn shelf_events_fire_for_sync_writes() {
    let d = tempfile::tempdir().unwrap();
    let s = mem(d.path());
    s.upsert_category(cat("a", "A", 0)).unwrap();
    let rx = s.subscribe();
    s.set_category_shared(&"a".into(), false).unwrap();
    s.update_category(&"a".into(), Some("B"), None).unwrap();
    s.sync_create_category("k", "K", None).unwrap();
    assert_eq!(rx.try_iter().count(), 3);
}
