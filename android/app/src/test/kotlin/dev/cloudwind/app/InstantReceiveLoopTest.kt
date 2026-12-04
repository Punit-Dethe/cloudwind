package dev.cloudwind.app

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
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
}
