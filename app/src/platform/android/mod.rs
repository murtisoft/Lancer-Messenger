//! Android implementation of `platform`; Java calls go through `jni` to `app.lancer.Bridge`.

pub mod jni;

use super::{NotifyChannel, Permission};

/// Android has its own launcher icon.
pub fn set_window_icon<C: slint::ComponentHandle + 'static>(_ui: &C) {}

/// Android: this only starts the system picker and never calls `done`; the chosen file (copied to
/// the cache) arrives later through `take_picked`.
pub fn pick_file(images_only: bool, _done: impl FnOnce(std::path::PathBuf) + 'static) {
    if let Err(e) = jni::call_with_string("pickFile", if images_only { "image" } else { "file" }) {
        tracing::warn!("file picker: {e:#}");
    }
}

/// A file chosen in the Android picker since the last call: `(is_image, path)`.
pub fn take_picked() -> Option<(bool, std::path::PathBuf)> {
    match jni::call_string("takePicked") {
        Ok(text) => text?.split_once(':').map(|(kind, path)| (kind == "image", path.into())),
        Err(e) => {
            tracing::warn!("picked file: {e:#}");
            None
        }
    }
}

fn to_io(e: anyhow::Error) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
}

fn unsupported() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Unsupported, "there is no folder view on Android")
}

pub fn open_path(path: &std::path::Path) -> std::io::Result<()> {
    jni::call_with_string("openFile", &path.to_string_lossy()).map_err(to_io)
}

pub fn open_url(target: &str) -> std::io::Result<()> {
    jni::call_with_string("openUrl", target).map_err(to_io)
}

pub fn show_in_folder(_path: &std::path::Path) -> std::io::Result<()> {
    Err(unsupported())
}

/// Android: whether the activity has the focus. Slint may still call the window visible in the background
/// or with the screen off. `true` when unknown.
pub fn app_in_foreground<C: slint::ComponentHandle>(_ui: &C) -> bool {
    let focused = jni::with_env(|env, context| {
        Ok(jni::call_bridge(env, context, "hasFocus", "(Landroid/content/Context;)Z", &[])?.z()?)
    });
    focused.unwrap_or_else(|e| {
        tracing::debug!("window focus: {e:#}");
        true
    })
}

/// Android: a notification on `channel` through `Bridge.notify` (needs the notification permission).
/// `target` is a key the app understands (`toast::target_key`); tapping the notification reports it
/// through `take_open_target`.
pub fn notify_for(channel: NotifyChannel, title: &str, body: &str, target: &str) {
    use ::jni::objects::JValue;
    let shown = jni::with_env(|env, activity| {
        let (title, body) = (env.new_string(title)?, env.new_string(body)?);
        let channel = env.new_string(if channel == NotifyChannel::Calls { "calls" } else { "messages" })?;
        let target = env.new_string(target)?;
        let sig = "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V";
        let args = [JValue::Object(&title), JValue::Object(&body), JValue::Object(&channel), JValue::Object(&target)];
        jni::call_bridge(env, activity, "notify", sig, &args)?;
        Ok(())
    });
    if let Err(e) = shown {
        tracing::debug!("notification failed: {e:#}");
    }
}

/// Android: buzz the phone (the nudge). A no-op on desktop.
pub fn vibrate() {
    let done = jni::with_env(|env, activity| {
        jni::call_bridge(env, activity, "vibrate", "(Landroid/content/Context;)V", &[])?;
        Ok(())
    });
    if let Err(e) = done {
        tracing::debug!("vibration failed: {e:#}");
    }
}

/// The target of a notification tapped since the last call (Android); nothing on desktop.
pub fn take_open_target() -> Option<String> {
    jni::call_string("takeOpenTarget").unwrap_or_else(|e| {
        tracing::warn!("notification target: {e:#}");
        None
    })
}

/// Whether Back was pressed since the last call (Android).
pub fn take_back() -> bool {
    matches!(jni::call_string("takeBack"), Ok(Some(_)))
}

/// Android: Back with nothing left to close; warns first, quits on a second press.
pub fn back_at_top() {
    if let Err(e) = jni::call_void("backAtTop") {
        tracing::warn!("Back at the top: {e:#}");
    }
}

