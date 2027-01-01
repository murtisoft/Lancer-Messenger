package app.lancer

import android.Manifest
import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.Uri
import android.provider.OpenableColumns
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.os.SystemClock
import android.widget.Toast
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.view.View
import android.view.WindowInsets
import androidx.core.content.FileProvider
import java.io.File
import java.net.URLConnection

/**
 * Java/Android calls that Rust makes through JNI (`platform/android/jni.rs`).
 * Every method is static and takes the Android `Context` first; later steps add permissions,
 * the multicast lock, the file picker and the foreground service here.
 */
object Bridge {
    /**
     * The live activity, set by [LancerActivity]. The `Context` that Rust passes in is the Application
     * (android-activity 0.6.1 and later), so anything that shows UI or reads the window needs this.
     */
    @Volatile var activity: Activity? = null

    /** Whether the activity's window has the focus. */
    @JvmStatic
    @Suppress("UNUSED_PARAMETER") // Rust passes the context to every method
    fun hasFocus(context: Context): Boolean = activity?.hasWindowFocus() ?: false

    private var multicastLock: WifiManager.MulticastLock? = null
    private const val PICK_REQUEST = 4101
    private const val NOTICE_ID = 1000   // the tag tells notifications apart
    private const val MESSAGES = "messages"
    private const val CALLS = "calls"
    private const val PICK_KEEP_MS = 24L * 60 * 60 * 1000   // picked copies older than this are deleted
    private const val TARGET = "lancer.target"
    private var focusRequest: AudioFocusRequest? = null
    private var modeBefore = AudioManager.MODE_NORMAL
    private var deviceWatcher: AudioDeviceCallback? = null
    private var scoStarted = false

    /** Result of the last file picker: "file:<path>" or "image:<path>" of the copy in the cache, until taken. */
    @Volatile private var picked: String? = null
    private var pickKind = "file"

    /** What a tapped notification asked to open (its `target`), until taken. */
    @Volatile private var openTarget: String? = null

    /** Put plain text on the system clipboard. */
    @JvmStatic
    fun copyText(context: Context, text: String) {
        val activity = this.activity ?: return
        activity.runOnUiThread {
            val clipboard = activity.getSystemService(Context.CLIPBOARD_SERVICE) as? android.content.ClipboardManager
            clipboard?.setPrimaryClip(android.content.ClipData.newPlainText("Lancer", text))
        }
    }

    /** The plain text on the system clipboard, else null. Android only lets the focused app read it. */
    @JvmStatic
    fun pasteText(context: Context): String? {
        val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as? android.content.ClipboardManager
        return clipboard?.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text?.toString()
    }

    /** Smoke test for the JNI path (`call_bridge`). */
    @JvmStatic
    fun packageName(context: Context): String = context.packageName

    /**
     * Ask for a runtime permission (a system dialog), unless it is already granted or not needed on
     * this Android version. Returns at once; the answer is not reported back, callers retry later.
     */
    @JvmStatic
    fun requestPermission(context: Context, permission: String) {
        val activity = this.activity ?: return
        if (permission == Manifest.permission.POST_NOTIFICATIONS && Build.VERSION.SDK_INT < 33) return
        if (activity.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED) return
        activity.runOnUiThread { activity.requestPermissions(arrayOf(permission), 1) }
    }

    /** Hold the Wi-Fi multicast lock (without it Android drops UDP broadcasts, so discovery hears nothing). */
    @JvmStatic
    @Synchronized
    fun acquireMulticastLock(context: Context) {
        if (multicastLock?.isHeld == true) return
        val wifi = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager ?: return
        multicastLock = wifi.createMulticastLock("lancer").apply {
            setReferenceCounted(false)
            acquire()
        }
    }

    @JvmStatic
    @Synchronized
    @Suppress("UNUSED_PARAMETER") // Rust passes the context to every method
    fun releaseMulticastLock(context: Context) {
        multicastLock?.let { if (it.isHeld) it.release() }
        multicastLock = null
    }

