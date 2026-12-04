package dev.cloudwind.app

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import dev.cloudwind.core.Crypto
import dev.cloudwind.core.HttpError
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanHint
import dev.cloudwind.core.LanPlanItem
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.LanSend
import dev.cloudwind.core.LanUnavailable
import dev.cloudwind.core.Meta
import dev.cloudwind.core.UploadInterrupted
import dev.cloudwind.core.WorkerClient
import java.io.File
import java.io.IOException
import java.net.URLDecoder
import java.net.URLEncoder
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.TimeUnit
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

enum class SendDelivery(val wire: String, val label: String) {
    SAVE(Meta.DELIVERY_SAVE, "Save to PC"),
    QUICK(Meta.DELIVERY_QUICK, "Quick Send");

    companion object {
        fun fromComponentName(className: String?): SendDelivery =
            if (className?.endsWith("QuickSendAlias") == true) QUICK else SAVE

        fun fromWire(value: String?): SendDelivery =
            if (value == Meta.DELIVERY_QUICK) QUICK else SAVE
    }
}

data class SendJob(
    val id: String,
    val name: String,
    val fileNameOnDisk: String,
    val size: Long,
    val delivery: SendDelivery,
    val objectId: String,
    val createdAt: Long,
    /** SHA-256 of the staged copy, computed while staging (null for jobs queued by older versions). */
    val sha256: String? = null,
)

/** Pure filename resolution and manifest encoding helpers (JVM-testable). */
object SendNaming {
    fun sanitize(raw: String?): String {
        val cleaned = raw
            .orEmpty()
            .substringAfterLast('/')
            .substringAfterLast('\\')
            .replace(Regex("[\\p{Cntrl}<>:\"|?*]"), "_")
            .trim()
            .trimEnd('.', ' ')
        return cleaned.ifEmpty { "Shared file" }
    }

    fun resolveName(displayName: String?, uriLastSegment: String?, mimeType: String?): String {
        val candidate = displayName?.takeIf { it.isNotBlank() }
            ?: uriLastSegment?.takeIf { it.isNotBlank() && !it.all(Char::isDigit) }
        val base = sanitize(candidate)
        if (base != "Shared file" && base.contains('.')) return base

        val ext = extensionForMime(mimeType)
        val stem = if (candidate.isNullOrBlank()) {
            when {
                mimeType?.startsWith("image/") == true -> "Shared photo"
                mimeType?.startsWith("video/") == true -> "Shared video"
                mimeType?.startsWith("audio/") == true -> "Shared audio"
                mimeType == "application/pdf" -> "Shared document"
                mimeType?.startsWith("text/") == true -> "Shared note"
                else -> "Shared file"
            }
        } else {
            base
        }
        return if (!ext.isNullOrBlank() && !stem.endsWith(".$ext", ignoreCase = true)) {
            "$stem.$ext"
        } else {
            stem
        }
    }

    fun textFileName(text: String): String {
        val trimmed = text.trim()
        return if (trimmed.startsWith("http://", ignoreCase = true) || trimmed.startsWith("https://", ignoreCase = true)) {
            "Shared link.txt"
        } else {
            "Shared note.txt"
        }
    }

    /** Caps long filenames cleanly in the middle so extensions stay visible on a single line. */
    fun shortDisplayName(name: String, maxChars: Int = 26): String {
        val s = name.trim()
        if (s.length <= maxChars) return s
        val dot = s.lastIndexOf('.')
        val ext = if (dot in 1 until s.length && s.length - dot <= 8) s.substring(dot) else ""
        val keepTail = (ext.length + 3).coerceAtMost(maxChars - 6)
        val keepHead = (maxChars - keepTail - 1).coerceAtLeast(4)
        return s.take(keepHead) + "…" + s.takeLast(keepTail)
    }

