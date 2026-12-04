package dev.cloudwind.core

import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.URLEncoder
import java.security.MessageDigest
import java.security.SecureRandom
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.Base64
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLSocketFactory
import javax.net.ssl.X509TrustManager
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/** `Authorization` token for the LAN link. Derived from the library key, so only paired phones can compute it. */
fun lanAuthToken(key: ByteArray): String {
    val mac = Mac.getInstance("HmacSHA256")
    mac.init(SecretKeySpec(key, "HmacSHA256"))
    return Crypto.hex(mac.doFinal("cloudwind/lan-auth/v1".toByteArray()))
}

@Serializable data class LanPlanItem(val id: String, val sha256: String, val size: Long, val object_id: String? = null, val delivery: String? = null)
@Serializable data class LanWant(val id: String, val offset: Long = 0)
@Serializable data class LanPlan(val have: List<String> = emptyList(), val cloud: List<String> = emptyList(), val want: List<LanWant> = emptyList())
@Serializable private data class LanPlanRequest(val items: List<LanPlanItem>)
@Serializable private data class HaveBody(val have: Long = 0)

sealed interface LanSend {
    /** Verified and stored on the PC. `duplicate` means it already had these bytes. */
    data class Stored(val duplicate: Boolean) : LanSend
    data class Progress(val have: Long) : LanSend
    data class Conflict(val have: Long) : LanSend
    data object BadHash : LanSend
    data object Busy : LanSend
}

/** The PC can't be reached or authenticated on this network. */
class LanUnavailable(message: String, cause: Throwable? = null) : IOException(message, cause)

/**
 * Talks to the PC over HTTPS, trusting exactly one certificate: the one whose SHA-256 fingerprint was in the
 * pairing QR. No certificate authority is involved, so a look-alike PC on the same Wi-Fi is rejected.
 */
