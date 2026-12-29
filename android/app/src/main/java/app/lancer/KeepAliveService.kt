package app.lancer

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder

/**
 * Foreground service with a quiet "Lancer is running" notification, so Android keeps the process
 * (and its network sockets) alive with the screen off. Started again with `microphone = true`
 * during a call: Android only lets a background app keep recording under that service type.
 */
class KeepAliveService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // the microphone service type is refused (SecurityException) until RECORD_AUDIO is granted
        val microphone = (intent?.getBooleanExtra("microphone", false) ?: false) &&
            checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel(CHANNEL, Bridge.label(this, "background", "Running in background"), NotificationManager.IMPORTANCE_MIN))
        val builder = Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle(Bridge.label(this, "running", "Lancer is running"))
            .setOngoing(true)
        packageManager.getLaunchIntentForPackage(packageName)?.let {
            builder.setContentIntent(PendingIntent.getActivity(this, 0, it, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT))
        }
        val notification = builder.build()
        // Android may refuse the microphone type (e.g. asked from the background): fall back to without it
        if (!foreground(notification, microphone) && !(microphone && foreground(notification, false))) stopSelf()
        return START_NOT_STICKY
    }

    @Suppress("DEPRECATION") // FOREGROUND_SERVICE_TYPE_NONE, needed on Android 11 to 13
    private fun foreground(notification: Notification, microphone: Boolean): Boolean = try {
        when {
            Build.VERSION.SDK_INT >= 34 -> {
                var type = ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
                if (microphone) type = type or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
                startForeground(ID, notification, type)
            }
            // an explicit type, as the default takes every manifest type, microphone included
            Build.VERSION.SDK_INT >= 30 -> startForeground(
                ID, notification,
                if (microphone) ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE else ServiceInfo.FOREGROUND_SERVICE_TYPE_NONE,
            )
            else -> startForeground(ID, notification)
        }
        true
    } catch (e: Exception) {
        android.util.Log.w("Lancer", "could not enter the foreground", e)
        false
    }

    private companion object {
        const val CHANNEL = "background"
        const val ID = 1
    }
}
