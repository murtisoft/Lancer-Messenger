package app.lancer

import android.app.NativeActivity
import android.content.Intent

/** The NativeActivity that runs `liblancer.so`; it forwards results of system screens (file picker) and notification taps to `Bridge`. */
class LancerActivity : NativeActivity() {
    override fun onCreate(savedInstanceState: android.os.Bundle?) {
        super.onCreate(savedInstanceState)
        Bridge.onIntent(intent)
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
