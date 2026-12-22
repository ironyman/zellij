package io.github.ironyman.zellij_remote

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder

/**
 * Keeps the app's process running while it is not on screen, so that the link to the bridge
 * (and the forwarded ports) stays up: without a foreground service, Android freezes the app
 * soon after it leaves the screen. Its ongoing notification says how the link is doing (the
 * app updates it, see lib/background_service.dart), and its Disconnect button closes the link
 * (and stops it retrying), which ends the service. It ends with the app's task (swiped away).
 */
class KeepAliveService : Service() {
    companion object {
        private const val CHANNEL = "connection"
        private const val NOTIFICATION = 7301
        private const val TITLE = "title"
        private const val TEXT = "text"
        private const val ACTION_DISCONNECT = "io.github.ironyman.zellij_remote.DISCONNECT"

        /** What the Disconnect button does: tells the app (set by MainActivity). */
        @Volatile
        var onDisconnect: (() -> Unit)? = null

        @Volatile
        var running = false
            private set

        /** Starts the service, or changes what its notification says. */
        fun show(context: Context, title: String, text: String) {
            if (running) {
                manager(context).notify(NOTIFICATION, notification(context, title, text))
                return
            }
            val intent = Intent(context, KeepAliveService::class.java)
                .putExtra(TITLE, title)
                .putExtra(TEXT, text)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, KeepAliveService::class.java))
        }

        private fun manager(context: Context) =
            context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager

        private fun notification(context: Context, title: String, text: String): Notification {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val channel = NotificationChannel(CHANNEL, "Connection", NotificationManager.IMPORTANCE_LOW)
                channel.description = "Shown while the app stays connected in the background"
                channel.setShowBadge(false)
                manager(context).createNotificationChannel(channel)
            }
            val open = context.packageManager.getLaunchIntentForPackage(context.packageName)
            val tap = PendingIntent.getActivity(
                context,
                0,
                open,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                Notification.Builder(context, CHANNEL)
            } else {
                @Suppress("DEPRECATION")
                Notification.Builder(context)
            }
            val disconnect = PendingIntent.getService(
                context,
                1,
                Intent(context, KeepAliveService::class.java).setAction(ACTION_DISCONNECT),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            @Suppress("DEPRECATION")
            return builder
                .setSmallIcon(R.mipmap.ic_launcher)
                .setContentTitle(title)
                .setContentText(text)
                .setContentIntent(tap)
                .addAction(Notification.Action.Builder(null, "Disconnect", disconnect).build())
                .setOngoing(true)
                .setShowWhen(false)
                .setOnlyAlertOnce(true)
                .build()
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_DISCONNECT) {
            // (the app stops the service once the link is closed; without the app there is no
            // link to close)
            val disconnect = onDisconnect
            if (disconnect == null || !running) stopSelf() else disconnect()
            return START_NOT_STICKY
        }
        val title = intent?.getStringExtra(TITLE) ?: "Zellij Remote"
        val text = intent?.getStringExtra(TEXT) ?: "Connected"
        val notification = notification(this, title, text)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startForeground(NOTIFICATION, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else {
            startForeground(NOTIFICATION, notification)
        }
        running = true
        // (restarted by Android without the app's engine would keep nothing up: not sticky)
        return START_NOT_STICKY
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        stopSelf()
        super.onTaskRemoved(rootIntent)
    }

    override fun onDestroy() {
        running = false
        super.onDestroy()
    }
}
