package dev.cloudwind.app

import android.content.ContentResolver
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Bundle
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.os.StatFs
import android.provider.MediaStore
import android.util.Log
import android.webkit.MimeTypeMap
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.ForegroundInfo
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanHint
import dev.cloudwind.core.Outbox
import dev.cloudwind.core.OutboxFetch
import dev.cloudwind.core.OutboxItem
import dev.cloudwind.core.OutboxUnsupported
import dev.cloudwind.core.UploadInterrupted
import dev.cloudwind.core.WorkerClient
import dev.cloudwind.core.lanAuthToken
import java.io.File
import java.io.IOException
import java.io.OutputStream
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * What this phone has received from the PC. Delivered ids and the "From your PC" list are small files in
 * app storage; in-flight downloads (their pending Downloads URI) and failure counts are preferences.
 */
class OutboxStore(context: Context) {
    private val dir = File(context.applicationContext.filesDir, "outbox").apply { mkdirs() }
    private val deliveredFile = File(dir, "delivered.tsv")
    private val receivedFile = File(dir, "received.tsv")
    private val sp = context.applicationContext.getSharedPreferences("cloudwind_outbox", Context.MODE_PRIVATE)

    private fun read(f: File) = if (f.exists()) f.readText() else ""
    private fun write(f: File, text: String) {
        val tmp = File(dir, f.name + ".tmp")
        tmp.writeText(text)
        if (!tmp.renameTo(f)) { f.writeText(text); tmp.delete() }
    }

    fun isDelivered(id: String) = synchronized(LOCK) { id in DeliveredIds.decode(read(deliveredFile)) }

    fun markDelivered(id: String, nowSecs: Long = System.currentTimeMillis() / 1000) = synchronized(LOCK) {
        val d = DeliveredIds.decode(read(deliveredFile))
        d.add(id, nowSecs)
        d.prune(nowSecs)
        write(deliveredFile, d.encode())
    }

    fun received(): List<ReceivedEntry> = synchronized(LOCK) { ReceivedEntry.decode(read(receivedFile)) }

    fun addReceived(e: ReceivedEntry) = synchronized(LOCK) {
        write(receivedFile, ReceivedEntry.encode(ReceivedEntry.prepend(received(), e)))
    }

    /** Changes whenever the list does; lets the UI skip re-reading it. */
    fun receivedStamp(): Long = receivedFile.lastModified()

    fun partialUri(id: String): String? = sp.getString("partial_$id", null)
    fun setPartialUri(id: String, uri: String) = sp.edit().putString("partial_$id", uri).apply()

    /** Ids with an in-flight download row. */
    fun partialIds(): List<String> = sp.all.keys.filter { it.startsWith("partial_") }.map { it.removePrefix("partial_") }

    fun noteFailure(id: String): Int {
        val n = sp.getInt("fail_$id", 0) + 1
        sp.edit().putInt("fail_$id", n).apply()
        return n
    }

    /** True exactly once per item, after it has failed [FAILS_BEFORE_NOTICE] times. */
    fun shouldAnnounceFailure(id: String): Boolean {
        if (sp.getInt("fail_$id", 0) < FAILS_BEFORE_NOTICE || sp.getBoolean("failnote_$id", false)) return false
        sp.edit().putBoolean("failnote_$id", true).apply()
        return true
    }

    /** Forget in-flight state for an item (done, or gone from the PC). */
    fun clearWork(id: String) = sp.edit().remove("partial_$id").remove("fail_$id").remove("failnote_$id").apply()

    /** Port the PC was last reached on (the cloud hint can move it away from the pairing port). */
    var lastPort: Int
        get() = sp.getInt("last_port", 0)
        set(v) = sp.edit().putInt("last_port", v).apply()

    fun clearAll() {
        sp.edit().clear().apply()
        synchronized(LOCK) { deliveredFile.delete(); receivedFile.delete() }
    }

    companion object {
        private val LOCK = Any()
        const val FAILS_BEFORE_NOTICE = 3
    }
}

