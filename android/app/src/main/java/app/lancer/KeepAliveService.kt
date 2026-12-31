package app.lancer

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.Process

/**
 * Foreground service with a quiet "Lancer is running" notification, so Android keeps the process
 * (and its network sockets) alive with the screen off. Started again with `microphone = true`
 * during a call: Android only lets a background app keep recording under that service type.
 * While it runs, the CPU and Wi-Fi are kept awake, or announces and connections stall.
 * Android 14+ lets the user swipe the notification away, so it is posted again; "Close" quits Lancer.
 */
class KeepAliveService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == CLOSE) {
            close()
            return START_NOT_STICKY
        }
        // the microphone service type is refused (SecurityException) until RECORD_AUDIO is granted
        val requested = intent?.getBooleanExtra("microphone", false) ?: false
        val microphone = requested &&
            checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        val manager = getSystemService(NotificationManager::class.java)
        manager.deleteNotificationChannel("background")   // the old MIN one: a channel's importance cannot be raised
        manager.createNotificationChannel(NotificationChannel(CHANNEL, Bridge.label(this, "background", "Running in background"), NotificationManager.IMPORTANCE_LOW))
        val builder = Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle(Bridge.label(this, "running", "Lancer is running"))
            .setOngoing(true)
        packageManager.getLaunchIntentForPackage(packageName)?.let {
            builder.setContentIntent(PendingIntent.getActivity(this, 0, it, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT))
        }
        builder.setDeleteIntent(command(REPOST, requested))
        builder.addAction(Notification.Action.Builder(null, Bridge.label(this, "close", "Close"), command(CLOSE, false)).build())
        val notification = builder.build()
        // Android may refuse the microphone type (e.g. asked from the background): fall back to without it
        if (foreground(notification, microphone) || (microphone && foreground(notification, false))) {
            up = true
            if (Bridge.keepAliveNeeded()) keepAwake() else stopSelf()   // else: the app came back meanwhile
        } else {
            stopSelf()
        }
        return START_NOT_STICKY
    }

    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null

    /** Take both locks; safe to repeat, as neither is reference counted. */
    @Suppress("DEPRECATION", "WakelockTimeout") // held for as long as the service runs
    private fun keepAwake() {
        val cpu = wakeLock ?: getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "lancer:running")
            .apply { setReferenceCounted(false) }
            .also { wakeLock = it }
        cpu.acquire()
        // Android 14+ treats this mode as low-latency, which only works with the screen on
        val wifi = wifiLock ?: (applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager)
            .createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "lancer:running")
            .apply { setReferenceCounted(false) }
            .also { wifiLock = it }
        wifi.acquire()
    }

    /** A tap on the notification's button, or its removal, coming back to this service. */
    private fun command(action: String, microphone: Boolean): PendingIntent = PendingIntent.getService(
        this, 0, Intent(this, KeepAliveService::class.java).setAction(action).putExtra("microphone", microphone),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    /** Quit for good. The engine lives in this process: ending it closes the connections, so peers see us leave. */
    private fun close() {
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
        Bridge.activity?.finishAndRemoveTask()
        // a moment for Android to take the task and the notification down first
        Handler(Looper.getMainLooper()).postDelayed({ Process.killProcess(Process.myPid()) }, 300)
    }

    override fun onDestroy() {
        up = false
        wakeLock?.let { if (it.isHeld) it.release() }
        wifiLock?.let { if (it.isHeld) it.release() }
        super.onDestroy()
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

    companion object {
        /** Whether the service has reached the foreground and was not destroyed since. */
        var up = false
            private set

        private const val CHANNEL = "running"
        private const val CLOSE = "app.lancer.CLOSE"
        private const val REPOST = "app.lancer.REPOST"
        private const val ID = 1
    }
}
