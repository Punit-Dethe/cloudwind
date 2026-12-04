package dev.cloudwind.app

import android.app.Application
import android.content.Intent
import android.content.IntentSender
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.MediaStore
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import dev.cloudwind.core.LanInvalidPairToken
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.Pairing
import dev.cloudwind.core.ShelfCategory
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.ShelfSync
import dev.cloudwind.core.WorkerClient
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean
import dev.cloudwind.core.Outbox
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

data class FolderRow(
    val path: String,
    val count: Int,
    val homeOnly: Boolean,
    val pending: Int = 0,
    val uploaded: Int = 0,
    val synced: Int = 0,
    val totalBytes: Long = 0L,
    val displayName: String = FolderSelection.displayName(path),
    val selected: Boolean = true,
    val isSaf: Boolean = false,
    val isFiles: Boolean = false,
    val pcFolder: String = FolderSelection.defaultPcFolder(path, displayName),
)

data class UiState(
    /** False until the first DB/pairing load finishes so we never flash the Pairing screen on cold start. */
    val loaded: Boolean = false,
    val paired: Boolean = false,
    val server: String = "",
    val counts: Counts = Counts(),
    val inboxBytes: Long = 0,
    val directEnabled: Boolean = true,
    val wifiOnly: Boolean = true,
    val batteryGate: Boolean = true,
    val batteryMin: Int = 40,
    val bigMb: Int = 50,
    val newPhotoDelaySecs: Int = SettleWindow.DEFAULT_DELAY_SECS,
    /** The PC advertised direct sync at pairing, and whether the last pass found it on this network. */
    val directAvailable: Boolean = false,
    val pcOnNetwork: Boolean = false,
    val lastDirect: Int = 0,
    val lastCloud: Int = 0,
    /** Why some files are held back, e.g. "3 waiting for Wi-Fi". */
    val waiting: String? = null,
    /** Folders currently selected for backup (merged with live DB sync status). */
    val folders: List<FolderRow> = emptyList(),
    /** Auto-discovered photo/video folders on this phone not yet selected for backup. */
    val availableFolders: List<FolderRow> = emptyList(),
    /** Selected non-media Files Backup folders. */
    val fileFolders: List<FolderRow> = emptyList(),
    /** Auto-discovered non-media folders on this phone not yet selected. */
    val availableFileFolders: List<FolderRow> = emptyList(),
    val allFilesAccess: Boolean = false,
    val allFolders: Boolean = false,
    /** Persistent backup history with cached preview thumbnail references. */
    val history: List<HistoryItem> = emptyList(),
    /** Absolute path to `filesDir/thumbs` where cached 320px WebP previews live. */
    val thumbDirPath: String = "",
    /** Map of normalized folder relPath -> most recent cached WebP thumbnail filename. */
    val folderThumbs: Map<String, String> = emptyMap(),
    val busy: Boolean = false,
    val message: String? = null,
    val lastError: String? = null,
    val inboxFull: Boolean = false,
    val notice: String? = null,
    val maxObjectBytes: Long = 0,
    val access: MediaAccess = MediaAccess.FULL,
    /** Epoch seconds of the last successful pass (0 = never) and of pairing. */
    val lastRunAt: Long = 0,
    val pairedAt: Long = 0,
    val nowSecs: Long = 0,
    val batteryUnrestricted: Boolean = false,
    /** Recent things sent from the PC's shelf, newest first. */
    val fromPc: List<ReceivedEntry> = emptyList(),
    /** >100 MB PC -> phone files waiting for an explicit Download tap. */
    val pendingFromPc: List<PendingOutboxDownload> = emptyList(),
    /** Heads-up notifications for them can be shown (permission granted and channel on). */
    val notificationsOn: Boolean = true,
    // ---- Clipboard-first shelf mirror ----
    val shelfCategories: List<ShelfCategory> = emptyList(),
    val shelfItems: List<ShelfItem> = emptyList(),
    val shelfPendingCount: Int = 0,
    val quarantinedOps: List<QuarantinedShelfOp> = emptyList(),
    val shelfLastSyncedAtMs: Long = 0L,
    val shelfUnsupported: Boolean = false,
    val shelfThumbPaths: Map<String, String> = emptyMap(),
    val recentCategoryIds: Map<String, Long> = emptyMap(),
    val deviceName: String = "",
    val darkTheme: Boolean = true,
    val pcHost: String? = null,
    val pcName: String = "",
    val revokedByPc: Boolean = false,
    val revokedPcName: String = "",
) {
    val backupSetupMessage: String?
        get() = if (paired && server.isBlank()) "Backup needs cloud setup on the PC" else null
}

class MainViewModel(app: Application) : AndroidViewModel(app) {
    private val store = SecureStore(app)
    private val settings = Settings(app)
    private val db = PhotoDb(app)
    private val thumbBackfillBusy = AtomicBoolean(false)
    @Volatile private var cachedPairing: Pairing? = null
    @Volatile private var pairingChecked: Boolean = false
    @Volatile private var cachedMediaFolders: List<DeviceFolder> = emptyList()
    @Volatile private var cachedFileFolders: List<DeviceFolder> = emptyList()
    @Volatile private var lastDiscoveryAtMs: Long = 0L
    @Volatile private var lastDiscoveryAllFiles: Boolean? = null
    @Volatile private var lastDiscoveryAccess: MediaAccess? = null

    private fun invalidateFolderDiscovery() {
        lastDiscoveryAtMs = 0L
    }

    private val _state = MutableStateFlow(UiState())
    val state: StateFlow<UiState> = _state

    /** Batches waiting for the user's system delete confirmation. */
    private val deleteBatches = ArrayDeque<List<Long>>()
    private var activeBatch: List<Long>? = null

    private val outboxStore = OutboxStore(app)
    private val shelfDb = ShelfDb(app)
    private val shelfSync = ShelfSyncManager(app)
    private val replayNudge = Channel<Unit>(Channel.CONFLATED)
    private val manualSyncRunning = AtomicBoolean(false)
    @Volatile private var fromPcStamp = -1L
    @Volatile private var observedOutboxVersion = -1L
    @Volatile private var observedShelfVersion = -1L

