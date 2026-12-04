package dev.cloudwind.app

import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.LanUnavailable
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfCategoryNotFound
import dev.cloudwind.core.ShelfCategoryPrivate
import dev.cloudwind.core.ShelfChanges
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfItemGone
import dev.cloudwind.core.ShelfSync
import java.io.File
import java.io.IOException

/**
 * Pure mirror state & pending-operation queue engine for the local clipboard shelf.
 * Zero Android dependencies so every edge case (full replace, deletes, cursor persistence,
 * optimistic overlay, offline replay & idempotency) is JVM unit-tested.
 */
data class ShelfMirrorState(
    val cursor: String? = null,
    val categories: Map<String, ShelfCategory> = emptyMap(),
    val items: Map<String, ShelfItem> = emptyMap(),
)

sealed interface PendingShelfOp {
    val opId: Long
    val createdAt: Long

    data class AddTextItem(
        override val opId: Long,
        val clientId: String,
        val categoryId: String,
        val kind: String,
        val text: String,
        override val createdAt: Long,
    ) : PendingShelfOp

    data class AddFileItem(
        override val opId: Long,
        val clientId: String,
        val categoryId: String,
        val kind: String,
        val name: String,
        val mime: String,
        val size: Long,
        val stagedPath: String,
        override val createdAt: Long,
    ) : PendingShelfOp

    data class UpdateItem(
        override val opId: Long,
        val itemId: String,
        val favorite: Boolean? = null,
        val categoryId: String? = null,
        override val createdAt: Long,
    ) : PendingShelfOp

    data class DeleteItem(
        override val opId: Long,
        val itemId: String,
        override val createdAt: Long,
    ) : PendingShelfOp

    data class CreateCategory(
        override val opId: Long,
        val clientId: String,
        val name: String,
        val color: String? = null,
        override val createdAt: Long,
    ) : PendingShelfOp

    data class UpdateCategory(
        override val opId: Long,
        val categoryId: String,
        val name: String? = null,
        val color: String? = null,
        override val createdAt: Long,
    ) : PendingShelfOp

    data class DeleteCategory(
        override val opId: Long,
        val categoryId: String,
        override val createdAt: Long,
    ) : PendingShelfOp

    companion object {
        const val PENDING_PREFIX = "pending:"
        fun pendingId(clientId: String): String = "$PENDING_PREFIX$clientId"
        fun isPendingId(id: String): Boolean = id.startsWith(PENDING_PREFIX)
    }
}

object ShelfMirrorEngine {
    /**
     * Applies one `/lan/v1/shelf/changes` payload onto [state].
     * - `full == true` replaces the entire local mirror with the snapshot.
     * - `full == false` removes deleted categories (and any items in them), removes deleted items,
     *   and upserts updated categories & items.
     */
    fun applyChanges(state: ShelfMirrorState, changes: ShelfChanges): ShelfMirrorState {
        val cats = if (changes.full) LinkedHashMap() else LinkedHashMap(state.categories)
        val items = if (changes.full) LinkedHashMap() else LinkedHashMap(state.items)

        if (changes.deleted.categories.isNotEmpty()) {
            val delCatSet = changes.deleted.categories.toHashSet()
            delCatSet.forEach { cats.remove(it) }
            items.entries.removeAll { it.value.category in delCatSet }
        }
        for (delItem in changes.deleted.items) {
            items.remove(delItem)
        }
        for (cat in changes.categories) {
            cats[cat.id] = cat
        }
        for (item in changes.items) {
            items[item.id] = item
        }
        val nextCursor = changes.cursor.ifBlank { state.cursor }
        return ShelfMirrorState(cursor = nextCursor, categories = cats, items = items)
    }

