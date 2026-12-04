package dev.cloudwind.app

import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfCategoryNotFound
import dev.cloudwind.core.ShelfCategoryPrivate
import dev.cloudwind.core.ShelfChanges
import dev.cloudwind.core.ShelfDeleted
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync
import java.io.File
import java.io.IOException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Ignore
import org.junit.Test

class ShelfMirrorLogicTest {
    private fun cat(id: String, name: String, order: Int = 0) =
        ShelfCategory(id = id, name = name, color = "#0A84FF", order = order, updated = 1000L)

    private fun item(
        id: String,
        catId: String,
        kind: String = ShelfSync.KIND_TEXT,
        text: String? = "hello",
        fav: Boolean = false,
    ) = ShelfItem(
        id = id,
        category = catId,
        kind = kind,
        text = text,
        size = text?.length?.toLong() ?: 0L,
        favorite = fav,
        created = 2000L,
        updated = 2000L,
    )

    @Test
    fun full_replace_clears_old_mirror_and_persists_cursor() {
        val initial = ShelfMirrorState(
            cursor = "c-old",
            categories = mapOf("old-cat" to cat("old-cat", "Old")),
            items = mapOf("old-item" to item("old-item", "old-cat")),
        )
        val snapshot = ShelfChanges(
            v = 1,
            cursor = "c-10",
            full = true,
            more = false,
            categories = listOf(cat("c1", "Assets")),
            items = listOf(item("i1", "c1", text = "fresh")),
        )
        val next = ShelfMirrorEngine.applyChanges(initial, snapshot)
        assertEquals("c-10", next.cursor)
        assertEquals(setOf("c1"), next.categories.keys)
        assertEquals(setOf("i1"), next.items.keys)
    }

    @Test
    fun incremental_changes_apply_upserts_and_cascade_deleted_categories() {
        val initial = ShelfMirrorState(
            cursor = "c-10",
            categories = mapOf("c1" to cat("c1", "Assets"), "c2" to cat("c2", "PrivateSoon")),
            items = mapOf(
                "i1" to item("i1", "c1", text = "keep"),
                "i2" to item("i2", "c1", text = "remove-me"),
                "i3" to item("i3", "c2", text = "became-private"),
            ),
        )
        val delta = ShelfChanges(
            v = 1,
            cursor = "c-11",
            full = false,
            more = true,
            categories = listOf(cat("c3", "Links")),
            items = listOf(item("i1", "c1", text = "updated", fav = true), item("i4", "c3", kind = ShelfSync.KIND_LINK, text = "https://a.com")),
            deleted = ShelfDeleted(categories = listOf("c2"), items = listOf("i2")),
        )
        val next = ShelfMirrorEngine.applyChanges(initial, delta)
        assertEquals("c-11", next.cursor)
        assertEquals(setOf("c1", "c3"), next.categories.keys)
        assertEquals(setOf("i1", "i4"), next.items.keys)
        assertTrue(next.items["i1"]!!.favorite)
        assertNull(next.items["i2"])
        assertNull("item in deleted/private category must disappear", next.items["i3"])
    }

    @Test
    fun optimistic_ops_overlay_adds_updates_and_deletes_before_sync() {
        val mirror = ShelfMirrorState(
            cursor = "c-1",
            categories = mapOf("c1" to cat("c1", "Notes")),
            items = mapOf("i1" to item("i1", "c1", text = "original", fav = false)),
        )
        val tempCat = PendingShelfOp.pendingId("cat-uuid")
        val ops = listOf(
            PendingShelfOp.CreateCategory(1L, "cat-uuid", "Ideas", "#30D158", 5000L),
            PendingShelfOp.AddTextItem(2L, "item-uuid", tempCat, ShelfSync.KIND_COLOR, "#9DDB46", 5001L),
            PendingShelfOp.UpdateItem(3L, "i1", favorite = true, categoryId = tempCat, createdAt = 5002L),
        )
        val effective = ShelfMirrorEngine.withOptimisticOps(mirror, ops)
        assertTrue(tempCat in effective.categories)
        assertEquals("Ideas", effective.categories[tempCat]!!.name)
        val added = effective.items[PendingShelfOp.pendingId("item-uuid")]!!
        assertEquals(ShelfSync.KIND_COLOR, added.kind)
        assertEquals("#9DDB46", added.color)
        assertEquals(tempCat, effective.items["i1"]!!.category)
        assertTrue(effective.items["i1"]!!.favorite)
    }