class LanClient(
    private val host: String,
    private val port: Int,
    pinSha256Hex: String,
    private val token: String,
    private val connectTimeoutMs: Int = 1500,
    internal val readTimeoutMs: Int = 30_000,
    val deviceName: String? = null,
) : java.io.Closeable {
    private val json = Json { ignoreUnknownKeys = true }
    internal val http = LanHttp(host, port, pinnedFactory(pinSha256Hex.lowercase()), connectTimeoutMs, readTimeoutMs)
    internal val auth: List<Pair<String, String>> = buildList {
        add("Authorization" to "Bearer $token")
        deviceName?.let { ShelfSync.encodeDeviceName(it) }?.takeIf { it.isNotEmpty() }?.let {
            add(ShelfSync.HEADER_DEVICE_NAME to it)
        }
    }

    /** Drop idle connections (they also expire on their own). */
    override fun close() = http.close()

    /** True if the PC at this address presents the pinned certificate and accepts our token. */
    fun hello(): Boolean = try {
        http.exchange("GET", "/lan/v1/hello", auth).use { it.code == 200 }
    } catch (e: IOException) {
        false
    }

    fun plan(items: List<LanPlanItem>): LanPlan {
        val body = json.encodeToString(LanPlanRequest.serializer(), LanPlanRequest(items)).toByteArray()
        val r = http.exchange("POST", "/lan/v1/plan", auth + ("Content-Type" to "application/json"), body.size.toLong()) { it.write(body) }
        val text = r.text()
        if (r.code != 200) throw LanUnavailable("PC refused the plan: HTTP ${r.code}")
        return json.decodeFromString(LanPlan.serializer(), text)
    }

    /**
     * Send `size` bytes of the file starting at `offset`. `open` yields a fresh stream of the whole file
     * (we skip to `offset`). `shouldStop` is checked every chunk; stopping leaves the PC with a resumable partial.
     */
    fun send(
        sha256: String, size: Long, offset: Long, name: String, modified: Long?, objectId: String?,
        open: () -> InputStream, shouldStop: () -> Boolean = { false }, folder: String? = null,
        delivery: String? = null,
    ): LanSend {
        val cleanFolder = folder?.trim()?.ifEmpty { null }
        val cleanDelivery = delivery?.trim()?.ifEmpty { null }
        val q = buildString {
            append("?size=$size&offset=$offset&name=${URLEncoder.encode(name, "UTF-8")}")
            if (cleanFolder != null) append("&folder=${URLEncoder.encode(cleanFolder, "UTF-8")}")
            if (cleanDelivery != null) append("&delivery=${URLEncoder.encode(cleanDelivery, "UTF-8")}")
            if (modified != null) append("&modified=$modified")
            if (objectId != null) append("&object=${URLEncoder.encode(objectId, "UTF-8")}")
        }
        val r = http.exchange("PUT", "/lan/v1/file/$sha256$q", auth, size - offset) { out ->
            open().use { input ->
                var skipped = 0L
                while (skipped < offset) { val n = input.skip(offset - skipped); if (n <= 0) throw IOException("file shorter than expected"); skipped += n }
                val buf = ByteArray(BUF)
                var left = size - offset
                while (left > 0) {
                    if (shouldStop()) throw UploadInterrupted()
                    val n = input.read(buf, 0, minOf(buf.size.toLong(), left).toInt())
                    if (n < 0) throw IOException("file shorter than expected")
                    out.write(buf, 0, n); left -= n
                }
            }
        }
        val code = r.code
        val text = r.text()
        fun have() = try { json.decodeFromString(HaveBody.serializer(), text).have } catch (e: Exception) { 0L }
        return when (code) {
            200 -> LanSend.Stored(duplicate = text.contains("\"stored\":false"))
            202 -> LanSend.Progress(have())
            409 -> LanSend.Conflict(have())
            422 -> LanSend.BadHash
            423 -> LanSend.Busy
            401, 403 -> throw LanUnavailable("PC rejected this phone")
            else -> throw IOException("PC replied HTTP $code")
        }
    }

    /**
     * What the PC has queued for this phone. Long-polls: the PC answers at once if something is waiting,
     * otherwise after up to [waitSecs] (0..25) seconds. Throws [OutboxUnsupported] on an older PC.
     */
    fun outbox(waitSecs: Int): List<OutboxItem> {
        val w = Outbox.clampWait(waitSecs)
        val r = http.exchange("GET", "/lan/v1/outbox?wait=$w", auth, readTimeoutMs = maxOf(readTimeoutMs, (w + 15) * 1000))
        val text = r.text()
        return when (val code = r.code) {
            200 -> Outbox.parse(text)
            404 -> throw OutboxUnsupported()
            401, 403 -> throw LanUnavailable("PC rejected this phone")
            else -> throw IOException("PC replied HTTP $code")
        }
    }

    /**
     * Download one outbox file, resuming at [offset] with a `Range` request. [sink] is called once with
     * `append = true` when the PC resumed (206) or `false` when it sent the whole file (200): the caller must
     * then truncate. [shouldStop] is checked every chunk; stopping throws [UploadInterrupted] and leaves the
     * partial in the sink for next time.
     */
    fun fetchOutbox(
        id: String,
        offset: Long,
        sink: (append: Boolean) -> OutputStream,
        shouldStop: () -> Boolean = { false },
        onBytes: (total: Long) -> Unit = {},
    ): OutboxFetch {
        require(Outbox.isValidId(id)) { "bad outbox id" }
        val headers = auth + ("Accept-Encoding" to "identity") + // byte offsets must mean file offsets
            listOfNotNull(Outbox.rangeHeader(offset)?.let { "Range" to it })
        val r = http.exchange("GET", "/lan/v1/outbox/$id", headers)
        r.use {
            val append = when (val code = r.code) {
                206 -> {
                    if (Outbox.contentRangeStart(r.header("content-range")) != offset) return OutboxFetch.RangeRejected
                    true
                }
                200 -> false
                404, 410 -> return OutboxFetch.Gone
                416 -> return OutboxFetch.RangeRejected
                401, 403 -> throw LanUnavailable("PC rejected this phone")
                else -> throw IOException("PC replied HTTP $code")
            }
            var total = if (append) offset else 0L
            sink(append).use { out ->
                val buf = ByteArray(BUF)
                while (true) {
                    if (shouldStop()) throw UploadInterrupted()
                    val n = r.body.read(buf)
                    if (n < 0) break
                    out.write(buf, 0, n)
                    total += n
                    onBytes(total)
                }
            }
            return OutboxFetch.Done(total)
        }
    }

    /** Tell the PC this item is safely on the phone. Idempotent; true once the PC has let go of it (204, or 404 = already gone). */
    fun ackOutbox(id: String): Boolean {
        require(Outbox.isValidId(id)) { "bad outbox id" }
        val r = http.exchange("POST", "/lan/v1/outbox/$id/ack", auth, 0)
        r.close()
        return when (val code = r.code) {
            200, 204, 404 -> true
            401, 403 -> throw LanUnavailable("PC rejected this phone")
            else -> throw IOException("PC replied HTTP $code")
        }
    }

    private fun pinnedFactory(pin: String): SSLSocketFactory {
        val tm = object : X509TrustManager {
            override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String) = throw CertificateException("no client auth")
            override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) {
                val got = Crypto.hex(MessageDigest.getInstance("SHA-256").digest(chain[0].encoded))
                if (!MessageDigest.isEqual(got.toByteArray(), pin.toByteArray())) throw CertificateException("certificate does not match the paired PC")
            }
            override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
        }
        val ctx = SSLContext.getInstance("TLS")
        ctx.init(null, arrayOf(tm), SecureRandom())
        return ctx.socketFactory
    }

    private companion object {
        const val BUF = 256 * 1024
    }
}

/** The PC's address announcement, encrypted with the library key so the cloud learns nothing from it. */
@Serializable
data class LanHint(val addrs: List<String> = emptyList(), val port: Int = 0, val at: Long = 0) {
    companion object {
        fun decode(payload: String, key: ByteArray): LanHint? = try {
            val out = java.io.ByteArrayOutputStream()
            Crypto.decrypt(key, Base64.getUrlDecoder().decode(payload).inputStream(), out)
            Json { ignoreUnknownKeys = true }.decodeFromString(serializer(), out.toString(Charsets.UTF_8))
        } catch (e: Exception) {
            null
        }
    }
}

/** Find the PC: try the last address that worked, then the announced ones. First pinned handshake wins. */
class LanFinder(
    private val pin: String,
    private val token: String,
    private val port: Int,
    private val deviceName: String? = null,
) {
    fun find(candidates: List<String>, hintPort: Int? = null): LanClient? {
        for (host in candidates.distinct()) {
            val c = LanClient(host, hintPort ?: port, pin, token, deviceName = deviceName)
            if (c.hello()) return c
            c.close()
        }
        return null
    }
}