/**
 * Writes into the public Downloads folder through MediaStore (no storage permission on Android 10+).
 * The row stays `IS_PENDING` (hidden from other apps) while bytes arrive, so a half-written file never shows.
 */
class DownloadsWriter(context: Context) {
    private val resolver: ContentResolver = context.applicationContext.contentResolver
    private val collection: Uri = MediaStore.Downloads.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
    private val relPath = Environment.DIRECTORY_DOWNLOADS + "/"

    private fun nameTaken(name: String): Boolean {
        val args = Bundle().apply {
            putString(ContentResolver.QUERY_ARG_SQL_SELECTION, "${MediaStore.MediaColumns.DISPLAY_NAME}=? AND ${MediaStore.MediaColumns.RELATIVE_PATH}=?")
            putStringArray(ContentResolver.QUERY_ARG_SQL_SELECTION_ARGS, arrayOf(name, relPath))
            putInt(MediaStore.QUERY_ARG_MATCH_PENDING, MediaStore.MATCH_INCLUDE)
        }
        return try {
            resolver.query(collection, arrayOf(MediaStore.MediaColumns._ID), args, null)?.use { it.count > 0 } ?: false
        } catch (e: Exception) {
            false
        }
    }

    /**
     * New hidden row named "name" or "name (n)". We can only see our own files here; if another app already
     * has the name, MediaStore itself picks a free one, which [publish] reports back.
     */
    fun createPending(name: String, mime: String): Uri {
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, ReceivedNaming.unique(name, ::nameTaken))
            put(MediaStore.MediaColumns.MIME_TYPE, mime)
            put(MediaStore.MediaColumns.RELATIVE_PATH, relPath)
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        return resolver.insert(collection, values) ?: throw IOException("Couldn't create a file in Downloads")
    }

    /** Bytes already written, or null if the row is gone (e.g. MediaStore cleaned up an old pending file). */
    fun length(uri: Uri): Long? = try {
        resolver.openFileDescriptor(uri, "r")?.use { it.statSize }
    } catch (e: Exception) {
        null
    }

    /** Stream into the row: appending at [offset], or truncating to empty. */
    fun open(uri: Uri, append: Boolean, offset: Long): OutputStream {
        val pfd = resolver.openFileDescriptor(uri, if (append) "rw" else "rwt") ?: throw IOException("Couldn't open the Downloads file")
        val out = ParcelFileDescriptor.AutoCloseOutputStream(pfd)
        if (append) out.channel.position(offset)
        return out
    }

    /** Make it visible in Downloads. Returns the name MediaStore actually gave it. */
    fun publish(uri: Uri): String? {
        resolver.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
        return try {
            resolver.query(uri, arrayOf(MediaStore.MediaColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                if (c.moveToFirst()) c.getString(0) else null
            }
        } catch (e: Exception) {
            null
        }
    }

    fun delete(uri: Uri) { try { resolver.delete(uri, null, null) } catch (_: Exception) {} }

    fun freeBytes(): Long = try { StatFs(Environment.getExternalStorageDirectory().path).availableBytes } catch (e: Exception) { Long.MAX_VALUE }
}

private class NoSpace : IOException("Not enough free space on this phone")

/**
 * Pulls what the PC's shelf queued for this phone over the paired LAN link and lands it: files in Downloads,
 * text and links in the "From your PC" list plus a heads-up notification. Every item is acked only after it
 * is safely on the phone, and handled at most once (see [DeliveredIds]).
 *
 * One check at a time per process: the visible-app long-poll, the periodic worker and the post-share check
 * share [lock].
 */
class OutboxReceiver(context: Context) {
    private val ctx = context.applicationContext
    private val store = OutboxStore(ctx)
    private val secure = SecureStore(ctx)
    private val settings = Settings(ctx)
    private val downloads = DownloadsWriter(ctx)