    /**
     * PC status lives in [Settings] and changes from workers / LAN sessions; react to those writes
     * (delivered on the main thread, only when a value really changes) instead of polling.
     */
    private val statusListener = android.content.SharedPreferences.OnSharedPreferenceChangeListener { _, key ->
        if (key in STATUS_KEYS) {
            _state.update {
                it.copy(
                    pcOnNetwork = settings.pcOnNetwork,
                    pcName = settings.pcName.orEmpty(),
                    pcHost = settings.lastLanHost,
                    revokedByPc = settings.revokedByPc,
                    revokedPcName = settings.revokedPcName.orEmpty(),
                )
            }
        }
    }

    init {
        viewModelScope.launch {
            RevocationHandler.events.collect { seq ->
                if (seq > 0L) onRevokedInUi()
            }
        }
        settings.addChangeListener(statusListener)
        refresh()
    }

    override fun onCleared() {
        settings.removeChangeListener(statusListener)
        super.onCleared()
    }

    private fun onRevokedInUi() {
        cachedPairing = null
        pairingChecked = true
        _state.update {
            it.copy(
                loaded = true,
                paired = false,
                pcOnNetwork = false,
                revokedByPc = settings.revokedByPc,
                revokedPcName = settings.revokedPcName.orEmpty(),
            )
        }
    }

    /** Cheap: re-reads the received and pending-download lists only when changed. */
    private fun refreshFromPc() {
        val app = getApplication<Application>()
        val curOutboxVersion = DataChangeBus.outboxVersion.value
        val stamp = outboxStore.receivedStamp()
        val outboxChanged = curOutboxVersion != observedOutboxVersion
        val list = if (stamp != fromPcStamp || outboxChanged) outboxStore.received().also { fromPcStamp = stamp } else null
        val pending = if (outboxChanged || observedOutboxVersion == -1L) outboxStore.pendingDownloads() else null
        observedOutboxVersion = curOutboxVersion
        val notifOn = FromPcNotifications.enabled(app)
        _state.update {
            it.copy(
                fromPc = list ?: it.fromPc,
                pendingFromPc = pending ?: it.pendingFromPc,
                notificationsOn = notifOn,
            )
        }
    }

    /** Triggered by [DataChangeBus.outboxVersion] when a background worker or Instant Receive saves an item. */
    fun refreshFromPcNow() {
        viewModelScope.launch(Dispatchers.IO) { refreshFromPc() }
    }

    /** Pure in-memory clock tick for relative timestamps ("2 min ago") with zero DB or disk I/O. */
    fun tickClock() {
        _state.update { it.copy(nowSecs = System.currentTimeMillis() / 1000) }
    }

    /**
     * Refreshes the local shelf mirror (with optimistic pending ops overlaid) and cached thumb paths.
     * Skips SQLite reads and thumbnail filesystem stats when [DataChangeBus.shelfVersion] hasn't moved
     * unless [force] is true.
     */
    fun refreshShelf(force: Boolean = false) {
        val curVersion = DataChangeBus.shelfVersion.value
        val curPcOnNetwork = settings.pcOnNetwork
        val curPcName = settings.pcName.orEmpty()
        val curDeviceName = settings.effectiveDeviceName()
        val curHost = settings.lastLanHost
        val prev = _state.value
        if (!force &&
            observedShelfVersion == curVersion &&
            prev.pcOnNetwork == curPcOnNetwork &&
            prev.pcName == curPcName &&
            prev.deviceName == curDeviceName &&
            prev.pcHost == curHost
        ) {
            return
        }
        val app = getApplication<Application>()
        val mirror = shelfDb.readEffectiveMirror()
        val cats = mirror.categories.values.sortedWith(compareBy<ShelfCategory> { it.order }.thenBy { it.name.lowercase() })
        val items = mirror.items.values.sortedWith(compareByDescending<ShelfItem> { it.created }.thenByDescending { it.updated })
        val pending = shelfDb.pendingCount()
        val quarantined = shelfDb.listQuarantinedOps()
        val syncedAt = shelfDb.lastSyncedAtMs
        val unsupported = shelfDb.pcUnsupported
        val recents = shelfDb.recentCategoryOrder()
        val knownThumbs = prev.shelfThumbPaths
        val thumbs = HashMap<String, String>()
        for (item in items) {
            if (item.has_thumb && item.id !in knownThumbs) {
                ShelfCache.existingThumbPath(app, item.id)?.let { thumbs[item.id] = it }
            }
        }
        observedShelfVersion = curVersion
        _state.update {
            it.copy(
                shelfCategories = cats,
                shelfItems = items,
                shelfPendingCount = pending,
                quarantinedOps = quarantined,
                shelfLastSyncedAtMs = syncedAt,
                shelfUnsupported = unsupported,
                shelfThumbPaths = if (thumbs.isEmpty()) it.shelfThumbPaths else it.shelfThumbPaths + thumbs,
                recentCategoryIds = recents,
                deviceName = curDeviceName,
                darkTheme = settings.darkTheme,
                pcHost = curHost,
                pcName = curPcName,
                pcOnNetwork = curPcOnNetwork,
                revokedByPc = settings.revokedByPc,
                revokedPcName = settings.revokedPcName.orEmpty(),
            )
        }
    }