    /**
     * Overlays queued local edits onto the authoritative mirror so the UI feels instant even offline.
     * Once ops replay and the next `changes` response arrives, the pending ops are gone and the PC's
     * authoritative state cleanly takes over.
     */
    fun withOptimisticOps(mirror: ShelfMirrorState, ops: List<PendingShelfOp>): ShelfMirrorState {
        if (ops.isEmpty()) return mirror
        val cats = LinkedHashMap(mirror.categories)
        val items = LinkedHashMap(mirror.items)
        var maxOrder = cats.values.maxOfOrNull { it.order } ?: -1

        for (op in ops) {
            when (op) {
                is PendingShelfOp.CreateCategory -> {
                    val tempId = PendingShelfOp.pendingId(op.clientId)
                    if (tempId !in cats) {
                        maxOrder += 1
                        cats[tempId] = ShelfCategory(
                            id = tempId,
                            name = op.name,
                            color = op.color,
                            order = maxOrder,
                            updated = op.createdAt,
                        )
                    }
                }
                is PendingShelfOp.UpdateCategory -> {
                    val existing = cats[op.categoryId] ?: continue
                    cats[op.categoryId] = existing.copy(
                        name = op.name ?: existing.name,
                        color = op.color ?: existing.color,
                        updated = op.createdAt,
                    )
                }
                is PendingShelfOp.DeleteCategory -> {
                    cats.remove(op.categoryId)
                    items.entries.removeAll { it.value.category == op.categoryId }
                }
                is PendingShelfOp.AddTextItem -> {
                    val tempId = PendingShelfOp.pendingId(op.clientId)
                    val trimmed = op.text.trim()
                    items[tempId] = ShelfItem(
                        id = tempId,
                        category = op.categoryId,
                        kind = op.kind,
                        text = op.text,
                        title = if (op.kind == ShelfSync.KIND_LINK) extractHost(trimmed) else null,
                        url = if (op.kind == ShelfSync.KIND_LINK) trimmed else null,
                        color = if (op.kind == ShelfSync.KIND_COLOR) trimmed else null,
                        size = op.text.toByteArray(Charsets.UTF_8).size.toLong(),
                        favorite = false,
                        source = "This phone",
                        created = op.createdAt,
                        updated = op.createdAt,
                        has_file = false,
                        has_thumb = false,
                    )
                }
                is PendingShelfOp.AddFileItem -> {
                    val tempId = PendingShelfOp.pendingId(op.clientId)
                    items[tempId] = ShelfItem(
                        id = tempId,
                        category = op.categoryId,
                        kind = op.kind,
                        name = op.name,
                        mime = op.mime,
                        size = op.size,
                        favorite = false,
                        source = "This phone",
                        created = op.createdAt,
                        updated = op.createdAt,
                        has_file = true,
                        has_thumb = false,
                    )
                }
                is PendingShelfOp.UpdateItem -> {
                    val existing = items[op.itemId] ?: continue
                    items[op.itemId] = existing.copy(
                        favorite = op.favorite ?: existing.favorite,
                        category = op.categoryId ?: existing.category,
                        updated = op.createdAt,
                    )
                }
                is PendingShelfOp.DeleteItem -> {
                    items.remove(op.itemId)
                }
            }
        }
        return ShelfMirrorState(cursor = mirror.cursor, categories = cats, items = items)
    }

    fun extractHost(url: String?): String? {
        if (url.isNullOrBlank()) return null
        return try {
            java.net.URI(url.trim()).host?.removePrefix("www.")
        } catch (_: Exception) {
            null
        }
    }

    /** Filters items by search query across text, title, url, name, source, and color. */
    fun matchesQuery(item: ShelfItem, query: String): Boolean {
        val q = query.trim().lowercase()
        if (q.isEmpty()) return true
        val tokens = q.split(Regex("\\s+")).filter { it.isNotEmpty() }
        return tokens.all { tok ->
            item.text?.lowercase()?.contains(tok) == true ||
                item.title?.lowercase()?.contains(tok) == true ||
                item.url?.lowercase()?.contains(tok) == true ||
                item.name?.lowercase()?.contains(tok) == true ||
                item.source?.lowercase()?.contains(tok) == true ||
                item.color?.lowercase()?.contains(tok) == true
        }
    }

    /** Formats a safe SQLite FTS4 MATCH expression from arbitrary user input. */
    fun ftsQuery(raw: String): String? {
        val tokens = raw.trim()
            .replace(Regex("[^\\p{L}\\p{N}_-]+"), " ")
            .trim()
            .split(Regex("\\s+"))
            .filter { it.isNotEmpty() }
        if (tokens.isEmpty()) return null
        return tokens.joinToString(" ") { "$it*" }
    }
}

/** Narrow transport interface for pending-op replay (implemented by `LanClient`, mocked in unit tests). */
interface ShelfOpTransport {
    fun addTextItem(clientId: String, categoryId: String, kind: String, text: String): ShelfItem
    fun addFileItem(clientId: String, categoryId: String, kind: String, name: String, mime: String, size: Long, file: File): ShelfItem
    fun updateItem(id: String, favorite: Boolean?, categoryId: String?): ShelfItem
    fun deleteItem(id: String): Boolean
    fun createCategory(clientId: String, name: String, color: String?): ShelfCategory
    fun updateCategory(id: String, name: String?, color: String?): ShelfCategory
    fun deleteCategory(id: String): Boolean
}

/** Persistence hooks used by [ShelfOpReplayer] (implemented by `ShelfDb`, mocked in unit tests). */
interface ShelfOpStore {
    fun listPendingOps(): List<PendingShelfOp>
    fun removePendingOp(opId: Long)
    fun remapPendingCategory(oldCategoryId: String, newCategoryId: String)
    fun remapPendingItem(oldItemId: String, newItemId: String)
    fun upsertCategory(cat: ShelfCategory)
    fun upsertItem(item: ShelfItem)
    fun deleteItemLocal(id: String)
    fun deleteCategoryLocal(id: String)
}

data class ReplaySummary(
    val applied: Int = 0,
    val dropped: Int = 0,
    val remaining: Int = 0,
    val stoppedByNetwork: Boolean = false,
    val revoked: Boolean = false,
)

