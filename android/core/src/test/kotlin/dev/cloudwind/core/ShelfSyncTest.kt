package dev.cloudwind.core

import com.sun.net.httpserver.HttpExchange
import com.sun.net.httpserver.HttpsConfigurator
import com.sun.net.httpserver.HttpsServer
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.net.InetSocketAddress
import java.security.KeyStore
import java.security.MessageDigest
import java.util.concurrent.CopyOnWriteArrayList
import javax.net.ssl.KeyManagerFactory
import javax.net.ssl.SSLContext
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class ShelfSyncParsingTest {
    @Test
    fun parses_full_changes_with_unknown_fields_and_deleted() {
        val body = """
            {
              "v": 1,
              "cursor": "42",
              "full": true,
              "more": false,
              "future_root": {"nested": [1, 2]},
              "categories": [
                {"id": "cat-1", "name": "Assets", "color": "#30D158", "order": 1, "updated": 1700000000000, "extra_cat": true},
                {"id": "cat-2", "name": "Colors", "color": null, "order": 2, "updated": 1700000001000}
              ],
              "items": [
                {
                  "id": "item-1",
                  "category": "cat-1",
                  "kind": "text",
                  "text": "Hello world",
                  "title": null,
                  "url": null,
                  "color": null,
                  "name": null,
                  "mime": null,
                  "size": 11,
                  "favorite": true,
                  "source": "Notepad",
                  "created": 1700000002000,
                  "updated": 1700000003000,
                  "has_file": false,
                  "has_thumb": false,
                  "unknown_field": "ignored"
                },
                {
                  "id": "item-2",
                  "category": "cat-2",
                  "kind": "color",
                  "color": "#9DDB46",
                  "size": 7,
                  "favorite": false,
                  "created": 1700000004000,
                  "updated": 1700000004000,
                  "has_file": false,
                  "has_thumb": false
                }
              ],
              "deleted": {
                "categories": ["cat-old"],
                "items": ["item-old-1", "item-old-2"],
                "future_del": ["x"]
              }
            }
        """.trimIndent()

        val c = ShelfSync.parseChanges(body)
        assertEquals(1, c.v)
        assertEquals("42", c.cursor)
        assertTrue(c.full)
        assertFalse(c.more)
        assertEquals(2, c.categories.size)
        assertEquals("Assets", c.categories[0].name)
        assertEquals("#30D158", c.categories[0].color)
        assertEquals(null, c.categories[1].color)
        assertEquals(2, c.items.size)
        assertTrue(c.items[0].favorite)
        assertEquals("Notepad", c.items[0].source)
        assertEquals("#9DDB46", c.items[1].color)
        assertEquals(listOf("cat-old"), c.deleted.categories)
        assertEquals(listOf("item-old-1", "item-old-2"), c.deleted.items)
    }

    @Test
    fun skips_malformed_entries_without_failing_batch() {
        val body = """
            {
              "v": 1,
              "cursor": "99",
              "full": false,
              "more": true,
              "categories": [
                {"id": "", "name": "Blank"},
                "junk",
                {"id": "c1", "name": "Valid", "order": 0, "updated": 1}
              ],
              "items": [
                {"id": "i-bad-kind", "category": "c1", "kind": "contact", "size": 1},
                {"id": "i-neg", "category": "c1", "kind": "file", "size": -5},
                {"id": "", "category": "c1", "kind": "text", "text": "no id"},
                {"id": "i-ok", "category": "c1", "kind": "code", "text": "val x = 1", "size": 9, "has_file": false, "has_thumb": false}
              ]
            }
        """.trimIndent()

        val c = ShelfSync.parseChanges(body)
        assertTrue(c.more)
        assertEquals(listOf("c1"), c.categories.map { it.id })
        assertEquals(listOf("i-ok"), c.items.map { it.id })
    }

    @Test
    fun encodes_device_name_and_classifies_text_kinds() {
        assertEquals("Pixel%208%20Pro", ShelfSync.encodeDeviceName("  Pixel 8 Pro  "))
        assertEquals("Alex%27s%20Phone", ShelfSync.encodeDeviceName("Alex's Phone"))
        assertEquals("", ShelfSync.encodeDeviceName("   "))

        assertEquals(ShelfSync.KIND_LINK, ShelfSync.classifyTextKind("https://cloudwind.dev/docs"))
        assertEquals(ShelfSync.KIND_COLOR, ShelfSync.classifyTextKind("#9DDB46"))
        assertEquals(ShelfSync.KIND_CODE, ShelfSync.classifyTextKind("fun greet() {\n  return 42;\n}"))
        assertEquals(ShelfSync.KIND_TEXT, ShelfSync.classifyTextKind("Remember to buy milk"))
    }

    @Test
    fun extracts_shared_urls_and_normalizes_shared_text() {
        assertEquals("https://example.com/a?b=1#c", ShelfSync.extractSharedUrl("https://example.com/a?b=1#c"))
        assertEquals("HTTPS://EXAMPLE.COM/page", ShelfSync.extractSharedUrl("  HTTPS://EXAMPLE.COM/page  \n"))
        assertEquals("https://example.com/article", ShelfSync.extractSharedUrl("Article Title\nhttps://example.com/article"))
        assertEquals("https://example.com/jp", ShelfSync.extractSharedUrl("日本語タイトル\r\nhttps://example.com/jp"))
        assertEquals("https://example.com/post", ShelfSync.extractSharedUrl("\"Cool Title\" - https://example.com/post."))
        assertEquals(
            "https://en.wikipedia.org/wiki/Rust_(programming_language)",
            ShelfSync.extractSharedUrl("See (https://en.wikipedia.org/wiki/Rust_(programming_language))."),
        )
        assertEquals("https://example.com/wrapped", ShelfSync.extractSharedUrl("<https://example.com/wrapped>"))
        assertEquals("https://example.com/foo", ShelfSync.extractSharedUrl("https://example.com/foo\nShared via Chrome"))

        assertEquals(ShelfSync.KIND_LINK to "https://example.com/guide", ShelfSync.normalizeSharedText("Page Title\nhttps://example.com/guide"))
        assertEquals(ShelfSync.KIND_COLOR to "#0A84FF", ShelfSync.normalizeSharedText("  #0A84FF  "))
        assertEquals(ShelfSync.KIND_TEXT to "Remember to buy milk", ShelfSync.normalizeSharedText("Remember to buy milk"))

        // Non-links, multiple URLs, code, and long notes remain text/code.
        assertEquals(null, ShelfSync.extractSharedUrl("Remember to buy milk"))
        assertEquals(null, ShelfSync.extractSharedUrl("Compare https://a.com and https://b.com"))
        assertEquals(null, ShelfSync.extractSharedUrl("ftp://example.com"))
        assertEquals(null, ShelfSync.extractSharedUrl("https://"))
        assertEquals(null, ShelfSync.extractSharedUrl("https://..."))
        assertEquals(null, ShelfSync.extractSharedUrl("foohttps://example.com"))
        assertEquals(null, ShelfSync.extractSharedUrl("git clone https://example.com/repo.git"))
        assertEquals(null, ShelfSync.extractSharedUrl("curl https://example.com/api"))
        assertEquals(null, ShelfSync.extractSharedUrl("fun main() {\n  // https://example.com\n  return 1;\n}"))
        assertEquals(null, ShelfSync.extractSharedUrl("${"word ".repeat(80)} https://example.com"))
        assertEquals(null, ShelfSync.extractSharedUrl("line1\nline2\nline3\nline4\nhttps://example.com"))
    }
}

