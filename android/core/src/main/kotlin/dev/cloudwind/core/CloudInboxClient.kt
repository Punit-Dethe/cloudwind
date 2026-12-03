package dev.cloudwind.core

import java.io.File
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * Common interface implemented by both [WorkerClient] (Cloudflare Worker) and
 * [S3Client] (any S3-compatible bucket: AWS S3, Cloudflare R2, Backblaze B2, MinIO, Wasabi, Spaces, etc.).
 */
interface CloudInboxClient {
    fun checkAccess(): Boolean

    fun upload(
        id: String,
        file: File,
        resume: ResumeState? = null,
        onState: (ResumeState?) -> Unit = {},
        shouldStop: () -> Boolean = { false },
    )

    fun abortUpload(id: String, uploadId: String)

    fun lanHint(): String?

    fun limits(): Limits

    fun status(since: Long = 0): StatusResponse
}

/** Configuration for any S3-compatible bucket used directly as a Cloudwind encrypted inbox. */
@Serializable
data class S3Config(
    val endpoint: String,
    val region: String,
    val bucket: String,
    val accessKeyId: String,
    val secretAccessKey: String,
    val prefix: String? = null,
    val pathStyle: Boolean = true,
    val capBytes: Long = DEFAULT_CAP_BYTES,
) {
    fun normalizedPrefix(): String {
        val t = prefix.orEmpty().trim().trim('/')
        return if (t.isEmpty()) "" else "$t/"
    }

    fun displayHost(): String {
        val ep = endpoint.trim().trimEnd('/')
        val host = ep.removePrefix("https://").removePrefix("http://").substringBefore('/')
        return "$bucket · $host"
    }

    fun isValid(): Boolean {
        val ep = endpoint.trim()
        return (ep.startsWith("https://") || ep.startsWith("http://")) &&
            bucket.trim().isNotEmpty() &&
            !bucket.contains('/') &&
            !bucket.contains(' ') &&
            region.trim().isNotEmpty() &&
            accessKeyId.trim().isNotEmpty() &&
            secretAccessKey.trim().isNotEmpty()
    }

    fun toJson(): String = json.encodeToString(serializer(), this)

    companion object {
        const val DEFAULT_CAP_BYTES: Long = 8L * 1024L * 1024L * 1024L
        const val DEFAULT_MAX_OBJECT_BYTES: Long = 5L * 1024L * 1024L * 1024L
        private val json = Json { ignoreUnknownKeys = true }

        fun fromJson(raw: String?): S3Config? =
            if (raw.isNullOrBlank()) null else try {
                json.decodeFromString(serializer(), raw)
            } catch (_: Exception) {
                null
            }
    }
}