    @Test
    fun pending_op_replayer_reuses_client_id_on_retry_and_remaps_offline_category_ids() {
        val store = FakeOpStore()
        val tempCatId = PendingShelfOp.pendingId("uuid-cat-1")
        store.enqueue(PendingShelfOp.CreateCategory(1L, "uuid-cat-1", "Snippets", "#FF9F0A", 100L))
        store.enqueue(PendingShelfOp.AddTextItem(2L, "uuid-item-1", tempCatId, ShelfSync.KIND_TEXT, "hello", 101L))
        store.enqueue(PendingShelfOp.UpdateItem(3L, PendingShelfOp.pendingId("uuid-item-1"), favorite = true, categoryId = null, createdAt = 102L))

        val seenClientIds = mutableListOf<String>()
        var failFirstAdd = true
        val transport = object : ShelfOpTransport {
            override fun createCategory(clientId: String, name: String, color: String?): ShelfCategory {
                seenClientIds += "cat:$clientId"
                return ShelfCategory("srv-cat-99", name, color, 0, 200L)
            }
            override fun addTextItem(clientId: String, categoryId: String, kind: String, text: String): ShelfItem {
                seenClientIds += "item:$clientId:$categoryId"
                if (failFirstAdd) {
                    failFirstAdd = false
                    throw IOException("temporary wifi drop")
                }
                return ShelfItem("srv-item-77", categoryId, kind, text = text, size = text.length.toLong(), created = 201L, updated = 201L)
            }
            override fun addFileItem(clientId: String, categoryId: String, kind: String, name: String, mime: String, size: Long, file: File): ShelfItem =
                error("unused")
            override fun updateItem(id: String, favorite: Boolean?, categoryId: String?): ShelfItem {
                val base = store.items[id] ?: error("missing $id")
                return base.copy(favorite = favorite ?: base.favorite, category = categoryId ?: base.category)
            }
            override fun deleteItem(id: String) = true
            override fun updateCategory(id: String, name: String?, color: String?) = error("unused")
            override fun deleteCategory(id: String) = true
        }

        // Pass 1: CreateCategory succeeds (remapping tempCatId -> srv-cat-99), AddTextItem hits transient IO error.
        val first = ShelfOpReplayer.replayAll(store, transport)
        assertTrue(first.stoppedByNetwork)
        assertEquals(1, first.applied)
        assertEquals(2, first.remaining)
        assertTrue("srv-cat-99" in store.categories)

        // Pass 2: Retries AddTextItem with the EXACT same client_id and remapped srv-cat-99, then replays UpdateItem on srv-item-77.
        val second = ShelfOpReplayer.replayAll(store, transport)
        assertFalse(second.stoppedByNetwork)
        assertEquals(2, second.applied)
        assertEquals(0, second.remaining)
        assertEquals(
            listOf("cat:uuid-cat-1", "item:uuid-item-1:srv-cat-99", "item:uuid-item-1:srv-cat-99"),
            seenClientIds,
        )
        assertTrue(store.items["srv-item-77"]!!.favorite)
    }

    @Test
    fun private_or_missing_category_drops_op_without_blocking_later_ops() {
        val store = FakeOpStore()
        store.enqueue(PendingShelfOp.AddTextItem(1L, "cid-priv", "priv-cat", ShelfSync.KIND_TEXT, "secret", 10L))
        store.enqueue(PendingShelfOp.AddTextItem(2L, "cid-miss", "gone-cat", ShelfSync.KIND_TEXT, "missing", 11L))
        store.enqueue(PendingShelfOp.AddTextItem(3L, "cid-ok", "shared-cat", ShelfSync.KIND_TEXT, "kept", 12L))

        val transport = object : ShelfOpTransport {
            override fun addTextItem(clientId: String, categoryId: String, kind: String, text: String): ShelfItem = when (categoryId) {
                "priv-cat" -> throw ShelfCategoryPrivate()
                "gone-cat" -> throw ShelfCategoryNotFound()
                else -> item("srv-ok", categoryId, kind, text)
            }
            override fun addFileItem(clientId: String, categoryId: String, kind: String, name: String, mime: String, size: Long, file: File): ShelfItem = error("unused")
            override fun updateItem(id: String, favorite: Boolean?, categoryId: String?) = error("unused")
            override fun deleteItem(id: String) = true
            override fun createCategory(clientId: String, name: String, color: String?) = error("unused")
            override fun updateCategory(id: String, name: String?, color: String?) = error("unused")
            override fun deleteCategory(id: String) = true
        }

        val summary = ShelfOpReplayer.replayAll(store, transport)
        assertEquals(1, summary.applied)
        assertEquals(2, summary.dropped)
        assertEquals(0, summary.remaining)
        assertTrue("srv-ok" in store.items)
    }