class ShelfSyncClientTest {
    private var server: HttpsServer? = null
    private val token = "tok-shelf"
    private val requests = CopyOnWriteArrayList<RecordedReq>()

    private data class RecordedReq(
        val method: String,
        val uri: String,
        val deviceNameHeader: String?,
        val contentType: String?,
        val range: String?,
        val ifRange: String?,
        val body: ByteArray,
    )

    private data class Pc(val port: Int, val pin: String)

    @AfterTest
    fun stop() {
        server?.stop(0)
        server = null
        requests.clear()
    }

    private fun startPc(checkAuth: Boolean = true, handler: (HttpExchange, ByteArray) -> Unit): Pc {
        val dir = File.createTempFile("cwsh", "").also { it.delete(); it.mkdirs() }
        val ks = File(dir, "k.p12")
        val keytool = File(
            System.getProperty("java.home"),
            "bin/keytool" + if (System.getProperty("os.name").startsWith("Windows")) ".exe" else "",
        )
        val p = ProcessBuilder(
            keytool.path, "-genkeypair", "-alias", "pc", "-keyalg", "EC", "-groupname", "secp256r1",
            "-dname", "CN=cloudwind-shelf-test", "-validity", "2", "-storetype", "PKCS12",
            "-keystore", ks.path, "-storepass", "changeit", "-keypass", "changeit",
        ).redirectErrorStream(true).start()
        val out = p.inputStream.bufferedReader().readText()
        check(p.waitFor() == 0) { "keytool failed: $out" }
        val store = KeyStore.getInstance("PKCS12").apply { ks.inputStream().use { load(it, "changeit".toCharArray()) } }
        val pin = Crypto.hex(MessageDigest.getInstance("SHA-256").digest(store.getCertificate("pc").encoded))
        val kmf = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm()).apply { init(store, "changeit".toCharArray()) }
        val ctx = SSLContext.getInstance("TLS").apply { init(kmf.keyManagers, null, null) }
        val s = HttpsServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        s.httpsConfigurator = HttpsConfigurator(ctx)
        s.createContext("/") { ex ->
            try {
                val reqBody = ex.requestBody.readBytes()
                requests += RecordedReq(
                    method = ex.requestMethod,
                    uri = ex.requestURI.toString(),
                    deviceNameHeader = ex.requestHeaders.getFirst(ShelfSync.HEADER_DEVICE_NAME),
                    contentType = ex.requestHeaders.getFirst("Content-Type"),
                    range = ex.requestHeaders.getFirst("Range"),
                    ifRange = ex.requestHeaders.getFirst("If-Range"),
                    body = reqBody,
                )
                if (checkAuth && ex.requestHeaders.getFirst("Authorization") != "Bearer $token") {
                    ex.sendResponseHeaders(401, -1)
                    return@createContext
                }
                handler(ex, reqBody)
            } finally {
                ex.close()
            }
        }
        s.start()
        server = s
        return Pc(s.address.port, pin)
    }

    private fun HttpExchange.reply(code: Int, body: ByteArray = ByteArray(0), headers: Map<String, String> = emptyMap()) {
        headers.forEach { (k, v) -> responseHeaders.add(k, v) }
        sendResponseHeaders(code, if (body.isEmpty()) -1 else body.size.toLong())
        if (body.isNotEmpty()) responseBody.use { it.write(body) }
    }

    @Test
    fun changes_paging_device_name_header_and_crud_endpoints() {
        val fileBytes = ByteArray(300_000) { (it * 7 % 251).toByte() }
        val thumbBytes = byteArrayOf(1, 2, 3, 4, 5)
        val pc = startPc { ex, body ->
            val path = ex.requestURI.path
            val query = ex.requestURI.rawQuery.orEmpty()
            when {
                path == "/lan/v1/hello" -> ex.reply(200)
                path == "/lan/v1/shelf/changes" && !query.contains("since=") -> {
                    ex.reply(
                        200,
                        """{"v":1,"cursor":"c1","full":true,"more":true,"categories":[{"id":"cat1","name":"Assets","color":"#0A84FF","order":0,"updated":100}],"items":[],"deleted":{"categories":[],"items":[]}}""".toByteArray(),
                    )
                }
                path == "/lan/v1/shelf/changes" && query.contains("since=c1") -> {
                    ex.reply(
                        200,
                        """{"v":1,"cursor":"c2","full":false,"more":false,"categories":[],"items":[{"id":"it1","category":"cat1","kind":"image","name":"shot.png","mime":"image/png","size":${fileBytes.size},"favorite":false,"created":200,"updated":200,"has_file":true,"has_thumb":true}],"deleted":{"categories":[],"items":[]}}""".toByteArray(),
                    )
                }
                path == "/lan/v1/shelf/items/it1/thumb" -> ex.reply(200, thumbBytes, mapOf("Content-Type" to "image/png"))
                path == "/lan/v1/shelf/items/missing/thumb" -> ex.reply(404)
                path == "/lan/v1/shelf/items/it1/file" -> {
                    val r = ex.requestHeaders.getFirst("Range")
                    if (r == null) {
                        ex.reply(200, fileBytes)
                    } else {
                        val start = r.removePrefix("bytes=").removeSuffix("-").toInt()
                        ex.reply(
                            206,
                            fileBytes.copyOfRange(start, fileBytes.size),
                            mapOf("Content-Range" to "bytes $start-${fileBytes.size - 1}/${fileBytes.size}"),
                        )
                    }
                }
                path == "/lan/v1/shelf/items" && query.isEmpty() -> {
                    val s = body.toString(Charsets.UTF_8)
                    when {
                        s.contains("\"priv\"") -> ex.reply(403)
                        s.contains("\"missing\"") -> ex.reply(404)
                        else -> ex.reply(
                            200,
                            """{"id":"it-text","category":"cat1","kind":"text","text":"hi","size":2,"favorite":false,"created":300,"updated":300,"has_file":false,"has_thumb":false}""".toByteArray(),
                        )
                    }
                }
                path == "/lan/v1/shelf/items" && query.contains("kind=image") -> {
                    ex.reply(
                        200,
                        """{"id":"it-img","category":"cat1","kind":"image","name":"pic.jpg","mime":"image/jpeg","size":${body.size},"favorite":false,"created":301,"updated":301,"has_file":true,"has_thumb":true}""".toByteArray(),
                    )
                }
                path == "/lan/v1/shelf/items/it-text/update" -> {
                    ex.reply(
                        200,
                        """{"id":"it-text","category":"cat1","kind":"text","text":"hi","size":2,"favorite":true,"created":300,"updated":302,"has_file":false,"has_thumb":false}""".toByteArray(),
                    )
                }
                path == "/lan/v1/shelf/items/it-text/delete" -> ex.reply(204)
                path == "/lan/v1/shelf/categories" -> {
                    ex.reply(200, """{"id":"cat-new","name":"Links","color":"#FF9F0A","order":1,"updated":303}""".toByteArray())
                }
                path == "/lan/v1/shelf/categories/cat-new/update" -> {
                    ex.reply(200, """{"id":"cat-new","name":"Reading","color":"#30D158","order":1,"updated":304}""".toByteArray())
                }
                path == "/lan/v1/shelf/categories/cat-new/delete" -> ex.reply(204)
                else -> ex.reply(404)
            }
        }

        LanClient("127.0.0.1", pc.port, pc.pin, token, deviceName = "Pixel 8 Pro").use { lan ->
            assertTrue(lan.hello())

            // Full snapshot + more=true follow-up
            val page1 = lan.shelfChanges(since = null, waitSecs = 99)
            assertTrue(page1.full)
            assertTrue(page1.more)
            assertEquals("c1", page1.cursor)
            val page2 = lan.shelfChanges(since = page1.cursor, waitSecs = 0)
            assertFalse(page2.full)
            assertFalse(page2.more)
            assertEquals("c2", page2.cursor)
            assertEquals(listOf("it1"), page2.items.map { it.id })

            // Thumb fetch
            val thumb = lan.fetchShelfThumb("it1") as ShelfThumbFetch.Found
            assertContentEquals(thumbBytes, thumb.bytes)
            assertEquals(ShelfThumbFetch.NotFound, lan.fetchShelfThumb("missing"))

            // File fetch with Range resume
            val sink = ByteArrayOutputStream()
            sink.write(fileBytes.copyOfRange(0, 100_000))
            var appended: Boolean? = null
            val res = lan.fetchShelfFile("it1", offset = 100_000, sink = { a -> appended = a; if (!a) sink.reset(); sink })
            assertEquals(true, appended)
            assertEquals(ShelfFileFetch.Done(fileBytes.size.toLong()), res)
            assertContentEquals(fileBytes, sink.toByteArray())

            // Add text item + 403/404 handling
            val addedText = lan.addShelfTextItem("cid-1", "cat1", "text", "hi")
            assertEquals("it-text", addedText.id)
            assertFailsWith<ShelfCategoryPrivate> { lan.addShelfTextItem("cid-2", "priv", "text", "no") }
            assertFailsWith<ShelfCategoryNotFound> { lan.addShelfTextItem("cid-3", "missing", "text", "no") }

            // Add file item
            val payload = ByteArray(128) { it.toByte() }
            val addedImg = lan.addShelfFileItem("cid-4", "cat1", "image", "pic.jpg", "image/jpeg", payload.size.toLong(), { ByteArrayInputStream(payload) })
            assertEquals("it-img", addedImg.id)
            assertEquals(payload.size.toLong(), addedImg.size)

            // Update & delete item
            assertTrue(lan.updateShelfItem("it-text", favorite = true).favorite)
            assertTrue(lan.deleteShelfItem("it-text"))

            // Categories CRUD
            val cat = lan.createShelfCategory("cid-cat", "Links", "#FF9F0A")
            assertEquals("cat-new", cat.id)
            assertEquals("Reading", lan.updateShelfCategory("cat-new", name = "Reading", color = "#30D158").name)
            assertTrue(lan.deleteShelfCategory("cat-new"))

            // Every request carried X-Cloudwind-Device-Name
            assertTrue(requests.isNotEmpty())
            assertTrue(requests.all { it.deviceNameHeader == "Pixel%208%20Pro" })
        }
    }

    @Test
    fun older_pc_returns_404_and_auth_or_pin_mismatch_fails() {
        val pc = startPc { ex, _ -> ex.reply(404) }
        LanClient("127.0.0.1", pc.port, pc.pin, token).use { lan ->
            assertFailsWith<ShelfSyncUnsupported> { lan.shelfChanges(null, 0) }
        }
        LanClient("127.0.0.1", pc.port, pc.pin, "wrong-token").use { lan ->
            assertFailsWith<LanUnavailable> { lan.shelfChanges(null, 0) }
        }
        LanClient("127.0.0.1", pc.port, "00".repeat(32), token).use { lan ->
            assertFailsWith<LanUnavailable> { lan.shelfChanges(null, 0) }
        }
    }

    @Test
    fun pair_pc_name_propagation_and_revoked_throws_lan_revoked_everywhere() {
        var revoked = false
        var currentPcName = "Studio PC"
        val observedNames = mutableListOf<String>()
        val pc = startPc(checkAuth = false) { ex, body ->
            val path = ex.requestURI.path
            if (path == "/lan/v1/pair") {
                val req = String(body)
                if (req.contains("good-offer")) {
                    ex.responseHeaders.add("X-Cloudwind-Pc-Name", "Studio%20PC")
                    ex.reply(
                        200,
                        """{"v":1,"device_id":"dev-42","lan_token":"tok-42","pc_name":"$currentPcName"}""".toByteArray(),
                    )
                } else {
                    ex.reply(401, """{"error":"invalid_pair_token"}""".toByteArray())
                }
                return@startPc
            }
            if (ex.requestHeaders.getFirst("Authorization") != "Bearer tok-42") {
                ex.reply(401, """{"error":"unauthorized"}""".toByteArray())
                return@startPc
            }
            if (revoked) {
                ex.reply(401, """{"error":"device_revoked"}""".toByteArray())
                return@startPc
            }
            ex.responseHeaders.add("X-Cloudwind-Pc-Name", ShelfSync.encodeDeviceName(currentPcName))
            when (path) {
                "/lan/v1/hello" -> ex.reply(200, """{"v":2,"service":"cloudwind","keepalive":true,"pc_name":"$currentPcName","device_id":"dev-42"}""".toByteArray())
                "/lan/v1/shelf/changes" -> ex.reply(200, """{"v":1,"cursor":"c1","full":false,"more":false,"categories":[],"items":[],"deleted":{"categories":[],"items":[]}}""".toByteArray())
                else -> ex.reply(200, "{}".toByteArray())
            }
        }

        // 1. Pair with single-use offer -> receives per-device credentials + PC name
        val pairReply = LanClient("127.0.0.1", pc.port, pc.pin, "", deviceName = "Pixel 9", onPcName = { observedNames += it }).use { probe ->
            probe.pair("good-offer", "Pixel 9")
        }
        assertEquals("dev-42", pairReply.device_id)
        assertEquals("tok-42", pairReply.lan_token)
        assertEquals("Studio PC", pairReply.pc_name)
        assertEquals(listOf("Studio PC"), observedNames)

        // Expired / reused offer throws LanInvalidPairToken (distinct from LanRevoked)
        LanClient("127.0.0.1", pc.port, pc.pin, "").use { probe ->
            assertFailsWith<LanInvalidPairToken> { probe.pair("bad-offer", "Pixel 9") }
        }

        // Wrong bearer token returns 401 unauthorized -> LanUnauthorized (NOT LanRevoked)
        LanClient("127.0.0.1", pc.port, pc.pin, "wrong-token").use { bad ->
            assertFalse(bad.hello())
            val err = assertFailsWith<LanUnauthorized> { bad.shelfChanges(null, 0) }
            assertEquals("unauthorized", err.errorCode)
            assertFailsWith<LanUnauthorized> { bad.outbox(0) }
            assertFailsWith<LanUnauthorized> { bad.plan(listOf(LanPlanItem("1", "a".repeat(64), 3, delivery = "quick"))) }
        }

        // 2. Authenticated requests pick up renamed PC name via X-Cloudwind-Pc-Name header
        LanClient("127.0.0.1", pc.port, pc.pin, pairReply.lan_token, deviceName = "Pixel 9", onPcName = { observedNames += it }).use { lan ->
            val info = lan.helloInfo()
            assertEquals("Studio PC", info?.pc_name)
            currentPcName = "Living Room PC"
            lan.shelfChanges(null, 0)
            assertEquals("Living Room PC", lan.lastPcName)
            assertTrue("Living Room PC" in observedNames)

            // 3. Once PC revokes this phone, every LAN call throws LanRevoked
            revoked = true
            assertFailsWith<LanRevoked> { lan.hello() }
            assertFailsWith<LanRevoked> { lan.plan(listOf(LanPlanItem("1", "a".repeat(64), 3, delivery = "quick"))) }
            assertFailsWith<LanRevoked> {
                lan.send("a".repeat(64), 3, 0, "a.txt", null, { ByteArrayInputStream("abc".toByteArray()) }, delivery = "quick")
            }
            assertFailsWith<LanRevoked> { lan.outbox(0) }
            assertFailsWith<LanRevoked> { lan.fetchOutbox("1".repeat(32), 0, { ByteArrayOutputStream() }) }
            assertFailsWith<LanRevoked> { lan.ackOutbox("1".repeat(32)) }
            assertFailsWith<LanRevoked> { lan.shelfChanges(null, 0) }
            assertFailsWith<LanRevoked> { lan.fetchShelfThumb("it1") }
            assertFailsWith<LanRevoked> { lan.fetchShelfFile("it1", 0, { ByteArrayOutputStream() }) }
            assertFailsWith<LanRevoked> { lan.addShelfTextItem("c1", "cat1", "text", "hi") }
            assertFailsWith<LanRevoked> { lan.updateShelfItem("it1", favorite = true) }
            assertFailsWith<LanRevoked> { lan.deleteShelfItem("it1") }
            assertFailsWith<LanRevoked> { lan.createShelfCategory("c2", "New") }
            assertFailsWith<LanRevoked> { lan.updateShelfCategory("cat1", name = "Renamed") }
            assertFailsWith<LanRevoked> { lan.deleteShelfCategory("cat1") }
            assertFailsWith<LanRevoked> { lan.outboxEvent(null) }
        }
    }

    @Test
    fun mid_stream_revocation_on_upload_and_outbox_unavailable_error_code() {
        val id = "1".repeat(32)
        val sha = "a".repeat(64)
        var outboxDown = true
        val pc = startPc(checkAuth = false) { ex, _ ->
            val path = ex.requestURI.path
            when {
                path == "/lan/v1/outbox" && outboxDown -> {
                    ex.reply(500, """{"error":"outbox_unavailable"}""".toByteArray())
                }
                path == "/lan/v1/outbox/$id" && outboxDown -> {
                    ex.reply(500, """{"error":"outbox_unavailable"}""".toByteArray())
                }
                path == "/lan/v1/outbox/$id/ack" && outboxDown -> {
                    ex.reply(500, """{"error":"outbox_unavailable"}""".toByteArray())
                }
                path == "/lan/v1/file/$sha" || path == "/lan/v1/shelf/items" -> {
                    ex.responseHeaders.add("Connection", "close")
                    ex.reply(401, """{"error":"device_revoked"}""".toByteArray())
                }
                else -> ex.reply(404)
            }
        }
        LanClient("127.0.0.1", pc.port, pc.pin, token).use { lan ->
            assertFailsWith<OutboxUnavailable> { lan.outbox(0) }
            assertFailsWith<OutboxUnavailable> { lan.fetchOutbox(id, 0, { ByteArrayOutputStream() }) }
            assertFailsWith<OutboxUnavailable> { lan.ackOutbox(id) }

            outboxDown = false
            val payload = ByteArray(128 * 1024) { it.toByte() }
            assertFailsWith<LanRevoked> {
                lan.send(sha, payload.size.toLong(), 0, "big.bin", null, { ByteArrayInputStream(payload) }, delivery = "quick", clientId = "cid-rev")
            }
            assertFailsWith<LanRevoked> {
                lan.addShelfFileItem("cid-srev", "cat1", "file", "big.bin", "application/octet-stream", payload.size.toLong(), { ByteArrayInputStream(payload) })
            }
        }
    }

    @Test
    fun permanent_and_transient_http_errors_are_typed() {
        val pc = startPc { ex, _ ->
            when (ex.requestURI.path) {
                "/lan/v1/shelf/items" -> when {
                    ex.requestURI.rawQuery.orEmpty().contains("kind=file") -> ex.reply(413, """{"error":"too_large"}""".toByteArray())
                    else -> ex.reply(400, """{"error":"bad_request"}""".toByteArray())
                }
                "/lan/v1/shelf/categories" -> ex.reply(422, """{"error":"invalid_name"}""".toByteArray())
                "/lan/v1/shelf/items/i500/delete" -> ex.reply(500, """{"error":"internal"}""".toByteArray())
                "/lan/v1/shelf/items/i429/update" -> ex.reply(429)
                "/lan/v1/shelf/categories/c408/update" -> ex.reply(408)
                else -> ex.reply(404)
            }
        }
        LanClient("127.0.0.1", pc.port, pc.pin, token).use { lan ->
            val e413 = assertFailsWith<ShelfOpPermanentError> {
                lan.addShelfFileItem("c1", "cat1", "file", "big.bin", "application/octet-stream", 3, { ByteArrayInputStream(byteArrayOf(1, 2, 3)) })
            }
            assertEquals(413, e413.status)
            assertEquals("too_large", e413.code)

            val e400 = assertFailsWith<ShelfOpPermanentError> { lan.addShelfTextItem("c2", "cat1", "text", "bad") }
            assertEquals(400, e400.status)
            assertEquals("bad_request", e400.code)

            val e422 = assertFailsWith<ShelfOpPermanentError> { lan.createShelfCategory("c3", "bad") }
            assertEquals(422, e422.status)

            assertEquals(500, assertFailsWith<ShelfOpTransientError> { lan.deleteShelfItem("i500") }.status)
            assertEquals(429, assertFailsWith<ShelfOpTransientError> { lan.updateShelfItem("i429", favorite = true) }.status)
            assertEquals(408, assertFailsWith<ShelfOpTransientError> { lan.updateShelfCategory("c408", name = "x") }.status)
        }
    }

    @Test
    fun lan_client_and_finder_use_bound_socket_factory_with_keepalive() {
        val pc = startPc { ex, _ ->
            if (ex.requestURI.path == "/lan/v1/hello") ex.reply(200, """{"v":2,"service":"cloudwind"}""".toByteArray())
            else ex.reply(404)
        }
        val opened = CopyOnWriteArrayList<java.net.Socket>()
        val finder = LanFinder(pc.pin, token, pc.port) { java.net.Socket().also { sock -> opened += sock } }
        val client = finder.find(listOf("127.0.0.1"))
        assertTrue(client != null)
        client.use {
            assertEquals(1, opened.size)
            assertTrue(opened.single().keepAlive, "SO_KEEPALIVE must be enabled on bound LAN sockets")
        }
    }

    @Test
    fun parked_shelf_long_poll_can_be_interrupted_via_onSocket_without_waiting_25s() {
        val gate = java.util.concurrent.CountDownLatch(1)
        val pc = startPc { ex, _ ->
            // Simulate a 25-second parked long-poll on the PC.
            gate.await(5, java.util.concurrent.TimeUnit.SECONDS)
            ex.reply(200, """{"v":1,"cursor":"c1","full":false,"more":false,"categories":[],"items":[]}""".toByteArray())
        }
        val activeSock = java.util.concurrent.atomic.AtomicReference<java.net.Socket?>(null)
        val started = System.nanoTime()
        LanClient("127.0.0.1", pc.port, pc.pin, token).use { lan ->
            val killer = Thread {
                while (activeSock.get() == null) Thread.sleep(10)
                Thread.sleep(60)
                activeSock.get()?.close()
            }.apply { start() }
            assertFailsWith<java.io.IOException> {
                lan.shelfChanges(since = "c0", waitSecs = 25) { s -> activeSock.set(s) }
            }
            killer.join(1000)
            gate.countDown()
        }
        val elapsedMs = (System.nanoTime() - started) / 1_000_000L
        assertTrue(elapsedMs < 3_000L, "Long-poll interrupt must unblock immediately (took ${elapsedMs}ms)")
    }

    @Test
    fun fetch_shelf_file_sends_if_range_and_rejects_mismatched_etag_on_206() {
        val data = ByteArray(10_000) { (it * 3 % 251).toByte() }
        val shaOld = "1".repeat(64)
        val shaNew = Crypto.hex(MessageDigest.getInstance("SHA-256").digest(data))
        val pc = startPc { ex, _ ->
            if (ex.requestURI.path == "/lan/v1/shelf/items/it1/file") {
                val range = ex.requestHeaders.getFirst("Range")
                val headers = mapOf("ETag" to "\"$shaNew\"")
                if (range == null) {
                    ex.reply(200, data, headers)
                } else {
                    val start = range.removePrefix("bytes=").removeSuffix("-").toInt()
                    ex.reply(
                        206,
                        data.copyOfRange(start, data.size),
                        headers + ("Content-Range" to "bytes $start-${data.size - 1}/${data.size}"),
                    )
                }
            } else {
                ex.reply(404)
            }
        }
        LanClient("127.0.0.1", pc.port, pc.pin, token).use { lan ->
            val sink = ByteArrayOutputStream()
            val rej = lan.fetchShelfFile(
                id = "it1",
                offset = 2000,
                sink = { append -> if (!append) sink.reset(); sink },
                ifRange = shaOld,
            )
            assertEquals(ShelfFileFetch.RangeRejected, rej)
            assertEquals("\"$shaOld\"", requests.last().ifRange)

            var observedEtag: String? = null
            val ok = lan.fetchShelfFile(
                id = "it1",
                offset = 0,
                sink = { append -> if (!append) sink.reset(); sink },
                onEtag = { observedEtag = it },
            )
            assertEquals(ShelfFileFetch.Done(data.size.toLong(), shaNew), ok)
            assertEquals("\"$shaNew\"", observedEtag)
            assertContentEquals(data, sink.toByteArray())
        }
    }
}