    sealed interface Outcome {
        data object Unpaired : Outcome
        /** Not on Wi-Fi/Ethernet: nothing was attempted. */
        data object OffNetwork : Outcome
        data object PcNotFound : Outcome
        /** The PC doesn't do direct sync, or runs a version without the outbox. */
        data object Unsupported : Outcome
        /** Another check is running. */
        data object Busy : Outcome
        /** Asked to stop mid-download; the partial is kept for next time. */
        data object Stopped : Outcome
        /** [offered] items were listed; [received] are now on the phone; the rest wait for a later try. */
        data class Checked(val offered: Int, val received: Int) : Outcome
    }

    fun check(waitSecs: Int, shouldStop: () -> Boolean = { false }, onLargeDownload: () -> Unit = {}): Outcome {
        if (!lock.tryLock()) return Outcome.Busy
        try {
            if (!secure.hasPairing()) return Outcome.Unpaired
            if (!Device.onLocalNetwork(ctx)) return Outcome.OffNetwork
            var lan = cached
            var items: List<OutboxItem>? = null
            if (lan != null) {
                items = try { lan.outbox(waitSecs) } catch (e: OutboxUnsupported) { throw e } catch (e: IOException) { null }
            }
            if (items == null) {
                cached = null
                lan = locate() ?: return Outcome.PcNotFound
                cached = lan
                items = lan.outbox(waitSecs)
            }
            dropOrphanPartials(items)
            return process(lan!!, items, shouldStop, onLargeDownload)
        } catch (e: OutboxUnsupported) {
            return Outcome.Unsupported
        } catch (e: UploadInterrupted) {
            return Outcome.Stopped
        } catch (e: IOException) {
            cached = null
            Log.d(TAG, "outbox check failed: ${e.javaClass.simpleName}")
            return Outcome.PcNotFound
        } catch (e: RuntimeException) {
            cached = null
            Log.w(TAG, "outbox check crashed: ${e.javaClass.simpleName}")
            return Outcome.PcNotFound
        } finally {
            lock.unlock()
        }
    }

    /** Last address that worked first (one handshake); the cloud's encrypted address hint only if that fails. */
    private fun locate(): LanClient? {
        val pairing = secure.loadPairing() ?: return null
        val fp = pairing.lanFingerprint ?: throw OutboxUnsupported()
        val token = lanAuthToken(pairing.key)
        val port = store.lastPort.takeIf { it > 0 } ?: pairing.lanPort ?: return null
        settings.lastLanHost?.let { host ->
            val c = LanClient(host, port, fp, token)
            if (c.hello()) return c
        }
        val now = System.currentTimeMillis()
        if (now - lastHintAt < HINT_EVERY_MS || !Device.conditions(ctx, false).internet) return null
        lastHintAt = now
        val hint = try {
            WorkerClient(pairing.url, pairing.token).lanHint()?.let { LanHint.decode(it, pairing.key) }
        } catch (e: IOException) {
            null
        } ?: return null
        val hintPort = hint.port.takeIf { it > 0 } ?: port
        for (host in hint.addrs.distinct()) {
            val c = LanClient(host, hintPort, fp, token)
            if (c.hello()) {
                settings.lastLanHost = host
                store.lastPort = hintPort
                return c
            }
        }
        return null
    }

    /**
     * A half-downloaded file whose item the PC no longer lists (cancelled or expired there) would otherwise stay
     * hidden in Downloads until MediaStore's 7-day cleanup. Only trusted when the listing isn't truncated.
     */
    private fun dropOrphanPartials(items: List<OutboxItem>) {
        if (items.size >= Outbox.MAX_LISTED) return
        val listed = items.mapTo(HashSet()) { it.id }
        for (id in store.partialIds()) {
            if (id in listed) continue
            store.partialUri(id)?.let { downloads.delete(Uri.parse(it)) }
            store.clearWork(id)
        }
    }

