package dev.cloudwind.app

import android.content.Context
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanHint
import dev.cloudwind.core.WorkerClient
import dev.cloudwind.core.lanAuthToken
import java.io.IOException

/**
 * Shared PC-finding logic and single cached keep-alive [LanClient] for the whole process.
 * Outbox polling, shelf sync, pending-op replay, and lazy thumbnail loads all reuse the same
 * pinned TLS connection pool, carrying `X-Cloudwind-Device-Name` on every request.
 */
object LanSession {
    private const val HINT_EVERY_MS = 10 * 60_000L
    private val lock = Any()

    @Volatile private var cached: LanClient? = null
    @Volatile private var cachedDeviceName: String? = null
    @Volatile private var lastHintAt = 0L

    /** Returns the cached [LanClient], or locates the PC over LAN (with throttled cloud hint fallback). */
    fun obtain(ctx: Context): LanClient? {
        val app = ctx.applicationContext
        val secure = SecureStore(app)
        if (!secure.hasPairing()) return null
        if (!Device.onLocalNetwork(app)) return null

        val settings = Settings(app)
        val wantedName = settings.effectiveDeviceName()

        synchronized(lock) {
            val existing = cached
            if (existing != null && cachedDeviceName == wantedName) {
                return existing
            }
            if (existing != null) {
                existing.close()
                cached = null
            }
        }

        val pairing = secure.loadPairing() ?: return null
        val fp = pairing.lanFingerprint ?: return null
        val token = lanAuthToken(pairing.key)
        val outboxStore = OutboxStore(app)
        val port = outboxStore.lastPort.takeIf { it > 0 } ?: pairing.lanPort ?: return null

        // 1. Try last known LAN host first (single handshake).
        settings.lastLanHost?.let { host ->
            val c = LanClient(host, port, fp, token, deviceName = wantedName)
            if (c.hello()) {
                settings.pcOnNetwork = true
                return cache(c, wantedName)
            }
            c.close()
        }

        // 2. Ask the cloud Worker for the encrypted LAN hint (throttled to once every 10 minutes).
        val now = System.currentTimeMillis()
        val shouldHint = synchronized(lock) {
            if (now - lastHintAt < HINT_EVERY_MS) false
            else {
                lastHintAt = now
                true
            }
        }
        if (!shouldHint || !Device.conditions(app, false).internet) return null

        val hint = try {
            WorkerClient(pairing.url, pairing.token).lanHint()?.let { LanHint.decode(it, pairing.key) }
        } catch (_: IOException) {
            null
        } ?: return null

        val hintPort = hint.port.takeIf { it > 0 } ?: port
        for (host in hint.addrs.distinct()) {
            val c = LanClient(host, hintPort, fp, token, deviceName = wantedName)
            if (c.hello()) {
                settings.lastLanHost = host
                outboxStore.lastPort = hintPort
                settings.pcOnNetwork = true
                return cache(c, wantedName)
            }
            c.close()
        }
        settings.pcOnNetwork = false
        return null
    }

    /** True if the paired PC advertises direct LAN support (fingerprint present). */
    fun hasLanPairing(ctx: Context): Boolean {
        val p = SecureStore(ctx.applicationContext).loadPairing() ?: return false
        return p.lanFingerprint != null
    }

    /** Drops the cached client (after an IO error or device-name change) without resetting hint throttle. */
    fun invalidate(expected: LanClient? = null) {
        synchronized(lock) {
            if (expected == null || cached === expected) {
                cached?.close()
                cached = null
                cachedDeviceName = null
            }
        }
    }

    /** Full reset (after unpairing). */
    fun reset() {
        synchronized(lock) {
            cached?.close()
            cached = null
            cachedDeviceName = null
            lastHintAt = 0L
        }
    }

    private fun cache(client: LanClient, deviceName: String): LanClient {
        synchronized(lock) {
            cached?.takeIf { it !== client }?.close()
            cached = client
            cachedDeviceName = deviceName
            return client
        }
    }
}