    @Test
    fun polling_backoff_respects_older_pc_404_and_never_busy_loops() {
        val s = 1000L
        assertEquals(0L, ShelfPolling.nextDelayMs(ShelfSyncManager.Outcome.Synced(1, true, 0, 0), 0L, 100L))
        assertEquals(3 * s, ShelfPolling.nextDelayMs(ShelfSyncManager.Outcome.Synced(1, false, 0, 0), 0L, 100L))
        assertEquals(0L, ShelfPolling.nextDelayMs(ShelfSyncManager.Outcome.Synced(1, false, 0, 0), 0L, 25 * s))
        assertEquals(10 * 60 * s, ShelfPolling.nextDelayMs(ShelfSyncManager.Outcome.Unsupported, 0L, 0L))
        assertEquals(20 * s, ShelfPolling.nextDelayMs(ShelfSyncManager.Outcome.PcNotFound, 10 * s, 0L))
        assertEquals(120 * s, ShelfPolling.nextDelayMs(ShelfSyncManager.Outcome.PcNotFound, 100 * s, 0L))
        assertEquals(0L, ShelfPolling.nextDelayMs(ShelfSyncManager.Outcome.Revoked, 10 * s, 0L))
    }

    @Test
    fun replay_stops_on_revoked_without_dropping_local_ops() {
        val store = FakeOpStore()
        store.enqueue(PendingShelfOp.AddTextItem(1L, "cid-keep", "shared-cat", ShelfSync.KIND_TEXT, "keep me", 10L))
        val transport = object : ShelfOpTransport {
            override fun addTextItem(clientId: String, categoryId: String, kind: String, text: String): ShelfItem =
                throw dev.cloudwind.core.LanRevoked()
            override fun addFileItem(clientId: String, categoryId: String, kind: String, name: String, mime: String, size: Long, file: File): ShelfItem = error("unused")
            override fun updateItem(id: String, favorite: Boolean?, categoryId: String?) = error("unused")
            override fun deleteItem(id: String) = true
            override fun createCategory(clientId: String, name: String, color: String?) = error("unused")
            override fun updateCategory(id: String, name: String?, color: String?) = error("unused")
            override fun deleteCategory(id: String) = true
        }
        val summary = ShelfOpReplayer.replayAll(store, transport)
        assertTrue(summary.revoked)
        assertEquals(0, summary.applied)
        assertEquals(0, summary.dropped)
        assertEquals(1, summary.remaining)
        assertEquals(1, store.listPendingOps().size)
    }

    @Test
    fun search_and_fts_query_formatting() {
        val it = ShelfItem("1", "c1", ShelfSync.KIND_LINK, text = "https://revone.app/docs", title = "Revone macOS Revenue", url = "https://revone.app/docs", source = "Google Chrome")
        assertTrue(ShelfMirrorEngine.matchesQuery(it, "revone chrome"))
        assertFalse(ShelfMirrorEngine.matchesQuery(it, "revone firefox"))
        assertEquals("revone* docs*", ShelfMirrorEngine.ftsQuery("  revone, \"docs\"! "))
        assertNull(ShelfMirrorEngine.ftsQuery("   !!!   "))
    }

