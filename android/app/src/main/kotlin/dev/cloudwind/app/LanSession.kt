package dev.cloudwind.app

import android.content.Context
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanHint
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.Pairing
import dev.cloudwind.core.WorkerClient
import java.io.IOException

/**
 * Shared PC-finding logic and single cached keep-alive [LanClient] for the whole process.
 * Outbox polling, shelf sync, pending-op replay, and lazy thumbnail loads all reuse the same
 * pinned TLS connection pool, carrying `X-Cloudwind-Device-Name` on every request and updating
 * `Settings.pcName` from `hello` / `X-Cloudwind-Pc-Name`.
 */
object LanSession {
    private const val HINT_EVERY_MS = 10 * 60_000L
    private val lock = Any()

    @Volatile private var cached: LanClient? = null
    @Volatile private var cachedDeviceName: String? = null
    @Volatile private var lastHintAt = 0L

    /**
     * Best-effort immediate per-device enrollment right when a QR code is scanned on home Wi-Fi.
     * Returns the updated [Pairing] (with `deviceId` + `lanToken` and `pairToken = null`) if the
     * PC was reachable, or the original [pairing] (keeping `pairToken` for deferred enrollment on
     * first LAN contact) if the PC was unreachable.
     */
    fun tryEnrollAtPair(ctx: Context, pairing: Pairing, deviceName: String): Pairing {
        val app = ctx.applicationContext
        val fp = pairing.lanFingerprint ?: return pairing
        val port = pairing.lanPort ?: return pairing
        val pairToken = pairing.pairToken ?: return pairing
        if (!Device.onLocalNetwork(app)) return pairing

        val settings = Settings(app)
        val outboxStore = OutboxStore(app)
        val candidates = LinkedHashSet<String>().apply {
            addAll(pairing.lanAddrs)
        }
        var hintPort: Int? = null
        if (candidates.isEmpty() && Device.conditions(app, false).internet) {
            try {
                WorkerClient(pairing.url, pairing.token).lanHint()
                    ?.let { LanHint.decode(it, pairing.key) }
                    ?.let { h ->
                        candidates.addAll(h.addrs)
                        hintPort = h.port.takeIf { it > 0 }
                    }
            } catch (_: IOException) {}
        }
        val usePort = hintPort ?: port
        for (host in candidates) {
            val probe = LanClient(host, usePort, fp, "", deviceName = deviceName, onPcName = { settings.pcName = it })
            try {
                val reply = probe.pair(pairToken, deviceName)
                probe.close()
                val resolvedPcName = reply.pc_name?.trim()?.takeIf { it.isNotEmpty() } ?: pairing.pcName
                settings.lastLanHost = host
                outboxStore.lastPort = usePort
                settings.pcOnNetwork = true
                if (resolvedPcName != null) settings.pcName = resolvedPcName
                return pairing.copy(
                    pairToken = null,
                    deviceId = reply.device_id,
                    lanToken = reply.lan_token,
                    pcName = resolvedPcName,
                )
            } catch (e: LanRevoked) {
                probe.close()
                throw e
            } catch (_: IOException) {
                probe.close()
            }
        }
        return pairing
    }

    /**
     * Returns the cached [LanClient], or locates the PC over LAN (with throttled cloud hint fallback).
     * Throws [LanRevoked] if the pinned PC explicitly reports that this phone was unpaired.
     */
    fun obtain(ctx: Context, allowHint: Boolean = true): LanClient? {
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
        val outboxStore = OutboxStore(app)
        val port = outboxStore.lastPort.takeIf { it > 0 } ?: pairing.lanPort ?: return null

        // 1. Try last known LAN host (and any QR-advertised LAN addresses) first.
        val directHosts = LinkedHashSet<String>().apply {
            settings.lastLanHost?.let { add(it) }
            addAll(pairing.lanAddrs)
        }
        for (host in directHosts) {
            connectOrEnroll(host, port, fp, pairing, wantedName, secure, settings, outboxStore)?.let { c ->
                settings.lastLanHost = host
                settings.pcOnNetwork = true
                return cache(c, wantedName)
            }
        }

        // 2. Ask the cloud Worker for the encrypted LAN hint (throttled to once every 10 minutes).
        if (!allowHint || !Device.conditions(app, false).internet) return null
        val now = System.currentTimeMillis()
        val shouldHint = synchronized(lock) {
            if (now - lastHintAt < HINT_EVERY_MS) false
            else {
                lastHintAt = now
                true
            }
        }
        if (!shouldHint) return null

        val hint = try {
            WorkerClient(pairing.url, pairing.token).lanHint()?.let { LanHint.decode(it, pairing.key) }
        } catch (_: IOException) {
            null
        } ?: return null

        val hintPort = hint.port.takeIf { it > 0 } ?: port
        for (host in hint.addrs.distinct()) {
            connectOrEnroll(host, hintPort, fp, pairing, wantedName, secure, settings, outboxStore)?.let { c ->
                settings.lastLanHost = host
                outboxStore.lastPort = hintPort
                settings.pcOnNetwork = true
                return cache(c, wantedName)
            }
        }
        settings.pcOnNetwork = false
        return null
    }

    /**
     * Connects to [host]:[port] over pinned TLS. If this phone holds a deferred `pairToken` from an
     * offline QR scan, redeems it once for a dedicated `(deviceId, lanToken)` and persists it.
     * Propagates [LanRevoked] immediately.
     */
    private fun connectOrEnroll(
        host: String,
        port: Int,
        fp: String,
        pairing: Pairing,
        deviceName: String,
        secure: SecureStore,
        settings: Settings,
        outboxStore: OutboxStore,
    ): LanClient? {
        val onPcName: (String) -> Unit = { name -> settings.pcName = name }
        val pendingOffer = pairing.pairToken?.takeIf { pairing.lanToken.isNullOrEmpty() }
        if (pendingOffer != null) {
            val probe = LanClient(host, port, fp, "", deviceName = deviceName, onPcName = onPcName)
            try {
                val reply = probe.pair(pendingOffer, deviceName)
                probe.close()
                val updated = pairing.copy(
                    pairToken = null,
                    deviceId = reply.device_id,
                    lanToken = reply.lan_token,
                    pcName = reply.pc_name?.trim()?.takeIf { it.isNotEmpty() } ?: pairing.pcName,
                )
                secure.savePairing(updated)
                updated.pcName?.let { settings.pcName = it }
                outboxStore.lastPort = port
                return LanClient(host, port, fp, reply.lan_token, deviceName = deviceName, onPcName = onPcName)
            } catch (e: LanRevoked) {
                probe.close()
                throw e
            } catch (_: IOException) {
                probe.close()
                return null
            }
        }

        val c = LanClient(host, port, fp, pairing.effectiveLanToken(), deviceName = deviceName, onPcName = onPcName)
        return try {
            if (c.hello()) {
                c
            } else {
                c.close()
                null
            }
        } catch (e: LanRevoked) {
            c.close()
            throw e
        }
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
