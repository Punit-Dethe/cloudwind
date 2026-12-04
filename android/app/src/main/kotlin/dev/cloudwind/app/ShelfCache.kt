package dev.cloudwind.app

import android.content.Context
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.ShelfFileFetch
import dev.cloudwind.core.ShelfThumbFetch
import dev.cloudwind.core.fetchShelfFile
import dev.cloudwind.core.fetchShelfThumb
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.util.concurrent.ConcurrentHashMap

/**
 * Disk caches for shelf thumbnails (lazy, visible cards only, bounded LRU cap) and on-demand full
 * clip files (never fetched until the user explicitly opens, copies, or shares a clip).
 */
object ShelfCache {
    private const val THUMB_MAX_BYTES = 20L * 1024 * 1024 // 20 MiB
    private const val FILE_MAX_BYTES = 64L * 1024 * 1024 // 64 MiB

    private val inFlightThumbs = ConcurrentHashMap.newKeySet<String>()

    fun thumbDir(ctx: Context): File = File(ctx.applicationContext.cacheDir, "shelf_thumbs").apply { mkdirs() }
    fun fileDir(ctx: Context): File = File(ctx.applicationContext.cacheDir, "shelf_files").apply { mkdirs() }
    fun stageDir(ctx: Context): File = File(ctx.applicationContext.filesDir, "shelf_queue").apply { mkdirs() }

    private fun safeKey(id: String): String =
        id.replace(Regex("[^a-zA-Z0-9._-]"), "_").take(80)

    fun thumbFile(ctx: Context, itemId: String): File = File(thumbDir(ctx), "${safeKey(itemId)}.img")

    fun existingThumbPath(ctx: Context, itemId: String): String? {
        val f = thumbFile(ctx, itemId)
        return if (f.exists() && f.length() > 0L) {
            f.setLastModified(System.currentTimeMillis())
            f.absolutePath
        } else null
    }

    /**
     * Fetches one thumbnail lazily if not cached already. Returns the absolute path when available,
     * or null on 404/offline. Coalesces concurrent requests for the same item id.
     */
    fun fetchThumbIfNeeded(ctx: Context, itemId: String): String? {
        existingThumbPath(ctx, itemId)?.let { return it }
        if (PendingShelfOp.isPendingId(itemId)) return null
        if (!inFlightThumbs.add(itemId)) return null
        try {
            val lan = LanSession.obtain(ctx) ?: return null
            return when (val r = lan.fetchShelfThumb(itemId)) {
                is ShelfThumbFetch.Found -> {
                    val dst = thumbFile(ctx, itemId)
                    val tmp = File(dst.parentFile, "${dst.name}.tmp")
                    tmp.writeBytes(r.bytes)
                    if (!tmp.renameTo(dst)) {
                        dst.writeBytes(r.bytes)
                        tmp.delete()
                    }
                    pruneDir(thumbDir(ctx), THUMB_MAX_BYTES)
                    dst.absolutePath
                }
                ShelfThumbFetch.NotFound -> null
            }
        } catch (_: LanRevoked) {
            RevocationHandler.handleRevoked(ctx)
            return null
        } catch (_: IOException) {
            return null
        } finally {
            inFlightThumbs.remove(itemId)
        }
    }

    /**
     * Downloads a clip's full payload on demand (supports HTTP Range resume).
     * Never called by background sync — only when the user opens/copies/shares a clip with `has_file=true`.
     */
    fun fetchFullFile(
        ctx: Context,
        itemId: String,
        displayName: String?,
        expectedSize: Long,
        shouldStop: () -> Boolean = { false },
    ): File? {
        val safeName = ReceivedNaming.sanitize(displayName ?: itemId)
        val dst = File(fileDir(ctx), "${safeKey(itemId)}-$safeName")
        if (dst.exists() && expectedSize > 0L && dst.length() == expectedSize) {
            dst.setLastModified(System.currentTimeMillis())
            return dst
        }
        val lan = try {
            LanSession.obtain(ctx) ?: return null
        } catch (_: LanRevoked) {
            RevocationHandler.handleRevoked(ctx)
            return null
        }
        val part = File(fileDir(ctx), "${safeKey(itemId)}.part")
        var offset = if (part.exists()) part.length() else 0L
        if (expectedSize > 0L && offset > expectedSize) {
            part.delete()
            offset = 0L
        }
        fun download(lanClient: LanClient, start: Long): ShelfFileFetch =
            lanClient.fetchShelfFile(
                id = itemId,
                offset = start,
                sink = { append -> FileOutputStream(part, append) },
                shouldStop = shouldStop,
            )

        var res = try {
            download(lan, offset)
        } catch (_: LanRevoked) {
            RevocationHandler.handleRevoked(ctx)
            return null
        }
        if (res == ShelfFileFetch.RangeRejected) {
            part.delete()
            res = try {
                download(lan, 0L)
            } catch (_: LanRevoked) {
                RevocationHandler.handleRevoked(ctx)
                return null
            }
        }
        return when (res) {
            is ShelfFileFetch.Done -> {
                if (!part.renameTo(dst)) {
                    part.copyTo(dst, overwrite = true)
                    part.delete()
                }
                pruneDir(fileDir(ctx), FILE_MAX_BYTES, keep = dst)
                dst
            }
            ShelfFileFetch.Gone, ShelfFileFetch.RangeRejected -> {
                part.delete()
                null
            }
        }
    }

    /** Fetches the full UTF-8 text of a truncated (>64 KiB) text/code item on demand. */
    fun fetchFullText(ctx: Context, itemId: String, expectedSize: Long): String? {
        val f = fetchFullFile(ctx, itemId, "clip.txt", expectedSize) ?: return null
        return try {
            f.readText(Charsets.UTF_8)
        } catch (_: Exception) {
            null
        }
    }

    fun clearPartials(ctx: Context) {
        deleteIncompleteFilesIn(thumbDir(ctx))
        deleteIncompleteFilesIn(fileDir(ctx))
        stageDir(ctx).deleteRecursively()
    }

    internal fun deleteIncompleteFilesIn(dir: File): Int {
        val files = dir.listFiles() ?: return 0
        var deleted = 0
        for (f in files) {
            if (f.isFile && (f.name.endsWith(".part") || f.name.endsWith(".tmp"))) {
                if (f.delete()) deleted++
            }
        }
        return deleted
    }

    fun clearAll(ctx: Context) {
        thumbDir(ctx).deleteRecursively()
        fileDir(ctx).deleteRecursively()
        stageDir(ctx).deleteRecursively()
    }

    private fun pruneDir(dir: File, maxBytes: Long, keep: File? = null) {
        val files = dir.listFiles()?.filter { it.isFile && !it.name.endsWith(".tmp") && !it.name.endsWith(".part") } ?: return
        var total = files.sumOf { it.length() }
        if (total <= maxBytes) return
        val oldestFirst = files.sortedBy { it.lastModified() }
        for (f in oldestFirst) {
            if (total <= maxBytes) break
            if (keep != null && f.absolutePath == keep.absolutePath) continue
            val len = f.length()
            if (f.delete()) total -= len
        }
    }
}
