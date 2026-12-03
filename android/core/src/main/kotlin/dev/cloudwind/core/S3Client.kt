package dev.cloudwind.core

import java.io.File
import java.io.FileInputStream
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

/**
 * Direct phone-side client for any S3-compatible bucket (AWS S3, Cloudflare R2, Backblaze B2,
 * MinIO, Wasabi, DigitalOcean Spaces, Oracle Object Storage, Garage, Ceph RGW, etc.) using
 * standard AWS Signature Version 4 and pure `java.net.HttpURLConnection`.
 */
class S3Client(
    private val config: S3Config,
    private val maxObjectBytes: Long = S3Config.DEFAULT_MAX_OBJECT_BYTES,
    private val clockSecs: () -> Long = { System.currentTimeMillis() / 1000L },
) : CloudInboxClient {
    private val endpoint = parseEndpoint(config.endpoint)
    private val prefix = config.normalizedPrefix()
    private val capBytes = if (config.capBytes > 0L) config.capBytes else S3Config.DEFAULT_CAP_BYTES
    private val softBytes = (capBytes * 6L) / 10L

    private fun objKey(id: String) = "${prefix}o/$id"
    private fun lanHintKey() = "${prefix}meta/lan_hint"
    private fun phoneSeenKey() = "${prefix}meta/phone_seen"

    private fun buildTarget(key: String): Triple<String, String, String> {
        val (host, rawPath) = if (config.pathStyle) {
            val p = if (key.isEmpty()) {
                "${endpoint.basePath}/${config.bucket}"
            } else {
                "${endpoint.basePath}/${config.bucket}/${key.trimStart('/')}"
            }
            endpoint.authority to p
        } else {
            val h = "${config.bucket}.${endpoint.authority}"
            val p = if (key.isEmpty()) {
                endpoint.basePath.ifEmpty { "/" }
            } else {
                "${endpoint.basePath}/${key.trimStart('/')}"
            }
            h to p
        }
        val canonicalUri = encodeUriPath(rawPath)
        val url = "${endpoint.scheme}://$host$canonicalUri"
        return Triple(host, canonicalUri, url)
    }

    private fun openSigned(
        method: String,
        key: String,
        query: List<Pair<String, String>> = emptyList(),
        payloadSha256: String = EMPTY_SHA256,
    ): HttpURLConnection {
        val (host, canonicalUri, baseUrl) = buildTarget(key)
        val canonicalQuery = canonicalQueryString(query)
        val fullUrl = if (canonicalQuery.isEmpty()) baseUrl else "$baseUrl?$canonicalQuery"
        val signed = signV4(
            method = method,
            canonicalUri = canonicalUri,
            canonicalQuery = canonicalQuery,
            host = host,
            payloadSha256 = payloadSha256,
            unixSecs = clockSecs(),
            region = config.region,
            accessKeyId = config.accessKeyId,
            secretAccessKey = config.secretAccessKey,
        )
        val c = URL(fullUrl).openConnection() as HttpURLConnection
        c.requestMethod = method
        c.connectTimeout = 15_000
        c.readTimeout = 60_000
        c.setRequestProperty("host", host)
        c.setRequestProperty("x-amz-date", signed.amzDate)
        c.setRequestProperty("x-amz-content-sha256", payloadSha256)
        c.setRequestProperty("authorization", signed.authorization)
        return c
    }

    private fun readBody(c: HttpURLConnection, okCodes: Set<Int>): String {
        val code = c.responseCode
        val text = (if (code in 200..299) c.inputStream else c.errorStream)
            ?.bufferedReader()
            ?.use { it.readText() }
            ?: ""
        if (code !in okCodes) {
            val s3Code = xmlTagText(text, "Code")
            val s3Msg = xmlTagText(text, "Message")
            val msg = listOfNotNull(s3Code, s3Msg).joinToString(": ").ifEmpty { text.take(200) }
            val reason = when {
                s3Code.equals("NoSuchUpload", ignoreCase = true) -> "unknown_upload"
                s3Code.equals("SlowDown", ignoreCase = true) -> "rate_limited"
                else -> s3Code
            }
            val mappedCode = if (code == 503 && s3Code.equals("SlowDown", ignoreCase = true)) 429 else code
            throw HttpError(
                code = mappedCode,
                message = msg,
                reason = reason,
                retryAfterSecs = c.getHeaderField("retry-after")?.toIntOrNull(),
            )
        }
        return text
    }

    private fun putBytes(key: String, bytes: ByteArray, contentType: String) {
        val sha = sha256Hex(bytes)
        val c = openSigned("PUT", key, emptyList(), sha)
        c.doOutput = true
        c.setRequestProperty("content-type", contentType)
        c.setFixedLengthStreamingMode(bytes.size)
        c.outputStream.use { it.write(bytes) }
        readBody(c, setOf(200, 201, 204))
    }

    private fun putFileSlice(
        key: String,
        query: List<Pair<String, String>>,
        file: File,
        offset: Long,
        len: Long,
        contentType: String?,
    ): Pair<String, String?> {
        val sha = sha256FileRange(file, offset, len)
        val c = openSigned("PUT", key, query, sha)
        c.doOutput = true
        if (contentType != null) c.setRequestProperty("content-type", contentType)
        c.setFixedLengthStreamingMode(len)
        FileInputStream(file).use { fin ->
            fin.channel.position(offset)
            c.outputStream.use { os ->
                val buf = ByteArray(64 * 1024)
                var left = len
                while (left > 0L) {
                    val n = fin.read(buf, 0, minOf(buf.size.toLong(), left).toInt())
                    if (n < 0) throw IOException("file shorter than expected")
                    os.write(buf, 0, n)
                    left -= n
                }
            }
        }
        val text = readBody(c, setOf(200, 201))
        val etag = c.getHeaderField("etag") ?: c.getHeaderField("ETag")
        return text to etag
    }

    private fun deleteObject(key: String) {
        val c = openSigned("DELETE", key)
        readBody(c, setOf(200, 204, 404))
    }

    private fun listObjects(fullPrefix: String, maxKeys: Int? = null): List<S3Object> {
        val all = ArrayList<S3Object>()
        var token: String? = null
        repeat(MAX_LIST_PAGES) {
            val q = mutableListOf("list-type" to "2", "prefix" to fullPrefix)
            if (maxKeys != null) q += "max-keys" to maxKeys.toString()
            if (token != null) q += "continuation-token" to token!!
            val xml = readBody(openSigned("GET", "", q), setOf(200))
            val (page, next) = parseListObjectsV2(xml)
            all += page
            if (maxKeys != null || next.isNullOrEmpty()) return all
            token = next
        }
        return all
    }

    /** Record phone activity at most once every 10 minutes so the PC's watchdog knows the phone is alive. */
    private fun touchPhoneBestEffort() {
        val now = clockSecs()
        val key = "${endpoint.authority}/${config.bucket}/$prefix"
        val prev = lastHeartbeatByBucket[key] ?: 0L
        if (now - prev < 600L) return
        try {
            putBytes(phoneSeenKey(), now.toString().toByteArray(Charsets.UTF_8), "text/plain; charset=utf-8")
            lastHeartbeatByBucket[key] = now
        } catch (_: IOException) {
            // Best-effort heartbeat; never fail a backup pass over it.
        }
    }

    /**
     * Mirror Worker's `makeRoom`: above the 60% soft line, evict oldest already-synced copies
     * (ONLY objects with a PC receipt in `r/{id}`). Unsynced objects are NEVER touched.
     * Throws HTTP 507 (`inbox_full`) if the hard cap would still be exceeded.
     */
    private fun makeRoom(need: Long) {
        val objs = listObjects(prefix)
        val oPrefix = "${prefix}o/"
        val rPrefix = "${prefix}r/"

        val receipts = HashMap<String, Long>()
        for (o in objs) {
            if (o.key.startsWith(rPrefix)) {
                val id = o.key.removePrefix(rPrefix)
                if (WorkerClient.ID.matches(id)) receipts[id] = o.lastModified
            }
        }

        var used = 0L
        val evictable = ArrayList<Triple<String, Long, Long>>() // (key, size, syncedAt)
        for (o in objs) {
            if (o.key.startsWith(oPrefix)) {
                val id = o.key.removePrefix(oPrefix)
                if (WorkerClient.ID.matches(id)) {
                    used += o.size
                    val syncedAt = receipts[id]
                    if (syncedAt != null) evictable += Triple(o.key, o.size, syncedAt)
                }
            }
        }

        if (used + need > softBytes && evictable.isNotEmpty()) {
            evictable.sortBy { it.third }
            for ((k, sz, _) in evictable) {
                if (used + need <= softBytes) break
                try {
                    deleteObject(k)
                    used = (used - sz).coerceAtLeast(0L)
                } catch (_: IOException) {
                    break
                }
            }
        }

        if (used + need > capBytes) {
            throw HttpError(
                code = 507,
                message = "inbox_full",
                reason = "inbox_full",
                freeBytes = (capBytes - used).coerceAtLeast(0L),
            )
        }
    }

    override fun checkAccess(): Boolean = try {
        val q = listOf("list-type" to "2", "max-keys" to "1", "prefix" to prefix)
        openSigned("GET", "", q).responseCode == 200
    } catch (_: IOException) {
        false
    }

    override fun upload(
        id: String,
        file: File,
        resume: ResumeState?,
        onState: (ResumeState?) -> Unit,
        shouldStop: () -> Boolean,
    ) {
        require(WorkerClient.ID.matches(id)) { "bad id" }
        val size = file.length()
        if (size > maxObjectBytes) {
            throw HttpError(413, "object_too_large", reason = "object_too_large")
        }
        val key = objKey(id)
        if (size <= WorkerClient.SINGLE_MAX) {
            makeRoom(size)
            putFileSlice(key, emptyList(), file, 0L, size, "application/octet-stream")
            touchPhoneBestEffort()
            return
        }
        val valid = resume?.takeIf { validResume(it, size) }
        if (valid == null) makeRoom(size)
        try {
            multipart(key, file, size, valid, onState, shouldStop)
            touchPhoneBestEffort()
        } catch (e: HttpError) {
            if (e.reason == "unknown_upload" && valid != null) {
                onState(null)
                makeRoom(size)
                multipart(key, file, size, null, onState, shouldStop)
                touchPhoneBestEffort()
            } else {
                throw e
            }
        }
    }

    private fun validResume(r: ResumeState, size: Long): Boolean =
        r.uploadId.isNotEmpty() &&
            r.parts.withIndex().all { (i, p) -> p.partNumber == i + 1 } &&
            r.parts.size * WorkerClient.PART_SIZE <= size + WorkerClient.PART_SIZE

    private fun multipart(
        key: String,
        file: File,
        size: Long,
        resume: ResumeState?,
        onState: (ResumeState?) -> Unit,
        shouldStop: () -> Boolean,
    ) {
        var state = resume ?: run {
            val xml = readBody(openSigned("POST", key, listOf("uploads" to "")), setOf(200))
            val uploadId = xmlTagText(xml, "UploadId")?.takeIf { it.isNotEmpty() }
                ?: throw IOException("S3 CreateMultipartUpload returned no UploadId")
            ResumeState(uploadId).also { onState(it) }
        }
        var n = state.parts.size + 1
        var off = (n - 1) * WorkerClient.PART_SIZE
        var parts = state.parts
        while (off < size) {
            if (shouldStop()) throw UploadInterrupted()
            val len = minOf(WorkerClient.PART_SIZE, size - off)
            val (_, etag) = putFileSlice(
                key = key,
                query = listOf("partNumber" to n.toString(), "uploadId" to state.uploadId),
                file = file,
                offset = off,
                len = len,
                contentType = null,
            )
            if (etag.isNullOrEmpty()) throw IOException("S3 UploadPart missing ETag header")
            parts = parts + UploadedPart(n, etag)
            state = ResumeState(state.uploadId, parts)
            onState(state)
            n++
            off += len
        }
        val completeXml = buildString {
            append("<CompleteMultipartUpload>")
            for (p in parts) {
                append("<Part><PartNumber>").append(p.partNumber).append("</PartNumber><ETag>")
                append(xmlEscape(p.etag)).append("</ETag></Part>")
            }
            append("</CompleteMultipartUpload>")
        }.toByteArray(Charsets.UTF_8)
        val sha = sha256Hex(completeXml)
        val done = openSigned("POST", key, listOf("uploadId" to state.uploadId), sha)
        done.doOutput = true
        done.setRequestProperty("content-type", "application/xml")
        done.setFixedLengthStreamingMode(completeXml.size)
        done.outputStream.use { it.write(completeXml) }
        readBody(done, setOf(200))
        onState(null)
    }

    override fun abortUpload(id: String, uploadId: String) {
        val c = openSigned("DELETE", objKey(id), listOf("uploadId" to uploadId))
        readBody(c, setOf(200, 204, 404))
    }

    override fun lanHint(): String? = try {
        val text = readBody(openSigned("GET", lanHintKey()), setOf(200)).trim()
        text.ifEmpty { null }
    } catch (e: HttpError) {
        if (e.code == 404) null else throw e
    }

    override fun limits(): Limits {
        val objs = listObjects("${prefix}o/")
        var used = 0L
        for (o in objs) {
            val id = o.key.removePrefix("${prefix}o/")
            if (WorkerClient.ID.matches(id)) used += o.size
        }
        return Limits(
            cap_bytes = capBytes,
            soft_bytes = softBytes,
            free_bytes = (capBytes - used).coerceAtLeast(0L),
            max_object_bytes = maxObjectBytes,
        )
    }

    override fun status(since: Long): StatusResponse {
        touchPhoneBestEffort()
        val objs = listObjects(prefix)
        val oPrefix = "${prefix}o/"
        val rPrefix = "${prefix}r/"

        val oMap = HashMap<String, S3Object>()
        val rMap = HashMap<String, S3Object>()
        var used = 0L

        for (o in objs) {
            when {
                o.key.startsWith(oPrefix) -> {
                    val id = o.key.removePrefix(oPrefix)
                    if (WorkerClient.ID.matches(id)) {
                        oMap[id] = o
                        used += o.size
                    }
                }
                o.key.startsWith(rPrefix) -> {
                    val id = o.key.removePrefix(rPrefix)
                    if (WorkerClient.ID.matches(id)) {
                        rMap[id] = o
                    }
                }
            }
        }

        val allIds = LinkedHashSet<String>(oMap.size + rMap.size)
        allIds.addAll(oMap.keys)
        allIds.addAll(rMap.keys)

        val statuses = ArrayList<ObjectStatus>()
        for (id in allIds) {
            val obj = oMap[id]
            val rcpt = rMap[id]
            val uploadedAt = obj?.lastModified ?: rcpt?.lastModified ?: 0L
            val syncedAt = rcpt?.lastModified
            if (since > 0L && uploadedAt < since && (syncedAt == null || syncedAt < since)) {
                continue
            }
            statuses += ObjectStatus(
                id = id,
                state = if (rcpt != null) "synced" else "uploaded",
                size = obj?.size ?: 0L,
                uploaded_at = uploadedAt,
                synced_at = syncedAt,
            )
        }
        statuses.sortBy { it.uploaded_at }

        return StatusResponse(
            objects = statuses,
            inbox_bytes = used,
            limits = Limits(
                cap_bytes = capBytes,
                soft_bytes = softBytes,
                free_bytes = (capBytes - used).coerceAtLeast(0L),
                max_object_bytes = maxObjectBytes,
            ),
        )
    }

    internal data class S3Object(val key: String, val size: Long, val lastModified: Long)
    internal data class ParsedEndpoint(val scheme: String, val authority: String, val basePath: String)
    internal data class SigV4Result(val amzDate: String, val authorization: String)

    companion object {
        private const val EMPTY_SHA256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        private const val MAX_LIST_PAGES = 50
        private val lastHeartbeatByBucket = java.util.concurrent.ConcurrentHashMap<String, Long>()

        internal fun parseEndpoint(raw: String): ParsedEndpoint {
            val trimmed = raw.trim().trimEnd('/')
            val (scheme, rest) = when {
                trimmed.startsWith("https://") -> "https" to trimmed.removePrefix("https://")
                trimmed.startsWith("http://") -> "http" to trimmed.removePrefix("http://")
                else -> throw IllegalArgumentException("S3 endpoint must start with https:// or http://")
            }
            val slash = rest.indexOf('/')
            val authority = if (slash >= 0) rest.substring(0, slash) else rest
            val basePath = if (slash >= 0) rest.substring(slash).trimEnd('/') else ""
            require(authority.isNotEmpty()) { "S3 endpoint host is missing" }
            return ParsedEndpoint(scheme, authority, basePath)
        }

        internal fun signV4(
            method: String,
            canonicalUri: String,
            canonicalQuery: String,
            host: String,
            payloadSha256: String,
            unixSecs: Long,
            region: String,
            accessKeyId: String,
            secretAccessKey: String,
        ): SigV4Result {
            val (amzDate, dateStamp) = formatAmzDate(unixSecs)
            val canonicalHeaders = "host:$host\nx-amz-content-sha256:$payloadSha256\nx-amz-date:$amzDate\n"
            val signedHeaders = "host;x-amz-content-sha256;x-amz-date"
            val canonicalRequest = "$method\n$canonicalUri\n$canonicalQuery\n$canonicalHeaders\n$signedHeaders\n$payloadSha256"
            val scope = "$dateStamp/$region/s3/aws4_request"
            val stringToSign = "AWS4-HMAC-SHA256\n$amzDate\n$scope\n${sha256Hex(canonicalRequest.toByteArray(Charsets.UTF_8))}"

            val kDate = hmacSha256("AWS4$secretAccessKey".toByteArray(Charsets.UTF_8), dateStamp.toByteArray(Charsets.UTF_8))
            val kRegion = hmacSha256(kDate, region.toByteArray(Charsets.UTF_8))
            val kService = hmacSha256(kRegion, "s3".toByteArray(Charsets.UTF_8))
            val kSigning = hmacSha256(kService, "aws4_request".toByteArray(Charsets.UTF_8))
            val signature = Crypto.hex(hmacSha256(kSigning, stringToSign.toByteArray(Charsets.UTF_8)))

            val auth = "AWS4-HMAC-SHA256 Credential=$accessKeyId/$scope, SignedHeaders=$signedHeaders, Signature=$signature"
            return SigV4Result(amzDate, auth)
        }

        private fun hmacSha256(key: ByteArray, data: ByteArray): ByteArray {
            val mac = Mac.getInstance("HmacSHA256")
            mac.init(SecretKeySpec(key, "HmacSHA256"))
            return mac.doFinal(data)
        }

        private fun sha256Hex(data: ByteArray): String =
            Crypto.hex(MessageDigest.getInstance("SHA-256").digest(data))

        private fun sha256FileRange(file: File, offset: Long, len: Long): String {
            val md = MessageDigest.getInstance("SHA-256")
            FileInputStream(file).use { fin ->
                fin.channel.position(offset)
                val buf = ByteArray(64 * 1024)
                var left = len
                while (left > 0L) {
                    val n = fin.read(buf, 0, minOf(buf.size.toLong(), left).toInt())
                    if (n < 0) throw IOException("file shorter than expected while hashing")
                    md.update(buf, 0, n)
                    left -= n
                }
            }
            return Crypto.hex(md.digest())
        }

        internal fun uriEncode(s: String, encodeSlash: Boolean): String {
            val hex = "0123456789ABCDEF"
            val bytes = s.toByteArray(Charsets.UTF_8)
            val out = StringBuilder(bytes.size)
            for (b in bytes) {
                val c = b.toInt() and 0xFF
                val unreserved = (c in 'A'.code..'Z'.code) || (c in 'a'.code..'z'.code) ||
                    (c in '0'.code..'9'.code) || c == '-'.code || c == '_'.code || c == '.'.code || c == '~'.code
                if (unreserved || (!encodeSlash && c == '/'.code)) {
                    out.append(c.toChar())
                } else {
                    out.append('%').append(hex[c ushr 4]).append(hex[c and 0x0F])
                }
            }
            return out.toString()
        }

        internal fun encodeUriPath(path: String): String {
            val normalized = if (path.startsWith("/")) path else "/$path"
            return uriEncode(normalized, encodeSlash = false)
        }

        internal fun canonicalQueryString(params: List<Pair<String, String>>): String {
            if (params.isEmpty()) return ""
            return params
                .map { (k, v) -> uriEncode(k, true) to uriEncode(v, true) }
                .sortedWith(compareBy<Pair<String, String>> { it.first }.thenBy { it.second })
                .joinToString("&") { (k, v) -> "$k=$v" }
        }

        /** Convert Unix epoch seconds to UTC `(YYYYMMDDTHHMMSSZ, YYYYMMDD)` via Howard Hinnant's civil algorithm. */
        internal fun formatAmzDate(unixSecs: Long): Pair<String, String> {
            val days = unixSecs / 86_400L
            val rem = unixSecs % 86_400L
            val hour = rem / 3600L
            val min = (rem % 3600L) / 60L
            val sec = rem % 60L

            val z = days + 719_468L
            val era = (if (z >= 0L) z else z - 146_096L) / 146_097L
            val doe = z - era * 146_097L
            val yoe = (doe - doe / 1460L + doe / 36_524L - doe / 146_096L) / 365L
            var y = yoe + era * 400L
            val doy = doe - (365L * yoe + yoe / 4L - yoe / 100L)
            val mp = (5L * doy + 2L) / 153L
            val d = doy - (153L * mp + 2L) / 5L + 1L
            val m = if (mp < 10L) mp + 3L else mp - 9L
            if (m <= 2L) y += 1L

            val dateStamp = "%04d%02d%02d".format(y, m, d)
            val amzDate = "%sT%02d%02d%02dZ".format(dateStamp, hour, min, sec)
            return amzDate to dateStamp
        }

        internal fun parseIso8601Utc(s: String): Long? {
            val t = s.trim()
            if (t.length < 19) return null
            val y = t.substring(0, 4).toLongOrNull() ?: return null
            val m = t.substring(5, 7).toIntOrNull() ?: return null
            val d = t.substring(8, 10).toIntOrNull() ?: return null
            val hh = t.substring(11, 13).toLongOrNull() ?: return null
            val mm = t.substring(14, 16).toLongOrNull() ?: return null
            val ss = t.substring(17, 19).toLongOrNull() ?: return null
            if (m !in 1..12 || d !in 1..31 || hh !in 0..23 || mm !in 0..59 || ss !in 0..60) return null
            val yAdj = if (m <= 2) y - 1L else y
            val era = (if (yAdj >= 0L) yAdj else yAdj - 399L) / 400L
            val yoe = yAdj - era * 400L
            val mp = (if (m > 2) m - 3 else m + 9).toLong()
            val doy = (153L * mp + 2L) / 5L + d.toLong() - 1L
            val doe = yoe * 365L + yoe / 4L - yoe / 100L + doy
            val days = era * 146_097L + doe - 719_468L
            if (days < 0L) return null
            return days * 86_400L + hh * 3600L + mm * 60L + ss
        }

        internal fun xmlEscape(s: String): String = s
            .replace("&", "&amp;")
            .replace("<", "&lt;")
            .replace(">", "&gt;")
            .replace("\"", "&quot;")
            .replace("'", "&apos;")

        internal fun xmlUnescape(s: String): String {
            if ('&' !in s) return s
            val out = StringBuilder(s.length)
            var i = 0
            while (i < s.length) {
                val amp = s.indexOf('&', i)
                if (amp < 0) {
                    out.append(s, i, s.length)
                    break
                }
                out.append(s, i, amp)
                val semi = s.indexOf(';', amp + 1)
                if (semi < 0) {
                    out.append(s, amp, s.length)
                    break
                }
                val ent = s.substring(amp + 1, semi)
                when {
                    ent == "amp" -> out.append('&')
                    ent == "lt" -> out.append('<')
                    ent == "gt" -> out.append('>')
                    ent == "quot" -> out.append('"')
                    ent == "apos" -> out.append('\'')
                    ent.startsWith("#x") || ent.startsWith("#X") -> {
                        val cp = ent.substring(2).toIntOrNull(16)
                        if (cp != null) out.append(cp.toChar()) else out.append("&$ent;")
                    }
                    ent.startsWith("#") -> {
                        val cp = ent.substring(1).toIntOrNull()
                        if (cp != null) out.append(cp.toChar()) else out.append("&$ent;")
                    }
                    else -> out.append("&$ent;")
                }
                i = semi + 1
            }
            return out.toString()
        }

        internal fun xmlBlocks(xml: String, tag: String): List<String> {
            val out = ArrayList<String>()
            var pos = 0
            while (pos < xml.length) {
                val lt = xml.indexOf('<', pos)
                if (lt < 0) break
                val gt = xml.indexOf('>', lt + 1)
                if (gt < 0) break
                val header = xml.substring(lt + 1, gt).trim()
                if (header.startsWith("/") || header.startsWith("?") || header.startsWith("!") || header.endsWith("/")) {
                    pos = gt + 1
                    continue
                }
                val fullName = header.substringBefore(' ').substringBefore('\t').substringBefore('\n')
                val localName = fullName.substringAfterLast(':')
                if (localName == tag) {
                    val closePat = "</$fullName>"
                    val closeIdx = xml.indexOf(closePat, gt + 1)
                    if (closeIdx >= 0) {
                        out += xml.substring(gt + 1, closeIdx)
                        pos = closeIdx + closePat.length
                        continue
                    }
                }
                pos = gt + 1
            }
            return out
        }

        internal fun xmlTagText(xml: String, tag: String): String? =
            xmlBlocks(xml, tag).firstOrNull()?.let(::xmlUnescape)

        internal fun parseListObjectsV2(xml: String): Pair<List<S3Object>, String?> {
            val list = ArrayList<S3Object>()
            for (block in xmlBlocks(xml, "Contents")) {
                val key = xmlTagText(block, "Key") ?: continue
                val size = xmlTagText(block, "Size")?.trim()?.toLongOrNull() ?: 0L
                val lm = xmlTagText(block, "LastModified")?.let(::parseIso8601Utc) ?: 0L
                list += S3Object(key, size, lm)
            }
            val truncated = xmlTagText(xml, "IsTruncated")?.trim().equals("true", ignoreCase = true)
            val next = if (truncated) xmlTagText(xml, "NextContinuationToken")?.takeIf { it.isNotEmpty() } else null
            return list to next
        }
    }
}
