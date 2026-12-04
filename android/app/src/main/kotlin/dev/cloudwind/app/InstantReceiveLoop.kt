package dev.cloudwind.app

import dev.cloudwind.core.LanEvent
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive

internal class InstantReceiveBackoff {
    private var nextMs = 1_000L

    fun failed(minMs: Long = 1_000L): Long {
        val wait = maxOf(nextMs, minMs).coerceAtMost(60_000L)
        nextMs = (wait * 2).coerceAtMost(60_000L)
        return wait
    }

    fun connected() { nextMs = 1_000L }
}

internal enum class ShelfSyncStepResult {
    /** Shelf sync completed cleanly. */
    SYNCED,
    /** Shelf sync was busy or incomplete; retry with backoff. */
    INCOMPLETE,
    /** PC does not support shelf sync (404); stop watching shelf on this connection. */
    UNSUPPORTED,
}

internal data class EventPollArgs(
    val afterOutbox: String?,
    val sinceShelf: String?,
    val afterLegacy: String?,
)

/**
 * Combined Instant Receive loop over `GET /lan/v1/events` (or legacy `/lan/v1/outbox/events`).
 *
 * - First poll sends no cursors (immediate snapshot) and drains outbox (and shelf only if behind or pending).
 * - Subsequent polls send `after_outbox` + `since_shelf` (or `after` in legacy mode) and park on the PC.
 * - Idle heartbeats (`kind:"none"`) wake neither outbox nor shelf; short idle replies and stalled cursors
 *   back off so the loop can never spin or drain battery.
 */
internal suspend fun receiveLanEvents(
    poll: (EventPollArgs) -> LanEvent,
    drainOutbox: suspend () -> Boolean,
    syncShelf: suspend () -> ShelfSyncStepResult,
    currentShelfCursor: () -> String?,
    hasPendingShelfOps: () -> Boolean = { false },
    onShelfWatchingChanged: (Boolean) -> Unit = {},
    onParkedPollOk: () -> Unit = {},
    clockMs: () -> Long = { System.nanoTime() / 1_000_000L },
    sleepMs: suspend (Long) -> Unit = { delay(it) },
    minIdlePollMs: Long = 5_000L,
    shortIdleDelayMs: Long = 3_000L,
) {
    var initialized = false
    var legacyMode = false
    var outboxCursor: String? = null
    var shelfSupported = true
    var retryOutbox = false
    var retryShelf = false
    val stallBackoff = InstantReceiveBackoff()

    while (true) {
        currentCoroutineContext().ensureActive()
        val args = when {
            !initialized -> EventPollArgs(afterOutbox = null, sinceShelf = null, afterLegacy = null)
            legacyMode -> EventPollArgs(afterOutbox = null, sinceShelf = null, afterLegacy = outboxCursor)
            else -> EventPollArgs(
                afterOutbox = outboxCursor,
                sinceShelf = if (shelfSupported) currentShelfCursor()?.takeIf { it.isNotBlank() } else null,
                afterLegacy = null,
            )
        }
        val startedMs = clockMs()
        val event = poll(args)
        val elapsedMs = (clockMs() - startedMs).coerceAtLeast(0L)
        currentCoroutineContext().ensureActive()

        val tipShelf = event.shelf_cursor?.takeIf { it.isNotBlank() }

        if (!initialized) {
            initialized = true
            legacyMode = event.isLegacy
            outboxCursor = if (legacyMode) event.generation else (event.outbox_generation ?: event.generation)
            if (legacyMode) {
                shelfSupported = false
                onShelfWatchingChanged(false)
            } else {
                onShelfWatchingChanged(shelfSupported && tipShelf != null)
            }
            // Fetch outbox on initial connection/reconnect to cover pending entries and interrupted transfers.
            retryOutbox = !drainOutbox()
            val needInitialShelf = !legacyMode && shelfSupported && tipShelf != null &&
                (tipShelf != currentShelfCursor()?.takeIf { it.isNotBlank() } || hasPendingShelfOps())
            if (needInitialShelf) {
                val before = currentShelfCursor()?.takeIf { it.isNotBlank() }
                when (syncShelf()) {
                    ShelfSyncStepResult.SYNCED -> {
                        val after = currentShelfCursor()?.takeIf { it.isNotBlank() }
                        retryShelf = after != tipShelf && after == before
                    }
                    ShelfSyncStepResult.INCOMPLETE -> retryShelf = true
                    ShelfSyncStepResult.UNSUPPORTED -> {
                        shelfSupported = false
                        retryShelf = false
                        onShelfWatchingChanged(false)
                    }
                }
            }
            if (retryShelf) {
                // Avoid immediately re-sending a stale `since_shelf` that would bounce back in 1 ms.
                sleepMs(stallBackoff.failed())
            }
            continue
        }

        onShelfWatchingChanged(!legacyMode && shelfSupported && tipShelf != null)

        val needOutbox: Boolean
        val needShelf: Boolean
        if (legacyMode) {
            val next = event.generation
            needOutbox = next != outboxCursor || retryOutbox
            needShelf = false
            outboxCursor = next
        } else {
            val nextOutbox = event.outbox_generation ?: event.generation
            val outboxChanged = event.hasOutbox || nextOutbox != outboxCursor
            outboxCursor = nextOutbox
            val appliedBefore = currentShelfCursor()?.takeIf { it.isNotBlank() }
            val shelfChanged = shelfSupported && (
                event.hasShelf ||
                    (tipShelf != null && appliedBefore != null && tipShelf != appliedBefore)
                )
            needOutbox = outboxChanged || retryOutbox
            needShelf = shelfSupported && (shelfChanged || retryShelf)
        }

        var shelfStalled = false
        var madeProgress = false

        if (needOutbox) {
            val ok = drainOutbox()
            retryOutbox = !ok
            if (ok) madeProgress = true
        }
        if (needShelf) {
            val before = currentShelfCursor()?.takeIf { it.isNotBlank() }
            when (syncShelf()) {
                ShelfSyncStepResult.SYNCED -> {
                    val after = currentShelfCursor()?.takeIf { it.isNotBlank() }
                    if (tipShelf != null && after != tipShelf && after == before) {
                        retryShelf = true
                        shelfStalled = true
                    } else {
                        retryShelf = false
                        madeProgress = true
                    }
                }
                ShelfSyncStepResult.INCOMPLETE -> {
                    retryShelf = true
                    shelfStalled = true
                }
                ShelfSyncStepResult.UNSUPPORTED -> {
                    shelfSupported = false
                    retryShelf = false
                    onShelfWatchingChanged(false)
                }
            }
        }

        when {
            !needOutbox && !needShelf -> {
                if (elapsedMs < minIdlePollMs) {
                    // PC returned `kind:"none"` immediately instead of parking: never busy-loop.
                    sleepMs(maxOf(shortIdleDelayMs, stallBackoff.failed()))
                } else {
                    stallBackoff.connected()
                    onParkedPollOk()
                }
            }
            shelfStalled || retryOutbox -> {
                sleepMs(stallBackoff.failed())
            }
            madeProgress -> {
                stallBackoff.connected()
                onParkedPollOk()
            }
        }
    }
}

/** Legacy outbox-only loop wrapper kept for existing unit tests. */
internal suspend fun receiveOutboxEvents(
    poll: (ULong?) -> ULong,
    drain: suspend () -> Boolean,
) {
    var cursor: ULong? = null
    var retryDrain = false
    while (true) {
        currentCoroutineContext().ensureActive()
        val next = poll(cursor)
        currentCoroutineContext().ensureActive()
        if (next != cursor || retryDrain) retryDrain = !drain()
        cursor = next
    }
}
