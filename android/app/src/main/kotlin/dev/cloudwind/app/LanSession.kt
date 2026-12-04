package dev.cloudwind.app

import android.content.Context
import android.net.Network
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanInvalidPairToken
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.Pairing
import java.io.IOException
import java.net.Socket

/**
 * Shared PC-finding logic and single cached keep-alive [LanClient] for the whole process.
 * Outbox polling, shelf sync, pending-op replay, and lazy thumbnail loads all reuse the same
 * pinned TLS connection pool, carrying `X-Cloudwind-Device-Name` on every request and updating
 * `Settings.pcName` from `hello` / `X-Cloudwind-Pc-Name`.
 */
object LanSession {
    private val lock = Any()

    @Volatile private var cached: LanClient? = null
    @Volatile private var cachedDeviceName: String? = null
    @Volatile private var cachedNetwork: Network? = null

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
        val boundSocket = Device.localSocketFactory(app) ?: return pairing

        val settings = Settings(app)
        val outboxStore = OutboxStore(app)
        for (host in pairing.lanAddrs) {
            val probe = LanClient(host, port, fp, "", deviceName = deviceName, onPcName = { settings.pcName = it }, openSocket = boundSocket)
            try {
                val reply = probe.pair(pairToken, deviceName)
                probe.close()
                val resolvedPcName = reply.pc_name?.trim()?.takeIf { it.isNotEmpty() } ?: pairing.pcName
                settings.lastLanHost = host
                outboxStore.lastPort = port
                settings.pcOnNetwork = true
                if (resolvedPcName != null) settings.pcName = resolvedPcName
                return pairing.copy(
                    pairToken = null,
                    deviceId = reply.device_id,
                    lanToken = reply.lan_token,
                    pcName = resolvedPcName,
                )
            } catch (e: LanInvalidPairToken) {
                probe.close()
                throw e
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
     * Returns the cached [LanClient], or locates the PC using cached or QR-advertised LAN addresses.
     * Throws [LanRevoked] if the pinned PC explicitly reports that this phone was unpaired.
     */
    @Synchronized // Prevent two callers from redeeming the same single-use offer.
    fun obtain(ctx: Context, openSocket: (() -> Socket)? = null): LanClient? {
        val app = ctx.applicationContext
        val secure = SecureStore(app)
        if (!secure.hasPairing()) return null
        val localNet = if (openSocket == null) Device.localNetwork(app) ?: return null else null
        val socketFactory: () -> Socket = openSocket ?: { localNet!!.socketFactory.createSocket() }

        val settings = Settings(app)
        val wantedName = settings.effectiveDeviceName()

        if (openSocket == null) synchronized(lock) {
            val existing = cached
            if (existing != null && cachedDeviceName == wantedName && cachedNetwork == localNet) {
                return existing
            }
            if (existing != null) {
                existing.close()
                cached = null
                cachedNetwork = null
            }
        }

        val pairing = secure.loadPairing() ?: return null
        val fp = pairing.lanFingerprint ?: return null
        val outboxStore = OutboxStore(app)
        val qrPort = pairing.lanPort ?: return null

        val candidates = buildSet {
            settings.lastLanHost?.let { add(it to (outboxStore.lastPort.takeIf { port -> port > 0 } ?: qrPort)) }
            pairing.lanAddrs.forEach { add(it to qrPort) }
        }
        for ((host, port) in candidates) {
            connectOrEnroll(host, port, fp, pairing, wantedName, secure, settings, outboxStore, socketFactory)?.let { c ->
                settings.lastLanHost = host
                outboxStore.lastPort = port
                settings.pcOnNetwork = true
                return if (openSocket == null) cache(c, wantedName, localNet) else c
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
        openSocket: () -> Socket,
    ): LanClient? {
        val onPcName: (String) -> Unit = { name -> settings.pcName = name }
        val pendingOffer = pairing.pairToken?.takeIf { pairing.lanToken.isNullOrEmpty() }
        if (pendingOffer != null) {
            val probe = LanClient(host, port, fp, "", deviceName = deviceName, onPcName = onPcName, openSocket = openSocket)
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
                return LanClient(host, port, fp, reply.lan_token, deviceName = deviceName, onPcName = onPcName, openSocket = openSocket)
            } catch (_: LanInvalidPairToken) {
                probe.close()
                return null
            } catch (e: LanRevoked) {
                probe.close()
                throw e
            } catch (_: IOException) {
                probe.close()
                return null
            }
        }

        val token = pairing.effectiveLanToken() ?: return null
        val c = LanClient(host, port, fp, token, deviceName = deviceName, onPcName = onPcName, openSocket = openSocket)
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

    /** Drops the cached client after an IO error or device-name change. */
    fun invalidate(expected: LanClient? = null) {
        synchronized(lock) {
            if (expected == null || cached === expected) {
                cached?.close()
                cached = null
                cachedDeviceName = null
                cachedNetwork = null
            }
        }
    }

    /** Full reset (after unpairing). */
    fun reset() {
        synchronized(lock) {
            cached?.close()
            cached = null
            cachedDeviceName = null
            cachedNetwork = null
        }
    }

    private fun cache(client: LanClient, deviceName: String, network: Network?): LanClient {
        synchronized(lock) {
            cached?.takeIf { it !== client }?.close()
            cached = client
            cachedDeviceName = deviceName
            cachedNetwork = network
            return client
        }
    }
}