    /** The app's own downloads folder on shared storage (needs no permission, shows in file managers). */
    @JvmStatic
    fun downloadsDir(context: Context): String {
        val dir = context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS)
            ?: java.io.File(context.filesDir, "downloads")
        dir.mkdirs()
        return dir.absolutePath
    }

    /** Open a received file with the app Android picks for its type (the file is shared through the FileProvider). */
    @JvmStatic
    fun openFile(context: Context, path: String) {
        // no app for the type, or a path outside file_paths.xml: log it, an exception must not reach Rust
        try {
            val file = File(path)
            val uri = FileProvider.getUriForFile(context, context.packageName + ".files", file)
            val type = URLConnection.guessContentTypeFromName(file.name) ?: "*/*"
            val intent = Intent(Intent.ACTION_VIEW)
                .setDataAndType(uri, type)
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            context.startActivity(intent)
        } catch (e: Exception) {
            android.util.Log.w("Lancer", "could not open $path", e)
        }
    }

    /** Open a web address (or any link) in the matching app. */
    @JvmStatic
    fun openUrl(context: Context, url: String) {
        try {
            context.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        } catch (e: Exception) {
            android.util.Log.w("Lancer", "could not open $url", e)
        }
    }

    /** Show the system document picker; `kind` is "file" or "image". The answer comes through [takePicked]. */
    @JvmStatic
    fun pickFile(context: Context, kind: String) {
        val activity = this.activity ?: return
        pickKind = kind
        purgePicked(context)
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT)
            .addCategory(Intent.CATEGORY_OPENABLE)
            .setType(if (kind == "image") "image/*" else "*/*")
        activity.runOnUiThread { activity.startActivityForResult(intent, PICK_REQUEST) }
    }

    /** Delete the copies of earlier picks (`cache/picked/<millis>`) that are older than [PICK_KEEP_MS]. */
    private fun purgePicked(context: Context) {
        val limit = System.currentTimeMillis() - PICK_KEEP_MS
        Thread {
            File(context.cacheDir, "picked").listFiles()?.forEach {
                if ((it.name.toLongOrNull() ?: 0L) < limit) it.deleteRecursively()
            }
        }.start()
    }

    /** The picked file as "kind:path" (a copy in the cache, because content:// links cannot be read as paths), once; else null. */
    @JvmStatic
    @Synchronized
    @Suppress("UNUSED_PARAMETER") // Rust passes the context to every method
    fun takePicked(context: Context): String? = picked.also { picked = null }

    /** Called by [LancerActivity] for every activity result. */
    fun onActivityResult(context: Context, requestCode: Int, resultCode: Int, data: Intent?) {
        val uri = data?.data
        if (requestCode != PICK_REQUEST || resultCode != Activity.RESULT_OK || uri == null) return
        val kind = pickKind
        Thread {
            try {
                var name = "file"
                context.contentResolver.query(uri, null, null, null, null)?.use { c ->
                    val i = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (c.moveToFirst() && i >= 0) name = c.getString(i) ?: name
                }
                val dir = File(context.cacheDir, "picked/" + System.currentTimeMillis()).apply { mkdirs() }
                val copy = File(dir, File(name).name)
                val stream = context.contentResolver.openInputStream(uri) ?: throw java.io.IOException("no stream for $uri")
                stream.use { input -> copy.outputStream().use { input.copyTo(it) } }
                synchronized(this) { picked = kind + ":" + copy.absolutePath }
            } catch (e: Exception) {
                android.util.Log.w("Lancer", "could not copy the picked file", e)
            }
        }.start()
    }

    /** A translated notification text saved by [setLabels], else the English `fallback`. */
    fun label(context: Context, key: String, fallback: String): String =
        context.getSharedPreferences("labels", Context.MODE_PRIVATE).getString(key, null) ?: fallback

    /** Save the translated notification texts and rename the channels; the keep-alive notice uses them when next started. */
    @JvmStatic
    @Synchronized
    fun setLabels(context: Context, messages: String, calls: String, background: String, running: String) {
        context.getSharedPreferences("labels", Context.MODE_PRIVATE).edit()
            .putString("messages", messages).putString("calls", calls)
            .putString("background", background).putString("running", running)
            .apply()
        context.getSystemService(NotificationManager::class.java)?.let { ensureChannels(context, it) }
    }

    /** The translated "Close" of the running notification, read by [KeepAliveService]. */
    @JvmStatic
    fun setCloseLabel(context: Context, label: String) {
        context.getSharedPreferences("labels", Context.MODE_PRIVATE).edit().putString("close", label).apply()
    }

    /** The translated bubble text for a first Back at the top, read by [backAtTop]. */
    @JvmStatic
    fun setAgainLabel(context: Context, label: String) {
        context.getSharedPreferences("labels", Context.MODE_PRIVATE).edit().putString("again", label).apply()
    }

    /** The translated bubble text for quitting, read by [KeepAliveService]. */
    @JvmStatic
    fun setStoppedLabel(context: Context, label: String) {
        context.getSharedPreferences("labels", Context.MODE_PRIVATE).edit().putString("stopped", label).apply()
    }

    /** Create the two notification channels: Messages and Calls (the keep-alive notice has its own, made by [KeepAliveService]). */
    private fun ensureChannels(context: Context, manager: NotificationManager) {
        // creating an existing channel again only updates its name
        manager.createNotificationChannel(NotificationChannel(MESSAGES, label(context, "messages", "Messages"), NotificationManager.IMPORTANCE_HIGH))
        manager.createNotificationChannel(NotificationChannel(CALLS, label(context, "calls", "Calls"), NotificationManager.IMPORTANCE_HIGH))
    }

    /**
     * Show a notification on `channel` ("messages" or "calls"; anything else counts as messages); tapping it
     * brings the app to the front and reports `target` (a chat or call key; may be empty) through [takeOpenTarget].
     * Skipped when the permission is missing.
     */
    @JvmStatic
    @Synchronized
    fun notify(context: Context, title: String, body: String, channel: String, target: String) {
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) return
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        ensureChannels(context, manager)
        val calls = channel == CALLS
        val builder = Notification.Builder(context, if (calls) CALLS else MESSAGES)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle(title)
            .setContentText(body)
            .setAutoCancel(true)
        if (calls) builder.setCategory(Notification.CATEGORY_CALL)
        // one per chat and channel: a newer one replaces the older. Without a target each stays on its own.
        val tag = channel + ":" + target.ifEmpty { System.currentTimeMillis().toString() }
        val id = tag.hashCode()
        val open = Intent(context, LancerActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            .putExtra(TARGET, target)
        // a request code of its own per tag, so each keeps its own target
        builder.setContentIntent(PendingIntent.getActivity(context, id, open, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT))
        manager.notify(tag, NOTICE_ID, builder.build())
    }

    /** Remove the message notification of the chat `target`, if it is showing. */
    @JvmStatic
    fun clearNotification(context: Context, target: String) {
        (context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager)
            .cancel("messages:$target", NOTICE_ID)
    }

    /** A short double buzz (the nudge); needs only the normal VIBRATE permission. */
    @JvmStatic
    @Suppress("DEPRECATION")
    fun vibrate(context: Context) {
        val vibrator = (if (Build.VERSION.SDK_INT >= 31) {
            context.getSystemService(VibratorManager::class.java)?.defaultVibrator
        } else {
            context.getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
        }) ?: return
        if (vibrator.hasVibrator()) vibrator.vibrate(VibrationEffect.createWaveform(longArrayOf(0, 80, 70, 80, 70, 160), -1))
    }

    /** Called by [LancerActivity] for the launch intent and every later one (a tapped notification). */
    fun onIntent(intent: Intent?) {
        val target = intent?.getStringExtra(TARGET)
        if (!target.isNullOrEmpty()) openTarget = target
    }

    /** The target of a tapped notification, once; else null. */
    @JvmStatic
    @Suppress("UNUSED_PARAMETER") // Rust passes the context to every method
    fun takeOpenTarget(context: Context): String? = openTarget.also { openTarget = null }

    @Volatile
    var backPressed = false

    /** Non-null once after Back was pressed. */
    @JvmStatic
    @Suppress("UNUSED_PARAMETER") // Rust passes the context to every method
    fun takeBack(context: Context): String? = if (backPressed) "".also { backPressed = false } else null

    private var lastBack = -10_000L
    private var exitHint: Toast? = null

    /** Back with nothing left to close: a first press warns, a second within 2 seconds quits. */
    @JvmStatic
    @Suppress("UNUSED_PARAMETER")
    fun backAtTop(context: Context) {
        main.post {
            val now = SystemClock.elapsedRealtime()
            if (now - lastBack < 2000) {
                exitHint?.cancel()
                quit(context)
            } else {
                lastBack = now
                val text = label(context, "again", "Press Back again to exit.")
                exitHint = Toast.makeText(context.applicationContext, text, Toast.LENGTH_SHORT).also { it.show() }
            }
        }
    }

    /** Quit for good, on the main thread. The engine lives in this process: ending it closes the connections. */
    fun quit(context: Context) {
        val app = context.applicationContext
        keepWanted = false
        inCall = false
        updateKeepAlive(app)   // stops the service, which removes its notification
        activity?.finishAndRemoveTask()
        Toast.makeText(app, label(app, "stopped", "Stopped. You won't receive any more messages."), Toast.LENGTH_SHORT).show()
        // end the process only after the bubble: before Android 11 it goes away with the process
        main.postDelayed({ Process.killProcess(Process.myPid()) }, 2200)
    }

    // Keep-alive state, touched on the main thread only. The service (and so its notification) runs only
    // while it is wanted (the setting, or a running call), whether or not the app is in sight.
    private var keepWanted = false
    var visible = false   // the activity is started (in sight)
    private var inCall = false
    private val main = Handler(Looper.getMainLooper())

    /** Keep running in the background; `microphone` is true while a call is running. */
    @JvmStatic
    fun startKeepAlive(context: Context, microphone: Boolean) {
        val app = context.applicationContext
        main.post {
            keepWanted = true
            inCall = microphone
            updateKeepAlive(app)
        }
    }

    @JvmStatic
    fun stopKeepAlive(context: Context) {
        val app = context.applicationContext
        main.post {
            keepWanted = false
            inCall = false
            updateKeepAlive(app)
        }
    }

    /** Called by [LancerActivity] to (re)post the notice: on coming into sight and after a permission answer. */
    fun refreshKeepAlive(context: Context) {
        updateKeepAlive(context.applicationContext)
    }

    fun keepAliveNeeded(): Boolean = keepWanted

    private fun updateKeepAlive(context: Context) {
        val intent = Intent(context, KeepAliveService::class.java).putExtra("microphone", inCall)
        if (keepAliveNeeded()) {
            // Android may refuse a start from the background
            try {
                context.startForegroundService(intent)
            } catch (e: Exception) {
                android.util.Log.w("Lancer", "could not start the keep-alive service", e)
            }
        } else if (KeepAliveService.up) {
            // stopping one that has not reached the foreground yet would crash; it then stops itself
            context.stopService(intent)
        }
    }

    /**
     * Height in pixels of the status/navigation bars and display cutout that the content view does not
     * already avoid, as [top, bottom]. The keyboard is not counted: with adjustResize the content view
     * shrinks above it, which also takes the navigation bar out of the bottom value.
     */
    @JvmStatic
    @Suppress("DEPRECATION")
    fun safeInsets(context: Context): IntArray {
        val activity = this.activity ?: return intArrayOf(0, 0)
        val decor = activity.window.decorView
        val insets = decor.rootWindowInsets ?: return intArrayOf(0, 0)
        var top = insets.systemWindowInsetTop
        var bottom = insets.systemWindowInsetBottom
        if (Build.VERSION.SDK_INT >= 30) {
            val bars = insets.getInsetsIgnoringVisibility(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
            top = bars.top
            bottom = bars.bottom
        }
        val content = activity.findViewById<View>(android.R.id.content) ?: return intArrayOf(0, 0)
        val where = IntArray(2)
        content.getLocationInWindow(where)
        val coveredTop = where[1]
        val coveredBottom = decor.height - (where[1] + content.height)
        return intArrayOf(maxOf(0, top - coveredTop), maxOf(0, bottom - maxOf(0, coveredBottom)))
    }

    private fun headsetConnected(audio: AudioManager): Boolean = audio.getDevices(AudioManager.GET_DEVICES_OUTPUTS).any {
        it.type == AudioDeviceInfo.TYPE_WIRED_HEADSET || it.type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES ||
            it.type == AudioDeviceInfo.TYPE_USB_HEADSET || it.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO ||
            it.type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP || it.type == AudioDeviceInfo.TYPE_BLE_HEADSET
    }

    /**
     * Call audio on/off: audio focus (other players pause), communication mode (echo cancelling, the
     * call volume) and the loudspeaker. Without the mode, the microphone is poor and the volume keys
     * change the media volume instead of the call volume.
     */
    @JvmStatic
    @Synchronized
    @Suppress("DEPRECATION") // isSpeakerphoneOn, before Android 12
    fun setCallAudio(context: Context, on: Boolean) {
        val audio = context.getSystemService(AudioManager::class.java) ?: return
        if (on) {
            if (focusRequest == null) {
                modeBefore = audio.mode
                val attributes = AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build()
                val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
                    .setAudioAttributes(attributes)
                    .setOnAudioFocusChangeListener { }
                    .build()
                audio.requestAudioFocus(request)
                focusRequest = request
            }
            audio.mode = AudioManager.MODE_IN_COMMUNICATION
            routeCall(audio)
            if (deviceWatcher == null) {
                // a headset connected or removed during the call moves the sound
                val watcher = object : AudioDeviceCallback() {
                    override fun onAudioDevicesAdded(added: Array<out AudioDeviceInfo>) = reroute(audio)
                    override fun onAudioDevicesRemoved(removed: Array<out AudioDeviceInfo>) = reroute(audio)
                }
                audio.registerAudioDeviceCallback(watcher, android.os.Handler(android.os.Looper.getMainLooper()))
                deviceWatcher = watcher
            }
        } else {
            focusRequest?.let { audio.abandonAudioFocusRequest(it) }
            focusRequest = null
            deviceWatcher?.let { audio.unregisterAudioDeviceCallback(it) }
            deviceWatcher = null
            if (Build.VERSION.SDK_INT >= 31) {
                audio.clearCommunicationDevice()
            } else {
                setSco(audio, false)
                audio.isSpeakerphoneOn = false
            }
            audio.mode = modeBefore
        }
    }

    @Synchronized
    private fun reroute(audio: AudioManager) {
        if (focusRequest != null) routeCall(audio)
    }

    /** A connected headset (wired first, then Bluetooth) gets the call, else the loudspeaker. */
    @Suppress("DEPRECATION")
    private fun routeCall(audio: AudioManager) {
        if (Build.VERSION.SDK_INT >= 31) {
            val order = intArrayOf(
                AudioDeviceInfo.TYPE_WIRED_HEADSET, AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
                AudioDeviceInfo.TYPE_USB_HEADSET, AudioDeviceInfo.TYPE_BLE_HEADSET,
                AudioDeviceInfo.TYPE_BLUETOOTH_SCO, AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
            )
            val devices = audio.availableCommunicationDevices
            val device = order.asList().firstNotNullOfOrNull { type -> devices.firstOrNull { it.type == type } }
            if (device != null) audio.setCommunicationDevice(device)
        } else {
            val outputs = audio.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
            val wired = outputs.any {
                it.type == AudioDeviceInfo.TYPE_WIRED_HEADSET || it.type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES ||
                    it.type == AudioDeviceInfo.TYPE_USB_HEADSET
            }
            setSco(audio, !wired && outputs.any { it.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO })
            audio.isSpeakerphoneOn = !headsetConnected(audio)
        }
    }

    /** Before Android 12 the Bluetooth headset link (SCO) has to be started by hand. */
    @Suppress("DEPRECATION")
    private fun setSco(audio: AudioManager, on: Boolean) {
        if (on == scoStarted) return
        if (on) audio.startBluetoothSco() else audio.stopBluetoothSco()
        audio.isBluetoothScoOn = on
        scoStarted = on
    }
}