    private fun process(lan: LanClient, items: List<OutboxItem>, shouldStop: () -> Boolean, onLargeDownload: () -> Unit): Outcome {
        var received = 0
        val shown = mutableListOf<ReceivedEntry>()
        try {
            for (item in items) {
                if (shouldStop()) throw UploadInterrupted()
                if (store.isDelivered(item.id)) { ack(lan, item.id); continue } // our earlier ack was lost
                val entry = try {
                    when (item.kind) {
                        Outbox.TEXT, Outbox.LINK -> receiveText(item)
                        Outbox.FILE -> receiveFile(lan, item, shouldStop, onLargeDownload)
                        else -> null // unknown kinds are filtered by the parser; never acked
                    }
                } catch (e: UploadInterrupted) {
                    throw e
                } catch (e: Exception) { // IOException, or MediaStore refusing something: try again next time
                    store.noteFailure(item.id)
                    if (store.shouldAnnounceFailure(item.id)) FromPcNotifications.showFailure(ctx, e is NoSpace)
                    if (e is dev.cloudwind.core.LanUnavailable) throw e
                    Log.d(TAG, "outbox item failed: ${e.javaClass.simpleName}")
                    null
                } ?: continue
                received++
                FromPcNotifications.show(ctx, entry, alert = shown.isEmpty())
                shown += entry
                ack(lan, item.id)
            }
        } finally {
            if (shown.isNotEmpty()) FromPcNotifications.updateSummary(ctx)
        }
        if (received > 0) Log.d(TAG, "received $received item(s) from the PC")
        return Outcome.Checked(items.size, received)
    }

    private fun ack(lan: LanClient, id: String) {
        try { lan.ackOutbox(id) } catch (e: IOException) { /* re-offered next time; we ack again then */ }
    }

    private fun receiveText(item: OutboxItem): ReceivedEntry {
        val text = item.text.orEmpty()
        val kind = if (item.kind == Outbox.LINK && OutboxActions.isWebLink(text)) Outbox.LINK else Outbox.TEXT
        val entry = ReceivedEntry(
            id = item.id, kind = kind, title = ReceivedEntry.titleFor(text), text = text,
            size = text.length.toLong(), at = System.currentTimeMillis() / 1000,
        )
        store.addReceived(entry)
        store.markDelivered(item.id)
        return entry
    }

    private fun receiveFile(lan: LanClient, item: OutboxItem, shouldStop: () -> Boolean, onLargeDownload: () -> Unit): ReceivedEntry? {
        val (name, mime) = ReceivedNaming.resolve(
            item.name, item.mime,
            extToMime = { MimeTypeMap.getSingleton().getMimeTypeFromExtension(it) },
            mimeToExt = { MimeTypeMap.getSingleton().getExtensionFromMimeType(it) },
        )
        var uri = store.partialUri(item.id)?.let(Uri::parse)
        var have = uri?.let { downloads.length(it) }
        if (uri == null || have == null) {
            ensureSpace(item.size)
            uri = downloads.createPending(name, mime)
            store.setPartialUri(item.id, uri.toString())
            have = 0L
        } else {
            ensureSpace(item.size - have)
        }
        if (item.size > 0 && have > item.size) have = 0L // stale partial: start over
        val complete = item.size > 0 && have == item.size
        if (!complete) {
            if (item.size - have > LARGE_BYTES) onLargeDownload()
            var r = fetch(lan, item.id, uri, have, shouldStop)
            if (r == OutboxFetch.RangeRejected) r = fetch(lan, item.id, uri, 0, shouldStop)
            when (r) {
                OutboxFetch.Gone -> {
                    downloads.delete(uri); store.clearWork(item.id); return null
                }
                OutboxFetch.RangeRejected -> throw IOException("PC refused to resume")
                is OutboxFetch.Done -> if (item.size > 0 && r.total != item.size) throw IOException("size mismatch")
            }
        }
        val shownName = downloads.publish(uri) ?: name
        val entry = ReceivedEntry(
            id = item.id, kind = Outbox.FILE, title = shownName, uri = uri.toString(), mime = mime,
            size = item.size, at = System.currentTimeMillis() / 1000,
        )
        store.addReceived(entry)
        store.markDelivered(item.id)
        store.clearWork(item.id)
        return entry
    }

