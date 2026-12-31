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
        Bridge.setVisible(this, true)
    }

    override fun onStop() {
        super.onStop()
        if (!isFinishing) Bridge.setVisible(this, false)
    }

    override fun onDestroy() {
        if (Bridge.activity === this) Bridge.activity = null
        super.onDestroy()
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