/**
 * Replays queued local edits in FIFO order against the PC.
 * - Preserves `client_id` across retries so creates are idempotent.
 * - Remaps offline-created `pending:<clientId>` category/item ids once the PC assigns real ids.
 * - Stops immediately on network errors (`IOException` / `LanUnavailable`) without dropping the op.
 * - Drops permanently rejected ops (403 private category, 404 unknown category/item) so the queue never jams.
 */
object ShelfOpReplayer {
    fun replayAll(
        store: ShelfOpStore,
        transport: ShelfOpTransport,
        shouldStop: () -> Boolean = { false },
    ): ReplaySummary {
        var applied = 0
        var dropped = 0
        while (!shouldStop()) {
            val ops = store.listPendingOps()
            if (ops.isEmpty()) return ReplaySummary(applied, dropped, 0, false)
            val op = ops.first()
            try {
                when (op) {
                    is PendingShelfOp.CreateCategory -> {
                        val created = transport.createCategory(op.clientId, op.name, op.color)
                        val tempId = PendingShelfOp.pendingId(op.clientId)
                        store.upsertCategory(created)
                        store.remapPendingCategory(tempId, created.id)
                        store.removePendingOp(op.opId)
                        applied++
                    }
                    is PendingShelfOp.UpdateCategory -> {
                        if (PendingShelfOp.isPendingId(op.categoryId)) {
                            store.removePendingOp(op.opId); dropped++; continue
                        }
                        val updated = transport.updateCategory(op.categoryId, op.name, op.color)
                        store.upsertCategory(updated)
                        store.removePendingOp(op.opId)
                        applied++
                    }
                    is PendingShelfOp.DeleteCategory -> {
                        if (!PendingShelfOp.isPendingId(op.categoryId)) {
                            transport.deleteCategory(op.categoryId)
                        }
                        store.deleteCategoryLocal(op.categoryId)
                        store.removePendingOp(op.opId)
                        applied++
                    }
                    is PendingShelfOp.AddTextItem -> {
                        if (PendingShelfOp.isPendingId(op.categoryId)) {
                            store.removePendingOp(op.opId); dropped++; continue
                        }
                        val created = transport.addTextItem(op.clientId, op.categoryId, op.kind, op.text)
                        val tempId = PendingShelfOp.pendingId(op.clientId)
                        store.upsertItem(created)
                        store.remapPendingItem(tempId, created.id)
                        store.removePendingOp(op.opId)
                        applied++
                    }
                    is PendingShelfOp.AddFileItem -> {
                        val file = File(op.stagedPath)
                        if (PendingShelfOp.isPendingId(op.categoryId) || !file.exists()) {
                            file.delete()
                            store.removePendingOp(op.opId)
                            dropped++
                            continue
                        }
                        val created = transport.addFileItem(
                            op.clientId, op.categoryId, op.kind, op.name, op.mime, file.length(), file,
                        )
                        val tempId = PendingShelfOp.pendingId(op.clientId)
                        store.upsertItem(created)
                        store.remapPendingItem(tempId, created.id)
                        file.delete()
                        store.removePendingOp(op.opId)
                        applied++
                    }
                    is PendingShelfOp.UpdateItem -> {
                        if (PendingShelfOp.isPendingId(op.itemId)) {
                            store.removePendingOp(op.opId); dropped++; continue
                        }
                        val updated = transport.updateItem(op.itemId, op.favorite, op.categoryId)
                        store.upsertItem(updated)
                        store.removePendingOp(op.opId)
                        applied++
                    }
                    is PendingShelfOp.DeleteItem -> {
                        if (!PendingShelfOp.isPendingId(op.itemId)) {
                            transport.deleteItem(op.itemId)
                        }
                        store.deleteItemLocal(op.itemId)
                        store.removePendingOp(op.opId)
                        applied++
                    }
                }
            } catch (_: ShelfCategoryPrivate) {
                cleanupStagedFile(op)
                store.removePendingOp(op.opId)
                dropped++
            } catch (_: ShelfCategoryNotFound) {
                cleanupStagedFile(op)
                store.removePendingOp(op.opId)
                dropped++
            } catch (_: ShelfItemGone) {
                cleanupStagedFile(op)
                store.removePendingOp(op.opId)
                dropped++
            } catch (_: LanRevoked) {
                return ReplaySummary(applied, dropped, store.listPendingOps().size, stoppedByNetwork = false, revoked = true)
            } catch (_: LanUnavailable) {
                return ReplaySummary(applied, dropped, store.listPendingOps().size, stoppedByNetwork = true)
            } catch (_: IOException) {
                return ReplaySummary(applied, dropped, store.listPendingOps().size, stoppedByNetwork = true)
            }
        }
        return ReplaySummary(applied, dropped, store.listPendingOps().size, stoppedByNetwork = false)
    }

    private fun cleanupStagedFile(op: PendingShelfOp) {
        if (op is PendingShelfOp.AddFileItem) {
            try { File(op.stagedPath).delete() } catch (_: Exception) {}
        }
    }
}
