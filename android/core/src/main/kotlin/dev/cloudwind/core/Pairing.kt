package dev.cloudwind.core

import java.util.Base64
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/** What the PC shows as a QR code: `cloudwind://pair/<base64url(json)>`. */
data class Pairing(
    val key: ByteArray,
    val url: String,
    val token: String,
    /** SHA-256 of the PC's LAN certificate and its port; null if the PC didn't advertise direct sync. */
    val lanFingerprint: String? = null,
    val lanPort: Int? = null,
    /** Single-use pairing token from the QR, exchanged once over LAN for [deviceId] + [lanToken]. */
    val pairToken: String? = null,
    /** Stable per-phone id assigned by the PC after enrollment. */
    val deviceId: String? = null,
    /** Per-phone LAN bearer token assigned by the PC (replaces shared HMAC(key) when present). */
    val lanToken: String? = null,
    /** Friendly name of the paired PC, from QR or LAN hello. */
    val pcName: String? = null,
    /** Optional candidate LAN IPs advertised in the QR for immediate first-time enrollment. */
    val lanAddrs: List<String> = emptyList(),
) {
    /** Token to send in `Authorization: Bearer ...` on the LAN link. */
    fun effectiveLanToken(): String = lanToken?.takeIf { it.isNotEmpty() } ?: lanAuthToken(key)

    override fun equals(other: Any?) =
        other is Pairing && key.contentEquals(other.key) && url == other.url && token == other.token &&
            lanFingerprint == other.lanFingerprint && lanPort == other.lanPort &&
            pairToken == other.pairToken && deviceId == other.deviceId &&
            lanToken == other.lanToken && pcName == other.pcName && lanAddrs == other.lanAddrs
    override fun hashCode() = key.contentHashCode() xor url.hashCode() xor token.hashCode()
    override fun toString() = "Pairing(url=$url, deviceId=$deviceId, pcName=$pcName)" // never print keys or tokens

    @Serializable
    private data class Payload(
        val v: Int = 1, val key: String, val url: String? = null, val token: String? = null,
        val fp: String? = null, val port: Int? = null,
        val pair_token: String? = null, val pc_name: String? = null, val addrs: List<String>? = null,
    )

    companion object {
        private const val PREFIX = "cloudwind://pair/"
        private val json = Json { ignoreUnknownKeys = true }

        /** Returns null if `text` isn't a usable pairing code. */
        fun parse(text: String): Pairing? = try {
            val t = text.trim()
            if (!t.startsWith(PREFIX)) null else {
                val raw = String(Base64.getUrlDecoder().decode(t.removePrefix(PREFIX)), Charsets.UTF_8)
                val p = json.decodeFromString(Payload.serializer(), raw)
                val key = Base64.getUrlDecoder().decode(p.key)
                val url = p.url?.trim()?.trimEnd('/')
                if (p.v != 1 || key.size != 32 || url.isNullOrEmpty() || p.token.isNullOrEmpty() ||
                    !(url.startsWith("https://") || url.startsWith("http://"))
                ) null else Pairing(
                    key, url, p.token,
                    lanFingerprint = p.fp?.lowercase()?.takeIf { it.matches(Regex("^[0-9a-f]{64}$")) },
                    lanPort = p.port?.takeIf { it in 1..65535 },
                    pairToken = p.pair_token?.trim()?.takeIf { it.isNotEmpty() },
                    pcName = p.pc_name?.trim()?.take(64)?.takeIf { it.isNotEmpty() },
                    lanAddrs = p.addrs.orEmpty().map { it.trim() }.filter { it.isNotEmpty() }.distinct(),
                )
            }
        } catch (e: Exception) {
            null
        }
    }
}
