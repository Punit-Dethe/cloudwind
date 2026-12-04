package dev.cloudwind.app

import android.content.Context
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import java.util.concurrent.atomic.AtomicLong

/**
 * Handles PC-initiated revocation (`401 {"error":"device_revoked"}`):
 *  - Drops pairing credentials from [SecureStore] so no future LAN/cloud work runs.
 *  - Cancels all background WorkManager jobs (backup, outbox, send).
 *  - Records `revokedByPc` + the PC's name so the app shows a calm re-pair prompt.
 *  - **Keeps all local data** (PhotoDb, ShelfDb, OutboxStore received list, caches, and preferences).
 */
object RevocationHandler {
    private val counter = AtomicLong(0L)
    private val _events = MutableStateFlow(0L)
    val events: StateFlow<Long> = _events

    fun handleRevoked(context: Context) {
        val app = context.applicationContext
        val settings = Settings(app)
        val rememberedPc = settings.pcName ?: settings.revokedPcName
        settings.revokedPcName = rememberedPc
        settings.revokedByPc = true
        settings.pcOnNetwork = false

        SecureStore(app).clear()
        Scheduler.cancelAll(app)
        SendScheduler.cancel(app)
        LanSession.reset()

        _events.value = counter.incrementAndGet()
    }
}
