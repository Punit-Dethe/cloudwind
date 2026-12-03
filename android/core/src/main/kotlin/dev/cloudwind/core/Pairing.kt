package dev.cloudwind.core

import java.util.Base64
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * What the PC shows as a QR code: `cloudwind://pair/<base64url(json)>`.
 *
 * Supports both:
 *  - `v = 1` (Cloudflare Worker — `url` + `token`, 100% backwards-compatible with existing installs)
 *  - `v = 2` (`type = "s3"` — any S3-compatible bucket via [s3])
 */
data class Pairing(
    val key: ByteArray,
    val url: String = "",
    val token: String = "",
    /** SHA-256 of the PC's LAN certificate and its port; null if the PC didn't advertise direct sync. */
    val lanFingerprint: String? = null,
    val lanPort: Int? = null,
    /** Non-null when paired with an S3-compatible bucket instead of a Cloudflare Worker. */
    val s3: S3Config? = null,
) {
    val isS3: Boolean get() = s3 != null

    val providerLabel: String get() = if (s3 != null) "S3 Bucket" else "Cloudflare Worker"

    val displayServer: String
        get() = s3?.displayHost() ?: url.removePrefix("https://").removePrefix("http://")

    fun createClient(): CloudInboxClient = s3?.let { S3Client(it) } ?: WorkerClient(url, token)

    override fun equals(other: Any?) =
        other is Pairing && key.contentEquals(other.key) && url == other.url && token == other.token &&
            lanFingerprint == other.lanFingerprint && lanPort == other.lanPort && s3 == other.s3

    override fun hashCode() = key.contentHashCode() xor url.hashCode() xor token.hashCode() xor (s3?.hashCode() ?: 0)
    override fun toString() = "Pairing(provider=$providerLabel, server=$displayServer)" // never print keys or tokens

    @Serializable
    private data class S3Payload(
        val endpoint: String? = null,
        val region: String? = null,
        val bucket: String? = null,
        val ak: String? = null,
        val sk: String? = null,
        val prefix: String? = null,
        val path_style: Boolean = true,
        val cap_bytes: Long = S3Config.DEFAULT_CAP_BYTES,
    )

    @Serializable
    private data class Payload(
        val v: Int = 1,
        val type: String? = null,
        val key: String,
        val url: String? = null,
        val token: String? = null,
        val fp: String? = null,
        val port: Int? = null,
        val s3: S3Payload? = null,
    )

    companion object {
        private const val PREFIX = "cloudwind://pair/"
        private val json = Json { ignoreUnknownKeys = true }

        /** Returns null if `text` isn't a usable pairing code. */
        fun parse(text: String): Pairing? {
            return try {
                val t = text.trim()
                if (!t.startsWith(PREFIX)) return null
                val raw = String(Base64.getUrlDecoder().decode(t.removePrefix(PREFIX)), Charsets.UTF_8)
                val p = json.decodeFromString(Payload.serializer(), raw)
                val key = Base64.getUrlDecoder().decode(p.key)
                if (key.size != 32) return null
                val fp = p.fp?.lowercase()?.takeIf { it.matches(Regex("^[0-9a-f]{64}$")) }
                val port = p.port?.takeIf { it in 1..65535 }

                when {
                    p.v == 2 && p.type == "s3" -> {
                        val sp = p.s3 ?: return null
                        val ep = sp.endpoint?.trim()?.trimEnd('/') ?: return null
                        val region = sp.region?.trim() ?: return null
                        val bucket = sp.bucket?.trim() ?: return null
                        val ak = sp.ak?.trim() ?: return null
                        val sk = sp.sk?.trim() ?: return null
                        val cfg = S3Config(
                            endpoint = ep,
                            region = region,
                            bucket = bucket,
                            accessKeyId = ak,
                            secretAccessKey = sk,
                            prefix = sp.prefix?.trim()?.trim('/')?.takeIf { it.isNotEmpty() },
                            pathStyle = sp.path_style,
                            capBytes = if (sp.cap_bytes > 0L) sp.cap_bytes else S3Config.DEFAULT_CAP_BYTES,
                        )
                        if (!cfg.isValid()) null else Pairing(
                            key = key,
                            lanFingerprint = fp,
                            lanPort = port,
                            s3 = cfg,
                        )
                    }
                    p.v == 1 -> {
                        val url = p.url?.trim()?.trimEnd('/')
                        if (url.isNullOrEmpty() || p.token.isNullOrEmpty() ||
                            !(url.startsWith("https://") || url.startsWith("http://"))
                        ) null else Pairing(
                            key = key,
                            url = url,
                            token = p.token,
                            lanFingerprint = fp,
                            lanPort = port,
                        )
                    }
                    else -> null
                }
            } catch (e: Exception) {
                null
            }
        }
    }
}