    private fun extensionForMime(mimeType: String?): String? {
        if (mimeType.isNullOrBlank() || mimeType == "*/*") return null
        return when (mimeType.lowercase()) {
            "image/jpeg", "image/jpg" -> "jpg"
            "image/png" -> "png"
            "image/webp" -> "webp"
            "image/gif" -> "gif"
            "image/heic" -> "heic"
            "video/mp4" -> "mp4"
            "application/pdf" -> "pdf"
            "text/plain" -> "txt"
            "application/zip" -> "zip"
            else -> try {
                MimeTypeMap.getSingleton().getExtensionFromMimeType(mimeType)
            } catch (_: Throwable) {
                null
            }
        }
    }

    fun encodeManifest(jobs: List<SendJob>): String = jobs.joinToString("\n") { j ->
        listOf(
            j.id,
            URLEncoder.encode(j.name, "UTF-8"),
            j.fileNameOnDisk,
            j.size.toString(),
            j.delivery.wire,
            j.objectId,
            j.createdAt.toString(),
            j.sha256 ?: "", // older versions ignore extra columns
        ).joinToString("\t")
    }

    fun decodeManifest(raw: String): List<SendJob> = raw.lineSequence()
        .map { it.trim() }
        .filter { it.isNotEmpty() }
        .mapNotNull { line ->
            val p = line.split('\t')
            if (p.size < 7) return@mapNotNull null
            try {
                SendJob(
                    id = p[0],
                    name = URLDecoder.decode(p[1], "UTF-8"),
                    fileNameOnDisk = p[2],
                    size = p[3].toLong(),
                    delivery = SendDelivery.fromWire(p[4]),
                    objectId = p[5],
                    createdAt = p[6].toLong(),
                    sha256 = p.getOrNull(7)?.takeIf { it.length == 64 },
                )
            } catch (_: Exception) {
                null
            }
        }.toList()
}

/**
 * Persistent staging queue for files shared into Cloudwind.
 * Files are copied out of temporary `content://` URIs immediately while Share permissions are alive,
 * so transfers finish reliably even if the user leaves the sheet or the PC is offline.
 */
class SendQueue(private val dir: File) {
    constructor(context: Context) : this(File(context.filesDir, "send_queue"))

    private val manifest = File(dir, "jobs.tsv")

    init {
        dir.mkdirs()
    }

    fun fileFor(job: SendJob): File = File(dir, job.fileNameOnDisk)
    fun encFileFor(job: SendJob): File = File(dir, "${job.id}.enc")

    fun list(): List<SendJob> = synchronized(LOCK) {
        if (!manifest.exists()) return emptyList()
        SendNaming.decodeManifest(manifest.readText()).filter { fileFor(it).exists() }
    }

    fun enqueueStagedFile(name: String, stagedFile: File, delivery: SendDelivery, sha256: String? = null): SendJob = synchronized(LOCK) {
        val id = UUID.randomUUID().toString().replace("-", "").take(16)
        val destName = "$id.bin"
        val dest = File(dir, destName)
        if (!stagedFile.renameTo(dest)) {
            stagedFile.copyTo(dest, overwrite = true)
            stagedFile.delete()
        }
        val job = SendJob(
            id = id,
            name = SendNaming.sanitize(name),
            fileNameOnDisk = destName,
            size = dest.length(),
            delivery = delivery,
            objectId = WorkerClient.newObjectId(),
            createdAt = System.currentTimeMillis() / 1000,
            sha256 = sha256,
        )
        val all = list().toMutableList().apply { add(job) }
        saveLocked(all)
        job
    }

    fun ensureFreeSpace(neededBytes: Long) {
        if (neededBytes <= 0L) return
        val reserve = 32L * 1024 * 1024 // keep at least 32 MiB free on internal storage
        val usable = dir.usableSpace
        if (usable > 0L && usable < neededBytes + reserve) {
            throw IOException("Not enough free space on phone")
        }
    }

