//! What differs per OS, behind one API: `pick_file`, `open_path`, `show_in_folder`, `open_url`, `notify_for`.
//! Desktop lives in `desktop.rs`, Android in `android/mod.rs`; what both share is here.
//! The safety rules (a program is never run by a click) stay in `file_open` and `links`; this layer only
//! does what it is told.

mod autostart;
pub use autostart::*;

#[cfg(not(target_os = "android"))]
mod desktop;
#[cfg(not(target_os = "android"))]
pub use desktop::*;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub use android::*;

/// Notification channels on Android (Messages, Calls); desktop has one kind of toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyChannel {
    Messages,
    Calls,
}

/// Android: remove the message notification of the chat with this `toast::target_key`. A no-op on desktop,
/// whose toasts leave by themselves.
pub fn clear_notification(target: &str) {
    #[cfg(target_os = "android")]
    if let Err(e) = android::jni::call_with_string("clearNotification", target) {
        tracing::debug!("clearing a notification: {e:#}");
    }
    #[cfg(not(target_os = "android"))]
    let _ = target;
}

/// Android: the translated text of the running notification's "Close" button. A no-op on desktop.
pub fn set_close_label(label: &str) {
    #[cfg(target_os = "android")]
    if let Err(e) = android::jni::call_with_string("setCloseLabel", label) {
        tracing::warn!("notification labels: {e:#}");
    }
    #[cfg(not(target_os = "android"))]
    let _ = label;
}

/// Android: the translated text of the bubble shown on quitting from the notification. A no-op on desktop.
pub fn set_stopped_label(label: &str) {
    #[cfg(target_os = "android")]
    if let Err(e) = android::jni::call_with_string("setStoppedLabel", label) {
        tracing::warn!("notification labels: {e:#}");
    }
    #[cfg(not(target_os = "android"))]
    let _ = label;
}

/// Android: the translated text of the bubble shown on a first Back at the top. A no-op on desktop.
pub fn set_again_label(label: &str) {
    #[cfg(target_os = "android")]
    if let Err(e) = android::jni::call_with_string("setAgainLabel", label) {
        tracing::warn!("notification labels: {e:#}");
    }
    #[cfg(not(target_os = "android"))]
    let _ = label;
}

/// Runtime permissions Android asks for; desktop needs none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Notifications,
    Microphone,
}
