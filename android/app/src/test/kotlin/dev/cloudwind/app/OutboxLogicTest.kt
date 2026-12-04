package dev.cloudwind.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class OutboxLogicTest {
    private val a = "a".repeat(32)
    private val b = "b".repeat(32)

    // ---- file names ----
    @Test fun names_are_flattened_and_cleaned() {
        assertEquals("photo.jpg", ReceivedNaming.sanitize("C:\\Users\\me\\photo.jpg"))
        assertEquals("evil.sh", ReceivedNaming.sanitize("../../evil.sh"))
        assertEquals("a_b_.txt", ReceivedNaming.sanitize("a:b?.txt"))
        assertEquals("no hidden files in Downloads", "bashrc", ReceivedNaming.sanitize(".bashrc"))
        assertEquals("From PC", ReceivedNaming.sanitize("  ..  "))
        assertEquals("From PC", ReceivedNaming.sanitize(null))
        val long = ReceivedNaming.sanitize("x".repeat(300) + ".pdf")
        assertEquals(120, long.length)
        assertTrue(long.endsWith(".pdf"))
    }

    @Test fun duplicates_get_a_counter_before_the_extension() {
        val taken = setOf("photo.jpg", "photo (1).jpg", "notes")
        assertEquals("photo (2).jpg", ReceivedNaming.unique("photo.jpg") { it in taken })
        assertEquals("notes (1)", ReceivedNaming.unique("notes") { it in taken })
        assertEquals("fresh.pdf", ReceivedNaming.unique("fresh.pdf") { it in taken })
        assertEquals("archive.tar (1).gz", ReceivedNaming.unique("archive.tar.gz") { it == "archive.tar.gz" })
    }

    @Test fun mime_follows_a_known_extension_else_the_pc() {
        assertEquals("photo.jpg" to "image/jpeg", ReceivedNaming.resolve("photo.jpg", "application/octet-stream"))
        assertEquals("app.apk" to "application/vnd.android.package-archive", ReceivedNaming.resolve("app.apk", null))
        // no extension: keep the PC's type and give the file a matching extension
        assertEquals("scan.pdf" to "application/pdf", ReceivedNaming.resolve("scan", "application/pdf"))
        // unknown everything: still saved, as a generic file
        assertEquals("blob" to "application/octet-stream", ReceivedNaming.resolve("blob", "not a mime"))
        assertEquals("data.xyz" to "chemical/x-xyz", ReceivedNaming.resolve("data.xyz", null, extToMime = { if (it == "xyz") "chemical/x-xyz" else null }))
    }

    // ---- kind -> notification / list actions ----
    @Test fun actions_per_kind_first_is_the_tap_action() {
        assertEquals(listOf(FromPcAction.VIEW), OutboxActions.forItem("file", null))
        assertEquals(listOf(FromPcAction.COPY), OutboxActions.forItem("text", "hello"))
        assertEquals(listOf(FromPcAction.OPEN, FromPcAction.COPY), OutboxActions.forItem("link", "https://example.com/a?b=1"))
        // a "link" that isn't a web address can't be opened, only copied
        assertEquals(listOf(FromPcAction.COPY), OutboxActions.forItem("link", "javascript:alert(1)"))
        assertEquals(listOf(FromPcAction.COPY), OutboxActions.forItem("link", "file:///etc/passwd"))
        assertEquals(listOf(FromPcAction.COPY), OutboxActions.forItem("link", "see https://x.com"))
    }

    @Test fun web_links() {
        assertTrue(OutboxActions.isWebLink("  http://192.168.1.2:8080/x  "))
        assertFalse(OutboxActions.isWebLink("https://"))
        assertFalse(OutboxActions.isWebLink(null))
    }

    @Test fun notification_ids_are_stable_and_clear_of_app_ids() {
        assertEquals(OutboxActions.notificationId(a), OutboxActions.notificationId(a))
        assertTrue(OutboxActions.notificationId(a) != OutboxActions.notificationId(b))
        assertTrue(OutboxActions.notificationId("f".repeat(32)) in 1000..1_000_999)
    }

    // ---- delivered-id dedupe ----
    @Test fun delivered_ids_survive_a_round_trip_and_expire() {
        val d = DeliveredIds()
        d.add(a, 1000)
        d.add(b.uppercase(), 2000)
        val back = DeliveredIds.decode(d.encode())
        assertTrue(a in back)
        assertTrue("ids are case-insensitive", b in back)
        back.prune(nowSecs = 1000 + DeliveredIds.KEEP_SECS + 1)
        assertFalse(a in back)
        assertTrue(b in back)
        assertEquals(0, DeliveredIds.decode("garbage\nnot-an-id\t5\n").size)
    }

    @Test fun delivered_ids_are_capped_oldest_first() {
        val d = DeliveredIds()
        for (i in 0 until 10) d.add("%032x".format(i), 100L + i)
        d.prune(nowSecs = 200, max = 3)
        assertEquals(3, d.size)
        assertFalse("%032x".format(0) in d)
        assertTrue("%032x".format(9) in d)
    }

    // ---- received list ----
    @Test fun received_list_round_trips_tabs_newlines_and_nulls() {
        val text = "line 1\n\tline 2 ~ % +"
        val list = listOf(
            ReceivedEntry(a, "text", ReceivedEntry.titleFor(text), text, null, null, 20, 1700),
            ReceivedEntry(b, "file", "photo (1).jpg", null, "content://media/external/downloads/5", "image/jpeg", 12345, 1600),
        )
        assertEquals(list, ReceivedEntry.decode(ReceivedEntry.encode(list)))
        assertEquals("line 1 line 2 ~ % +", list[0].title)
    }

    @Test fun received_list_is_newest_first_unique_and_capped() {
        var list = emptyList<ReceivedEntry>()
        for (i in 0 until 60) list = ReceivedEntry.prepend(list, ReceivedEntry("%032x".format(i), "text", "t$i", "t$i", at = i.toLong()))
        assertEquals(ReceivedEntry.MAX, list.size)
        assertEquals("t59", list.first().title)
        list = ReceivedEntry.prepend(list, list[3].copy(title = "again"))
        assertEquals(ReceivedEntry.MAX, list.size)
        assertEquals("again", list.first().title)
    }

    // ---- visible-app polling never spins ----
    @Test fun polling_backs_off_and_never_busy_loops() {
        val s = 1000L
        assertEquals("long-poll waited: go again", 0L, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Checked(0, 0), 0, 25 * s))
        assertEquals("PC answered instantly with nothing", 3 * s, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Checked(0, 0), 0, 100))
        assertEquals(0L, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Checked(2, 2), 0, 100))
        assertEquals("stuck item: slow down", 15 * s, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Checked(1, 0), 0, 100))
        assertEquals(20 * s, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.PcNotFound, 10 * s, 0))
        assertEquals(120 * s, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.PcNotFound, 100 * s, 0))
        assertTrue(OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.OffNetwork, 0, 0) >= 10 * s)
        assertTrue(OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Unsupported, 0, 0) >= 5 * 60 * s)
        assertEquals(0L, OutboxPolling.nextDelayMs(OutboxReceiver.Outcome.Revoked, 10 * s, 0))
    }
}
