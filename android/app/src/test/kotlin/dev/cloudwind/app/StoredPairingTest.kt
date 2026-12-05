package dev.cloudwind.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class StoredPairingTest {
    private val lanFields = mapOf(
        "lan_fp" to "ab".repeat(32).toByteArray(),
        "lan_port" to "47615".toByteArray(),
        "device_id" to "dev-1".toByteArray(),
        "lan_token" to "lan-secret".toByteArray(),
        "lan_addrs" to "192.168.1.5\n10.0.0.2".toByteArray(),
    )

    @Test
    fun legacy_stored_credentials_keep_lan_authentication() {
        val fields = lanFields + mapOf(
            "key" to ByteArray(32),
            "url" to "https://worker.example".toByteArray(),
            "token" to "backup-secret".toByteArray(),
        )
        val p = checkNotNull(readStoredPairing(fields::get))
        assertEquals("lan-secret", p.effectiveLanToken())

        assertNull(readStoredPairing((fields - lanFields.keys)::get))
    }

    @Test
    fun stored_lan_credentials_work_with_or_without_a_library_key() {
        for (fields in listOf(lanFields, lanFields + ("key" to ByteArray(32)))) {
            val p = checkNotNull(readStoredPairing(fields::get))
            assertEquals("dev-1", p.deviceId)
            assertEquals("lan-secret", p.effectiveLanToken())
            assertEquals(listOf("192.168.1.5", "10.0.0.2"), p.lanAddrs)
        }
    }

    @Test
    fun stored_pending_offer_can_enroll_later_without_backup() {
        val fields = (lanFields - setOf("lan_token", "device_id")) + ("pair_token" to "offer".toByteArray())
        val p = checkNotNull(readStoredPairing(fields::get))
        assertNull(p.key)
        assertNull(p.effectiveLanToken())
        assertEquals("offer", p.pairToken)
    }

}
