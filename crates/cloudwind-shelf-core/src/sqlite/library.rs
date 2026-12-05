//! Library queries (WP-D1): combined tab + type + search paging.
//! Kept apart from the core store so other work on `mod.rs` does not collide with it.

use std::{collections::HashMap, sync::Arc};

use rusqlite::{
    params, params_from_iter,
    types::{Value, ValueRef},
    OptionalExtension,
};

use super::{
    bad_column, collect_decoded, decode_item, fts_phrase, row_to_item, DbResult, SqliteStore,
    CARD_COLS, COLS, FTS_MIN_CHARS, ORDER_NEWEST,
};
use crate::{
    error::Result,
    library::{looks_like_code, LibraryFilter, LibraryPage, LibraryTab, TypeFilter},
    model::Payload,
};

pub(super) fn payload_is_code(payload: &Payload) -> bool {
    matches!(payload, Payload::Text(text) if looks_like_code(text))
}

impl SqliteStore {
    /// Classify old rows on demand in short transactions. New writes carry the flag.
    fn backfill_code(&self) -> Result<()> {
        // Fast path: check the partial index `items_code_pending` before opening any write tx.
        {
            let conn = self.lock();
            let has_pending: bool = conn
                .query_row(
                    "SELECT 1 FROM items WHERE is_code IS NULL AND ptype = 'text' LIMIT 1",
                    [],
                    |_| Ok(true),
                )
                .map_or_else(
                    |e| match e {
                        rusqlite::Error::QueryReturnedNoRows => Ok(false),
                        other => Err(other),
                    },
                    Ok,
                )
                .db()?;
            if !has_pending {
                return Ok(());
            }
        }
        loop {
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let pending = {
                let mut stmt = tx
                    .prepare(
                        "SELECT seq, text FROM items WHERE is_code IS NULL AND ptype = 'text'
                     ORDER BY seq LIMIT 32",
                    )
                    .db()?;
                let rows = stmt
                    .query_map([], |row| {
                        let text = row.get_ref(1)?.as_str()?;
                        Ok((row.get::<_, i64>(0)?, looks_like_code(text)))
                    })
                    .db()?;
                rows.collect::<rusqlite::Result<Vec<_>>>().db()?
            };
            if pending.is_empty() {
                return Ok(());
            }
            {
                let mut stmt = tx
                    .prepare("UPDATE items SET is_code = ?1 WHERE seq = ?2")
                    .db()?;
                for (seq, is_code) in pending {
                    stmt.execute(params![is_code, seq]).db()?;
                }
            }
            tx.commit().db()?;
        }
    }

    fn build_tab_clause(tab: &LibraryTab, clauses: &mut Vec<String>, args: &mut Vec<Value>) {
        match tab {
            LibraryTab::History => clauses.push("lane = 'clipboard'".into()),
            LibraryTab::QuickSend => clauses.push("lane = 'quick_send'".into()),
            LibraryTab::Favorites => clauses.push("favorite = 1".into()),
            LibraryTab::All => {}
            LibraryTab::Category(c) => {
                args.push(Value::Text(c.0.clone()));
                clauses.push(format!("category = ?{}", args.len()));
            }
        }
    }

    fn build_filter_sql(&self, filter: &LibraryFilter) -> Result<(String, Vec<Value>)> {
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<Value> = Vec::new();
        Self::build_tab_clause(&filter.tab, &mut clauses, &mut args);
        if let Some(kind) = filter.kind {
            let mut marks = Vec::new();
            for k in kind.kinds() {
                args.push(Value::Text(k.as_str().to_owned()));
                marks.push(format!("?{}", args.len()));
            }
            clauses.push(format!("kind IN ({})", marks.join(",")));
        }
        if filter.kind == Some(TypeFilter::Code) {
            self.observe(self.backfill_code(), true)?;
            clauses.push("is_code = 1".into());
        }
        let needle = filter.search.trim().to_lowercase();
        if needle.is_empty() && self.hide_grain_in(&filter.tab) {
            clauses.push("grain_dictation_id IS NULL".into());
        }
        if !needle.is_empty() {
            if self.fts && needle.chars().count() >= FTS_MIN_CHARS {
                args.push(Value::Text(fts_phrase(&needle)));
                clauses.push(format!(
                    "seq IN (SELECT rowid FROM items_fts WHERE items_fts MATCH ?{})",
                    args.len()
                ));
            } else {
                args.push(Value::Text(needle));
                clauses.push(format!("instr(search_body, ?{}) > 0", args.len()));
            }
        }
        let filter_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        Ok((filter_sql, args))
    }

