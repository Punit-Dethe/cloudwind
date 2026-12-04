//! Library queries (WP-D1): combined tab + type + search paging, and deleting a category.
//! Kept apart from the core store so other work on `mod.rs` does not collide with it.

use rusqlite::{params_from_iter, types::Value};

use super::{fts_phrase, row_to_item, DbResult, SqliteStore, COLS, FTS_MIN_CHARS, ORDER_NEWEST};
use crate::{
    error::{Result, ShelfError},
    library::{looks_like_code, LibraryFilter, LibraryPage, LibraryTab, TypeFilter},
    model::{CategoryId, Payload},
    store::ShelfEvent,
};

impl SqliteStore {
    /// Newest-first page of items matching `filter`, plus the total number of matches.
    pub fn library_page(&self, filter: &LibraryFilter, limit: usize, offset: usize) -> Result<LibraryPage> {
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<Value> = Vec::new();
        match &filter.tab {
            LibraryTab::History => clauses.push("lane = 'clipboard'".into()),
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
        let conn = self.lock();

        if filter.kind == Some(TypeFilter::Code) {
            // The code check is a Rust heuristic: filter every text candidate, then page.
            let sql = format!("SELECT {COLS} FROM items {filter_sql} {ORDER_NEWEST}");
            let mut st = conn.prepare(&sql).db()?;
            let all: Vec<_> = st
                .query_map(params_from_iter(args.iter()), row_to_item)
                .db()?
                .filter_map(|r| r.ok())
                .filter(|it| matches!(&it.payload, Payload::Text(t) if looks_like_code(t)))
                .collect();
            let total = all.len();
            let items = all.into_iter().skip(offset).take(limit).collect();
            return Ok(LibraryPage { total, items });
        }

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
        let items = st
            .query_map(params_from_iter(args.iter()), row_to_item)
            .db()?
            .filter_map(|r| r.ok())
            .collect();
        Ok(LibraryPage { total: total.max(0) as usize, items })
    }

    /// Delete a category. Its items stay and become uncategorized (they keep their lane and
    /// favorite flag). Emits `Changed` for each item and `CountsChanged`.
    pub fn delete_category(&self, id: &CategoryId) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().db()?;
        let moved: Vec<String> = {
            let mut st = tx.prepare("SELECT id FROM items WHERE category = ?1").db()?;
            let rows = st.query_map([&id.0], |r| r.get(0)).db()?;
            rows.filter_map(|r| r.ok()).collect()
        };
        tx.execute("UPDATE items SET category = NULL WHERE category = ?1", [&id.0])
            .db()?;
        let removed = tx.execute("DELETE FROM categories WHERE id = ?1", [&id.0]).db()?;
        if removed == 0 {
            return Err(ShelfError::CategoryNotFound(id.0.clone()));
        }
        tx.commit().db()?;
        self.emit(
            moved
                .into_iter()
                .map(|i| ShelfEvent::Changed(crate::model::ItemId(i)))
                .chain([ShelfEvent::CountsChanged]),
        );
        Ok(())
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

        store.delete_category(&"c1".into()).unwrap();
        assert!(store.categories().is_empty());
        assert_eq!(store.get(&ids[0]).unwrap().category, None);
        assert!(store.delete_category(&"c1".into()).is_err());
    }
}
