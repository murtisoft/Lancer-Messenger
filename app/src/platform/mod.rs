//! What differs per OS, behind one API: `pick_file`, `open_path`, `show_in_folder`, `open_url`, `notify`.
//! Desktop lives in `desktop.rs`; Android is implemented below, through the JNI glue in `android/jni.rs`.
//! The safety rules (a program is never run by a click) stay in `file_open` and `links`; this layer only
//! does what it is told.

#[cfg(not(target_os = "android"))]
mod desktop;
#[cfg(not(target_os = "android"))]
pub use desktop::*;

/// Android has its own launcher icon.
#[cfg(target_os = "android")]
pub fn set_window_icon<C: slint::ComponentHandle + 'static>(_ui: &C) {}

// JNI glue: Java calls go through `app.lancer.Bridge`
#[cfg(target_os = "android")]
#[path = "android/jni.rs"]
pub mod jni;

/// Android: the system picker cannot block, so this only starts it and returns `None`; the chosen
/// file (copied to the cache) arrives later through `take_picked`.
#[cfg(target_os = "android")]
pub fn pick_file(images_only: bool) -> Option<std::path::PathBuf> {
    if let Err(e) = jni::call_with_string("pickFile", if images_only { "image" } else { "file" }) {
        tracing::warn!("file picker: {e:#}");
    }
    None
}

/// A file chosen in the Android picker since the last call: `(is_image, path)`.
#[cfg(target_os = "android")]
pub fn take_picked() -> Option<(bool, std::path::PathBuf)> {
    let found = jni::with_env(|env, activity| {
        let value = jni::call_bridge(env, activity, "takePicked", "(Landroid/content/Context;)Ljava/lang/String;", &[])?.l()?;
        if value.is_null() {
            return Ok(None);
        }
        Ok(Some(String::from(env.get_string(&::jni::objects::JString::from(value))?)))
    });
    match found {
        Ok(Some(text)) => text.split_once(':').map(|(kind, path)| (kind == "image", path.into())),
        Ok(None) => None,
        Err(e) => {
            tracing::warn!("picked file: {e:#}");
            None
        }
    }
}

/// Desktop pickers block and return the file at once, so nothing is ever waiting.
#[cfg(not(target_os = "android"))]
pub fn take_picked() -> Option<(bool, std::path::PathBuf)> {
    None
}

#[cfg(target_os = "android")]
fn to_io(e: anyhow::Error) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
}

#[cfg(target_os = "android")]
fn unsupported() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Unsupported, "there is no folder view on Android")
}

#[cfg(target_os = "android")]
pub fn open_path(path: &std::path::Path) -> std::io::Result<()> {
    jni::call_with_string("openFile", &path.to_string_lossy()).map_err(to_io)
}

#[cfg(target_os = "android")]
pub fn open_url(target: &str) -> std::io::Result<()> {
    jni::call_with_string("openUrl", target).map_err(to_io)
}

#[cfg(target_os = "android")]
pub fn show_in_folder(_path: &std::path::Path) -> std::io::Result<()> {
    Err(unsupported())
}

/// Notification channels on Android (Messages, Calls); desktop has one kind of toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyChannel {
    Messages,
    Calls,
}

/// Android: a message-channel notification (see `notify_on`).
#[cfg(target_os = "android")]
pub fn notify(title: &str, body: &str) {
    notify_on(NotifyChannel::Messages, title, body);
}

/// Android: a notification without a target (tapping it only opens the app).
#[cfg(target_os = "android")]
pub fn notify_on(channel: NotifyChannel, title: &str, body: &str) {
    notify_for(channel, title, body, "");
}

/// Android: a notification on `channel` through `Bridge.notify` (needs the notification permission).
/// `target` is a key the app understands (`toast::target_key`); tapping the notification reports it
/// through `take_open_target`.
#[cfg(target_os = "android")]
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

/// Desktop: the channel makes no difference.
#[cfg(not(target_os = "android"))]
pub fn notify_on(_channel: NotifyChannel, title: &str, body: &str) {
    notify(title, body);
}

/// Desktop: toasts cannot be tapped, so the target is dropped.
#[cfg(not(target_os = "android"))]
pub fn notify_for(channel: NotifyChannel, title: &str, body: &str, _target: &str) {
    notify_on(channel, title, body);
}

/// Android: buzz the phone (the nudge). A no-op on desktop.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn vibrate() {
    #[cfg(target_os = "android")]
    {
        let done = jni::with_env(|env, activity| {
            jni::call_bridge(env, activity, "vibrate", "(Landroid/content/Context;)V", &[])?;
            Ok(())
        });
        if let Err(e) = done {
            tracing::debug!("vibration failed: {e:#}");
        }
    }
}

