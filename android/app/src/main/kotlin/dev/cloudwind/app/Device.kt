package dev.cloudwind.app

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.BatteryManager
import android.os.Build
import androidx.work.Constraints
import androidx.work.NetworkType
import dev.cloudwind.core.Conditions

/** Reads what the route planner needs to know about the phone right now. */
object Device {
    /** Default display name for this phone (sent to the PC as X-Cloudwind-Device-Name). */
    fun defaultName(): String {
        val model = try { Build.MODEL?.trim().orEmpty() } catch (_: Throwable) { "" }
        return model.ifEmpty { "Android Phone" }
    }

    /** Wi-Fi or Ethernet: somewhere the PC could be. Cellular can't be "the same network". */
    fun onLocalNetwork(ctx: Context): Boolean {
        val cm = ctx.getSystemService(ConnectivityManager::class.java)
        val caps = cm.getNetworkCapabilities(cm.activeNetwork) ?: return false
        return caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) || caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
    }

    /**
     * WorkManager constraints for LAN-only sync/outbox/send workers: requires Wi-Fi or Ethernet
     * (without requiring `NET_CAPABILITY_INTERNET`, so offline local LANs still run) so work queued
     * off-Wi-Fi runs promptly when the phone returns to Wi-Fi.
     */
    fun localNetworkConstraints(): Constraints = Constraints.Builder()
        .setRequiredNetworkRequest(
            NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET)
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .build(),
            NetworkType.UNMETERED,
        )
        .build()

    fun conditions(ctx: Context, lanReachable: Boolean): Conditions {
        val cm = ctx.getSystemService(ConnectivityManager::class.java)
        val caps = cm.getNetworkCapabilities(cm.activeNetwork)
        val internet = caps?.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) == true &&
            caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)
        // "Wi-Fi" here means a local connection that isn't metered, so a phone hotspot doesn't count.
        val unmeteredLocal = caps != null && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED) &&
            (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) || caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET))
        val bm = ctx.getSystemService(BatteryManager::class.java)
        val pct = bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY).let { if (it in 0..100) it else 100 }
        return Conditions(lanReachable, internet, unmeteredLocal, bm.isCharging, pct)
    }
}