    /** Deletes orphaned staging temp files and stale encryption temps left behind by process kills. */
    fun cleanOrphanTemps(maxAgeMs: Long = 3_600_000L, nowMs: Long = System.currentTimeMillis()): Int = synchronized(LOCK) {
        val files = dir.listFiles() ?: return 0
        var deleted = 0
        for (f in files) {
            if (!f.isFile) continue
            val stale = nowMs - f.lastModified() >= maxAgeMs
            val isOrphanStage = f.name.startsWith("stage-") && f.name.endsWith(".tmp") && stale
            val isOrphanEnc = f.name.endsWith(".enc") && stale && f.name.removeSuffix(".enc") !in inFlight
            if ((isOrphanStage || isOrphanEnc) && f.delete()) deleted++
        }
        deleted
    }

    fun stageUri(context: Context, uri: Uri, mimeHint: String?, delivery: SendDelivery): SendJob {
        val resolver = context.contentResolver
        var displayName: String? = null
        var knownSize = -1L
        try {
            resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
                if (c.moveToFirst()) {
                    val nameIdx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (nameIdx >= 0) displayName = c.getString(nameIdx)
                    val sizeIdx = c.getColumnIndex(OpenableColumns.SIZE)
                    if (sizeIdx >= 0 && !c.isNull(sizeIdx)) knownSize = c.getLong(sizeIdx)
                }
            }
        } catch (_: Exception) {
            // Fall back to URI segment / MIME type.
        }
        if (knownSize > 0L) ensureFreeSpace(knownSize)
        val resolvedMime = resolver.getType(uri) ?: mimeHint
        val name = SendNaming.resolveName(displayName, uri.lastPathSegment, resolvedMime)

        val tmp = File(dir, "stage-${UUID.randomUUID()}.tmp")
        try {
            val input = resolver.openInputStream(uri) ?: throw IOException("Could not open shared file")
            // Hash while copying: the direct link needs the SHA-256 up front, and this saves a second full read.
            val md = MessageDigest.getInstance("SHA-256")
            input.use { src ->
                tmp.outputStream().use { out ->
                    val buf = ByteArray(256 * 1024)
                    while (true) {
                        val n = src.read(buf)
                        if (n < 0) break
                        md.update(buf, 0, n)
                        out.write(buf, 0, n)
                    }
                }
            }
            return enqueueStagedFile(name, tmp, delivery, Crypto.hex(md.digest()))
        } catch (e: Exception) {
            tmp.delete()
            throw e
        }
    }

    fun stageText(text: String, delivery: SendDelivery): SendJob {
        val name = SendNaming.textFileName(text)
        val tmp = File(dir, "stage-${UUID.randomUUID()}.tmp")
        try {
            val bytes = text.toByteArray(Charsets.UTF_8)
            tmp.writeBytes(bytes)
            return enqueueStagedFile(name, tmp, delivery, Crypto.hex(MessageDigest.getInstance("SHA-256").digest(bytes)))
        } catch (e: Exception) {
            tmp.delete()
            throw e
        }
    }

    fun remove(jobId: String) = synchronized(LOCK) {
        val all = list()
        val target = all.firstOrNull { it.id == jobId }
        if (target != null) {
            fileFor(target).delete()
            encFileFor(target).delete()
        }
        saveLocked(all.filterNot { it.id == jobId })
    }

    private fun saveLocked(jobs: List<SendJob>) {
        val tmp = File(dir, "jobs.tsv.tmp")
        tmp.writeText(SendNaming.encodeManifest(jobs))
        if (!tmp.renameTo(manifest)) {
            manifest.writeText(SendNaming.encodeManifest(jobs))
            tmp.delete()
        }
    }

    companion object {
        private val LOCK = Any()
        private val inFlight = HashSet<String>()

        /** Claims exclusive ownership of a queued job so SendToPcActivity and SendWorker cannot duplicate-send it. */
        fun tryClaim(jobId: String): Boolean = synchronized(LOCK) { inFlight.add(jobId) }

        fun release(jobId: String) = synchronized(LOCK) { inFlight.remove(jobId) }

        fun extractUris(intent: Intent): List<Uri> {
            val out = LinkedHashSet<Uri>()
            when (intent.action) {
                Intent.ACTION_SEND -> {
                    val u = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                        intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                    } else {
                        @Suppress("DEPRECATION")
                        intent.getParcelableExtra(Intent.EXTRA_STREAM)
                    }
                    if (u != null) out += u
                }
                Intent.ACTION_SEND_MULTIPLE -> {
                    val list = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                        intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
                    } else {
                        @Suppress("DEPRECATION")
                        intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM)
                    }
                    list?.filterNotNull()?.let { out.addAll(it) }
                }
            }
            val clip = intent.clipData
            if (clip != null) {
                for (i in 0 until clip.itemCount) {
                    clip.getItemAt(i).uri?.let { out += it }
                }
            }
            return out.toList()
        }
    }
}