/// The target of a notification tapped since the last call (Android); nothing on desktop.
pub fn take_open_target() -> Option<String> {
    #[cfg(target_os = "android")]
    {
        let found = jni::with_env(|env, activity| {
            let value = jni::call_bridge(env, activity, "takeOpenTarget", "(Landroid/content/Context;)Ljava/lang/String;", &[])?.l()?;
            if value.is_null() {
                return Ok(None);
            }
            Ok(Some(String::from(env.get_string(&::jni::objects::JString::from(value))?)))
        });
        return found.unwrap_or_else(|e| {
            tracing::warn!("notification target: {e:#}");
            None
        });
    }
    #[cfg(not(target_os = "android"))]
    None
}

/// Runtime permissions Android asks for; desktop needs none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Notifications,
    Microphone,
}

/// Ask for `permission` (a system dialog on Android; nothing when it is already granted or not needed).
/// Returns at once: whoever needs the permission retries later, as devices are polled anyway.
pub fn request_permission(permission: Permission) {
    #[cfg(target_os = "android")]
    {
        let name = match permission {
            Permission::Notifications => "android.permission.POST_NOTIFICATIONS",
            Permission::Microphone => "android.permission.RECORD_AUDIO",
        };
        if let Err(e) = jni::request_permission(name) {
            tracing::warn!("permission request for {name} failed: {e:#}");
        }
    }
    #[cfg(not(target_os = "android"))]
    let _ = permission;
}

/// Android only: hold the Wi-Fi multicast lock so UDP discovery broadcasts are received (it lives
/// as long as the process). A no-op on desktop.
pub fn acquire_multicast_lock() {
    #[cfg(target_os = "android")]
    if let Err(e) = jni::call_void("acquireMulticastLock") {
        tracing::warn!("multicast lock failed: {e:#}");
    }
}

/// Where received files go when the OS has a better place than `<data dir>/downloads`
/// (Android: the app's downloads folder on shared storage). `None` on desktop.
pub fn downloads_dir() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "android")]
    {
        let found = jni::with_env(|env, activity| {
            let value = jni::call_bridge(env, activity, "downloadsDir", "(Landroid/content/Context;)Ljava/lang/String;", &[])?.l()?;
            Ok(String::from(env.get_string(&::jni::objects::JString::from(value))?))
        });
        match found {
            Ok(path) => Some(path.into()),
            Err(e) => {
                tracing::warn!("downloads directory: {e:#}");
                None
            }
        }
    }
    #[cfg(not(target_os = "android"))]
    None
}

/// Android: run (`on`) or stop the keep-alive foreground service; `microphone` is true during a call so
/// recording continues with the screen off. A no-op on desktop.
pub fn set_keep_alive(on: bool, microphone: bool) {
    #[cfg(target_os = "android")]
    {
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
    #[cfg(not(target_os = "android"))]
    let _ = (on, microphone);
}

/// Android: `(top, bottom)` in physical pixels of the system bars and cutout that the window does not
/// already avoid (the keyboard is not counted). `(0, 0)` on desktop and when unknown.
pub fn safe_insets() -> (i32, i32) {
    #[cfg(target_os = "android")]
    {
        let found = jni::with_env(|env, activity| {
            let value = jni::call_bridge(env, activity, "safeInsets", "(Landroid/content/Context;)Ljava/lang/String;", &[])?.l()?;
            Ok(String::from(env.get_string(&::jni::objects::JString::from(value))?))
        });
        if let Ok(text) = found {
            if let Some((top, bottom)) = text.split_once(',') {
                return (top.parse().unwrap_or(0), bottom.parse().unwrap_or(0));
            }
        }
    }
    (0, 0)
}

/// Android: switch the phone to call audio (communication mode, audio focus, loudspeaker) while a call
/// runs and back afterwards. A no-op on desktop.
pub fn set_call_audio(on: bool) {
    #[cfg(target_os = "android")]
    {
        use ::jni::objects::JValue;
        let done = jni::with_env(|env, activity| {
            jni::call_bridge(env, activity, "setCallAudio", "(Landroid/content/Context;Z)V", &[JValue::Bool(on as u8)])?;
            Ok(())
        });
        if let Err(e) = done {
            tracing::warn!("call audio mode: {e:#}");
        }
    }
    #[cfg(not(target_os = "android"))]
    let _ = on;
}

/// Windows timers tick every ~15.6 ms by default, so a 20 ms tokio interval fires late and unevenly (audible as
/// stutter in calls). Ask for 1 ms for the whole process; other systems already have fine timers.
#[cfg(windows)]
pub fn raise_timer_resolution() {
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(ms: u32) -> u32;
    }
    // SAFETY: plain Win32 call without pointers
    unsafe {
        timeBeginPeriod(1);
    }
}

#[cfg(not(windows))]
pub fn raise_timer_resolution() {}
