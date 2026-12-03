package dev.cloudwind.app

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import dev.cloudwind.core.Pairing
import dev.cloudwind.core.S3Config
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Keeps the library key and cloud credentials (Cloudflare Worker token or S3 access keys)
 * encrypted with a hardware-backed Android Keystore key. The raw key never touches disk
 * unencrypted and is never logged.
 *
 * Backwards compatible: existing installs that stored `key` + `url` + `token` without a
 * `backend` key continue loading seamlessly as Cloudflare Worker pairings with zero reset.
 */
class SecureStore(context: Context) {
    private val sp = context.applicationContext.getSharedPreferences("cloudwind_secure", Context.MODE_PRIVATE)

    private fun wrapKey(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }

    private fun put(name: String, bytes: ByteArray) {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, wrapKey())
        val blob = c.iv + c.doFinal(bytes)
        sp.edit().putString(name, Base64.encodeToString(blob, Base64.NO_WRAP)).apply()
    }

    private fun get(name: String): ByteArray? {
        val blob = sp.getString(name, null)?.let { Base64.decode(it, Base64.NO_WRAP) } ?: return null
        return try {
            val c = Cipher.getInstance("AES/GCM/NoPadding")
            c.init(Cipher.DECRYPT_MODE, wrapKey(), GCMParameterSpec(128, blob, 0, 12))
            c.doFinal(blob, 12, blob.size - 12)
        } catch (e: Exception) {
            null // wrapping key lost (e.g. restored to a new phone): treat as unpaired
        }
    }

    fun savePairing(p: Pairing) {
        put("key", p.key)
        if (p.s3 != null) {
            put("backend", "s3".toByteArray(Charsets.UTF_8))
            put("s3_config", p.s3!!.toJson().toByteArray(Charsets.UTF_8))
            sp.edit().remove("url").remove("token").apply()
        } else {
            put("backend", "worker".toByteArray(Charsets.UTF_8))
            put("url", p.url.toByteArray(Charsets.UTF_8))
            put("token", p.token.toByteArray(Charsets.UTF_8))
            sp.edit().remove("s3_config").apply()
        }
        p.lanFingerprint?.let { put("lan_fp", it.toByteArray(Charsets.UTF_8)) } ?: sp.edit().remove("lan_fp").apply()
        p.lanPort?.let { put("lan_port", it.toString().toByteArray(Charsets.UTF_8)) } ?: sp.edit().remove("lan_port").apply()
    }

    /** Fast check (no Keystore RPC) for whether pairing credentials exist on disk. */
    fun hasPairing(): Boolean =
        sp.contains("key") && ((sp.contains("url") && sp.contains("token")) || sp.contains("s3_config"))

    fun loadPairing(): Pairing? {
        val key = get("key") ?: return null
        val lanFp = get("lan_fp")?.toString(Charsets.UTF_8)
        val lanPort = get("lan_port")?.toString(Charsets.UTF_8)?.toIntOrNull()
        val backend = get("backend")?.toString(Charsets.UTF_8)

        if (backend == "s3" || (backend == null && sp.contains("s3_config"))) {
            val raw = get("s3_config")?.toString(Charsets.UTF_8) ?: return null
            val s3 = S3Config.fromJson(raw)?.takeIf { it.isValid() } ?: return null
            return Pairing(
                key = key,
                lanFingerprint = lanFp,
                lanPort = lanPort,
                s3 = s3,
            )
        }

        // Default / legacy Cloudflare Worker pairing (no `backend` key on pre-S3 installs).
        val url = get("url")?.toString(Charsets.UTF_8) ?: return null
        val token = get("token")?.toString(Charsets.UTF_8) ?: return null
        return Pairing(
            key = key,
            url = url,
            token = token,
            lanFingerprint = lanFp,
            lanPort = lanPort,
        )
    }

    fun clear() = sp.edit().clear().apply()

    private companion object { const val ALIAS = "cloudwind_wrap_v1" }
}
