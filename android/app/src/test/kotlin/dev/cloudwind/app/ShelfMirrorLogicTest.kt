package dev.cloudwind.app

import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfCategoryNotFound
import dev.cloudwind.core.ShelfCategoryPrivate
import dev.cloudwind.core.ShelfChanges
import dev.cloudwind.core.ShelfDeleted
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfOpPermanentError
import dev.cloudwind.core.ShelfOpTransientError
import dev.cloudwind.core.ShelfSync
import java.io.File
import java.io.IOException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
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
    fun private_or_missing_category_quarantines_adds_without_deleting_files_or_blocking_later_ops() {
        val store = FakeOpStore()
        val staged = File.createTempFile("cw-quarantine-", ".bin")
        staged.writeBytes(byteArrayOf(1, 2, 3, 4))
        try {
            store.enqueue(PendingShelfOp.AddTextItem(1L, "cid-priv", "priv-cat", ShelfSync.KIND_TEXT, "secret", 10L))
            store.enqueue(
                PendingShelfOp.AddFileItem(
                    opId = 2L,
                    clientId = "cid-miss-file",
                    categoryId = "gone-cat",
                    kind = ShelfSync.KIND_FILE,
                    name = "photo.jpg",
                    mime = "image/jpeg",
                    size = 4L,
                    stagedPath = staged.absolutePath,
                    createdAt = 11L,
                ),
            )
            store.enqueue(PendingShelfOp.AddTextItem(3L, "cid-ok", "shared-cat", ShelfSync.KIND_TEXT, "kept", 12L))

            val transport = object : ShelfOpTransport {
                override fun addTextItem(clientId: String, categoryId: String, kind: String, text: String): ShelfItem = when (categoryId) {
                    "priv-cat" -> throw ShelfCategoryPrivate()
                    "gone-cat" -> throw ShelfCategoryNotFound()
                    else -> item("srv-ok", categoryId, kind, text)
                }
                override fun addFileItem(clientId: String, categoryId: String, kind: String, name: String, mime: String, size: Long, file: File): ShelfItem =
                    throw ShelfCategoryNotFound()
                override fun updateItem(id: String, favorite: Boolean?, categoryId: String?) = error("unused")
                override fun deleteItem(id: String) = true
                override fun createCategory(clientId: String, name: String, color: String?) = error("unused")
                override fun updateCategory(id: String, name: String?, color: String?) = error("unused")
                override fun deleteCategory(id: String) = true
            }

            val summary = ShelfOpReplayer.replayAll(store, transport)
            assertEquals(1, summary.applied)
            assertEquals(0, summary.dropped)
            assertEquals(2, summary.quarantined)
            assertEquals(0, summary.remaining)
            assertTrue("srv-ok" in store.items)
            assertEquals(2, store.listQuarantinedOps().size)
            assertTrue(store.listQuarantinedOps().all { it.reason == QuarantineReason.CATEGORY_UNAVAILABLE })
            assertTrue("Staged file must NOT be silently deleted on 404 category", staged.exists())
        } finally {
            staged.delete()
        }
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
     * Regression (audit P0-1): when the PC rejects a queued upload with HTTP 413 (`too_large`),
     * `ShelfOpReplayer.replayAll` must quarantine the oversized op (preserving its staged file)
     * and continue replaying subsequent valid ops without wedging the FIFO queue.
     */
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
            assertEquals(1, summary.quarantined)
            assertEquals(QuarantineReason.TOO_LARGE, store.listQuarantinedOps().single().reason)
            assertTrue("Staged file stays available for Quick Send", staged.exists())
            assertTrue("srv-ok" in store.items)
        } finally {
            staged.delete()
        }
    }

    @Test
    fun permanent_400_and_422_quarantine_while_transient_408_429_5xx_retry_and_cap_5xx() {
        val store = FakeOpStore()
        store.enqueue(PendingShelfOp.AddTextItem(1L, "c-400", "cat1", ShelfSync.KIND_TEXT, "bad", 10L))
        store.enqueue(PendingShelfOp.AddTextItem(2L, "c-422", "cat1", ShelfSync.KIND_TEXT, "unproc", 11L))
        store.enqueue(PendingShelfOp.AddTextItem(3L, "c-429", "cat1", ShelfSync.KIND_TEXT, "rate", 12L))
        store.enqueue(PendingShelfOp.AddTextItem(4L, "c-500", "cat1", ShelfSync.KIND_TEXT, "boom", 13L))
        store.enqueue(PendingShelfOp.AddTextItem(5L, "c-ok", "cat1", ShelfSync.KIND_TEXT, "ok", 14L))

        var rateLimitOnce = true
        val transport = object : ShelfOpTransport {
            override fun addTextItem(clientId: String, categoryId: String, kind: String, text: String): ShelfItem = when (clientId) {
                "c-400" -> throw ShelfOpPermanentError(400, "bad_request")
                "c-422" -> throw ShelfOpPermanentError(422, "unprocessable")
                "c-429" -> if (rateLimitOnce) {
                    rateLimitOnce = false
                    throw ShelfOpTransientError(429)
                } else {
                    item("srv-429", categoryId, kind, text)
                }
                "c-500" -> throw ShelfOpTransientError(500)
                else -> item("srv-ok", categoryId, kind, text)
            }
            override fun addFileItem(clientId: String, categoryId: String, kind: String, name: String, mime: String, size: Long, file: File): ShelfItem = error("unused")
            override fun updateItem(id: String, favorite: Boolean?, categoryId: String?) = error("unused")
            override fun deleteItem(id: String) = true
            override fun createCategory(clientId: String, name: String, color: String?) = error("unused")
            override fun updateCategory(id: String, name: String?, color: String?) = error("unused")
            override fun deleteCategory(id: String) = true
        }

        // Pass 1: 400 and 422 quarantine immediately, then 429 pauses as transient.
        val p1 = ShelfOpReplayer.replayAll(store, transport)
        assertTrue(p1.stoppedByNetwork)
        assertEquals(429, p1.transientStatus)
        assertEquals(2, p1.quarantined)
        assertEquals(3, p1.remaining)

        // Pass 2..5: c-429 succeeds, then c-500 hits 500 four times (retries < 5) and stops transiently.
        val p2 = ShelfOpReplayer.replayAll(store, transport)
        assertEquals(1, p2.applied)
        assertTrue(p2.stoppedByNetwork)
        assertEquals(500, p2.transientStatus)
        assertTrue("srv-429" in store.items)

        repeat(ShelfOpReplayer.MAX_SERVER_ERROR_RETRIES - 2) {
            val s = ShelfOpReplayer.replayAll(store, transport)
            assertTrue(s.stoppedByNetwork)
            assertEquals(500, s.transientStatus)
        }

        // 5th consecutive 500 quarantines c-500 and unblocks c-ok!
        val finalPass = ShelfOpReplayer.replayAll(store, transport)
        assertFalse(finalPass.stoppedByNetwork)
        assertEquals(1, finalPass.applied)
        assertEquals(1, finalPass.quarantined)
        assertEquals(0, finalPass.remaining)
        assertTrue("srv-ok" in store.items)
        assertEquals(3, store.listQuarantinedOps().size)
    }

    @Test
    fun retry_backoff_follows_1_3_10_30_60s_with_up_to_20_percent_jitter() {
        assertEquals(
            listOf(1_000L, 3_000L, 10_000L, 30_000L, 60_000L, 60_000L),
            (0..5).map { ShelfRetryBackoff.delayMs(it, jitterUnit = 0.0) },
        )
        assertEquals(
            listOf(1_200L, 3_600L, 12_000L, 36_000L, 72_000L, 72_000L),
            (0..5).map { ShelfRetryBackoff.delayMs(it, jitterUnit = 1.0) },
        )
    }

    @Test
    fun op_compactor_cancels_add_then_delete_and_merges_redundant_updates() {
        val staged = File.createTempFile("cw-compact-", ".bin")
        staged.writeBytes(byteArrayOf(9, 8, 7))
        try {
            val pendingItem = PendingShelfOp.pendingId("file-1")
            val pendingCat = PendingShelfOp.pendingId("cat-temp")
            val ops = listOf(
                PendingShelfOp.AddFileItem(1L, "file-1", "c1", ShelfSync.KIND_FILE, "a.bin", "application/octet-stream", 3L, staged.absolutePath, 10L),
                PendingShelfOp.UpdateItem(2L, pendingItem, favorite = true, categoryId = null, createdAt = 11L),
                PendingShelfOp.DeleteItem(3L, pendingItem, createdAt = 12L),
                PendingShelfOp.CreateCategory(4L, "cat-temp", "Draft", "#0A84FF", 13L),
                PendingShelfOp.UpdateCategory(5L, pendingCat, name = "Draft 2", color = null, createdAt = 14L),
                PendingShelfOp.AddTextItem(6L, "note-in-temp", pendingCat, ShelfSync.KIND_TEXT, "ephemeral", 15L),
                PendingShelfOp.DeleteCategory(7L, pendingCat, createdAt = 16L),
                PendingShelfOp.UpdateItem(8L, "srv-1", favorite = true, categoryId = null, createdAt = 17L),
                PendingShelfOp.UpdateItem(9L, "srv-1", favorite = null, categoryId = "c2", createdAt = 18L),
                PendingShelfOp.UpdateItem(10L, "srv-2", favorite = true, categoryId = null, createdAt = 19L),
                PendingShelfOp.DeleteItem(11L, "srv-2", createdAt = 20L),
            )
            val store = FakeOpStore()
            ops.forEach(store::enqueue)
            val calls = mutableListOf<String>()
            val transport = object : ShelfOpTransport {
                override fun addTextItem(clientId: String, categoryId: String, kind: String, text: String): ShelfItem = error("should be compacted")
                override fun addFileItem(clientId: String, categoryId: String, kind: String, name: String, mime: String, size: Long, file: File): ShelfItem = error("should be compacted")
                override fun updateItem(id: String, favorite: Boolean?, categoryId: String?): ShelfItem {
                    calls += "updateItem:$id:$favorite:$categoryId"
                    return item(id, categoryId ?: "c1", fav = favorite ?: false)
                }
                override fun deleteItem(id: String): Boolean {
                    calls += "deleteItem:$id"
                    return true
                }
                override fun createCategory(clientId: String, name: String, color: String?): ShelfCategory = error("should be compacted")
                override fun updateCategory(id: String, name: String?, color: String?): ShelfCategory = error("should be compacted")
                override fun deleteCategory(id: String) = error("should be compacted")
            }

            val summary = ShelfOpReplayer.replayAll(store, transport)
            assertEquals(2, summary.applied)
            assertEquals(0, summary.remaining)
            assertEquals(listOf("updateItem:srv-1:true:c2", "deleteItem:srv-2"), calls)
            assertFalse("Cancelled AddFileItem staged file must be deleted", staged.exists())
        } finally {
            staged.delete()
        }
    }

    @Test
    fun compaction_never_drops_an_op_enqueued_while_replay_is_compacting() {
        val store = FakeOpStore()
        store.enqueue(PendingShelfOp.UpdateItem(1L, "srv-1", favorite = true, categoryId = null, createdAt = 10L))
        store.enqueue(PendingShelfOp.UpdateItem(2L, "srv-1", favorite = false, categoryId = null, createdAt = 11L))
        // The share sheet adds a clip between the replayer reading the queue and writing the compaction back.
        store.afterNextList = {
            store.enqueue(PendingShelfOp.AddTextItem(3L, "cid-late", "cat1", ShelfSync.KIND_TEXT, "late", 12L))
        }
        val calls = mutableListOf<String>()
        val transport = object : ShelfOpTransport {
            override fun addTextItem(clientId: String, categoryId: String, kind: String, text: String): ShelfItem {
                calls += "add:$clientId"
                return item("srv-late", categoryId, kind, text)
            }
            override fun addFileItem(clientId: String, categoryId: String, kind: String, name: String, mime: String, size: Long, file: File): ShelfItem = error("unused")
            override fun updateItem(id: String, favorite: Boolean?, categoryId: String?): ShelfItem {
                calls += "update:$id:$favorite"
                return item(id, "c1", fav = favorite ?: false)
            }
            override fun deleteItem(id: String) = true
            override fun createCategory(clientId: String, name: String, color: String?) = error("unused")
            override fun updateCategory(id: String, name: String?, color: String?) = error("unused")
            override fun deleteCategory(id: String) = true
        }

        val summary = ShelfOpReplayer.replayAll(store, transport)

        assertEquals(listOf("update:srv-1:false", "add:cid-late"), calls)
        assertEquals(2, summary.applied)
        assertEquals(0, summary.remaining)
    }

    @Test
    fun share_to_category_enforces_50mb_file_limit() {
        val fiftyMb = 50L * 1024L * 1024L
        assertFalse(ShelfShareLimits.isFileTooLarge(fiftyMb))
        assertTrue(ShelfShareLimits.isFileTooLarge(fiftyMb + 1L))
        assertFalse(ShelfShareLimits.isTextTooLarge("a".repeat(1024 * 1024)))
        assertTrue(ShelfShareLimits.isTextTooLarge("a".repeat(1024 * 1024 + 1)))
    }

    @Test
    fun sync_now_status_surfaces_busy_and_actual_sync_outcomes() {
        assertEquals("Already syncing", SyncNowStatus.messageFor(ShelfSyncManager.Outcome.Busy, "Studio PC"))
        assertEquals("Synced 2 edit(s) with Studio PC", SyncNowStatus.messageFor(ShelfSyncManager.Outcome.Synced(1, true, 2, 0), "Studio PC"))
        assertEquals("Synced with Studio PC", SyncNowStatus.messageFor(ShelfSyncManager.Outcome.Synced(1, true, 0, 0), "Studio PC"))
        assertEquals("Up to date with Studio PC", SyncNowStatus.messageFor(ShelfSyncManager.Outcome.Synced(1, false, 0, 0), "Studio PC"))
        assertEquals("Connect to Wi-Fi to sync", SyncNowStatus.messageFor(ShelfSyncManager.Outcome.OffNetwork, "Studio PC"))
        assertEquals("Couldn't reach PC. Check it's on this Wi-Fi and its firewall allows Cloudwind.", SyncNowStatus.messageFor(ShelfSyncManager.Outcome.PcNotFound, ""))
    }

    @Test
    fun data_change_bus_increments_independently_for_shelf_outbox_and_backup() {
        val s0 = DataChangeBus.shelfVersion.value
        val o0 = DataChangeBus.outboxVersion.value
        val b0 = DataChangeBus.backupVersion.value

        DataChangeBus.notifyShelfChanged()
        assertEquals(s0 + 1L, DataChangeBus.shelfVersion.value)
        assertEquals(o0, DataChangeBus.outboxVersion.value)
        assertEquals(b0, DataChangeBus.backupVersion.value)

        DataChangeBus.notifyOutboxChanged()
        assertEquals(o0 + 1L, DataChangeBus.outboxVersion.value)

        DataChangeBus.notifyBackupChanged()
        assertEquals(b0 + 1L, DataChangeBus.backupVersion.value)
    }

    private class FakeOpStore : ShelfOpStore {
        private val ops = mutableListOf<PendingShelfOp>()
        private val quarantined = mutableListOf<QuarantinedShelfOp>()
        private val retryCounts = HashMap<Long, Int>()
        val categories = LinkedHashMap<String, ShelfCategory>()
        val items = LinkedHashMap<String, ShelfItem>()

        fun enqueue(op: PendingShelfOp) { ops += op }
        override fun listPendingOps(): List<PendingShelfOp> = ops.toList().also {
            afterNextList?.let { hook -> afterNextList = null; hook() }
        }
        override fun removePendingOp(opId: Long) { ops.removeAll { it.opId == opId } }
        override fun quarantinePendingOp(opId: Long, reason: QuarantineReason, error: String?) {
            val target = ops.firstOrNull { it.opId == opId } ?: return
            ops.removeAll { it.opId == opId }
            quarantined += QuarantinedShelfOp(target, reason, error)
        }
        override fun incrementOpRetry(opId: Long): Int {
            val next = (retryCounts[opId] ?: 0) + 1
            retryCounts[opId] = next
            return next
        }
        /** Same contract as ShelfDb: rewrite/delete only the rows in [original], by id, in place. */
        override fun replacePendingOps(original: List<PendingShelfOp>, compacted: List<PendingShelfOp>) {
            val keep = compacted.associateBy { it.opId }
            val originalIds = original.mapTo(HashSet()) { it.opId }
            val next = ops.mapNotNull { op -> if (op.opId in originalIds) keep[op.opId] else op }
            ops.clear()
            ops.addAll(next)
        }

        /** Runs [hook] once, right after the next [listPendingOps] (simulates a concurrent enqueue). */
        var afterNextList: (() -> Unit)? = null
        override fun listQuarantinedOps(): List<QuarantinedShelfOp> = quarantined.toList()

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
