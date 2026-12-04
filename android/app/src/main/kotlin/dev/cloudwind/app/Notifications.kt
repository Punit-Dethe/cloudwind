package dev.cloudwind.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.content.pm.ServiceInfo
import androidx.core.app.NotificationCompat
import androidx.work.ForegroundInfo

object Notifications {
    private const val CHANNEL = "backup"
    private const val SEND_CHANNEL = "send_to_pc"
    private const val ID = 1
    private const val SEND_ID = 2
    /** Foreground notification while a big file arrives from the PC (kept apart from backups' id). */
    const val RECEIVE_FG_ID = 3
    const val SEND_FG_ID = 4

    fun ensureChannel(context: Context) {
        val nm = context.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel(CHANNEL, "Backup progress", NotificationManager.IMPORTANCE_LOW))
        nm.createNotificationChannel(NotificationChannel(SEND_CHANNEL, "Send to PC", NotificationManager.IMPORTANCE_DEFAULT))
        // High importance = heads-up: what you send from the PC drops down from the top of the screen.
        nm.createNotificationChannel(
            NotificationChannel(FromPcNotifications.CHANNEL, "From your PC", NotificationManager.IMPORTANCE_HIGH).apply {
                description = "Text, links and files you send from your PC's shelf"
            },
        )
    }

    private fun build(context: Context, text: String, done: Int, total: Int): Notification {
        ensureChannel(context)
        return NotificationCompat.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle("Cloudwind")
            .setContentText(if (total > 0) "$text (${done + 1}/$total)" else text)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setProgress(total, done, total == 0)
            .build()
    }

    fun foreground(context: Context, text: String, done: Int, total: Int, id: Int = ID) =
        ForegroundInfo(id,build(context, text, done, total), ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)

    fun showSendResult(context: Context, title: String, text: String) {
        try {
            ensureChannel(context)
            val nm = context.getSystemService(NotificationManager::class.java)
            val n = NotificationCompat.Builder(context, SEND_CHANNEL)
                .setSmallIcon(R.drawable.ic_stat)
                .setContentTitle(title)
                .setContentText(text)
                .setAutoCancel(true)
                .build()
            nm.notify(SEND_ID, n)
        } catch (_: SecurityException) {
            // POST_NOTIFICATIONS not granted; ignore quietly.
        }
    }
}
