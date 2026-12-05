package dev.cloudwind.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class LogicTest {
    // ---- partial photo access (Android 14) ----
    @Test fun full_access_needs_both_images_and_video() {
        assertEquals(MediaAccess.FULL, MediaAccess.from(34, images = true, video = true, selected = false, legacyStorage = false))
        assertEquals(MediaAccess.PARTIAL, MediaAccess.from(34, images = true, video = false, selected = false, legacyStorage = false))
    }

    @Test fun picking_selected_photos_is_partial_not_full() {
        // What Android 14 grants when the user taps "Select photos and videos".
        assertEquals(MediaAccess.PARTIAL, MediaAccess.from(34, images = false, video = false, selected = true, legacyStorage = false))
        assertEquals(MediaAccess.NONE, MediaAccess.from(34, images = false, video = false, selected = false, legacyStorage = false))
    }

    @Test fun older_android_uses_legacy_storage_permission() {
        assertEquals(MediaAccess.FULL, MediaAccess.from(31, images = false, video = false, selected = false, legacyStorage = true))
        assertEquals(MediaAccess.NONE, MediaAccess.from(31, images = true, video = true, selected = true, legacyStorage = false))
    }

    @Test fun android_14_requests_the_selected_photos_permission_too() {
        assertTrue(MediaAccess.requestList(34).contains("android.permission.READ_MEDIA_VISUAL_USER_SELECTED"))
        assertFalse(MediaAccess.requestList(33).contains("android.permission.READ_MEDIA_VISUAL_USER_SELECTED"))
    }

    // ---- "backups have stopped" ----
    private val day = 86400L

    @Test fun nothing_waiting_is_never_stale() = assertFalse(BackupHealth.isStale(0, 0, 100, 100 + 30 * day))

    @Test fun waiting_work_with_a_day_of_silence_is_stale() {
        assertTrue(BackupHealth.isStale(5, lastSuccess = 1000, pairedAt = 0, now = 1000 + day + 1))
        assertFalse(BackupHealth.isStale(5, lastSuccess = 1000, pairedAt = 0, now = 1000 + day - 1))
    }

    @Test fun fresh_pairing_is_not_stale_before_its_first_run() {
        assertFalse(BackupHealth.isStale(5, lastSuccess = 0, pairedAt = 5000, now = 5000 + 3600))
        assertTrue(BackupHealth.isStale(5, lastSuccess = 0, pairedAt = 5000, now = 5000 + day + 1))
    }

    @Test fun ago_formats_naturally() {
        assertEquals("just now", BackupHealth.ago(20))
        assertEquals("5 min ago", BackupHealth.ago(300))
        assertEquals("3 h ago", BackupHealth.ago(3 * 3600))
        assertEquals("1 day ago", BackupHealth.ago(day + 5))
        assertEquals("3 days ago", BackupHealth.ago(3 * day))
    }

    // ---- Android 15 foreground-service budget ----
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
    @Test fun waiting_summary_names_each_reason_once_with_counts() {
        assertEquals(null, SyncRunner.summarizeWaits(emptyMap()))
        val text = SyncRunner.summarizeWaits(mapOf(dev.cloudwind.core.Wait.WIFI to 4, dev.cloudwind.core.Wait.HOME_NETWORK to 3))!!
        assertEquals("4 waiting for Wi-Fi · 3 waiting for your home network", text)
        assertEquals("2 waiting a moment (new)", SyncRunner.summarizeWaits(emptyMap(), settling = 2))
        assertEquals(
            "1 waiting a moment (new) · 3 waiting for Wi-Fi",
            SyncRunner.summarizeWaits(mapOf(dev.cloudwind.core.Wait.WIFI to 3), settling = 1),
        )
    }

    // ---- new-photo grace period (snap -> review -> quick delete / edit) ----
    @Test fun settle_window_holds_brand_new_photos_then_releases_them() {
        assertEquals(45L, SettleWindow.remainingSecs(dateModified = 1000, nowSecs = 1015, delaySecs = 60))
        assertEquals(0L, SettleWindow.remainingSecs(dateModified = 1000, nowSecs = 1060, delaySecs = 60))
        assertEquals(0L, SettleWindow.remainingSecs(dateModified = 1000, nowSecs = 1200, delaySecs = 60))
    }

    @Test fun settle_window_bypasses_delay_on_manual_backup_or_bad_timestamps() {
        assertEquals(0L, SettleWindow.remainingSecs(dateModified = 1000, nowSecs = 1005, delaySecs = 60, ignoreDelay = true))
        assertEquals(0L, SettleWindow.remainingSecs(dateModified = 1000, nowSecs = 1005, delaySecs = 0))
        assertEquals(0L, SettleWindow.remainingSecs(dateModified = 0, nowSecs = 1005, delaySecs = 60))
        assertEquals(0L, SettleWindow.remainingSecs(dateModified = 2000, nowSecs = 1005, delaySecs = 60))
    }

    // ---- proactive in-place edit detection ----
    @Test fun edit_detector_distinguishes_edits_from_v3_backfill() {
        // Legacy pre-v4 row (dateModified == 0) with identical size: backfill timestamp, do NOT re-upload.
        assertEquals(ScanAction.KEEP, EditDetector.classify("synced", 5000, 0, 5000, 1700000000))
        // Untouched v4 row: keep.
        assertEquals(ScanAction.KEEP, EditDetector.classify("synced", 5000, 1000, 5000, 1000))
        // Edited during grace window (still pending): refresh metadata & clear stale hash/stage.
        assertEquals(ScanAction.REFRESH_PENDING, EditDetector.classify("pending", 5000, 1000, 5200, 1010))
        assertEquals(ScanAction.REFRESH_PENDING, EditDetector.classify("pending", 5000, 1000, 5000, 1010))
        // Edited in-place after already uploaded or synced: re-queue for backup!
        assertEquals(ScanAction.REQUEUE_EDITED, EditDetector.classify("synced", 5000, 1000, 4800, 1020))
        assertEquals(ScanAction.REQUEUE_EDITED, EditDetector.classify("uploaded", 5000, 1000, 5000, 1020))
    }

    // ---- per-folder selection, auto-discovery naming, and SAF paths ----
    @Test fun folder_selection_supports_explicit_picks_and_legacy_defaults() {
        val wa = "Android/media/com.whatsapp/WhatsApp/Media/WhatsApp Images/"
        // Fresh default (not explicit, legacyAllFolders = false): DCIM only.
        assertTrue(FolderSelection.isSelected("DCIM/Camera/", explicit = false, selected = emptySet(), legacyAllFolders = false))
        assertFalse(FolderSelection.isSelected(wa, explicit = false, selected = emptySet(), legacyAllFolders = false))
        // Explicit selection: only user-chosen folders (including WhatsApp, Canva, etc.).
        val picked = setOf("DCIM/Camera", FolderSelection.norm(wa), "Pictures/Canva")
        assertTrue(FolderSelection.isSelected("DCIM/Camera/", explicit = true, selected = picked, legacyAllFolders = false))
        assertTrue(FolderSelection.isSelected(wa, explicit = true, selected = picked, legacyAllFolders = false))
        assertTrue(FolderSelection.isSelected("Pictures/Canva/", explicit = true, selected = picked, legacyAllFolders = false))
        assertFalse(FolderSelection.isSelected("Pictures/Screenshots/", explicit = true, selected = picked, legacyAllFolders = false))
    }

    @Test fun saf_tree_doc_ids_and_media_filters_behave_safely() {
        assertEquals("Pictures/Canva", FolderSelection.relativePathFromTreeDocId("primary:Pictures/Canva"))
        assertEquals(
            "Android/media/com.whatsapp/WhatsApp/Media/WhatsApp Images",
            FolderSelection.relativePathFromTreeDocId("primary:Android/media/com.whatsapp/WhatsApp/Media/WhatsApp Images"),
        )
        assertEquals("Photos/Trips", FolderSelection.relativePathFromTreeDocId("1A2B-3C4D:Photos/Trips"))
        assertEquals(null, FolderSelection.relativePathFromTreeDocId("primary:"))

        // SAF IDs are strictly negative and deterministic so they never collide with MediaStore IDs.
        val id1 = FolderSelection.safMediaId("content://com.android.externalstorage.documents/tree/primary%3ADoc/1")
        val id2 = FolderSelection.safMediaId("content://com.android.externalstorage.documents/tree/primary%3ADoc/2")
        assertTrue(id1 < 0L && id2 < 0L && id1 != id2)
        assertEquals(id1, FolderSelection.safMediaId("content://com.android.externalstorage.documents/tree/primary%3ADoc/1"))

        assertTrue(FolderSelection.isSupportedMedia("image/jpeg", "IMG_1.jpg"))
        assertTrue(FolderSelection.isSupportedMedia("video/mp4", "VID_1.mp4"))
        assertTrue(FolderSelection.isSupportedMedia(null, "design.png"))
        assertFalse(FolderSelection.isSupportedMedia("application/octet-stream", ".nomedia"))
        assertFalse(FolderSelection.isSupportedMedia("text/plain", "notes.txt"))

        // Non-media Files Backup filtering and distinct negative ID namespace
        assertTrue(FolderSelection.isNonMediaBackupFile("report.pdf"))
        assertTrue(FolderSelection.isNonMediaBackupFile("voice.m4a"))
        assertTrue(FolderSelection.isNonMediaBackupFile("notes.md"))
        assertFalse(FolderSelection.isNonMediaBackupFile("IMG_1234.jpg"))
        assertFalse(FolderSelection.isNonMediaBackupFile("clip.mp4"))
        assertFalse(FolderSelection.isNonMediaBackupFile(".hidden.pdf"))
        assertFalse(FolderSelection.isNonMediaBackupFile("file.crdownload"))
        assertTrue(FolderSelection.isAnyBackupFile("photo_in_custom_folder.png"))
        assertFalse(FolderSelection.isAnyBackupFile("download.part"))

        val fId = FolderSelection.fileBackupId(FolderSelection.fileBackupKey("Documents", "Work/2026", "report.pdf"))
        assertTrue(fId < 0L && fId != FolderSelection.safMediaId("Documents/Work/2026/report.pdf"))
        assertEquals(
            fId,
            FolderSelection.fileBackupId(FolderSelection.fileBackupKey("Documents/", "/Work/2026/", "report.pdf")),
        )
        assertEquals("Documents/report.pdf", FolderSelection.fileBackupKey("Documents", null, "report.pdf"))
        assertEquals("Documents/Work/2026/report.pdf", FolderSelection.fileBackupKey("Documents", "Work/2026", "report.pdf"))

        assertEquals("Documents/Work/2026/Taxes", FolderSelection.nestedPcFolder("Documents", "Work/2026/Taxes"))
        assertEquals("Documents", FolderSelection.nestedPcFolder("Documents", null))
        assertEquals("WhatsApp/Invoices/2026", FolderSelection.nestedPcFolder("WhatsApp", "../Invoices/./2026"))
    }

    // ---- history day bucketing, video duration formatting, and rolling thumbnail cap ----
    @Test fun history_logic_groups_days_and_prunes_oldest_thumbnails() {
        val now = 1_795_800_000L // UTC midday reference
        assertEquals("Today", HistoryLogic.dayGroup(now - 120, now, zoneOffsetSecs = 0))
        assertEquals("Yesterday", HistoryLogic.dayGroup(now - 86_400L, now, zoneOffsetSecs = 0))
        assertEquals("Earlier This Week", HistoryLogic.dayGroup(now - 3 * 86_400L, now, zoneOffsetSecs = 0))
        assertEquals("Earlier", HistoryLogic.dayGroup(now - 12 * 86_400L, now, zoneOffsetSecs = 0))

        assertEquals(null, HistoryLogic.formatDuration(0L))
        assertEquals("0:24", HistoryLogic.formatDuration(24_000L))
        assertEquals("2:05", HistoryLogic.formatDuration(125_000L))
        assertEquals("1:04:12", HistoryLogic.formatDuration(3_852_000L))

        val thumbs = (1..505).map { "obj_$it.webp" }
        val dropped = HistoryLogic.thumbsToPrune(thumbs, maxKeep = 500)
        assertEquals(listOf("obj_501.webp", "obj_502.webp", "obj_503.webp", "obj_504.webp", "obj_505.webp"), dropped)
        assertEquals(emptyList<String>(), HistoryLogic.thumbsToPrune(thumbs.take(20), maxKeep = 500))
    }

    // ---- PC destination folder defaults, sanitization, and grouping suggestions ----
    @Test fun pc_folder_mapping_produces_clean_one_level_subfolders() {
        assertEquals("Camera", FolderSelection.defaultPcFolder("DCIM/Camera/"))
        assertEquals("Downloads", FolderSelection.defaultPcFolder("Download/"))
        assertEquals("WhatsApp Images", FolderSelection.defaultPcFolder("Android/media/com.whatsapp/WhatsApp/Media/WhatsApp Images"))
        assertEquals("Canva", FolderSelection.defaultPcFolder("Pictures/Canva"))

        assertEquals("WhatsApp", FolderSelection.sanitizePcFolder("  WhatsApp  "))
        assertEquals("Work 2026", FolderSelection.sanitizePcFolder("../Work:2026?"))
        assertEquals("hidden", FolderSelection.sanitizePcFolder("..hidden..."))
        assertEquals("", FolderSelection.sanitizePcFolder("   /\\..  "))

        val suggestions = FolderSelection.suggestedPcFolders(
            relPath = "Android/media/com.whatsapp/WhatsApp/Media/WhatsApp Video",
            displayName = "WhatsApp Video",
            existingTargets = listOf("Camera", "WhatsApp", "Canva"),
        )
        assertEquals(listOf("WhatsApp", "WhatsApp Video", "Camera", "Canva"), suggestions)
    }

    // ---- Android share targets and persistent Quick Send queue ----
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
}
