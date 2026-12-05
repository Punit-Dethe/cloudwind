//! Library queries (WP-D1): combined tab + type + search paging.
//! Kept apart from the core store so other work on `mod.rs` does not collide with it.

use rusqlite::{params, params_from_iter, types::Value};

use super::{
    collect_decoded, fts_phrase, row_to_item, DbResult, SqliteStore, COLS, FTS_MIN_CHARS,
    ORDER_NEWEST,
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

    /// Newest-first page of items matching `filter`, plus the total number of matches.
    pub fn library_page(&self, filter: &LibraryFilter, limit: usize, offset: usize) -> Result<LibraryPage> {
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<Value> = Vec::new();
        match &filter.tab {
            LibraryTab::History => {
                clauses.push("lane = 'clipboard' AND hidden_from_history = 0".into())
            }
            LibraryTab::QuickSend => clauses.push("lane = 'quick_send'".into()),
            LibraryTab::Favorites => clauses.push("favorite = 1".into()),
            LibraryTab::All => {}
            LibraryTab::Category(c) => {
                args.push(Value::Text(c.0.clone()));
                clauses.push(format!("category = ?{}", args.len()));
            }
        }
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
            .upsert_category(Category { id: "c1".into(), name: "Work".into(), position: 0 })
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
}