    /// Which [`TypeFilter`] kinds have at least one item in `tab`, in [`TypeFilter::ALL`] order.
    /// Runs a single `SELECT kind, COALESCE(MAX(is_code), 0) ... GROUP BY kind` query.
    pub fn present_types(&self, tab: &LibraryTab) -> Result<Vec<TypeFilter>> {
        self.observe(self.backfill_code(), true)?;
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<Value> = Vec::new();
        Self::build_tab_clause(tab, &mut clauses, &mut args);
        if self.hide_grain_in(tab) {
            clauses.push("grain_dictation_id IS NULL".into());
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let res = (|| -> Result<Vec<TypeFilter>> {
            let conn = self.lock();
            let sql = format!(
                "SELECT kind, COALESCE(MAX(is_code), 0) FROM items {where_sql} GROUP BY kind"
            );
            let mut st = conn.prepare(&sql).db()?;
            let rows = st
                .query_map(params_from_iter(args.iter()), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .db()?;
            let (mut text, mut link, mut image, mut video, mut file, mut color, mut code) =
                (false, false, false, false, false, false, false);
            for row in rows {
                let (kind, has_code) = row.db()?;
                match kind.as_str() {
                    "text" => {
                        text = true;
                        if has_code != 0 {
                            code = true;
                        }
                    }
                    "link" => link = true,
                    "image" => image = true,
                    "video" => video = true,
                    "file" => file = true,
                    "color" => color = true,
                    _ => {}
                }
            }
            let mut out = Vec::with_capacity(7);
            for (present, tf) in [
                (text, TypeFilter::Text),
                (link, TypeFilter::Link),
                (image, TypeFilter::Image),
                (video, TypeFilter::Video),
                (file, TypeFilter::File),
                (color, TypeFilter::Color),
                (code, TypeFilter::Code),
            ] {
                if present {
                    out.push(tf);
                }
            }
            Ok(out)
        })();
        self.observe(res, false)
    }

    /// Newest-first items matching `filter` without running a separate `COUNT(*)` query.
    pub fn library_items(
        &self,
        filter: &LibraryFilter,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<crate::Item>> {
        let (filter_sql, mut args) = self.build_filter_sql(filter)?;
        let res = (|| -> Result<Vec<crate::Item>> {
            let conn = self.lock();
            let n = args.len();
            args.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
            args.push(Value::Integer(i64::try_from(offset).unwrap_or(i64::MAX)));
            let sql = format!(
                "SELECT {COLS} FROM items {filter_sql} {ORDER_NEWEST} LIMIT ?{} OFFSET ?{}",
                n + 1,
                n + 2
            );
            let mut st = conn.prepare(&sql).db()?;
            let rows = st
                .query_map(params_from_iter(args.iter()), row_to_item)
                .db()?;
            collect_decoded(rows).db()
        })();
        self.observe(res, false)
    }

    /// The shelf's card model carries a text prefix and one encoded allocation per icon ID.
    pub(super) fn library_cards(&self, filter: &LibraryFilter) -> Result<Vec<crate::Item>> {
        let (filter_sql, args) = self.build_filter_sql(filter)?;
        let res = (|| -> Result<_> {
            let conn = self.lock();
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {CARD_COLS} FROM items {filter_sql} {ORDER_NEWEST}"
                ))
                .db()?;
            let mut read_icon = conn
                .prepare("SELECT png FROM source_icons WHERE id = ?1")
                .db()?;
            let mut icons = HashMap::<i64, Option<Arc<[u8]>>>::new();
            let rows = stmt
                .query_map(params_from_iter(args.iter()), |row| {
                    let text = match row.get_ref(4)? {
                        ValueRef::Blob(bytes) => {
                            // The byte cap can cut the final UTF-8 character.
                            let text = match std::str::from_utf8(bytes) {
                                Ok(text) => text,
                                Err(err) if err.error_len().is_none() => {
                                    std::str::from_utf8(&bytes[..err.valid_up_to()])
                                        .map_err(|_| bad_column(4, "text"))?
                                }
                                Err(_) => return Err(bad_column(4, "text")),
                            };
                            Some(text.to_owned())
                        }
                        _ => row.get(4)?,
                    };
                    decode_item(row, 0, text, || {
                        let Some(id) = row.get::<_, Option<i64>>(12)? else {
                            return Ok(None);
                        };
                        if let Some(icon) = icons.get(&id) {
                            return Ok(icon.clone());
                        }
                        let icon = read_icon
                            .query_row([id], |r| r.get::<_, Vec<u8>>(0))
                            .optional()?
                            .map(Arc::from);
                        icons.insert(id, icon.clone());
                        Ok(icon)
                    })
                })
                .db()?;
            collect_decoded(rows).db()
        })();
        self.observe(res, false)
    }

    /// Newest-first page of items matching `filter`, plus the total number of matches.
    pub fn library_page(&self, filter: &LibraryFilter, limit: usize, offset: usize) -> Result<LibraryPage> {
        let (filter_sql, mut args) = self.build_filter_sql(filter)?;
        let res = (|| -> Result<LibraryPage> {
            let conn = self.lock();

            let total: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM items {filter_sql}"),
                    params_from_iter(args.iter()),
                    |r| r.get(0),
                )
                .db()?;
            let n = args.len();
            args.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
            args.push(Value::Integer(i64::try_from(offset).unwrap_or(i64::MAX)));
            let sql = format!(
                "SELECT {COLS} FROM items {filter_sql} {ORDER_NEWEST} LIMIT ?{} OFFSET ?{}",
                n + 1,
                n + 2
            );
            let mut st = conn.prepare(&sql).db()?;
            let rows = st
                .query_map(params_from_iter(args.iter()), row_to_item)
                .db()?;
            let items = collect_decoded(rows).db()?;
            Ok(LibraryPage {
                total: total.max(0) as usize,
                items,
            })
        })();
        self.observe(res, false)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        library::{LibraryFilter, LibraryTab, TypeFilter},
        model::{Category, Lane, NewItem, Origin},
        sqlite::SqliteStore,
        store::ItemStore,
    };