    /**
     * Regression (audit P0): when the PC rejects a queued upload with HTTP 413 (`too_large`),
     * `ShelfSync.addShelfFileItem` throws a generic `IOException("PC replied HTTP 413")`, which
     * `ShelfOpReplayer.replayAll` treats as a transient network error (`stoppedByNetwork = true`)
     * without quarantining/dropping the unrecoverable op—permanently jamming the FIFO queue for
     * every subsequent valid edit.
     */
    @Ignore("AUDIT P0: HTTP 413/400/500 mapped to IOException permanently wedges ShelfOpReplayer FIFO queue")
    @Test
    fun audit_http_413_too_large_does_not_permanently_jam_subsequent_pending_ops() {
        val store = FakeOpStore()
        val staged = File.createTempFile("cw-oversize-", ".bin")
        staged.writeBytes(ByteArray(16))
        try {
            store.enqueue(
                PendingShelfOp.AddFileItem(
                    opId = 1L,
                    clientId = "cid-big",
                    categoryId = "shared-cat",
                    kind = ShelfSync.KIND_FILE,
                    name = "huge.zip",
                    mime = "application/zip",
                    size = 100L * 1024L * 1024L,
                    stagedPath = staged.absolutePath,
                    createdAt = 10L,
                ),
            )
            store.enqueue(
                PendingShelfOp.AddTextItem(2L, "cid-ok", "shared-cat", ShelfSync.KIND_TEXT, "must still sync", 11L),
            )

            val transport = object : ShelfOpTransport {
                override fun addTextItem(clientId: String, categoryId: String, kind: String, text: String): ShelfItem =
                    item("srv-ok", categoryId, kind, text)
                override fun addFileItem(clientId: String, categoryId: String, kind: String, name: String, mime: String, size: Long, file: File): ShelfItem =
                    throw IOException("PC replied HTTP 413")
                override fun updateItem(id: String, favorite: Boolean?, categoryId: String?) = error("unused")
                override fun deleteItem(id: String) = true
                override fun createCategory(clientId: String, name: String, color: String?) = error("unused")
                override fun updateCategory(id: String, name: String?, color: String?) = error("unused")
                override fun deleteCategory(id: String) = true
            }

            val summary = ShelfOpReplayer.replayAll(store, transport)
            assertEquals("Valid ops queued after a 413 must still replay", 1, summary.applied)
            assertEquals("Oversized 413 op must not remain stuck at head of queue", 0, summary.remaining)
            assertTrue("srv-ok" in store.items)
        } finally {
            staged.delete()
        }
    }

    private class FakeOpStore : ShelfOpStore {
        private val ops = mutableListOf<PendingShelfOp>()
        val categories = LinkedHashMap<String, ShelfCategory>()
        val items = LinkedHashMap<String, ShelfItem>()

        fun enqueue(op: PendingShelfOp) { ops += op }
        override fun listPendingOps(): List<PendingShelfOp> = ops.toList()
        override fun removePendingOp(opId: Long) { ops.removeAll { it.opId == opId } }

        override fun remapPendingCategory(oldCategoryId: String, newCategoryId: String) {
            for (i in ops.indices) {
                ops[i] = when (val op = ops[i]) {
                    is PendingShelfOp.AddTextItem -> if (op.categoryId == oldCategoryId) op.copy(categoryId = newCategoryId) else op
                    is PendingShelfOp.AddFileItem -> if (op.categoryId == oldCategoryId) op.copy(categoryId = newCategoryId) else op
                    is PendingShelfOp.UpdateItem -> if (op.categoryId == oldCategoryId) op.copy(categoryId = newCategoryId) else op
                    is PendingShelfOp.UpdateCategory -> if (op.categoryId == oldCategoryId) op.copy(categoryId = newCategoryId) else op
                    is PendingShelfOp.DeleteCategory -> if (op.categoryId == oldCategoryId) op.copy(categoryId = newCategoryId) else op
                    else -> op
                }
            }
        }

        override fun remapPendingItem(oldItemId: String, newItemId: String) {
            for (i in ops.indices) {
                ops[i] = when (val op = ops[i]) {
                    is PendingShelfOp.UpdateItem -> if (op.itemId == oldItemId) op.copy(itemId = newItemId) else op
                    is PendingShelfOp.DeleteItem -> if (op.itemId == oldItemId) op.copy(itemId = newItemId) else op
                    else -> op
                }
            }
        }

        override fun upsertCategory(cat: ShelfCategory) { categories[cat.id] = cat }
        override fun upsertItem(item: ShelfItem) { items[item.id] = item }
        override fun deleteItemLocal(id: String) { items.remove(id) }
        override fun deleteCategoryLocal(id: String) { categories.remove(id); items.entries.removeAll { it.value.category == id } }
    }
}
