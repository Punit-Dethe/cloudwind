package dev.cloudwind.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class LogicTest {
    private val h = 3600_000L
    @Test fun ledger_tracks_usage_in_a_rolling_24h_window() {
        val l = FgLedger()
        val now = 100 * h
        l.record(now - 30 * h, now - 28 * h) // outside the window: ignored
        l.record(now - 5 * h, now - 3 * h)   // 2 h
        l.record(now - 1 * h, now)           // 1 h
        assertEquals(3 * h, l.usedMs(now))
        assertEquals(5 * h + 30 * 60_000L - 3 * h, l.remainingMs(now))
    }

    @Test fun ledger_runs_out_and_recovers() {
        val l = FgLedger()
        val t0 = 100 * h
        l.record(t0, t0 + 6 * h)
        assertEquals(0L, l.remainingMs(t0 + 6 * h))
        // Usage ages out gradually: at +25 h five of the six hours are still inside the window...
        assertEquals(30 * 60_000L, l.remainingMs(t0 + 25 * h))
        // ...and the whole allowance is back once all of it is older than 24 h.
        assertEquals(5 * h + 30 * 60_000L, l.remainingMs(t0 + 30 * h))
    }

    @Test fun ledger_survives_save_and_load() {
        val l = FgLedger()
        l.record(1000, 5000); l.record(7000, 9000)
        val back = FgLedger.decode(l.encode())
        assertEquals(l.usedMs(10_000), back.usedMs(10_000))
        assertEquals(0L, FgLedger.decode("garbage;1:x;:").usedMs(10_000))
    }

    // ---- "why is this held back" summary ----
    @Test fun share_targets_route_to_quick_send_or_category() {
        assertEquals(ShareDestination.QUICK_SEND, ShareDestination.forComponent("dev.cloudwind.app.QuickSendAlias"))
        assertEquals(ShareDestination.CATEGORY, ShareDestination.forComponent("dev.cloudwind.app.AddToCloudwindAlias"))
        assertEquals(null, ShareDestination.forComponent("dev.cloudwind.app.SaveToPcAlias"))
    }

    @Test fun browser_link_share_ignores_favicon_clip_preview() {
        val send = "android.intent.action.SEND"
        // Chrome: text/plain + EXTRA_TEXT link + favicon in ClipData -> send the link, not the icon.
        assertTrue(SendQueue.clipDataIsSharePreview(send, false, "text/plain", "https://example.com"))
        // Real file shares keep their ClipData URIs.
        assertFalse(SendQueue.clipDataIsSharePreview(send, true, "text/plain", "https://example.com"))
        assertFalse(SendQueue.clipDataIsSharePreview(send, false, "image/png", "caption"))
        assertFalse(SendQueue.clipDataIsSharePreview(send, false, "text/plain", null))
        assertFalse(SendQueue.clipDataIsSharePreview("android.intent.action.SEND_MULTIPLE", false, "text/plain", "x"))
    }

    @Test fun quick_send_keeps_staged_share_when_lan_is_unreachable() {
        val dir = java.nio.file.Files.createTempDirectory("send-offline").toFile()
        try {
            val queue = SendQueue(dir)
            val job = queue.stageText("Keep this share", SendDelivery.QUICK)
            val runner = SendRunner(queue) { null }

            assertEquals(SendRunner.Outcome(sent = 0, retry = true), runner.sendJobs { false })
            assertEquals(listOf(job), SendQueue(dir).list())
            assertEquals("Keep this share", queue.fileFor(job).readText())
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test fun send_to_pc_naming_and_queue_roundtrip() {
        assertEquals("Invoice 2026.pdf", SendNaming.resolveName("Invoice 2026.pdf", null, "application/pdf"))
        assertEquals("Shared document.pdf", SendNaming.resolveName(null, "12345", "application/pdf"))
        assertEquals("Shared photo.jpg", SendNaming.resolveName(null, null, "image/jpeg"))
        assertEquals("Shared link.txt", SendNaming.textFileName("https://example.com/abc"))
        assertEquals("Shared link.txt", SendNaming.textFileName("Article Title\nhttps://example.com/abc"))
        assertEquals("Shared note.txt", SendNaming.textFileName("Remember to pay rent"))
        assertEquals("evil_file.pdf", SendNaming.sanitize("../../evil:file.pdf"))
        assertEquals("short.pdf", SendNaming.shortDisplayName("short.pdf"))
        val capped = SendNaming.shortDisplayName("WhatsApp_Document_2026_12_01_Signed_Final.pdf", maxChars = 24)
        assertTrue(capped.length <= 24 && capped.endsWith(".pdf") && capped.contains("…"))

        val dir = java.io.File.createTempFile("cwsendq", "").also { it.delete(); it.mkdirs() }
        try {
            val q = SendQueue(dir)
            val j1 = q.stageText("https://cloudwind.example", SendDelivery.QUICK)
            val raw = java.io.File(dir, "raw.tmp").apply { writeBytes(byteArrayOf(1, 2, 3, 4)) }
            val j2 = q.enqueueStagedFile("My Report (Final).pdf", raw, SendDelivery.SAVE)

            val loaded = SendQueue(dir).list()
            assertEquals(2, loaded.size)
            assertEquals("Shared link.txt", loaded[0].name)
            assertEquals(SendDelivery.QUICK, loaded[0].delivery)
            assertEquals("My Report (Final).pdf", loaded[1].name)
            assertEquals(SendDelivery.SAVE, loaded[1].delivery)
            assertEquals(4L, loaded[1].size)
            // The hash computed while staging survives the manifest; older rows simply have none.
            val textSha = dev.cloudwind.core.Crypto.hex(java.security.MessageDigest.getInstance("SHA-256").digest("https://cloudwind.example".toByteArray()))
            assertEquals(textSha, loaded[0].sha256)
            assertEquals(null, loaded[1].sha256)
            val oldRow = "abc\tx.bin\tabc.bin\t3\tsave\tobj\t1700000000"
            val decodedOld = SendNaming.decodeManifest(oldRow).single()
            assertEquals(null, decodedOld.sha256)
            assertEquals("abc", decodedOld.clientId)
            val roundTripped = SendNaming.decodeManifest(SendNaming.encodeManifest(listOf(loaded[0]))).single()
            assertEquals(textSha, roundTripped.sha256)
            assertEquals(j1.clientId, roundTripped.clientId)
            assertTrue(dev.cloudwind.core.LanClient.isValidClientId(j1.clientId))

            q.remove(j1.id)
            val remaining = SendQueue(dir).list()
            assertEquals(listOf(j2.id), remaining.map { it.id })
            assertFalse(q.fileFor(j1).exists())

            // Orphaned staging/enc temps older than threshold are cleaned; fresh ones are kept.
            val oldStage = java.io.File(dir, "stage-old.tmp").apply {
                writeText("stale")
                setLastModified(1_000L)
            }
            val freshStage = java.io.File(dir, "stage-fresh.tmp").apply {
                writeText("active")
                setLastModified(10_000_000L)
            }
            val oldEnc = java.io.File(dir, "orphan.enc").apply {
                writeText("stale-enc")
                setLastModified(1_000L)
            }
            assertEquals(2, q.cleanOrphanTemps(maxAgeMs = 3_600_000L, nowMs = 10_005_000L))
            assertFalse(oldStage.exists())
            assertFalse(oldEnc.exists())
            assertTrue(freshStage.exists())
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test fun unpair_cleanup_clears_send_queue_and_incomplete_cache_partials() {
        val sendDir = java.nio.file.Files.createTempDirectory("cw-unpair-send").toFile()
        val cacheDir = java.nio.file.Files.createTempDirectory("cw-unpair-cache").toFile()
        try {
            val q = SendQueue(sendDir)
            val j1 = q.stageText("secret for PC A", SendDelivery.QUICK)
            java.io.File(sendDir, "stage-orphan.tmp").writeText("half")
            assertEquals(1, q.list().size)
            assertTrue(q.fileFor(j1).exists())

            q.clearAll()
            assertEquals(emptyList<SendJob>(), SendQueue(sendDir).list())
            assertEquals(0, sendDir.listFiles()?.size ?: 0)

            val done = java.io.File(cacheDir, "item-done.png").apply { writeBytes(byteArrayOf(1, 2)) }
            val part = java.io.File(cacheDir, "item-partial.part").apply { writeBytes(byteArrayOf(3)) }
            val tmp = java.io.File(cacheDir, "item-thumb.img.tmp").apply { writeBytes(byteArrayOf(4)) }
            assertEquals(2, ShelfCache.deleteIncompleteFilesIn(cacheDir))
            assertTrue(done.exists())
            assertFalse(part.exists())
            assertFalse(tmp.exists())
        } finally {
            sendDir.deleteRecursively()
            cacheDir.deleteRecursively()
        }
    }

    @Test fun send_queue_enforces_item_cap_byte_cap_and_7_day_ttl() {
        val dir = java.nio.file.Files.createTempDirectory("cw-send-caps").toFile()
        try {
            val q = SendQueue(dir)
            val t0 = 1_700_000_000L

            // 1. 7-day TTL expires stale jobs, deletes their files, and reports them via SendRunner.onExpired.
            val stale = q.stageText("week old", SendDelivery.QUICK, nowSecs = t0)
            val fresh = q.stageText("recent", SendDelivery.QUICK, nowSecs = t0 + SendQueue.TTL_SECS - 60L)
            val expiredNotified = mutableListOf<String>()
            val runner = SendRunner(q) { null }
            val outcome = runner.sendJobs(
                shouldStop = { false },
                nowSecs = t0 + SendQueue.TTL_SECS + 1L,
                onExpired = { list -> expiredNotified += list.map { it.id } },
            )
            assertEquals(listOf(stale.id), expiredNotified)
            assertEquals(1, outcome.expired)
            assertTrue(outcome.retry)
            assertFalse(q.fileFor(stale).exists())
            assertEquals(listOf(fresh.id), q.list().map { it.id })

            // 2. 2 GiB byte cap rejects oversized additions before staging.
            var byteCapHit = false
            try {
                q.checkCapacity(SendQueue.MAX_TOTAL_BYTES, nowSecs = t0 + SendQueue.TTL_SECS + 1L)
            } catch (_: SendQueueLimitException) {
                byteCapHit = true
            }
            assertTrue("Exceeding 2 GiB total must throw SendQueueLimitException", byteCapHit)

            // 3. 100-item cap rejects the 101st item.
            for (i in 1 until SendQueue.MAX_ITEMS) {
                q.stageText("item $i", SendDelivery.QUICK, nowSecs = t0 + SendQueue.TTL_SECS + 10L)
            }
            assertEquals(SendQueue.MAX_ITEMS, q.list().size)
            var itemCapHit = false
            try {
                q.stageText("item 101", SendDelivery.QUICK, nowSecs = t0 + SendQueue.TTL_SECS + 10L)
            } catch (_: SendQueueLimitException) {
                itemCapHit = true
            }
            assertTrue("Exceeding 100 items must throw SendQueueLimitException", itemCapHit)
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test fun quick_send_retry_after_post_commit_disconnect_reuses_client_id_and_does_not_duplicate() {
        val dir = java.nio.file.Files.createTempDirectory("cw-qs-idem").toFile()
        val ksDir = java.nio.file.Files.createTempDirectory("cw-qs-ks").toFile()
        var serverSock: javax.net.ssl.SSLServerSocket? = null
        var acceptThread: Thread? = null
        try {
            val ks = java.io.File(ksDir, "k.p12")
            val keytool = java.io.File(
                System.getProperty("java.home"),
                "bin/keytool" + if (System.getProperty("os.name").orEmpty().startsWith("Windows")) ".exe" else "",
            )
            val proc = ProcessBuilder(
                keytool.path, "-genkeypair", "-alias", "pc", "-keyalg", "EC", "-groupname", "secp256r1",
                "-dname", "CN=cloudwind-app-qs-test", "-validity", "2", "-storetype", "PKCS12",
                "-keystore", ks.path, "-storepass", "changeit", "-keypass", "changeit",
            ).redirectErrorStream(true).start()
            check(proc.waitFor() == 0) { proc.inputStream.bufferedReader().readText() }
            val store = java.security.KeyStore.getInstance("PKCS12").apply { ks.inputStream().use { load(it, "changeit".toCharArray()) } }
            val pin = dev.cloudwind.core.Crypto.hex(
                java.security.MessageDigest.getInstance("SHA-256").digest(store.getCertificate("pc").encoded),
            )
            val kmf = javax.net.ssl.KeyManagerFactory.getInstance(javax.net.ssl.KeyManagerFactory.getDefaultAlgorithm()).apply {
                init(store, "changeit".toCharArray())
            }
            val sslCtx = javax.net.ssl.SSLContext.getInstance("TLS").apply { init(kmf.keyManagers, null, null) }

            val committedDrops = java.util.concurrent.CopyOnWriteArrayList<String>()
            val receipts = java.util.concurrent.ConcurrentHashMap<String, String>()
            val seenClientIds = java.util.concurrent.CopyOnWriteArrayList<String>()
            val dropFirstResponse = java.util.concurrent.atomic.AtomicBoolean(true)
            val omitPlanHaveOnce = java.util.concurrent.atomic.AtomicBoolean(false)

            val ss = sslCtx.serverSocketFactory.createServerSocket(0, 16, java.net.InetAddress.getByName("127.0.0.1")) as javax.net.ssl.SSLServerSocket
            serverSock = ss
            val port = ss.localPort

            fun readLine(input: java.io.InputStream): String? {
                val b = java.io.ByteArrayOutputStream()
                while (true) {
                    val x = input.read()
                    if (x < 0) return if (b.size() == 0) null else b.toString(Charsets.ISO_8859_1.name()).removeSuffix("\r")
                    if (x == '\n'.code) return b.toString(Charsets.ISO_8859_1.name()).removeSuffix("\r")
                    b.write(x)
                }
            }

            fun writeJson(out: java.io.OutputStream, code: Int, jsonBody: String) {
                val bytes = jsonBody.toByteArray(Charsets.UTF_8)
                val head = "HTTP/1.1 $code OK\r\nContent-Type: application/json\r\nContent-Length: ${bytes.size}\r\nConnection: close\r\n\r\n"
                out.write(head.toByteArray(Charsets.ISO_8859_1))
                out.write(bytes)
                out.flush()
            }

            acceptThread = Thread {
                while (!ss.isClosed) {
                    val sock = try { ss.accept() } catch (_: Exception) { break }
                    Thread {
                        sock.use { s ->
                            val input = s.inputStream.buffered()
                            val out = s.outputStream
                            val reqLine = readLine(input) ?: return@use
                            var contentLen = 0
                            while (true) {
                                val h = readLine(input) ?: return@use
                                if (h.isEmpty()) break
                                if (h.lowercase().startsWith("content-length:")) {
                                    contentLen = h.substringAfter(':').trim().toIntOrNull() ?: 0
                                }
                            }
                            val body = ByteArray(contentLen)
                            var off = 0
                            while (off < contentLen) {
                                val n = input.read(body, off, contentLen - off)
                                if (n < 0) break
                                off += n
                            }
                            val target = reqLine.split(' ')[1]
                            val path = target.substringBefore('?')
                            val query = target.substringAfter('?', "")
                            when {
                                path == "/lan/v1/plan" -> {
                                    val raw = body.toString(Charsets.UTF_8)
                                    val id = Regex("\"id\":\"([^\"]+)\"").find(raw)!!.groupValues[1]
                                    val cid = Regex("\"client_id\":\"([^\"]+)\"").find(raw)?.groupValues?.get(1)
                                    if (cid != null) seenClientIds += cid
                                    val reply = if (cid != null && receipts.containsKey(cid) && !omitPlanHaveOnce.getAndSet(false)) {
                                        """{"have":["$id"],"cloud":[],"want":[]}"""
                                    } else {
                                        """{"have":[],"cloud":[],"want":[{"id":"$id","offset":0}]}"""
                                    }
                                    writeJson(out, 200, reply)
                                }
                                path.startsWith("/lan/v1/file/") -> {
                                    val cid = Regex("(?:^|&)client_id=([^&]+)").find(query)?.groupValues?.get(1)
                                        ?: error("missing client_id")
                                    seenClientIds += cid
                                    val existing = receipts[cid]
                                    if (existing != null) {
                                        writeJson(out, 200, """{"stored":true,"duplicate":true,"drop_id":"$existing"}""")
                                    } else {
                                        val dropId = "drop-${committedDrops.size + 1}"
                                        committedDrops += dropId
                                        receipts[cid] = dropId
                                        if (dropFirstResponse.getAndSet(false)) {
                                            // Simulate Wi-Fi drop AFTER PC committed the drop and saved receipt, BEFORE 200 OK reaches phone.
                                            return@use
                                        }
                                        writeJson(out, 200, """{"stored":true,"drop_id":"$dropId"}""")
                                    }
                                }
                                else -> writeJson(out, 404, """{"error":"not_found"}""")
                            }
                        }
                    }.start()
                }
            }.apply { isDaemon = true; start() }

            // 1. Stage a Quick Send job, simulate app restart (fresh SendQueue), and run SendRunner:
            //    PUT commits on PC, connection drops before 200 OK -> retry checks /plan with same client_id,
            //    gets `have`, finishes with 0 duplicates!
            val q1 = SendQueue(dir)
            val job1 = q1.stageText("Hello post-commit drop", SendDelivery.QUICK)
            val restartedQueue = SendQueue(dir)
            assertEquals(job1.clientId, restartedQueue.list().single().clientId)
            dev.cloudwind.core.LanClient("127.0.0.1", port, pin, "tok").use { lan ->
                val outcome = SendRunner(restartedQueue) { lan }.sendJobs { false }
                assertEquals(SendRunner.Outcome(sent = 1, retry = false), outcome)
            }
            assertEquals(1, committedDrops.size)
            assertTrue(restartedQueue.list().isEmpty())
            assertEquals(setOf(job1.clientId), seenClientIds.toSet())

            // 2. Verify direct PUT replay (when /plan omits `have`) treats `duplicate:true` as success.
            committedDrops.clear()
            receipts.clear()
            seenClientIds.clear()
            dropFirstResponse.set(true)
            omitPlanHaveOnce.set(true)
            val job2 = restartedQueue.stageText("Save to PC replay", SendDelivery.SAVE)
            dev.cloudwind.core.LanClient("127.0.0.1", port, pin, "tok").use { lan ->
                val outcome = SendRunner(SendQueue(dir)) { lan }.sendJobs { false }
                assertEquals(SendRunner.Outcome(sent = 1, retry = false), outcome)
            }
            assertEquals(1, committedDrops.size)
            assertTrue(SendQueue(dir).list().isEmpty())
            assertEquals(setOf(job2.clientId), seenClientIds.toSet())
        } finally {
            try { serverSock?.close() } catch (_: Exception) {}
            acceptThread?.join(1000)
            dir.deleteRecursively()
            ksDir.deleteRecursively()
        }
    }

    @Test
    fun local_subnet_picker_prefers_rfc1918_and_ignores_public_loopback_and_ipv6() {
        fun b(a: Int, b: Int, c: Int, d: Int) = byteArrayOf(a.toByte(), b.toByte(), c.toByte(), d.toByte())
        val picked = LocalNetworkMonitor.selectLocalIpv4Subnet(
            listOf(
                ByteArray(16) to 64,         // IPv6 ignored
                b(127, 0, 0, 1) to 8,        // loopback ignored
                b(8, 8, 8, 8) to 24,         // public IP ignored
                b(169, 254, 10, 5) to 16,    // link-local fallback only
                b(192, 168, 1, 42) to 24,    // RFC1918 preferred
            ),
        )
        assertEquals(
            dev.cloudwind.core.Ipv4Subnet(dev.cloudwind.core.LanDiscovery.parseIpv4("192.168.1.42")!!, 24),
            picked,
        )

        val linkLocalOnly = LocalNetworkMonitor.selectLocalIpv4Subnet(
            listOf(b(8, 8, 4, 4) to 24, b(169, 254, 10, 5) to 16),
        )
        assertEquals(
            dev.cloudwind.core.Ipv4Subnet(dev.cloudwind.core.LanDiscovery.parseIpv4("169.254.10.5")!!, 16),
            linkLocalOnly,
        )

        assertEquals(
            null,
            LocalNetworkMonitor.selectLocalIpv4Subnet(listOf(b(127, 0, 0, 1) to 8, b(1, 1, 1, 1) to 24)),
        )
    }

    @Test
    fun quick_send_inline_link_and_text_persist_across_restart_and_retry_idempotently() {
        val dir = java.nio.file.Files.createTempDirectory("cw-qs-inline").toFile()
        val ksDir = java.nio.file.Files.createTempDirectory("cw-qs-inline-ks").toFile()
        var serverSock: javax.net.ssl.SSLServerSocket? = null
        var acceptThread: Thread? = null
        try {
            val ks = java.io.File(ksDir, "k.p12")
            val keytool = java.io.File(
                System.getProperty("java.home"),
                "bin/keytool" + if (System.getProperty("os.name").orEmpty().startsWith("Windows")) ".exe" else "",
            )
            val proc = ProcessBuilder(
                keytool.path, "-genkeypair", "-alias", "pc", "-keyalg", "EC", "-groupname", "secp256r1",
                "-dname", "CN=cloudwind-app-inline-test", "-validity", "2", "-storetype", "PKCS12",
                "-keystore", ks.path, "-storepass", "changeit", "-keypass", "changeit",
            ).redirectErrorStream(true).start()
            check(proc.waitFor() == 0) { proc.inputStream.bufferedReader().readText() }
            val store = java.security.KeyStore.getInstance("PKCS12").apply { ks.inputStream().use { load(it, "changeit".toCharArray()) } }
            val pin = dev.cloudwind.core.Crypto.hex(
                java.security.MessageDigest.getInstance("SHA-256").digest(store.getCertificate("pc").encoded),
            )
            val kmf = javax.net.ssl.KeyManagerFactory.getInstance(javax.net.ssl.KeyManagerFactory.getDefaultAlgorithm()).apply {
                init(store, "changeit".toCharArray())
            }
            val sslCtx = javax.net.ssl.SSLContext.getInstance("TLS").apply { init(kmf.keyManagers, null, null) }

            val receivedQuick = java.util.concurrent.CopyOnWriteArrayList<Triple<String, String, String>>()
            val receipts = java.util.concurrent.ConcurrentHashMap<String, String>()
            val fileUploads = java.util.concurrent.atomic.AtomicInteger(0)
            val dropFirstQuickReply = java.util.concurrent.atomic.AtomicBoolean(true)

            val ss = sslCtx.serverSocketFactory.createServerSocket(0, 16, java.net.InetAddress.getByName("127.0.0.1")) as javax.net.ssl.SSLServerSocket
            serverSock = ss
            val port = ss.localPort

            fun readLine(input: java.io.InputStream): String? {
                val b = java.io.ByteArrayOutputStream()
                while (true) {
                    val x = input.read()
                    if (x < 0) return if (b.size() == 0) null else b.toString(Charsets.ISO_8859_1.name()).removeSuffix("\r")
                    if (x == '\n'.code) return b.toString(Charsets.ISO_8859_1.name()).removeSuffix("\r")
                    b.write(x)
                }
            }

            fun writeJson(out: java.io.OutputStream, code: Int, jsonBody: String) {
                val bytes = jsonBody.toByteArray(Charsets.UTF_8)
                val head = "HTTP/1.1 $code OK\r\nContent-Type: application/json\r\nContent-Length: ${bytes.size}\r\nConnection: close\r\n\r\n"
                out.write(head.toByteArray(Charsets.ISO_8859_1))
                out.write(bytes)
                out.flush()
            }

            acceptThread = Thread {
                while (!ss.isClosed) {
                    val sock = try { ss.accept() } catch (_: Exception) { break }
                    Thread {
                        sock.use { s ->
                            val input = s.inputStream.buffered()
                            val out = s.outputStream
                            val reqLine = readLine(input) ?: return@use
                            var contentLen = 0
                            while (true) {
                                val h = readLine(input) ?: return@use
                                if (h.isEmpty()) break
                                if (h.lowercase().startsWith("content-length:")) {
                                    contentLen = h.substringAfter(':').trim().toIntOrNull() ?: 0
                                }
                            }
                            val body = ByteArray(contentLen)
                            var off = 0
                            while (off < contentLen) {
                                val n = input.read(body, off, contentLen - off)
                                if (n < 0) break
                                off += n
                            }
                            val path = reqLine.split(' ')[1].substringBefore('?')
                            when {
                                path == "/lan/v1/quick" -> {
                                    val raw = body.toString(Charsets.UTF_8)
                                    val cid = Regex("\"client_id\":\"([^\"]+)\"").find(raw)!!.groupValues[1]
                                    val kind = Regex("\"kind\":\"([^\"]+)\"").find(raw)!!.groupValues[1]
                                    val text = Regex("\"text\":\"([^\"]+)\"").find(raw)!!.groupValues[1]
                                    val existing = receipts[cid]
                                    if (existing != null) {
                                        writeJson(out, 200, """{"stored":true,"duplicate":true,"item_id":"$existing","kind":"$kind"}""")
                                    } else {
                                        val id = "it-${receipts.size + 1}"
                                        receipts[cid] = id
                                        receivedQuick += Triple(cid, kind, text)
                                        if (dropFirstQuickReply.getAndSet(false)) {
                                            return@use // drop before 200 reaches phone
                                        }
                                        writeJson(out, 200, """{"stored":true,"item_id":"$id","kind":"$kind"}""")
                                    }
                                }
                                path.startsWith("/lan/v1/file/") -> {
                                    fileUploads.incrementAndGet()
                                    writeJson(out, 200, """{"stored":true,"drop_id":"d1"}""")
                                }
                                else -> writeJson(out, 404, """{"error":"not_found"}""")
                            }
                        }
                    }.start()
                }
            }.apply { isDaemon = true; start() }

            // Stage a Chrome-shaped link and a plain note, then reload SendQueue to simulate app death.
            val q1 = SendQueue(dir)
            val linkJob = q1.stageText("Article Title\nhttps://example.com/guide", SendDelivery.QUICK)
            val noteJob = q1.stageText("Buy oat milk", SendDelivery.QUICK)

            val reloaded = SendQueue(dir)
            val persisted = reloaded.list()
            assertEquals(2, persisted.size)
            assertEquals(SendKind.LINK, persisted[0].kind)
            assertEquals("https://example.com/guide", reloaded.fileFor(persisted[0]).readText())
            assertEquals(linkJob.clientId, persisted[0].clientId)
            assertEquals(SendKind.TEXT, persisted[1].kind)
            assertEquals("Buy oat milk", reloaded.fileFor(persisted[1]).readText())
            assertEquals(noteJob.clientId, persisted[1].clientId)

            dev.cloudwind.core.LanClient("127.0.0.1", port, pin, "tok").use { lan ->
                val outcome = SendRunner(reloaded) { lan }.sendJobs { false }
                assertEquals(SendRunner.Outcome(sent = 2, retry = false), outcome)
            }
            assertTrue(reloaded.list().isEmpty())
            assertEquals(0, fileUploads.get())
            assertEquals(
                listOf(
                    Triple(linkJob.clientId, "link", "https://example.com/guide"),
                    Triple(noteJob.clientId, "text", "Buy oat milk"),
                ),
                receivedQuick,
            )
        } finally {
            try { serverSock?.close() } catch (_: Exception) {}
            acceptThread?.join(1000)
            dir.deleteRecursively()
            ksDir.deleteRecursively()
        }
    }
}
