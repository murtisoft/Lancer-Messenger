package app.lancer

import android.app.NativeActivity
import android.content.Intent

/** The NativeActivity that runs `liblancer.so`; it forwards results of system screens (file picker) and notification taps to `Bridge`. */
class LancerActivity : NativeActivity() {
    override fun onCreate(savedInstanceState: android.os.Bundle?) {
        Bridge.activity = this   // before super: it starts the native thread, which calls Bridge
        super.onCreate(savedInstanceState)
        Bridge.onIntent(intent)
    }

    override fun onStart() {
        super.onStart()
        Bridge.visible = true
        Bridge.refreshKeepAlive(this)
    }

    override fun onStop() {
        super.onStop()
        Bridge.visible = false
    }

    // a notification posted before the permission was granted stays hidden until posted again
    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        Bridge.refreshKeepAlive(this)
    }

    override fun onDestroy() {
        if (Bridge.activity === this) Bridge.activity = null
        super.onDestroy()
    }

    // Back that the native side left unhandled: Rust collects it (Bridge.takeBack). No super: it would leave the app.
    @Deprecated("Deprecated in Java")
    override fun onBackPressed() {
        Bridge.backPressed = true
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        Bridge.onIntent(intent)
    }

    @Deprecated("Deprecated in Java")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        Bridge.onActivityResult(this, requestCode, resultCode, data)
    }
}
