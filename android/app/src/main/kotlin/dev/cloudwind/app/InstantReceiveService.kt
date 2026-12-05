package dev.cloudwind.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import dev.cloudwind.core.LanClient
import dev.cloudwind.core.LanEventListenerBusy
import dev.cloudwind.core.LanRevoked
import dev.cloudwind.core.Outbox
import dev.cloudwind.core.OutboxUnsupported
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.IOException
import java.net.Socket

internal fun instantReceiveNotificationTitle(connected: Boolean, pcName: String?): String {
    val device = pcName?.trim()?.takeIf { it.isNotEmpty() } ?: "your PC"
    return if (connected) {
        "Slipstream is connected to $device"
    } else {
        "Slipstream is waiting for $device"
    }
}

class InstantReceiveService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val connectivity by lazy { getSystemService(ConnectivityManager::class.java) }
    private val settings by lazy { Settings(this) }
    private val networks = linkedSetOf<Network>()
    private val connection = MutableStateFlow<WifiConnection?>(null)
    private var registered = false
    private var lastNotificationTitle: String? = null

    private val pcNameListener = SharedPreferences.OnSharedPreferenceChangeListener { _, key ->
        if (key == "pc_name") updateNotification(receiving.value)
    }

    private val callback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            networks.add(network)
            followWifi()
        }

        override fun onLost(network: Network) {
            networks.remove(network)
            followWifi()
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == TURN_OFF || !settings.instantReceive) {
            disable(this)
            return START_NOT_STICKY
        }
        val title = instantReceiveNotificationTitle(receiving.value, settings.pcName)
        lastNotificationTitle = title
        startForeground(NOTIFICATION, notification(title), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        if (!registered) {
            val request = NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI).build()
            connectivity.registerNetworkCallback(request, callback, Handler(Looper.getMainLooper()))
            settings.addChangeListener(pcNameListener)
            registered = true
            scope.launch {
                receiving.collect { connected ->
                    updateNotification(connected)
                }
            }
            scope.launch {
                connection.collectLatest { wifi ->
                    if (wifi != null) withContext(Dispatchers.IO) { receive(wifi) }
                }
            }
        }
        return START_STICKY
    }

    private fun followWifi() {
        val network = networks.lastOrNull()
        if (connection.value?.network == network) return
        connection.value?.close()
        connection.value = network?.let(::WifiConnection)
    }

    private suspend fun receive(wifi: WifiConnection) {
        val backoff = InstantReceiveBackoff()
        val receiver = OutboxReceiver(this)
        val shelfSync = ShelfSyncManager(this)
        val shelfDb = ShelfDb(this)
        val job = currentCoroutineContext()
        while (job.isActive && Settings(this).instantReceive) {
            var unsupported = false
            var listenerBusy = false
            try {
                if (!LanSession.hasLanPairing(this)) {
                    disable(this)
                    return
                }
                val lan = LanSession.obtain(
                    this,
                    openSocket = wifi::openSocket,
                    network = wifi.network,
                    shouldStop = { !job.isActive || !Settings(this).instantReceive },
                ) ?: throw IOException("PC unavailable")
                lan.use {
                    receiveLanEvents(
                        poll = { args ->
                            lan.events(
                                afterOutbox = args.afterOutbox,
                                sinceShelf = args.sinceShelf,
                                after = args.afterLegacy,
                                waitSecs = LanClient.DEFAULT_EVENT_WAIT_SECS,
                            ).also {
                                job.ensureActive()
                                receiving.value = true
                            }
                        },
                        drainOutbox = { drain(receiver, lan) },
                        syncShelf = { syncShelf(shelfSync, lan) },
                        currentShelfCursor = { shelfDb.cursor },
                        hasPendingShelfOps = { shelfDb.pendingCount() > 0 },
                        onShelfWatchingChanged = { watching -> receivingShelf.value = watching },
                        onParkedPollOk = { backoff.connected() },
                    )
                }
            } catch (_: LanRevoked) {
                if (job.isActive) RevocationHandler.handleRevoked(this)
                return
            } catch (_: OutboxUnsupported) {
                unsupported = true
            } catch (_: LanEventListenerBusy) {
                listenerBusy = true
                Log.d(TAG, "PC event listener busy (409); backing off")
            } catch (e: IOException) {
                Log.d(TAG, "Waiting for PC: ${e.javaClass.simpleName}")
            } finally {
                receiving.value = false
                receivingShelf.value = false
            }
            val waitMs = when {
                unsupported -> 60_000L
                listenerBusy -> backoff.failed(minMs = 5_000L)
                else -> backoff.failed()
            }
            delay(waitMs)
        }
    }

    private suspend fun syncShelf(shelfSync: ShelfSyncManager, lan: LanClient): ShelfSyncStepResult {
        val job = currentCoroutineContext()
        job.ensureActive()
        return when (
            shelfSync.syncOnce(
                waitSecs = 0,
                shouldStop = { !job.isActive || !Settings(this).instantReceive },
                connection = lan,
            )
        ) {
            is ShelfSyncManager.Outcome.Synced -> ShelfSyncStepResult.SYNCED
            ShelfSyncManager.Outcome.Busy -> ShelfSyncStepResult.INCOMPLETE
            ShelfSyncManager.Outcome.Unsupported -> ShelfSyncStepResult.UNSUPPORTED
            ShelfSyncManager.Outcome.Revoked, ShelfSyncManager.Outcome.Unpaired -> {
                disable(this)
                throw CancellationException("PC unpaired")
            }
            ShelfSyncManager.Outcome.OffNetwork, ShelfSyncManager.Outcome.PcNotFound -> {
                throw IOException("Shelf sync interrupted")
            }
        }
    }

    private suspend fun drain(receiver: OutboxReceiver, lan: LanClient): Boolean {
        val job = currentCoroutineContext()
        while (true) {
            job.ensureActive()
            val outcome = receiver.check(
                0,
                shouldStop = { !job.isActive || !Settings(this).instantReceive },
                connection = lan,
            )
            when (outcome) {
                OutboxReceiver.Outcome.Busy -> delay(250)
                is OutboxReceiver.Outcome.Checked -> {
                    if (outcome.offered < Outbox.MAX_LISTED || outcome.acknowledged == 0) {
                        return outcome.offered == outcome.acknowledged + outcome.deferred
                    }
                }
                OutboxReceiver.Outcome.Revoked, OutboxReceiver.Outcome.Unpaired -> {
                    disable(this)
                    throw CancellationException("PC unpaired")
                }
                OutboxReceiver.Outcome.Stopped -> throw CancellationException("Receive stopped")
                else -> throw IOException("Outbox check interrupted")
            }
        }
    }

    override fun onDestroy() {
        if (registered) {
            settings.removeChangeListener(pcNameListener)
            connectivity.unregisterNetworkCallback(callback)
        }
        connection.value?.close()
        scope.cancel()
        receiving.value = false
        receivingShelf.value = false
        stopForeground(STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }

    private fun updateNotification(connected: Boolean) {
        val title = instantReceiveNotificationTitle(connected, settings.pcName)
        if (title == lastNotificationTitle) return
        lastNotificationTitle = title
        try {
            getSystemService(NotificationManager::class.java).notify(NOTIFICATION, notification(title))
        } catch (_: SecurityException) {
            // POST_NOTIFICATIONS not granted; foreground notification keeps its initial text.
        }
    }

    private fun notification(title: String): Notification {
        val manager = getSystemService(NotificationManager::class.java)
        // Android requires LOW or higher for foreground services. Use a silent, separate channel.
        manager.createNotificationChannel(NotificationChannel(CHANNEL, "Instant receive", NotificationManager.IMPORTANCE_LOW).apply {
            setSound(null, null)
            enableVibration(false)
            setShowBadge(false)
        })
        val flags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP), flags,
        )
        val off = PendingIntent.getService(this, 0, Intent(this, javaClass).setAction(TURN_OFF), flags)
        return NotificationCompat.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle(title)
            .setContentIntent(open)
            .setOngoing(true)
            .setSilent(true)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .addAction(0, "Turn off", off)
            .build()
    }

    /** Own the raw socket so Wi-Fi changes and service stops can interrupt a blocked TLS read. */
    private class WifiConnection(val network: Network) {
        private var socket: Socket? = null
        private var closed = false

        @Synchronized
        fun openSocket(): Socket {
            if (closed) throw IOException("Wi-Fi listener closed")
            socket?.close()
            return network.socketFactory.createSocket().also { socket = it }
        }

        @Synchronized
        fun close() {
            closed = true
            runCatching { socket?.close() }
            socket = null
        }
    }

    companion object {
        private const val TAG = "CloudwindReceive"
        private const val CHANNEL = "instant_receive"
        private const val NOTIFICATION = 7
        private const val TURN_OFF = "dev.cloudwind.app.TURN_OFF_INSTANT_RECEIVE"
        private val receiving = MutableStateFlow(false)
        internal val listening = receiving.asStateFlow()
        private val receivingShelf = MutableStateFlow(false)
        internal val listeningShelf = receivingShelf.asStateFlow()

        fun startIfEnabled(context: Context): Boolean {
            if (!Settings(context).instantReceive) return false
            return try {
                ContextCompat.startForegroundService(context, Intent(context, InstantReceiveService::class.java))
                true
            } catch (e: IllegalStateException) {
                Log.d(TAG, "Android deferred Instant receive startup", e)
                false
            } catch (e: SecurityException) {
                Log.w(TAG, "Android rejected Instant receive startup", e)
                false
            }
        }

        fun disable(context: Context) {
            Settings(context).instantReceive = false
            context.stopService(Intent(context, InstantReceiveService::class.java))
        }
    }
}

class InstantReceiveRestart : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == Intent.ACTION_BOOT_COMPLETED || intent.action == Intent.ACTION_MY_PACKAGE_REPLACED) {
            InstantReceiveService.startIfEnabled(context)
        }
    }
}
