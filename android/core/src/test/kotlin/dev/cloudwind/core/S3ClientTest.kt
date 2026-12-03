package dev.cloudwind.core

import com.sun.net.httpserver.HttpExchange
import com.sun.net.httpserver.HttpServer
import java.io.File
import java.io.RandomAccessFile
import java.net.InetSocketAddress
import java.net.URLDecoder
import java.util.Base64
import java.util.concurrent.ConcurrentHashMap
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class S3ClientTest {
    private val objects = ConcurrentHashMap<String, Pair<ByteArray, Long>>()
    private val partsSeen = mutableListOf<Int>()
    private val abortedUploads = mutableListOf<String>()
    private var startCount = 0
    private var failPart: Int? = null
    private var staleUploadId: String? = null
    private var completeXml = ""
    private var rejectAuth = false

    private val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0).apply {
        createContext("/") { ex -> handle(ex) }
        start()
    }

    private fun s3Config(capBytes: Long = S3Config.DEFAULT_CAP_BYTES) = S3Config(
        endpoint = "http://127.0.0.1:${server.address.port}",
        region = "auto",
        bucket = "cw-test",
        accessKeyId = "AKIA_TEST",
        secretAccessKey = "SECRET_TEST",
        prefix = "cw",
        pathStyle = true,
        capBytes = capBytes,
    )

    @AfterTest fun stop() = server.stop(0)

    private fun reply(ex: HttpExchange, code: Int, body: String, vararg headers: Pair<String, String>) {
        val b = body.toByteArray(Charsets.UTF_8)
        headers.forEach { ex.responseHeaders.add(it.first, it.second) }
        ex.sendResponseHeaders(code, b.size.toLong())
        ex.responseBody.use { it.write(b) }
    }

    private fun parseQuery(raw: String?): Map<String, String> {
        if (raw.isNullOrEmpty()) return emptyMap()
        return raw.split('&').filter { it.isNotEmpty() }.associate { pair ->
            val i = pair.indexOf('=')
            if (i < 0) URLDecoder.decode(pair, "UTF-8") to ""
            else URLDecoder.decode(pair.substring(0, i), "UTF-8") to URLDecoder.decode(pair.substring(i + 1), "UTF-8")
        }
    }

    private fun handle(ex: HttpExchange) {
        val auth = ex.requestHeaders.getFirst("Authorization") ?: ""
        val body = ex.requestBody.readBytes()
        if (rejectAuth || !auth.startsWith("AWS4-HMAC-SHA256 ")) {
            reply(ex, 403, "<Error><Code>AccessDenied</Code><Message>Denied</Message></Error>")
            return
        }
        val path = ex.requestURI.path.trimStart('/')
        val key = path.substringAfter('/', "")
        val q = parseQuery(ex.requestURI.rawQuery)

        when (ex.requestMethod) {
            "GET" -> {
                if (key.isEmpty()) {
                    val pfx = q["prefix"] ?: ""
                    val xml = buildString {
                        append("<ListBucketResult><IsTruncated>false</IsTruncated>")
                        for ((k, v) in objects) {
                            if (k.startsWith(pfx)) {
                                val (compact, _) = S3Client.formatAmzDate(v.second)
                                val iso = "${compact.substring(0, 4)}-${compact.substring(4, 6)}-${compact.substring(6, 8)}T" +
                                    "${compact.substring(9, 11)}:${compact.substring(11, 13)}:${compact.substring(13, 15)}.000Z"
                                append("<Contents><Key>").append(S3Client.xmlEscape(k))
                                append("</Key><LastModified>").append(iso)
                                append("</LastModified><Size>").append(v.first.size).append("</Size></Contents>")
                            }
                        }
                        append("</ListBucketResult>")
                    }
                    reply(ex, 200, xml)
                } else {
                    val found = objects[key]
                    if (found == null) {
                        reply(ex, 404, "<Error><Code>NoSuchKey</Code></Error>")
                    } else {
                        ex.sendResponseHeaders(200, found.first.size.toLong())
                        ex.responseBody.use { it.write(found.first) }
                    }
                }
            }
            "POST" -> {
                if (q.containsKey("uploads")) {
                    startCount++
                    reply(ex, 200, "<InitiateMultipartUploadResult><UploadId>UP$startCount</UploadId></InitiateMultipartUploadResult>")
                } else if (q.containsKey("uploadId")) {
                    completeXml = String(body, Charsets.UTF_8)
                    objects[key] = ByteArray(16) to (System.currentTimeMillis() / 1000L)
                    reply(ex, 200, "<CompleteMultipartUploadResult><Key>${S3Client.xmlEscape(key)}</Key></CompleteMultipartUploadResult>")
                } else {
                    reply(ex, 400, "<Error><Code>InvalidRequest</Code></Error>")
                }
            }
            "PUT" -> {
                val uploadId = q["uploadId"]
                val partNum = q["partNumber"]?.toIntOrNull()
                if (uploadId != null && partNum != null) {
                    when {
                        uploadId == staleUploadId -> reply(ex, 404, "<Error><Code>NoSuchUpload</Code></Error>")
                        partNum == failPart -> {
                            failPart = null
                            reply(ex, 500, "<Error><Code>InternalError</Code></Error>")
                        }
                        else -> {
                            partsSeen += partNum
                            reply(ex, 200, "", "ETag" to "\"etag-$partNum\"")
                        }
                    }
                } else {
                    objects[key] = body to (System.currentTimeMillis() / 1000L)
                    reply(ex, 200, "", "ETag" to "\"single\"")
                }
            }
            "DELETE" -> {
                val uploadId = q["uploadId"]
                if (uploadId != null) {
                    abortedUploads += uploadId
                    reply(ex, 204, "")
                } else {
                    objects.remove(key)
                    reply(ex, 204, "")
                }
            }
            else -> reply(ex, 405, "")
        }
    }

    @Test
    fun sigv4_matches_aws_official_list_objects_vector() {
        val ts = S3Client.parseIso8601Utc("2013-05-24T00:00:00Z")!!
        assertEquals(1_369_353_600L, ts)
        val q = S3Client.canonicalQueryString(listOf("prefix" to "J", "max-keys" to "2"))
        assertEquals("max-keys=2&prefix=J", q)
        val signed = S3Client.signV4(
            method = "GET",
            canonicalUri = "/",
            canonicalQuery = q,
            host = "examplebucket.s3.amazonaws.com",
            payloadSha256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            unixSecs = ts,
            region = "us-east-1",
            accessKeyId = "AKIAIOSFODNN7EXAMPLE",
            secretAccessKey = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        )
        assertEquals(
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7",
            signed.authorization,
        )
    }

    @Test
    fun pairing_parses_legacy_v1_worker_and_v2_s3_codes() {
        val keyB64 = Base64.getUrlEncoder().withoutPadding().encodeToString(ByteArray(32) { it.toByte() })
        val fp = "ab".repeat(32)

        // Legacy v1 Cloudflare Worker QR (existing users)
        val v1Json = """{"v":1,"key":"$keyB64","fp":"$fp","port":47615,"url":"https://cw.example.workers.dev/","token":"phone-tok"}"""
        val v1Code = "cloudwind://pair/" + Base64.getUrlEncoder().withoutPadding().encodeToString(v1Json.toByteArray())
        val p1 = Pairing.parse(v1Code)
        assertNotNull(p1)
        assertFalse(p1.isS3)
        assertEquals("Cloudflare Worker", p1.providerLabel)
        assertEquals("https://cw.example.workers.dev", p1.url)
        assertEquals("phone-tok", p1.token)
        assertEquals(fp, p1.lanFingerprint)
        assertEquals(47615, p1.lanPort)
        assertTrue(p1.createClient() is WorkerClient)

        // New v2 S3-Compatible QR
        val v2Json = """{"v":2,"type":"s3","key":"$keyB64","fp":"$fp","port":47615,"s3":{"endpoint":"https://s3.us-east-1.amazonaws.com/","region":"us-east-1","bucket":"my-bucket","ak":"AKIA123","sk":"SECRET456","prefix":"/cw/","path_style":true,"cap_bytes":1000000}}"""
        val v2Code = "cloudwind://pair/" + Base64.getUrlEncoder().withoutPadding().encodeToString(v2Json.toByteArray())
        val p2 = Pairing.parse(v2Code)
        assertNotNull(p2)
        assertTrue(p2.isS3)
        assertEquals("S3 Bucket", p2.providerLabel)
        assertEquals("my-bucket · s3.us-east-1.amazonaws.com", p2.displayServer)
        assertEquals("cw", p2.s3?.prefix)
        assertEquals(1_000_000L, p2.s3?.capBytes)
        assertTrue(p2.createClient() is S3Client)
    }

    @Test
    fun s3_client_upload_status_lan_hint_eviction_and_inbox_full() {
        val client = S3Client(s3Config(capBytes = 10_000L))
        assertTrue(client.checkAccess())
        assertNull(client.lanHint())

        objects["cw/meta/lan_hint"] = "encrypted-hint".toByteArray() to 1000L
        assertEquals("encrypted-hint", client.lanHint())

        val id1 = WorkerClient.newObjectId()
        val id2 = WorkerClient.newObjectId()
        val f1 = File.createTempFile("s3f1", ".bin").apply { writeBytes(ByteArray(5_000) { 1 }); deleteOnExit() }
        val f2 = File.createTempFile("s3f2", ".bin").apply { writeBytes(ByteArray(4_500) { 2 }); deleteOnExit() }

        client.upload(id1, f1)
        assertTrue(objects.containsKey("cw/o/$id1"))
        val st1 = client.status(0)
        assertEquals(1, st1.objects.size)
        assertEquals("uploaded", st1.objects[0].state)
        assertEquals(5_000L, st1.inbox_bytes)

        // Simulate PC writing receipt for id1 -> phone sees "synced"
        objects["cw/r/$id1"] = """{"synced_at":2000}""".toByteArray() to 2000L
        val st2 = client.status(0)
        assertEquals("synced", st2.objects.first { it.id == id1 }.state)

        // Upload id2 (4500 B): 5000 + 4500 = 9500 > soft (6000) -> makeRoom evicts synced id1!
        client.upload(id2, f2)
        assertFalse(objects.containsKey("cw/o/$id1"), "synced copy evicted to make room")
        assertTrue(objects.containsKey("cw/r/$id1"), "receipt remains")
        assertTrue(objects.containsKey("cw/o/$id2"), "new upload stored")

        // Now upload id3 (6000 B): id2 is UNSYNCED (4500 B), 4500 + 6000 > cap (10000) -> 507 inbox_full!
        val id3 = WorkerClient.newObjectId()
        val f3 = File.createTempFile("s3f3", ".bin").apply { writeBytes(ByteArray(6_000) { 3 }); deleteOnExit() }
        val err = assertFailsWith<HttpError> { client.upload(id3, f3) }
        assertTrue(err.isInboxFull)
        assertEquals("inbox_full", err.reason)
        assertEquals(5_500L, err.freeBytes)
        assertTrue(objects.containsKey("cw/o/$id2"), "unsynced object is NEVER evicted")

        rejectAuth = true
        assertFalse(client.checkAccess())
    }

    @Test
    fun s3_multipart_resumes_handles_stale_upload_and_aborts() {
        val client = S3Client(s3Config())
        val big = File.createTempFile("s3big", ".bin").apply {
            RandomAccessFile(this, "rw").use { it.setLength(WorkerClient.SINGLE_MAX + 1) }
            deleteOnExit()
        }
        val id = WorkerClient.newObjectId()

        // Fail at part 4, verify parts 1..3 saved, then resume and send only parts 4..9.
        var saved: ResumeState? = null
        failPart = 4
        assertFailsWith<HttpError> { client.upload(id, big, onState = { saved = it }) }
        assertEquals(listOf(1, 2, 3), partsSeen)
        assertEquals(3, saved!!.parts.size)

        partsSeen.clear()
        client.upload(id, big, resume = ResumeState.fromJson(saved!!.toJson()), onState = { saved = it })
        assertEquals((4..9).toList(), partsSeen)
        assertEquals(1, startCount)
        assertNull(saved)
        (1..9).forEach { assertTrue(completeXml.contains("<PartNumber>$it</PartNumber>")) }

        // Stale uploadId (NoSuchUpload 404) automatically restarts fresh once.
        partsSeen.clear()
        staleUploadId = "OLD_UP"
        client.upload(id, big, resume = ResumeState("OLD_UP", listOf(UploadedPart(1, "\"e1\""))))
        assertEquals(2, startCount)
        assertEquals((1..9).toList(), partsSeen)

        // Abort sends DELETE with uploadId.
        client.abortUpload(id, "UP2")
        assertEquals(listOf("UP2"), abortedUploads)
    }
}
