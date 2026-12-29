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

/// Runtime permissions Android asks for; desktop needs none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Notifications,
    Microphone,
}