/// Ask for `permission` (a system dialog on Android; nothing when it is already granted or not needed).
/// Returns at once: whoever needs the permission retries later, as devices are polled anyway.
pub fn request_permission(permission: Permission) {
    let name = match permission {
        Permission::Notifications => "android.permission.POST_NOTIFICATIONS",
        Permission::Microphone => "android.permission.RECORD_AUDIO",
    };
    if let Err(e) = jni::request_permission(name) {
        tracing::warn!("permission request for {name} failed: {e:#}");
    }
}

/// Android only: hold the Wi-Fi multicast lock so UDP discovery broadcasts are received (it lives
/// as long as the process). A no-op on desktop.
pub fn acquire_multicast_lock() {
    if let Err(e) = jni::call_void("acquireMulticastLock") {
        tracing::warn!("multicast lock failed: {e:#}");
    }
}

/// Where received files go when the OS has a better place than `<data dir>/downloads`
/// (Android: the app's downloads folder on shared storage). `None` on desktop.
pub fn downloads_dir() -> Option<std::path::PathBuf> {
    match jni::call_string("downloadsDir") {
        Ok(path) => path.map(Into::into),
        Err(e) => {
            tracing::warn!("downloads directory: {e:#}");
            None
        }
    }
}

/// Android: run (`on`) or stop the keep-alive foreground service; `microphone` is true during a call so
/// recording continues with the screen off. A no-op on desktop.
pub fn set_keep_alive(on: bool, microphone: bool) {
    use ::jni::objects::JValue;
    let done = jni::with_env(|env, activity| {
        if on {
            let args = [JValue::Bool(microphone as u8)];
            jni::call_bridge(env, activity, "startKeepAlive", "(Landroid/content/Context;Z)V", &args)?;
        } else {
            jni::call_bridge(env, activity, "stopKeepAlive", "(Landroid/content/Context;)V", &[])?;
        }
        Ok(())
    });
    if let Err(e) = done {
        tracing::warn!("keep-alive service: {e:#}");
    }
}

/// Android: hand the translated notification texts to the Java side (channel names, keep-alive notice).
/// A no-op on desktop.
pub fn set_notification_labels(messages: &str, calls: &str, background: &str, running: &str) {
    use ::jni::objects::JValue;
    let done = jni::with_env(|env, activity| {
        let messages = env.new_string(messages)?;
        let calls = env.new_string(calls)?;
        let background = env.new_string(background)?;
        let running = env.new_string(running)?;
        let args = [
            JValue::Object(&messages),
            JValue::Object(&calls),
            JValue::Object(&background),
            JValue::Object(&running),
        ];
        let signature = "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V";
        jni::call_bridge(env, activity, "setLabels", signature, &args)?;
        Ok(())
    });
    if let Err(e) = done {
        tracing::warn!("notification labels: {e:#}");
    }
}

/// Android: `(top, bottom)` in physical pixels of the system bars and cutout that the window does not
/// already avoid (the keyboard is not counted). `(0, 0)` on desktop and when unknown.
pub fn safe_insets() -> (i32, i32) {
    let found = jni::with_env(|env, activity| {
        let value = jni::call_bridge(env, activity, "safeInsets", "(Landroid/content/Context;)[I", &[])?.l()?;
        let mut insets = [0; 2];
        env.get_int_array_region(&::jni::objects::JIntArray::from(value), 0, &mut insets)?;
        Ok((insets[0], insets[1]))
    });
    found.unwrap_or((0, 0))
}

/// Android: switch the phone to call audio (communication mode, audio focus, loudspeaker) while a call
/// runs and back afterwards. A no-op on desktop.
pub fn set_call_audio(on: bool) {
    use ::jni::objects::JValue;
    let done = jni::with_env(|env, activity| {
        jni::call_bridge(env, activity, "setCallAudio", "(Landroid/content/Context;Z)V", &[JValue::Bool(on as u8)])?;
        Ok(())
    });
    if let Err(e) = done {
        tracing::warn!("call audio mode: {e:#}");
    }
}