/** Sends queued Share-to-PC jobs over Direct LAN first, falling back seamlessly to the Cloud inbox. */
class SendRunner(private val context: Context) {
    private val queue = SendQueue(context)
    private val store = SecureStore(context)
    private val settings = Settings(context)

    sealed interface Result {
        data object NotPaired : Result
        data class Sent(val directCount: Int, val cloudCount: Int, val remaining: Int) : Result
        data class QueuedOffline(val remaining: Int, val reason: String) : Result
        data class Failed(val message: String) : Result
    }

    fun sendJobs(
        onlyIds: Set<String>? = null,
        onProgress: (index: Int, total: Int, name: String, via: String) -> Unit = { _, _, _, _ -> },
        shouldStop: () -> Boolean = { false },
    ): Result {
        val pairing = store.loadPairing() ?: return Result.NotPaired
        queue.cleanOrphanTemps()
        val jobs = queue.list().let { all -> if (onlyIds == null) all else all.filter { it.id in onlyIds } }
        if (jobs.isEmpty()) return Result.Sent(0, 0, 0)

        val client = WorkerClient(pairing.url, pairing.token)
        val internet = Device.conditions(context, false).internet
        var lan: LanClient? = if (settings.directEnabled && Device.onLocalNetwork(context)) {
            try {
                findPc(pairing, client, internet)
            } catch (_: LanRevoked) {
                RevocationHandler.handleRevoked(context)
                val pc = settings.revokedPcName ?: "your PC"
                return Result.Failed("This phone was unpaired from $pc. Open Cloudwind to pair again.")
            }
        } else {
            null
        }
        settings.pcOnNetwork = lan != null

        var directCount = 0
        var cloudCount = 0
        var lastRetryMsg: String? = null
        val progressLock = Any()
        val report = { i: Int, name: String, via: String -> synchronized(progressLock) { onProgress(i, jobs.size, name, via) } }

        val claimed = ArrayList<SendJob>()
        try {
            // 1. Claim and check every job. The SHA-256 was computed while staging; only jobs queued by an
            //    older version need a hashing pass here.
            val ready = ArrayList<Ready>()
            for ((idx, job) in jobs.withIndex()) {
                if (shouldStop()) break
                var got = SendQueue.tryClaim(job.id)
                var tries = 0
                // Brief wait in case SendToPcActivity just handed off this job to SendWorker.
                while (!got && tries < 6 && !shouldStop()) {
                    try { Thread.sleep(250) } catch (_: InterruptedException) { break }
                    got = SendQueue.tryClaim(job.id)
                    tries++
                }
                if (!got) continue
                claimed += job
                val file = queue.fileFor(job)
                if (!file.exists()) {
                    queue.remove(job.id)
                    continue
                }
                val sha = job.sha256 ?: try {
                    file.inputStream().buffered().use { Crypto.hash(it) }.first
                } catch (e: IOException) {
                    lastRetryMsg = e.message ?: "Could not read file"
                    continue
                }
                ready += Ready(idx, job, file, sha, file.length())
            }

            // 2. Direct Wi-Fi to the PC first (instant, any size, resumable): one plan for the whole batch,
            //    then up to DIRECT_STREAMS uploads at once over kept-alive connections.
            var interrupted = false
            val delivered = HashSet<String>()
            val direct = lan
            if (direct != null && ready.isNotEmpty() && !shouldStop()) {
                val offsets: Map<String, Long>? = try {
                    direct.plan(ready.map { LanPlanItem(it.job.id, it.sha, it.size, delivery = it.job.delivery.wire) })
                        .want.associate { it.id to it.offset }
                } catch (_: LanRevoked) {
                    RevocationHandler.handleRevoked(context)
                    val pc = settings.revokedPcName ?: "your PC"
                    return Result.Failed("This phone was unpaired from $pc. Open Cloudwind to pair again.")
                } catch (_: LanUnavailable) {
                    null
                } catch (_: IOException) {
                    emptyMap() // the uploads ask again if they need to
                }
                if (offsets == null) {
                    lan = null
                } else {
                    val out = sendDirectAll(direct, ready, offsets, report, shouldStop)
                    if (out.revoked) {
                        RevocationHandler.handleRevoked(context)
                        val pc = settings.revokedPcName ?: "your PC"
                        return Result.Failed("This phone was unpaired from $pc. Open Cloudwind to pair again.")
                    }
                    delivered += out.delivered
                    directCount = out.delivered.size
                    interrupted = out.interrupted
                    if (out.lanLost) lan = null
                }
                if (lan == null) settings.pcOnNetwork = false
            }

            // 3. Fallback to the encrypted Cloud inbox (PC picks it up whenever it turns on).
            if (!interrupted) for (r in ready) {
                if (r.job.id in delivered) continue
                if (shouldStop()) break
                val job = r.job
                if (!Device.conditions(context, false).internet) {
                    lastRetryMsg = "No internet or home Wi-Fi right now"
                    continue
                }
                report(r.index, job.name, "Cloud inbox")
                val enc = queue.encFileFor(job)
                var stopBatch = false
                try {
                    queue.ensureFreeSpace(r.size + (r.size / 64) + 65_536)
                    enc.outputStream().buffered().use { out ->
                        Crypto.encrypt(
                            key = pairing.key,
                            name = job.name,
                            modified = job.createdAt,
                            open = { r.file.inputStream().buffered() },
                            out = out,
                            delivery = job.delivery.wire,
                        )
                    }
                    client.upload(job.objectId, enc, shouldStop = shouldStop)
                    enc.delete()
                    queue.remove(job.id)
                    cloudCount++
                } catch (_: UploadInterrupted) {
                    enc.delete()
                    stopBatch = true
                } catch (e: HttpError) {
                    enc.delete()
                    if (e.code == 401 || e.code == 403) {
                        return Result.Failed("Cloudwind rejected this phone's pairing token. Pair again.")
                    }
                    if (e.isTooLarge) {
                        queue.remove(job.id)
                        return Result.Failed("“${job.name}” is too large for the cloud inbox. Send it on your home Wi-Fi.")
                    }
                    lastRetryMsg = if (e.isInboxFull) "Cloud inbox is full; waiting for your PC" else (e.message ?: "Upload failed")
                } catch (e: IOException) {
                    enc.delete()
                    lastRetryMsg = e.message ?: "Network error"
                }
                if (stopBatch) break
            }
        } finally {
            claimed.forEach { SendQueue.release(it.id) }
            lan?.close()
        }

        val left = queue.list().let { all -> if (onlyIds == null) all.size else all.count { it.id in onlyIds } }
        return if (directCount + cloudCount > 0) {
            Result.Sent(directCount, cloudCount, left)
        } else if (left > 0) {
            Result.QueuedOffline(left, lastRetryMsg ?: "Waiting for a connection")
        } else {
            Result.Sent(0, 0, 0)
        }
    }