    /**
     * While the app is on screen: shares the single [LanSession] keep-alive client across a bounded
     * outbox long-poll, a shelf changes long-poll, and an on-demand pending-op replay trigger.
     */
    suspend fun syncWhileVisible() = coroutineScope {
        val app = getApplication<Application>()
        val receiver = OutboxReceiver(app)

        // 1. Outbox long-poll (PC -> phone quick sends)
        launch {
            val job = currentCoroutineContext()[Job]
            var idleMs = 0L
            while (currentCoroutineContext().isActive) {
                if (InstantReceiveService.listening.value) {
                    InstantReceiveService.listening.first { !it }
                    continue
                }
                val started = android.os.SystemClock.elapsedRealtime()
                val r = withContext(Dispatchers.IO + NonCancellable) {
                    receiver.check(Outbox.MAX_WAIT_SECS, shouldStop = { job?.isActive == false })
                }
                if (r == OutboxReceiver.Outcome.Revoked) {
                    onRevokedInUi()
                    return@launch
                }
                if (r is OutboxReceiver.Outcome.Checked && r.received > 0) refreshFromPc()
                if (r == OutboxReceiver.Outcome.Stopped) {
                    OutboxScheduler.checkSoon(app)
                    return@launch
                }
                idleMs = OutboxPolling.nextDelayMs(r, idleMs, android.os.SystemClock.elapsedRealtime() - started)
                if (idleMs > 0) delay(idleMs)
            }
        }

        // 2. Shelf shared-categories long-poll (two-way mirror); paused when Instant Receive already watches shelf events.
        launch {
            val job = currentCoroutineContext()[Job]
            var idleMs = 0L
            while (currentCoroutineContext().isActive) {
                if (InstantReceiveService.listeningShelf.value) {
                    InstantReceiveService.listeningShelf.first { !it }
                    continue
                }
                val started = android.os.SystemClock.elapsedRealtime()
                val r = withContext(Dispatchers.IO + NonCancellable) {
                    shelfSync.syncOnce(ShelfSync.MAX_WAIT_SECS, shouldStop = { job?.isActive == false })
                }
                if (r == ShelfSyncManager.Outcome.Revoked) {
                    onRevokedInUi()
                    return@launch
                }
                if (r is ShelfSyncManager.Outcome.Synced || r == ShelfSyncManager.Outcome.Unsupported || r == ShelfSyncManager.Outcome.PcNotFound) {
                    withContext(Dispatchers.IO) { refreshShelf() }
                }
                idleMs = ShelfPolling.nextDelayMs(r, idleMs, android.os.SystemClock.elapsedRealtime() - started)
                if (idleMs > 0) delay(idleMs)
            }
        }

        // 3. Immediate pending-op replay when the user makes an edit while the app is open,
        // with live transient backoff (1s → 3s → 10s → 30s → 60s + up to 20% jitter).
        launch {
            for (unit in replayNudge) {
                var attempt = 0
                while (currentCoroutineContext().isActive) {
                    val summary = withContext(Dispatchers.IO) { shelfSync.replayPendingNow() }
                    if (summary.revoked) {
                        onRevokedInUi()
                        return@launch
                    }
                    withContext(Dispatchers.IO) { refreshShelf() }
                    if (summary.remaining == 0) break
                    if (!summary.stoppedByNetwork) break
                    OutboxScheduler.checkSoon(app)
                    val waitMs = ShelfRetryBackoff.delayMs(attempt)
                    attempt++
                    delay(waitMs)
                    if (!Device.onLocalNetwork(app)) break
                }
            }
        }
    }

    /** Backwards-compatible alias for tests or callers expecting the old name. */
    suspend fun receiveFromPcWhileVisible() = syncWhileVisible()

    fun copyFromPc(e: ReceivedEntry) { e.text?.let { FromPcIntents.copy(getApplication(), it) } }

    /** Approves a >100 MB pending outbox file from the in-app list and starts downloading it. */
    fun downloadPendingFromPc(item: PendingOutboxDownload, onStatus: (String) -> Unit = {}) {
        val app = getApplication<Application>()
        viewModelScope.launch {
            val onWifi = withContext(Dispatchers.IO) {
                outboxStore.approveDownload(item.id)
                FromPcNotifications.dismiss(app, OutboxActions.notificationId(item.id))
                refreshFromPc()
                OutboxScheduler.checkSoon(app)
                Device.onLocalNetwork(app)
            }
            onStatus(if (onWifi) "Downloading ${item.name}…" else "Will download when on Wi-Fi")
            if (onWifi) {
                withContext(Dispatchers.IO) {
                    val outcome = OutboxReceiver(app).check(waitSecs = 0)
                    if (outcome == OutboxReceiver.Outcome.Revoked) onRevokedInUi()
                    refreshFromPc()
                }
            }
        }
    }

    // ---- Two-way shelf actions (optimistic local overlay + queued replay) ----

    fun syncShelfNow(onResult: (String) -> Unit = {}) {
        if (!manualSyncRunning.compareAndSet(false, true)) {
            onResult("Already syncing")
            return
        }
        viewModelScope.launch {
            try {
                val app = getApplication<Application>()
                val r = withContext(Dispatchers.IO) {
                    val outcome = shelfSync.syncNow()
                    if (outcome == ShelfSyncManager.Outcome.Revoked) {
                        outcome
                    } else {
                        // Also piggyback a non-blocking outbox check unless Instant Receive already owns it.
                        if (!InstantReceiveService.listening.value) {
                            val outboxOutcome = OutboxReceiver(app).check(waitSecs = 0)
                            if (outboxOutcome is OutboxReceiver.Outcome.Checked && outboxOutcome.received > 0) {
                                refreshFromPc()
                            }
                        }
                        refreshShelf()
                        outcome
                    }
                }
                if (r == ShelfSyncManager.Outcome.Revoked) {
                    onRevokedInUi()
                }
                onResult(SyncNowStatus.messageFor(r, settings.pcName.orEmpty()))
            } finally {
                manualSyncRunning.set(false)
            }
        }
    }

    fun setDeviceName(name: String) {
        viewModelScope.launch(Dispatchers.IO) {
            val app = getApplication<Application>()
            settings.deviceName = name
            LanSession.invalidate()
            refreshShelf()
            // Immediately propagate the new X-Cloudwind-Device-Name via a lightweight LAN hello,
            // even while the foreground long-poll holds ShelfSyncManager.syncLock.
            try {
                LanSession.obtain(app)
            } catch (_: LanRevoked) {
                RevocationHandler.handleRevoked(app)
                onRevokedInUi()
                return@launch
            }
            refreshShelf()
        }
    }

