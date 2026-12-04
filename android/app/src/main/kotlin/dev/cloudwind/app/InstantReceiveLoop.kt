package dev.cloudwind.app

import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive

internal class InstantReceiveBackoff {
    private var nextMs = 1_000L

    fun failed(): Long = nextMs.also { nextMs = (nextMs * 2).coerceAtMost(60_000L) }
    fun connected() { nextMs = 1_000L }
}

/** Take a cursor before draining. Enqueues during a drain make the next poll return immediately. */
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