    private class Ready(val index: Int, val job: SendJob, val file: File, val sha: String, val size: Long)

    private class DirectOutcome(val delivered: Set<String>, val interrupted: Boolean, val lanLost: Boolean, val revoked: Boolean = false)

    /**
     * Upload [ready] over [DIRECT_STREAMS] parallel connections. Many small files are bound by per-file round
     * trips rather than bandwidth; two streams hide most of that (docs/LAN_SPEED.md). Each file is still one
     * resumable PUT. Stops picking new files once the user stops or the PC is lost.
     */
    private fun sendDirectAll(
        lan: LanClient,
        ready: List<Ready>,
        offsets: Map<String, Long>,
        report: (Int, String, String) -> Unit,
        shouldStop: () -> Boolean,
    ): DirectOutcome {
        val next = AtomicInteger(0)
        val delivered = ConcurrentHashMap.newKeySet<String>()
        val interrupted = AtomicBoolean(false)
        val lost = AtomicBoolean(false)
        val revoked = AtomicBoolean(false)
        val stop = { interrupted.get() || revoked.get() || shouldStop() }
        val worker = Runnable {
            while (!interrupted.get() && !lost.get() && !revoked.get()) {
                val i = next.getAndIncrement()
                if (i >= ready.size) return@Runnable
                val r = ready[i]
                if (shouldStop()) { interrupted.set(true); return@Runnable }
                report(r.index, r.job.name, "Direct Wi-Fi")
                try {
                    val offset = offsets[r.job.id]?.coerceIn(0L, r.size) ?: 0L
                    if (sendDirect(lan, r.file, r.job, r.sha, r.size, offset, stop)) {
                        queue.remove(r.job.id)
                        delivered += r.job.id
                    }
                } catch (_: UploadInterrupted) {
                    interrupted.set(true)
                } catch (_: LanRevoked) {
                    revoked.set(true)
                } catch (_: IOException) {
                    lost.set(true) // the PC went away; what is left goes through the cloud
                } catch (_: InterruptedException) {
                    interrupted.set(true)
                }
            }
        }
        val extra = (1 until minOf(DIRECT_STREAMS, ready.size)).map { Thread(worker, "cloudwind-send-$it").apply { start() } }
        worker.run()
        extra.forEach { it.join() }
        return DirectOutcome(delivered, interrupted.get(), lost.get(), revoked.get())
    }