    private fun fetch(lan: LanClient, id: String, uri: Uri, offset: Long, shouldStop: () -> Boolean) =
        lan.fetchOutbox(id, offset, { append -> downloads.open(uri, append, offset) }, shouldStop)

    private fun ensureSpace(needed: Long) {
        if (needed > 0 && downloads.freeBytes() < needed + RESERVE_BYTES) throw NoSpace()
    }

    companion object {
        private const val TAG = "CloudwindOutbox"
        private const val LARGE_BYTES = 16L shl 20
        private const val RESERVE_BYTES = 64L shl 20
        private const val HINT_EVERY_MS = 10 * 60_000L
        private val lock = ReentrantLock()
        @Volatile private var cached: LanClient? = null
        @Volatile private var lastHintAt = 0L

        /** Forget the remembered PC link (after unpairing). */
        fun reset() { cached = null; lastHintAt = 0L }
    }
}

/**
 * The background half of receiving: a tiny periodic job, separate from backups so none of the backup rules
 * (charging, paused, Wi-Fi-for-big-files) apply. Off Wi-Fi it returns at once; on Wi-Fi it costs one handshake
 * and one `wait=0` request when nothing is waiting.
 */
object OutboxScheduler {
    private const val PERIODIC = "cloudwind-outbox-periodic"
    private const val NOW = "cloudwind-outbox-now"

    // No network constraint: like backups, the LAN may have no internet. The worker checks Wi-Fi itself.
    private fun constraints() = Constraints.Builder().setRequiredNetworkType(NetworkType.NOT_REQUIRED).build()

    fun schedule(context: Context) {
        WorkManager.getInstance(context).enqueueUniquePeriodicWork(
            PERIODIC, ExistingPeriodicWorkPolicy.KEEP,
            PeriodicWorkRequestBuilder<OutboxWorker>(15, TimeUnit.MINUTES).setConstraints(constraints()).build(),
        )
    }

    /** Check right away (the PC was just reachable, or the app went to background mid-download). */
    fun checkSoon(context: Context) {
        WorkManager.getInstance(context).enqueueUniqueWork(
            NOW, ExistingWorkPolicy.KEEP,
            OneTimeWorkRequestBuilder<OutboxWorker>()
                .setConstraints(constraints())
                .setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
                .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 1, TimeUnit.MINUTES)
                .build(),
        )
    }

    fun cancel(context: Context) {
        val wm = WorkManager.getInstance(context)
        wm.cancelUniqueWork(PERIODIC); wm.cancelUniqueWork(NOW)
    }
}

class OutboxWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun getForegroundInfo(): ForegroundInfo =
        Notifications.foreground(applicationContext, "Receiving from your PC…", 0, 0, id = Notifications.RECEIVE_FG_ID)

    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        val ctx = applicationContext
        val budget = FgBudget(ctx)
        var fgStart = 0L
        val outcome = try {
            OutboxReceiver(ctx).check(
                waitSecs = 0,
                shouldStop = { isStopped },
                onLargeDownload = {
                    // Big files get a foreground run like backups do, while the daily allowance lasts.
                    if (fgStart == 0L && budget.remainingMs() > 20 * 60_000L) {
                        try {
                            setForegroundAsync(Notifications.foreground(ctx, "Receiving from your PC…", 0, 0, id = Notifications.RECEIVE_FG_ID)).get()
                            fgStart = System.currentTimeMillis()
                        } catch (_: Exception) { /* not allowed right now: carry on in the background */ }
                    }
                },
            )
        } finally {
            if (fgStart != 0L) budget.record(fgStart, System.currentTimeMillis())
        }
        // Stopped mid-file: try again soon; the partial download resumes where it left off.
        if (outcome == OutboxReceiver.Outcome.Stopped) Result.retry() else Result.success()
    }
}
