package dev.cloudwind.app

import dev.cloudwind.core.LanEvent
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class InstantReceiveLoopTest {
    @Test fun reconnectDelayGrowsToOneMinuteAndResetsAfterSuccess() {
        val backoff = InstantReceiveBackoff()
        assertEquals(
            listOf(1_000L, 2_000L, 4_000L, 8_000L, 16_000L, 32_000L, 60_000L, 60_000L),
            List(8) { backoff.failed() },
        )
        backoff.connected()
        assertEquals(1_000L, backoff.failed())

        val busy = InstantReceiveBackoff()
        assertEquals(
            listOf(5_000L, 10_000L, 20_000L, 40_000L, 60_000L, 60_000L),
            List(6) { busy.failed(minMs = 5_000L) },
        )
    }

    @Test fun subscribesBeforeDrainingAndCatchesEnqueueDuringDrain() = runBlocking {
        val order = mutableListOf<String>()
        var generation = 1uL
        var polls = 0
        try {
            receiveOutboxEvents(
                poll = { after ->
                    if (polls++ == 4) throw CancellationException()
                    order += "poll:$after"
                    generation
                },
                drain = {
                    order += "drain:$generation"
                    if (generation == 1uL) generation++
                    true
                },
            )
        } catch (_: CancellationException) {
            assertEquals(
                listOf("poll:null", "drain:1", "poll:1", "drain:2", "poll:2", "poll:2"),
                order,
            )
        }
    }

    @Test fun heartbeatRetriesAnIncompleteDrain() = runBlocking {
        var polls = 0
        var drains = 0
        try {
            receiveOutboxEvents(
                poll = { if (polls++ == 3) throw CancellationException() else 1uL },
                drain = { ++drains == 2 },
            )
        } catch (_: CancellationException) {
            assertEquals(2, drains)
        }
    }

    @Test fun unifiedEventsDispatchesOutboxAndShelfIndependentlyWithZeroIdleWakeups() = runBlocking {
        val actions = mutableListOf<String>()
        val seenArgs = mutableListOf<EventPollArgs>()
        var appliedShelfCursor: String? = "ep1.10"
        var nowMs = 0L
        var parkedOkCount = 0
        var watchingShelf = false
        val sleeps = mutableListOf<Long>()

        val replies = ArrayDeque(
            listOf(
                // 0: Initial snapshot -> matching shelf_cursor, so only outbox drains; shelf is NOT synced.
                0L to LanEvent(v = 1, generation = "100", kind = "none", kinds = emptyList(), outbox_generation = "100", shelf_cursor = "ep1.10"),
                // 1: Normal 45s idle heartbeat -> zero wakeups, backoff resets.
                45_000L to LanEvent(v = 1, generation = "100", kind = "none", kinds = emptyList(), outbox_generation = "100", shelf_cursor = "ep1.10"),
                // 2: Shelf-only change -> only syncShelf runs (advances cursor to ep1.11).
                500L to LanEvent(v = 1, generation = "101", kind = "shelf", kinds = listOf("shelf"), outbox_generation = "100", shelf_cursor = "ep1.11"),
                // 3: Outbox-only change -> only drainOutbox runs.
                500L to LanEvent(v = 1, generation = "102", kind = "outbox", kinds = listOf("outbox"), outbox_generation = "101", shelf_cursor = "ep1.11"),
                // 4: Both changed -> both run once (coalesced).
                500L to LanEvent(v = 1, generation = "104", kind = "both", kinds = listOf("outbox", "shelf"), outbox_generation = "102", shelf_cursor = "ep1.12"),
            ),
        )

        try {
            receiveLanEvents(
                poll = { args ->
                    seenArgs += args
                    val (dt, ev) = replies.removeFirstOrNull() ?: throw CancellationException()
                    nowMs += dt
                    ev
                },
                drainOutbox = {
                    actions += "outbox"
                    true
                },
                syncShelf = {
                    actions += "shelf"
                    appliedShelfCursor = when (appliedShelfCursor) {
                        "ep1.10" -> "ep1.11"
                        else -> "ep1.12"
                    }
                    ShelfSyncStepResult.SYNCED
                },
                currentShelfCursor = { appliedShelfCursor },
                onShelfWatchingChanged = { watchingShelf = it },
                onParkedPollOk = { parkedOkCount++ },
                clockMs = { nowMs },
                sleepMs = { sleeps += it },
            )
        } catch (_: CancellationException) {
        }

        assertTrue(watchingShelf)
        assertEquals(emptyList<Long>(), sleeps)
        assertEquals(4, parkedOkCount)
        assertEquals(listOf("outbox", "shelf", "outbox", "outbox", "shelf"), actions)
        assertEquals(
            listOf(
                EventPollArgs(null, null, null),
                EventPollArgs("100", "ep1.10", null),
                EventPollArgs("100", "ep1.10", null),
                EventPollArgs("100", "ep1.11", null),
                EventPollArgs("101", "ep1.11", null),
                EventPollArgs("102", "ep1.12", null),
            ),
            seenArgs,
        )
    }

    @Test fun shortIdlePollAndStalledShelfCursorBackOffAndNeverSpin() = runBlocking {
        var nowMs = 0L
        val sleeps = mutableListOf<Long>()
        var appliedShelf: String? = "ep1.1"
        var shelfCalls = 0
        var watchingShelf = true
        val replies = ArrayDeque(
            listOf(
                // 0: snapshot (already in sync)
                0L to LanEvent(v = 1, generation = "1", kind = "none", kinds = emptyList(), outbox_generation = "1", shelf_cursor = "ep1.1"),
                // 1: misbehaving short idle reply (50ms) -> must back off >= 3s!
                50L to LanEvent(v = 1, generation = "1", kind = "none", kinds = emptyList(), outbox_generation = "1", shelf_cursor = "ep1.1"),
                // 2: shelf change where syncShelf returns INCOMPLETE -> must back off before re-polling stale cursor!
                50L to LanEvent(v = 1, generation = "2", kind = "shelf", kinds = listOf("shelf"), outbox_generation = "1", shelf_cursor = "ep1.2"),
                // 3: shelf change where syncShelf reports UNSUPPORTED -> stops watching shelf!
                50L to LanEvent(v = 1, generation = "2", kind = "shelf", kinds = listOf("shelf"), outbox_generation = "1", shelf_cursor = "ep1.2"),
            ),
        )
        val seenArgs = mutableListOf<EventPollArgs>()

        try {
            receiveLanEvents(
                poll = { args ->
                    seenArgs += args
                    val (dt, ev) = replies.removeFirstOrNull() ?: throw CancellationException()
                    nowMs += dt
                    ev
                },
                drainOutbox = { true },
                syncShelf = {
                    if (++shelfCalls == 1) ShelfSyncStepResult.INCOMPLETE else ShelfSyncStepResult.UNSUPPORTED
                },
                currentShelfCursor = { appliedShelf },
                onShelfWatchingChanged = { watchingShelf = it },
                clockMs = { nowMs },
                sleepMs = { sleeps += it },
            )
        } catch (_: CancellationException) {
        }

        assertEquals(listOf(3_000L, 2_000L), sleeps)
        assertFalse(watchingShelf)
        // After UNSUPPORTED, next poll omits since_shelf so PC never triggers spurious shelf wakes.
        assertEquals(null, seenArgs.last().sinceShelf)
    }

    @Test fun legacyPcEventsFallbackOnlyDrainsOutboxWhenGenerationChanges() = runBlocking {
        var nowMs = 0L
        val actions = mutableListOf<String>()
        val seenArgs = mutableListOf<EventPollArgs>()
        var watchingShelf = true
        val replies = ArrayDeque(
            listOf(
                0L to LanEvent(v = 1, generation = "10"),
                45_000L to LanEvent(v = 1, generation = "10"),
                200L to LanEvent(v = 1, generation = "11"),
            ),
        )

        try {
            receiveLanEvents(
                poll = { args ->
                    seenArgs += args
                    val (dt, ev) = replies.removeFirstOrNull() ?: throw CancellationException()
                    nowMs += dt
                    ev
                },
                drainOutbox = { actions += "outbox"; true },
                syncShelf = { actions += "shelf"; ShelfSyncStepResult.SYNCED },
                currentShelfCursor = { "ep1.1" },
                onShelfWatchingChanged = { watchingShelf = it },
                clockMs = { nowMs },
            )
        } catch (_: CancellationException) {
        }

        assertFalse(watchingShelf)
        assertEquals(listOf("outbox", "outbox"), actions)
        assertEquals(
            listOf(
                EventPollArgs(null, null, null),
                EventPollArgs(null, null, "10"),
                EventPollArgs(null, null, "10"),
                EventPollArgs(null, null, "11"),
            ),
            seenArgs,
        )
    }
}