    fun setDarkTheme(dark: Boolean) {
        settings.darkTheme = dark
        _state.update { it.copy(darkTheme = dark) }
    }

    fun toggleFavorite(item: ShelfItem) {
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.enqueueUpdateItem(item.id, favorite = !item.favorite)
            refreshShelf()
            replayNudge.trySend(Unit)
        }
    }

    fun moveItemCategory(item: ShelfItem, newCategoryId: String) {
        if (item.category == newCategoryId) return
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.enqueueUpdateItem(item.id, categoryId = newCategoryId)
            refreshShelf()
            replayNudge.trySend(Unit)
        }
    }

    fun deleteItem(item: ShelfItem) {
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.enqueueDeleteItem(item.id)
            refreshShelf()
            replayNudge.trySend(Unit)
        }
    }

    fun createCategory(name: String, color: String?) {
        val clean = name.trim()
        if (clean.isEmpty()) return
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.enqueueCreateCategory(clean, color)
            refreshShelf()
            replayNudge.trySend(Unit)
        }
    }

    fun updateCategory(categoryId: String, name: String?, color: String?) {
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.enqueueUpdateCategory(categoryId, name?.trim()?.takeIf { it.isNotEmpty() }, color)
            refreshShelf()
            replayNudge.trySend(Unit)
        }
    }

    fun deleteCategory(categoryId: String) {
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.enqueueDeleteCategory(categoryId)
            refreshShelf()
            replayNudge.trySend(Unit)
        }
    }

    fun moveQuarantinedToCategory(opId: Long, newCategoryId: String) {
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.requeueQuarantinedOpToCategory(opId, newCategoryId)
            refreshShelf()
            replayNudge.trySend(Unit)
            OutboxScheduler.checkSoon(getApplication())
        }
    }

    fun quickSendQuarantined(q: QuarantinedShelfOp, onResult: (String) -> Unit = {}) {
        viewModelScope.launch {
            val app = getApplication<Application>()
            val msg = withContext(Dispatchers.IO) {
                try {
                    val queue = SendQueue(app)
                    when (val op = q.op) {
                        is PendingShelfOp.AddFileItem -> {
                            val file = File(op.stagedPath)
                            if (!file.exists()) {
                                shelfDb.deleteQuarantinedOp(q.opId, deleteStagedFile = false)
                                return@withContext "Staged file is no longer available"
                            }
                            queue.enqueueStagedFile(op.name, file, SendDelivery.QUICK)
                            shelfDb.deleteQuarantinedOp(q.opId, deleteStagedFile = false)
                        }
                        is PendingShelfOp.AddTextItem -> {
                            queue.stageText(op.text, SendDelivery.QUICK)
                            shelfDb.deleteQuarantinedOp(q.opId, deleteStagedFile = false)
                        }
                        else -> return@withContext "This edit can't be sent via Quick Send"
                    }
                    SendScheduler.enqueueBackground(app)
                    if (Device.onLocalNetwork(app)) "Queued for Quick Send" else waitingForPc(settings)
                } catch (e: Exception) {
                    e.message ?: "Couldn't queue Quick Send"
                }
            }
            withContext(Dispatchers.IO) { refreshShelf() }
            onResult(msg)
        }
    }

    fun deleteQuarantined(opId: Long) {
        viewModelScope.launch(Dispatchers.IO) {
            shelfDb.deleteQuarantinedOp(opId, deleteStagedFile = true)
            refreshShelf()
        }
    }

    /** Lazily fetches a visible card's thumbnail over LAN and updates UI state when ready. */
    fun requestThumb(itemId: String) {
        if (_state.value.shelfThumbPaths.containsKey(itemId)) return
        viewModelScope.launch(Dispatchers.IO) {
            val path = ShelfCache.fetchThumbIfNeeded(getApplication(), itemId) ?: return@launch
            _state.update { it.copy(shelfThumbPaths = it.shelfThumbPaths + (itemId to path)) }
        }
    }

    /** Downloads full text for a truncated (>64 KiB) clip on demand when opened or copied. */
    suspend fun loadFullText(item: ShelfItem): String? = withContext(Dispatchers.IO) {
        if (!item.has_file || PendingShelfOp.isPendingId(item.id)) return@withContext item.text
        ShelfCache.fetchFullText(getApplication(), item.id, item.size, item.sha256)
    }

    /** Downloads the full file for a clip on demand (never called in background). */
    suspend fun downloadClipFile(item: ShelfItem): File? =
        (downloadClipFileResult(item) as? ShelfFileResult.Ready)?.file

    /** Downloads the full file for a clip on demand, preserving a user-facing error reason on failure. */
    suspend fun downloadClipFileResult(item: ShelfItem): ShelfFileResult = withContext(Dispatchers.IO) {
        if (PendingShelfOp.isPendingId(item.id)) return@withContext ShelfFileResult.Failed("Item hasn't synced yet")
        ShelfCache.fetchFullFileResult(getApplication(), item.id, item.name, item.size, item.sha256)
    }

    /** Fast FTS4 search across synced items plus in-memory matching for pending optimistic items. */
    suspend fun searchShelfIds(query: String): Set<String>? = withContext(Dispatchers.IO) {
        val q = query.trim()
        if (q.isEmpty()) return@withContext null
        val fts = shelfDb.searchItemIds(q).orEmpty()
        val extra = _state.value.shelfItems
            .filter { ShelfMirrorEngine.matchesQuery(it, q) }
            .map { it.id }
        fts + extra
    }

    fun refresh() {
        viewModelScope.launch(Dispatchers.IO) {
            refreshFromPc()
            refreshShelf()
            val app = getApplication<Application>()
            // Avoid repeating Keystore decrypts every 4s poll, while still reacting immediately if
            // a background worker cleared credentials on revocation.
            val hasStored = store.hasPairing()
            val pairing = if (!hasStored) {
                cachedPairing = null
                pairingChecked = true
                null
            } else if (pairingChecked && cachedPairing != null) {
                cachedPairing
            } else {
                val p = store.loadPairing()
                cachedPairing = p
                pairingChecked = true
                p
            }
            val counts = db.counts()
            val dbByPath = db.folderStats(Photo.KIND_MEDIA).associateBy { FolderSelection.norm(it.path) }
            val dbFilesByPath = db.folderStats(Photo.KIND_FILES).associateBy { FolderSelection.norm(it.path) }
            val allFilesAccess = FileAccess.hasAllFilesAccess()
            val historyRows = db.historyList(HistoryLogic.MAX_THUMBS)
            val thumbDir = ThumbCache.dir(app).absolutePath
            val folderThumbs = LinkedHashMap<String, String>()
            for (item in historyRows) {
                val tf = item.thumbFile ?: continue
                val norm = FolderSelection.norm(item.relPath)
                if (norm.isNotEmpty() && norm !in folderThumbs) {
                    folderThumbs[norm] = tf
                }
            }
            val access = MediaAccess.current(app)
            val batteryUnrestricted = app.getSystemService(android.os.PowerManager::class.java)
                .isIgnoringBatteryOptimizations(app.packageName)

            // Fast first emit: unblocks the splash screen in ~20ms with real pairing, counts, and history
            // BEFORE scanning all device MediaStore folders.
            if (!_state.value.loaded) {
                _state.update {
                    it.copy(
                        loaded = true,
                        paired = pairing != null, server = pairing?.takeIf { it.backupConfigured }?.url.orEmpty(), counts = counts,
                        inboxBytes = SyncRunner.lastInboxBytes,
                        directEnabled = settings.directEnabled,
                        wifiOnly = settings.wifiOnly, batteryGate = settings.batteryGate, batteryMin = settings.batteryMin, bigMb = settings.bigMb,
                        newPhotoDelaySecs = settings.newPhotoDelaySecs,
                        allFolders = settings.allFolders,
                        directAvailable = pairing?.lanFingerprint != null, pcOnNetwork = settings.pcOnNetwork,
                        lastDirect = settings.lastDirect, lastCloud = settings.lastCloud, waiting = settings.waiting,
                        history = historyRows,
                        thumbDirPath = thumbDir,
                        folderThumbs = folderThumbs,
                        lastError = settings.lastError,
                        inboxFull = settings.inboxFull, notice = settings.notice, maxObjectBytes = settings.maxObjectBytes,
                        access = access,
                        allFilesAccess = allFilesAccess,
                        lastRunAt = settings.lastRunAt, pairedAt = settings.pairedAt,
                        nowSecs = System.currentTimeMillis() / 1000,
                        batteryUnrestricted = batteryUnrestricted,
                        pcHost = settings.lastLanHost,
                        pcName = settings.pcName.orEmpty(),
                        revokedByPc = settings.revokedByPc,
                        revokedPcName = settings.revokedPcName.orEmpty(),
                    )
                }
            }

            val nowMs = System.currentTimeMillis()
            val needDiscovery = pairing?.backupConfigured == true && (
                lastDiscoveryAtMs == 0L ||
                    (nowMs - lastDiscoveryAtMs) >= 30_000L ||
                    lastDiscoveryAllFiles != allFilesAccess ||
                    lastDiscoveryAccess != access
                )
            val discovered = if (needDiscovery) MediaScanner.discoverDeviceFolders(app, settings) else cachedMediaFolders
            val discoveredByPath = discovered.associateBy { it.relPath }

            // Union of discovered device folders, explicitly selected folders, and folders with tracked DB rows.
            val allPaths = linkedSetOf<String>()
            discovered.forEach { allPaths += it.relPath }
            if (settings.hasExplicitFolderSelection) allPaths += settings.selectedFolders
            dbByPath.keys.filter { it.isNotEmpty() }.forEach { allPaths += it }

            val allRows = allPaths.map { normPath ->
                val found = discoveredByPath[normPath]
                val st = dbByPath[normPath]
                val sel = settings.isFolderSelected(normPath)
                val displayName = found?.displayName ?: FolderSelection.displayName(normPath)
                FolderRow(
                    path = normPath,
                    count = maxOf(found?.itemCount ?: 0, st?.total ?: 0),
                    homeOnly = settings.policyFor(normPath) == dev.cloudwind.core.Policy.HOME_ONLY,
                    pending = st?.pending ?: 0,
                    uploaded = st?.uploaded ?: 0,
                    synced = st?.synced ?: 0,
                    totalBytes = maxOf(found?.totalBytes ?: 0L, st?.totalBytes ?: 0L),
                    displayName = displayName,
                    selected = sel,
                    isSaf = found?.isSaf ?: (normPath in settings.safFolders()),
                    pcFolder = settings.pcFolderFor(normPath, displayName),
                )
            }
            val selectedRows = allRows.filter { it.selected }
                .sortedWith(compareByDescending<FolderRow> { it.path == "DCIM/Camera" }.thenByDescending { it.count }.thenBy { it.displayName.lowercase() })
            val availableRows = allRows.filter { !it.selected && it.count > 0 }
                .sortedWith(compareByDescending<FolderRow> { it.count }.thenBy { it.displayName.lowercase() })

            // Non-media Files Backup folders (auto-discovered via All Files Access + custom SAF folders).
            val discoveredFiles = if (needDiscovery) FileScanner.discoverFileFolders(app, settings) else cachedFileFolders
            if (needDiscovery) {
                cachedMediaFolders = discovered
                cachedFileFolders = discoveredFiles
                lastDiscoveryAtMs = nowMs
                lastDiscoveryAllFiles = allFilesAccess
                lastDiscoveryAccess = access
            }
            val discoveredFilesByPath = discoveredFiles.associateBy { it.relPath }
            val allFilePaths = linkedSetOf<String>()
            discoveredFiles.forEach { allFilePaths += it.relPath }
            allFilePaths += settings.selectedFileFolders
            dbFilesByPath.keys.filter { it.isNotEmpty() }.forEach { allFilePaths += it }

            val allFileRows = allFilePaths.map { normPath ->
                val found = discoveredFilesByPath[normPath]
                val st = dbFilesByPath[normPath]
                val sel = settings.isFileFolderSelected(normPath)
                val displayName = found?.displayName ?: FolderSelection.displayName(normPath)
                FolderRow(
                    path = normPath,
                    count = maxOf(found?.itemCount ?: 0, st?.total ?: 0),
                    homeOnly = settings.policyFor(normPath) == dev.cloudwind.core.Policy.HOME_ONLY,
                    pending = st?.pending ?: 0,
                    uploaded = st?.uploaded ?: 0,
                    synced = st?.synced ?: 0,
                    totalBytes = maxOf(found?.totalBytes ?: 0L, st?.totalBytes ?: 0L),
                    displayName = displayName,
                    selected = sel,
                    isSaf = found?.isSaf ?: (normPath in settings.safFileFolders()),
                    isFiles = true,
                    pcFolder = settings.pcFolderFor(normPath, displayName),
                )
            }
            val selectedFileRows = allFileRows.filter { it.selected }
                .sortedWith(compareByDescending<FolderRow> { it.path.equals("Documents", ignoreCase = true) }.thenByDescending { it.count }.thenBy { it.displayName.lowercase() })
            val availableFileRows = allFileRows.filter { !it.selected }
                .sortedWith(compareByDescending<FolderRow> { it.path.equals("Documents", ignoreCase = true) }.thenByDescending { it.path.equals("Download", ignoreCase = true) }.thenByDescending { it.count }.thenBy { it.displayName.lowercase() })

            _state.update {
                it.copy(
                    loaded = true,
                    paired = pairing != null, server = pairing?.takeIf { it.backupConfigured }?.url.orEmpty(), counts = counts,
                    inboxBytes = SyncRunner.lastInboxBytes,
                    directEnabled = settings.directEnabled,
                    wifiOnly = settings.wifiOnly, batteryGate = settings.batteryGate, batteryMin = settings.batteryMin, bigMb = settings.bigMb,
                    newPhotoDelaySecs = settings.newPhotoDelaySecs,
                    allFolders = settings.allFolders,
                    directAvailable = pairing?.lanFingerprint != null, pcOnNetwork = settings.pcOnNetwork,
                    lastDirect = settings.lastDirect, lastCloud = settings.lastCloud, waiting = settings.waiting,
                    folders = selectedRows,
                    availableFolders = availableRows,
                    fileFolders = selectedFileRows,
                    availableFileFolders = availableFileRows,
                    allFilesAccess = allFilesAccess,
                    history = historyRows,
                    thumbDirPath = thumbDir,
                    folderThumbs = folderThumbs,
                    lastError = settings.lastError,
                    inboxFull = settings.inboxFull, notice = settings.notice, maxObjectBytes = settings.maxObjectBytes,
                    access = access,
                    lastRunAt = settings.lastRunAt, pairedAt = settings.pairedAt,
                    nowSecs = System.currentTimeMillis() / 1000,
                    batteryUnrestricted = batteryUnrestricted,
                    pcHost = settings.lastLanHost,
                    pcName = settings.pcName.orEmpty(),
                    revokedByPc = settings.revokedByPc,
                    revokedPcName = settings.revokedPcName.orEmpty(),
                )
            }

            // Lazily backfill thumbnails for any pre-v6 upgraded history items still on the phone.
            val missing = historyRows.filter { it.thumbFile == null && !it.localRemoved }.take(12)
            if (missing.isNotEmpty() && thumbBackfillBusy.compareAndSet(false, true)) {
                try {
                    var generated = 0
                    for (item in missing) {
                        val tf = ThumbCache.ensureThumbnail(app, item.objectId, item.mediaId, item.isVideo, item.docUri)
                        val dur = if (item.isVideo && item.durationMs <= 0L) {
                            ThumbCache.queryDurationMs(app.contentResolver, item.mediaId, true, item.docUri)
                        } else item.durationMs
                        if (tf != null || dur != item.durationMs) {
                            db.setHistoryThumb(item.id, tf, dur)
                            if (tf != null) generated++
                        }
                    }
                    if (generated > 0) {
                        ThumbCache.prune(app, db)
                        val updatedHistory = db.historyList(HistoryLogic.MAX_THUMBS)
                        val updatedFolderThumbs = LinkedHashMap<String, String>()
                        for (item in updatedHistory) {
                            val tf = item.thumbFile ?: continue
                            val norm = FolderSelection.norm(item.relPath)
                            if (norm.isNotEmpty() && norm !in updatedFolderThumbs) updatedFolderThumbs[norm] = tf
                        }
                        _state.update { it.copy(history = updatedHistory, folderThumbs = updatedFolderThumbs) }
                    }
                } finally {
                    thumbBackfillBusy.set(false)
                }
            }
        }
    }

    fun message(text: String?) = _state.update { it.copy(message = text) }

    /** Called with the text of a scanned or pasted pairing code. */
    fun pair(text: String) {
        val p = Pairing.parse(text)
        if (p == null) { message("That doesn't look like a Cloudwind pairing code."); return }
        _state.update { it.copy(busy = true, message = null) }
        viewModelScope.launch {
            val app = getApplication<Application>()
            val enrolled = try {
                withContext(Dispatchers.IO) {
                    LanSession.tryEnrollAtPair(app, p, settings.effectiveDeviceName())
                }
            } catch (_: LanInvalidPairToken) {
                _state.update {
                    it.copy(
                        busy = false,
                        message = "That pairing code has already been used or expired. Open a new QR code on your PC and try again.",
                    )
                }
                return@launch
            } catch (_: LanRevoked) {
                _state.update {
                    it.copy(
                        busy = false,
                        message = "That pairing code has already been used or expired. Open a new QR code on your PC and try again.",
                    )
                }
                return@launch
            }
            withContext(Dispatchers.IO) {
                val preserveDeviceName = settings.deviceName
                store.savePairing(enrolled)
                cachedPairing = enrolled
                pairingChecked = true
                db.clear()
                SendQueue.clearAll(app)
                OutboxStore(app).clearPendingDownloads(app)
                shelfDb.clearAll()
                ShelfCache.clearAll(app)
                LanSession.reset()
                settings.clearDiscoveryRateLimit()
                File(app.filesDir, "staging").deleteRecursively()
                ThumbCache.clearAll(app)
                if (enrolled.lanToken == null) {
                    settings.clearLanHosts()
                    settings.pcOnNetwork = false
                }
                settings.pcName = enrolled.pcName
                settings.revokedByPc = false
                settings.revokedPcName = null
                if (preserveDeviceName != null) settings.deviceName = preserveDeviceName
                // Default: back up photos taken from now on. "Back up older photos" opts into the rest.
                settings.since = System.currentTimeMillis() / 1000
                settings.pairedAt = settings.since
                settings.lastError = null
            }
            Scheduler.schedule(getApplication())
            Scheduler.backUpNow(getApplication())
            invalidateFolderDiscovery()
            _state.update { it.copy(busy = false) }
            refresh()
        }
    }

    fun unpair() {
        viewModelScope.launch(Dispatchers.IO) {
            val app = getApplication<Application>()
            InstantReceiveService.disable(app)
            Scheduler.cancelAll(app)
            SendScheduler.cancel(app)
            SendQueue.clearAll(app)
            OutboxStore(app).clearAll(app)
            shelfDb.clearAll()
            ShelfCache.clearAll(app)
            LanSession.reset()
            fromPcStamp = -1L
            store.clear(); settings.clear(); db.clear()
            cachedPairing = null
            pairingChecked = true
            invalidateFolderDiscovery()
            cachedMediaFolders = emptyList()
            cachedFileFolders = emptyList()
            File(app.filesDir, "staging").deleteRecursively()
            ThumbCache.clearAll(app)
            _state.value = UiState(loaded = true)
        }
    }

    fun setDirectEnabled(v: Boolean) { settings.directEnabled = v; refresh() }
    fun setWifiOnly(v: Boolean) { settings.wifiOnly = v; Scheduler.schedule(getApplication()); refresh() }
    fun setBatteryGate(v: Boolean) { settings.batteryGate = v; refresh() }
    fun setBatteryMin(v: Int) { settings.batteryMin = v; refresh() }
    fun setBigMb(v: Int) { settings.bigMb = v; refresh() }
    fun setNewPhotoDelaySecs(v: Int) { settings.newPhotoDelaySecs = v; refresh() }
    fun setFolderHomeOnly(path: String, homeOnly: Boolean) { settings.setFolderHomeOnly(path, homeOnly); refresh() }
    fun setFolderPcDest(path: String, destFolder: String?) { settings.setPcFolder(path, destFolder); refresh() }
    fun setAllFolders(v: Boolean) { settings.allFolders = v; invalidateFolderDiscovery(); Scheduler.backUpNow(getApplication()); refresh() }

    /** Seed explicit selection from currently active folders on first edit so nothing already active is dropped. */
    private fun currentSelectedSet(): MutableSet<String> {
        if (settings.hasExplicitFolderSelection) return settings.selectedFolders.toMutableSet()
        val seeded = linkedSetOf<String>()
        MediaScanner.discoverDeviceFolders(getApplication(), settings)
            .filter { settings.isFolderSelected(it.relPath) }
            .forEach { seeded += it.relPath }
        db.folderStats()
            .map { FolderSelection.norm(it.path) }
            .filter { it.isNotEmpty() && settings.isFolderSelected(it) }
            .forEach { seeded += it }
        if (seeded.isEmpty() && !settings.allFolders) seeded += "DCIM/Camera"
        return seeded
    }

    fun addFolder(relPath: String) {
        val norm = FolderSelection.norm(relPath)
        if (norm.isEmpty()) return
        viewModelScope.launch(Dispatchers.IO) {
            val next = currentSelectedSet()
            next += norm
            settings.selectedFolders = next
            invalidateFolderDiscovery()
            Scheduler.backUpNow(getApplication())
            refresh()
        }
    }

    fun removeFolder(relPath: String) {
        val norm = FolderSelection.norm(relPath)
        if (norm.isEmpty()) return
        viewModelScope.launch(Dispatchers.IO) {
            val next = currentSelectedSet()
            next -= norm
            settings.selectedFolders = next
            settings.removeSafFolder(norm)
            db.removePendingInFolder(norm)
            invalidateFolderDiscovery()
            refresh()
        }
    }

    fun addSafTreeUri(treeUri: Uri) {
        viewModelScope.launch(Dispatchers.IO) {
            val app = getApplication<Application>()
            try {
                app.contentResolver.takePersistableUriPermission(treeUri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
            } catch (_: SecurityException) {
                // Some providers don't support persistable grants; still extract path for MediaStore if applicable.
            }
            val docId = try { DocumentsContract.getTreeDocumentId(treeUri) } catch (_: Exception) { null }
            val norm = FolderSelection.relativePathFromTreeDocId(docId)
            if (norm == null) {
                message("Pick a specific folder instead of the storage root.")
                return@launch
            }
            settings.addSafFolder(norm, treeUri.toString())
            val next = currentSelectedSet()
            next += norm
            settings.selectedFolders = next
            invalidateFolderDiscovery()
            Scheduler.backUpNow(app)
            refresh()
        }
    }

    fun addFileFolder(relPath: String) {
        val norm = FolderSelection.norm(relPath)
        if (norm.isEmpty()) return
        viewModelScope.launch(Dispatchers.IO) {
            val app = getApplication<Application>()
            settings.selectedFileFolders = settings.selectedFileFolders + norm
            invalidateFolderDiscovery()
            Scheduler.armTrigger(app, replace = true)
            Scheduler.backUpNow(app)
            refresh()
        }
    }

    fun removeFileFolder(relPath: String) {
        val norm = FolderSelection.norm(relPath)
        if (norm.isEmpty()) return
        viewModelScope.launch(Dispatchers.IO) {
            val app = getApplication<Application>()
            settings.selectedFileFolders = settings.selectedFileFolders - norm
            settings.removeSafFileFolder(norm)
            db.removePendingInFolder(norm, kind = Photo.KIND_FILES)
            invalidateFolderDiscovery()
            Scheduler.armTrigger(app, replace = true)
            refresh()
        }
    }

    fun addSafFileTreeUri(treeUri: Uri) {
        viewModelScope.launch(Dispatchers.IO) {
            val app = getApplication<Application>()
            try {
                app.contentResolver.takePersistableUriPermission(treeUri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
            } catch (_: SecurityException) {}
            val docId = try { DocumentsContract.getTreeDocumentId(treeUri) } catch (_: Exception) { null }
            val norm = FolderSelection.relativePathFromTreeDocId(docId)
            if (norm == null) {
                message("Pick a specific folder instead of the storage root.")
                return@launch
            }
            settings.addSafFileFolder(norm, treeUri.toString())
            settings.selectedFileFolders = settings.selectedFileFolders + norm
            invalidateFolderDiscovery()
            Scheduler.armTrigger(app, replace = true)
            Scheduler.backUpNow(app)
            refresh()
        }
    }

    fun backUpNow() { invalidateFolderDiscovery(); Scheduler.backUpNow(getApplication()); message("Backing up…") }

    fun backUpOlder() {
        settings.since = 0
        invalidateFolderDiscovery()
        Scheduler.backUpNow(getApplication())
        message("Older photos will be added to the backup.")
    }

    // ---- safe-to-delete ---------------------------------------------------

    private val pendingUris = ArrayDeque<List<Pair<Long, Uri>>>()

    /**
     * Collects photos the PC has confirmed and that are still exactly what was backed up, in batches of 500
     * (one system prompt each). Returns the first prompt, or null if nothing to delete.
     *
     * A photo edited after it was backed up is never offered: deleting it would lose the edit. It is queued
     * for a fresh backup instead.
     */
    suspend fun startDelete(): IntentSender? = withContext(Dispatchers.IO) {
        val resolver = getApplication<Application>().contentResolver
        val live = mutableListOf<Pair<Long, Uri>>()
        val gone = mutableListOf<Long>()
        var changed = 0
        for (p in db.byState("synced")) {
            // MediaStore.createTrashRequest only supports MediaStore photos/videos (Files Backup & SAF items are untouched).
            if (p.isFileBackup || p.docUri != null) continue
            when (val now = MediaScanner.currentSize(resolver, p.mediaId, p.isVideo)) {
                null -> gone += p.mediaId
                p.size -> live += (p.mediaId to MediaScanner.uriFor(p.mediaId, p.isVideo))
                else -> { db.requeue(p.mediaId, now, WorkerClient.newObjectId()); changed++ }
            }
        }
        if (gone.isNotEmpty()) {
            db.remove(gone)
            db.markHistoryLocalRemoved(gone)
        }
        if (changed > 0) {
            message("$changed photo(s) changed after backup, so they were kept and will be backed up again.")
            Scheduler.backUpNow(getApplication())
        }
        deleteBatches.clear()
        pendingUris.clear()
        live.chunked(500).forEach { chunk ->
            deleteBatches.addLast(chunk.map { it.first })
            pendingUris.addLast(chunk)
        }
        nextDelete()
    }

    /**
     * Safely removes a single verified History item from the phone via Android's trash prompt,
     * while preserving the History entry and its cached WebP preview thumbnail.
     */
    suspend fun startDeleteSingle(item: HistoryItem): IntentSender? = withContext(Dispatchers.IO) {
        if (!item.onPc || item.localRemoved || item.docUri != null) return@withContext null
        val app = getApplication<Application>()
        val resolver = app.contentResolver
        when (val now = MediaScanner.currentSize(resolver, item.mediaId, item.isVideo)) {
            null -> {
                db.remove(listOf(item.mediaId))
                db.markHistoryLocalRemoved(listOf(item.mediaId))
                refresh()
                message("Already removed from this phone.")
                null
            }
            item.size -> {
                deleteBatches.clear()
                pendingUris.clear()
                val uri = MediaScanner.uriFor(item.mediaId, item.isVideo)
                deleteBatches.addLast(listOf(item.mediaId))
                pendingUris.addLast(listOf(item.mediaId to uri))
                nextDelete()
            }
            else -> {
                db.requeue(item.mediaId, now, WorkerClient.newObjectId())
                Scheduler.backUpNow(app)
                refresh()
                message("This item was edited after backup, so it was kept and queued again.")
                null
            }
        }
    }

    fun nextDelete(): IntentSender? {
        val batch = deleteBatches.removeFirstOrNull() ?: return null
        val pairs = pendingUris.removeFirstOrNull() ?: return null
        activeBatch = batch
        val uris = pairs.map { it.second }
        // Trash, not permanent delete: the phone keeps them restorable for about 30 days.
        return MediaStore.createTrashRequest(getApplication<Application>().contentResolver, uris, true).intentSender
    }

    /** The user answered the system prompt for the active batch. */
    fun deleteResult(confirmed: Boolean): IntentSender? {
        val batch = activeBatch
        activeBatch = null
        if (confirmed && batch != null) {
            db.remove(batch)
            db.markHistoryLocalRemoved(batch)
            invalidateFolderDiscovery()
            refresh()
            return nextDelete()
        }
        deleteBatches.clear()
        pendingUris.clear()
        refresh()
        return null
    }

    private companion object {
        val STATUS_KEYS = setOf("pc_on_network", "pc_name", "last_lan_host", "revoked_by_pc", "revoked_pc_name")
    }
}