    private fun findPc(pairing: dev.cloudwind.core.Pairing, client: WorkerClient, internet: Boolean): LanClient? {
        val fp = pairing.lanFingerprint ?: return null
        val candidates = mutableListOf<String>()
        settings.lastLanHost?.let { candidates += it }
        candidates += pairing.lanAddrs
        var hintPort: Int? = null
        if (internet) {
            try {
                client.lanHint()?.let { LanHint.decode(it, pairing.key) }?.let { h ->
                    candidates += h.addrs
                    hintPort = h.port.takeIf { it > 0 }
                }
            } catch (_: IOException) {}
        }
        val port = hintPort ?: pairing.lanPort ?: return null
        val devName = settings.effectiveDeviceName()
        val onPcName: (String) -> Unit = { name -> settings.pcName = name }
        val pendingOffer = pairing.pairToken?.takeIf { pairing.lanToken.isNullOrEmpty() }
        val token = pairing.effectiveLanToken()
        for (host in candidates.distinct()) {
            if (pendingOffer != null) {
                val probe = LanClient(host, port, fp, "", deviceName = devName, onPcName = onPcName)
                try {
                    val reply = probe.pair(pendingOffer, devName)
                    probe.close()
                    val updated = pairing.copy(
                        pairToken = null,
                        deviceId = reply.device_id,
                        lanToken = reply.lan_token,
                        pcName = reply.pc_name?.trim()?.takeIf { it.isNotEmpty() } ?: pairing.pcName,
                    )
                    store.savePairing(updated)
                    updated.pcName?.let { settings.pcName = it }
                    settings.lastLanHost = host
                    return LanClient(host, port, fp, reply.lan_token, deviceName = devName, onPcName = onPcName)
                } catch (e: LanRevoked) {
                    probe.close()
                    throw e
                } catch (_: IOException) {
                    probe.close()
                }
            } else {
                val c = LanClient(host, port, fp, token, deviceName = devName, onPcName = onPcName)
                try {
                    if (c.hello()) {
                        settings.lastLanHost = host
                        return c
                    }
                } catch (e: LanRevoked) {
                    c.close()
                    throw e
                }
                c.close()
            }
        }
        return null
    }