    #[test]
    fn code_filter_backfills_legacy_rows_and_pages_in_sql() {
        use crate::{ItemStore, Payload};
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_memory(dir.path()).unwrap();
        let item = store
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "fn main() {\n    let a = 1;\n    println!(\"{}\", a);\n}",
                Origin::pc(None),
                1,
            ))
            .unwrap();
        store
            .lock()
            .execute("UPDATE items SET is_code = NULL", [])
            .unwrap();
        let filter = LibraryFilter {
            kind: Some(TypeFilter::Code),
            ..Default::default()
        };
        let page = store.library_page(&filter, 1, 0).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].id, item.id);
        let mut edited = item;
        edited.payload = Payload::Text("plain words".into());
        store.update_item(&edited).unwrap();
        assert_eq!(store.library_page(&filter, 1, 0).unwrap().total, 0);
    }

    #[test]
    fn library_page_combines_tab_type_and_search() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_memory(dir.path()).unwrap();
        store
            .upsert_category(Category {
                id: "c1".into(),
                name: "Work".into(),
                position: 0,
                color: None,
            })
            .unwrap();
        let texts = [
            (Lane::Clipboard, "hello world"),
            (Lane::Clipboard, "fn main() {\n    run();\n}"),
            (Lane::Clipboard, "https://example.com/world"),
            (Lane::Clipboard, "#FF0000"),
            (Lane::QuickSend, "world from phone"),
        ];
        let mut ids = Vec::new();
        for (i, (lane, t)) in texts.iter().enumerate() {
            let item = store
                .insert(NewItem::from_text(*lane, *t, Origin::pc(None), 100 + i as u64))
                .unwrap();
            ids.push(item.id);
        }
        store.set_category(&ids[0], Some("c1".into())).unwrap();
        store.set_favorite(&ids[2], true).unwrap();

        let page = |tab, kind, search: &str| {
            let f = LibraryFilter { tab, kind, search: search.into() };
            store.library_page(&f, 10, 0).unwrap()
        };
        let p = page(LibraryTab::History, None, "");
        assert_eq!(p.total, 4);
        assert_eq!(p.items[0].id, ids[3], "newest first");
        assert_eq!(page(LibraryTab::All, None, "world").total, 3);
        assert_eq!(page(LibraryTab::History, None, "world").total, 2);
        assert_eq!(page(LibraryTab::All, Some(TypeFilter::Link), "").total, 1);
        assert_eq!(page(LibraryTab::All, Some(TypeFilter::Color), "").total, 1);
        assert_eq!(page(LibraryTab::All, Some(TypeFilter::Code), "").items[0].id, ids[1]);
        assert_eq!(page(LibraryTab::All, Some(TypeFilter::Text), "").total, 3);
        assert_eq!(page(LibraryTab::Favorites, None, "").items[0].id, ids[2]);
        assert_eq!(page(LibraryTab::QuickSend, None, "wo").total, 1);
        assert_eq!(page(LibraryTab::Category("c1".into()), None, "").items[0].id, ids[0]);
        let f = LibraryFilter { tab: LibraryTab::All, ..Default::default() };
        let second = store.library_page(&f, 2, 2).unwrap();
        assert_eq!((second.total, second.items.len()), (5, 2));
        assert_eq!(second.items[0].id, ids[2]);
    }

    #[test]
    fn present_types_per_tab_matches_sqlite_and_fake() {
        use crate::fake::FakeStore;

        let dir = tempfile::tempdir().unwrap();
        let sqlite = SqliteStore::open_in_memory(dir.path()).unwrap();
        let fake = FakeStore::new();

        let setup = |store: &dyn ItemStore| {
            store
                .upsert_category(Category {
                    id: "c-code".into(),
                    name: "CodeOnly".into(),
                    position: 0,
                    color: None,
                })
                .unwrap();
            store
                .upsert_category(Category {
                    id: "c-media".into(),
                    name: "Media".into(),
                    position: 1,
                    color: None,
                })
                .unwrap();
            store
                .upsert_category(Category {
                    id: "c-empty".into(),
                    name: "Empty".into(),
                    position: 2,
                    color: None,
                })
                .unwrap();

            // History (Clipboard): plain text, link, color, video
            let t = store
                .insert(NewItem::from_text(
                    Lane::Clipboard,
                    "just plain notes",
                    Origin::pc(None),
                    10,
                ))
                .unwrap();
            let l = store
                .insert(NewItem::from_text(
                    Lane::Clipboard,
                    "https://example.com",
                    Origin::pc(None),
                    20,
                ))
                .unwrap();
            let col = store
                .insert(NewItem::from_text(
                    Lane::Clipboard,
                    "#0080ff",
                    Origin::pc(None),
                    30,
                ))
                .unwrap();
            let vid = store
                .insert(NewItem::from_file(
                    Lane::Clipboard,
                    "clip.mp4",
                    1234,
                    "video/mp4",
                    None,
                    Origin::pc(None),
                    40,
                ))
                .unwrap();
            // Code item in category c-code.
            let code_item = store
                .insert(
                    NewItem::from_text(
                        Lane::Clipboard,
                        "fn main() {\n    println!(\"hi\");\n}",
                        Origin::pc(None),
                        50,
                    )
                    .in_category(Some("c-code".into())),
                )
                .unwrap();
            // Quick Send: file + code only (no link, no color, no image)
            let qs_file = store
                .insert(NewItem::from_file(
                    Lane::QuickSend,
                    "doc.pdf",
                    2048,
                    "application/pdf",
                    None,
                    Origin::device("Pixel 8"),
                    60,
                ))
                .unwrap();
            let _qs_code = store
                .insert(NewItem::from_text(
                    Lane::QuickSend,
                    "cargo test --workspace",
                    Origin::device("Pixel 8"),
                    70,
                ))
                .unwrap();

            store.set_favorite(&l.id, true).unwrap();
            store.set_favorite(&col.id, true).unwrap();
            store.set_category(&vid.id, Some("c-media".into())).unwrap();
            let _ = (t, code_item, qs_file);
        };

        setup(&sqlite);
        setup(&fake);

        let tabs = [
            (
                LibraryTab::History,
                vec![
                    TypeFilter::Text,
                    TypeFilter::Link,
                    TypeFilter::Video,
                    TypeFilter::Color,
                    TypeFilter::Code,
                ],
            ),
            (
                LibraryTab::QuickSend,
                vec![TypeFilter::Text, TypeFilter::File, TypeFilter::Code],
            ),
            (
                LibraryTab::Favorites,
                vec![TypeFilter::Link, TypeFilter::Color],
            ),
            (
                LibraryTab::Category("c-code".into()),
                vec![TypeFilter::Text, TypeFilter::Code],
            ),
            (
                LibraryTab::Category("c-media".into()),
                vec![TypeFilter::Video],
            ),
            (LibraryTab::Category("c-empty".into()), vec![]),
        ];

        for (tab, expected) in tabs {
            assert_eq!(
                sqlite.try_present_types(&tab).unwrap(),
                expected,
                "sqlite mismatch for {tab:?}"
            );
            assert_eq!(
                fake.try_present_types(&tab).unwrap(),
                expected,
                "fake mismatch for {tab:?}"
            );
        }

        // Legacy rows with is_code = NULL are backfilled on demand before presence is reported.
        sqlite
            .lock()
            .execute("UPDATE items SET is_code = NULL", [])
            .unwrap();
        assert_eq!(
            sqlite
                .present_types(&LibraryTab::Category("c-code".into()))
                .unwrap(),
            vec![TypeFilter::Text, TypeFilter::Code]
        );
    }

    #[test]
    fn present_types_cost_benchmark_500_and_5000() {
        use std::time::Instant;

        for total in [500usize, 5_000usize] {
            let dir = tempfile::tempdir().unwrap();
            let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
            store
                .upsert_category(Category {
                    id: "c1".into(),
                    name: "Work".into(),
                    position: 0,
                    color: None,
                })
                .unwrap();

            // Populate via raw transaction for fast test setup with realistic schema/FTS rows.
            {
                let mut conn = store.lock();
                let tx = conn.transaction().unwrap();
                let mut st = tx
                    .prepare(
                        "INSERT INTO items (
                            id, kind, lane, ptype, text, file_path, file_name, file_size, mime,
                            origin_device, created_at, favorite, category, search_body, is_code
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pc', ?10, ?11, ?12, ?13, ?14)",
                    )
                    .unwrap();
                for i in 0..total {
                    let id = format!("bench-{i}");
                    let lane = if i % 10 == 0 { "quick_send" } else { "clipboard" };
                    let fav = i32::from(i % 25 == 0);
                    let cat = if i % 7 == 0 { Some("c1") } else { None };
                    let (kind, ptype, text, fp, fnm, fsz, mime, is_code) = match i % 6 {
                        0 => ("text", "text", Some(format!("Plain note number {i}")), None, None, None, None, 0),
                        1 => ("text", "text", Some(format!("fn item_{i}() {{ return {i}; }}")), None, None, None, None, 1),
                        2 => ("link", "url", Some(format!("https://example.com/page/{i}")), None, None, None, None, 0),
                        3 => ("color", "hex", Some(format!("#{:06X}", (i * 997) & 0xFFFFFF)), None, None, None, None, 0),
                        4 => ("image", "file", None, Some(format!("img_{i}.png")), Some(format!("img_{i}.png")), Some(65536i64), Some("image/png"), 0),
                        _ => ("file", "file", None, Some(format!("doc_{i}.pdf")), Some(format!("doc_{i}.pdf")), Some(12345i64), Some("application/pdf"), 0),
                    };
                    let body = text.as_deref().or(fnm.as_deref()).unwrap_or("").to_lowercase();
                    st.execute(rusqlite::params![
                        id, kind, lane, ptype, text, fp, fnm, fsz, mime, i as i64, fav, cat, body, is_code
                    ])
                    .unwrap();
                }
                drop(st);
                tx.commit().unwrap();
            }

            let sqlite_mem = || -> i64 {
                unsafe { rusqlite::ffi::sqlite3_memory_used() }
            };

            let mem_before = sqlite_mem();
            // Cold query (first run)
            let t0 = Instant::now();
            let cold = store.present_types(&LibraryTab::History).unwrap();
            let cold_us = t0.elapsed().as_micros();
            assert_eq!(cold.len(), 6);

            // Warm average over 100 runs across tabs
            let runs = 100u32;
            let t1 = Instant::now();
            for _ in 0..runs {
                let _ = store.present_types(&LibraryTab::History).unwrap();
            }
            let hist_avg_us = t1.elapsed().as_micros() as f64 / runs as f64;

            let t2 = Instant::now();
            for _ in 0..runs {
                let _ = store.present_types(&LibraryTab::Category("c1".into())).unwrap();
            }
            let cat_avg_us = t2.elapsed().as_micros() as f64 / runs as f64;

            let t3 = Instant::now();
            for _ in 0..runs {
                let _ = store.present_types(&LibraryTab::QuickSend).unwrap();
            }
            let qs_avg_us = t3.elapsed().as_micros() as f64 / runs as f64;

            let mem_after = sqlite_mem();
            let mem_delta = mem_after - mem_before;
            eprintln!(
                "BENCH present_types ({total} items): cold={cold_us}us, history_avg={hist_avg_us:.1}us, cat_avg={cat_avg_us:.1}us, qs_avg={qs_avg_us:.1}us, sqlite_mem_before={mem_before}B, after={mem_after}B, delta={mem_delta}B"
            );
        }
    }
}