    private fun queryDropResumeOffset(lan: LanClient, job: SendJob, sha: String, size: Long): Long {
        val plan = lan.plan(listOf(LanPlanItem(job.id, sha, size, delivery = job.delivery.wire)))
        return plan.want.firstOrNull { it.id == job.id }?.offset?.coerceIn(0L, size) ?: 0L
    }

    private fun sendDirect(
        lan: LanClient,
        file: File,
        job: SendJob,
        sha: String,
        size: Long,
        startOffset: Long,
        shouldStop: () -> Boolean,
    ): Boolean {
        var offset = startOffset
        for (attempt in 0 until 4) {
            try {
                when (
                    val r = lan.send(
                        sha256 = sha,
                        size = size,
                        offset = offset,
                        name = job.name,
                        modified = job.createdAt,
                        objectId = null,
                        open = { file.inputStream() },
                        shouldStop = shouldStop,
                        delivery = job.delivery.wire,
                    )
                ) {
                    is LanSend.Stored -> return true
                    is LanSend.Conflict -> offset = r.have
                    is LanSend.Progress -> offset = r.have
                    LanSend.BadHash -> offset = 0L
                    LanSend.Busy -> Thread.sleep(2000)
                }
            } catch (e: UploadInterrupted) {
                throw e
            } catch (e: LanRevoked) {
                throw e
            } catch (e: LanUnavailable) {
                throw e
            } catch (e: IOException) {
                if (attempt >= 3 || shouldStop()) throw e
                try {
                    Thread.sleep(500)
                } catch (_: InterruptedException) {
                    throw UploadInterrupted()
                }
                // Re-query the PC's partial offset so large Wi-Fi drops resume instead of falling back to Cloud.
                offset = queryDropResumeOffset(lan, job, sha, size)
            }
        }
        throw LanUnavailable("Direct send did not finish")
    }

    private companion object {
        /** Parallel uploads for a multi-file share. */
        const val DIRECT_STREAMS = 2
    }
}

object SendScheduler {
    private const val WORK_NAME = "cloudwind-send-to-pc"

    fun enqueueBackground(context: Context) {
        val constraints = Constraints.Builder()
            .setRequiredNetworkType(NetworkType.CONNECTED)
            .build()
        val req = OneTimeWorkRequestBuilder<SendWorker>()
            .setConstraints(constraints)
            .setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
            .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 30, TimeUnit.SECONDS)
            .build()
        WorkManager.getInstance(context).enqueueUniqueWork(WORK_NAME, ExistingWorkPolicy.REPLACE, req)
    }

    fun cancel(context: Context) {
        WorkManager.getInstance(context).cancelUniqueWork(WORK_NAME)
    }
}

class SendWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        if (!running.compareAndSet(false, true)) return@withContext Result.retry()
        try {
            val ctx = applicationContext
            val runner = SendRunner(ctx)
            when (val res = runner.sendJobs(shouldStop = { isStopped })) {
                is SendRunner.Result.Sent -> {
                    val total = res.directCount + res.cloudCount
                    if (res.directCount > 0) OutboxScheduler.checkSoon(ctx) // the PC is reachable right now
                    if (total > 0) {
                        val route = when {
                            res.directCount > 0 && res.cloudCount == 0 -> "Sent directly over Wi-Fi"
                            res.cloudCount > 0 && res.directCount == 0 -> "Sent via Cloud inbox"
                            else -> "${res.directCount} direct · ${res.cloudCount} via Cloud"
                        }
                        Notifications.showSendResult(
                            ctx,
                            "Sent $total file${if (total == 1) "" else "s"} to PC",
                            route,
                        )
                    }
                    if (res.remaining > 0) Result.retry() else Result.success()
                }
                is SendRunner.Result.QueuedOffline -> Result.retry()
                is SendRunner.Result.Failed -> {
                    Notifications.showSendResult(ctx, "Send to PC failed", res.message)
                    Result.failure()
                }
                SendRunner.Result.NotPaired -> Result.failure()
            }
        } finally {
            running.set(false)
        }
    }

    companion object {
        val running = AtomicBoolean(false)
    }
}
