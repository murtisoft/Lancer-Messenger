//! Desktop implementation of `platform` (Windows, Linux, macOS).

use std::{io, path::{Path, PathBuf}};

use crate::settings::WindowGeometry;

use super::{NotifyChannel, Permission};

thread_local! {
    /// Makes a dialog owned by the main window (UI thread only).
    static DIALOG: std::cell::RefCell<Option<Box<dyn Fn() -> rfd::AsyncFileDialog>>> = const { std::cell::RefCell::new(None) };
}

/// Make `ui` the owner of later file dialogs, so they open over it and stay in front of it.
pub fn set_dialog_parent<C: slint::ComponentHandle + 'static>(ui: &C) {
    use slint::winit_030::WinitWindowAccessor;
    let weak = ui.as_weak();
    let make = move || {
        weak.upgrade()
            .and_then(|ui| ui.window().with_winit_window(|w| rfd::AsyncFileDialog::new().set_parent(w)))
            .unwrap_or_else(rfd::AsyncFileDialog::new)
    };
    DIALOG.with_borrow_mut(|slot| *slot = Some(Box::new(make)));
}

/// File chooser. `images_only` limits it to pictures an avatar can be made from. Returns at once, so the UI keeps
/// running; `done` gets the file on the UI thread, and is not called when the dialog is cancelled.
pub fn pick_file(images_only: bool, done: impl FnOnce(PathBuf) + 'static) {
    let dialog = DIALOG.with_borrow(|make| make.as_ref().map_or_else(rfd::AsyncFileDialog::new, |make| make()));
    let dialog = if images_only { dialog.add_filter("Images", &lancer_core::avatar::INPUT_EXTENSIONS) } else { dialog };
    let picked = dialog.pick_file();
    let shown = slint::spawn_local(async move {
        if let Some(file) = picked.await {
            done(file.path().to_path_buf());
        }
    });
    if let Err(e) = shown {
        tracing::warn!("file picker: {e}");
    }
}

/// Open a file with the OS default program (the caller has already decided that this is safe).
pub fn open_path(path: &Path) -> io::Result<()> {
    open::that_detached(path)
}

/// Open a web address or network path with the OS.
pub fn open_url(target: &str) -> io::Result<()> {
    open::that_detached(target)
}

/// Target of a clicked toast, until `take_open_target` collects it.
static CLICKED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn clicked(target: String) {
    *CLICKED.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(target);
}

/// System notification, on its own thread (D-Bus / OS calls can take a moment). Failures are logged only.
/// `target` (`toast::target_key`, or empty) comes back through `take_open_target` when it is clicked.
/// Desktop has one kind of toast, so the channel makes no difference.
pub fn notify_for(_channel: NotifyChannel, title: &str, body: &str, target: &str) {
    let (title, body, target) = (title.to_string(), body.to_string(), target.to_string());
    std::thread::spawn(move || {
        if let Err(e) = show_toast(&title, &body, target) {
            tracing::debug!("notification failed: {e}");
        }
    });
}

#[cfg(windows)]
fn show_toast(title: &str, body: &str, target: String) -> Result<(), tauri_winrt_notification::Error> {
    use tauri_winrt_notification::Toast;
    Toast::new(toast_app_id().unwrap_or(Toast::POWERSHELL_APP_ID))
        .title(title)
        .text1(body)
        .on_activated(move |_| {
            clicked(target.clone());
            Ok(())
        })
        .show()
}

/// Waits on this thread until the notification is clicked or closed.
#[cfg(not(windows))]
fn show_toast(title: &str, body: &str, target: String) -> Result<(), notify_rust::error::Error> {
    let mut toast = notify_rust::Notification::new();
    toast.appname("Lancer").summary(title).body(body);
    // "default" is the click on the notification itself
    #[cfg(target_os = "linux")]
    toast.action("default", "Open");
    let shown = toast.show()?;
    #[cfg(target_os = "linux")]
    shown.wait_for_action(|action| {
        if action == "default" {
            clicked(target);
        }
    });
    Ok(())
}

/// Windows names a toast after its AppUserModelID, and shows PowerShell for a program without one.
/// Registers ours (once per run, through `reg.exe`); `None` when that fails, which keeps the default.
#[cfg(windows)]
fn toast_app_id() -> Option<&'static str> {
    use std::os::windows::process::CommandExt;
    const ID: &str = "app.lancer.Lancer";
    const NO_WINDOW: u32 = 0x0800_0000;
    static REGISTERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let registered = *REGISTERED.get_or_init(|| {
        let key = format!(r"HKCU\Software\Classes\AppUserModelId\{ID}");
        std::process::Command::new("reg")
            .args(["add", key.as_str(), "/v", "DisplayName", "/t", "REG_SZ", "/d", "Lancer", "/f"])
            .creation_flags(NO_WINDOW)
            .output()
            .is_ok_and(|o| o.status.success())
    });
    registered.then_some(ID)
}

/// The window's place now; `None` while hidden or minimized, or where the OS does not tell (Wayland).
/// While maximized the rectangle of `before` is kept.
pub fn window_geometry<C: slint::ComponentHandle>(ui: &C, before: Option<WindowGeometry>) -> Option<WindowGeometry> {
    use slint::winit_030::WinitWindowAccessor;
    if !ui.window().is_visible() {
        return None;
    }
    ui.window()
        .with_winit_window(|w| {
            if w.is_minimized() == Some(true) {
                return None;
            }
            if w.is_maximized() {
                if let Some(g) = before {
                    return Some(WindowGeometry { maximized: true, ..g });
                }
            }
            let pos = w.outer_position().ok()?;
            let size = w.inner_size();
            Some(WindowGeometry { x: pos.x, y: pos.y, width: size.width, height: size.height, maximized: w.is_maximized() })
        })
        .flatten()
}

/// Put the window back where it was left. Call after `show`; like the icon, this waits for the winit window.
/// A position that is off every screen (a monitor was unplugged) is ignored; the size is still used.
pub fn restore_window<C: slint::ComponentHandle + 'static>(ui: &C, g: WindowGeometry) {
    retry_restore(ui.as_weak(), g, 40);
}

fn retry_restore<C: slint::ComponentHandle + 'static>(weak: slint::Weak<C>, g: WindowGeometry, left: u32) {
    use slint::winit_030::{winit::dpi::{PhysicalPosition, PhysicalSize}, WinitWindowAccessor};
    let Some(ui) = weak.upgrade() else { return };
    let done = ui.window().with_winit_window(|w| {
        // enough of the title bar must be on some screen to grab it
        let reachable = w.available_monitors().any(|m| {
            let (p, s) = (m.position(), m.size());
            i64::from(g.x) + i64::from(g.width) >= i64::from(p.x) + 100
                && i64::from(g.x) <= i64::from(p.x) + i64::from(s.width) - 100
                && i64::from(g.y) >= i64::from(p.y) - 10
                && i64::from(g.y) <= i64::from(p.y) + i64::from(s.height) - 50
        });
        if reachable {
            w.set_outer_position(PhysicalPosition::new(g.x, g.y));
        }
        if g.width > 0 && g.height > 0 {
            let _ = w.request_inner_size(PhysicalSize::new(g.width, g.height));
        }
        if g.maximized {
            w.set_maximized(true);
        }
    });
    if done.is_none() && left > 0 {
        slint::Timer::single_shot(std::time::Duration::from_millis(50), move || retry_restore(weak, g, left - 1));
    }
}

/// Give the window its icon (title bar, Alt-Tab, taskbar). Slint's `icon` property alone does not reach the
/// Windows title bar and taskbar, so the winit window is told directly. Slint creates the winit window only
/// once the event loop runs, so this retries every 50 ms (2 s at most) until the window exists; it is also
/// called whenever the window is shown. On Windows the embedded exe icon (resource 1, see `build.rs`) is
/// used so every size stays sharp; otherwise the application icon from `assets`.
pub fn set_window_icon<C: slint::ComponentHandle + 'static>(ui: &C) {
    retry_window_icon(ui.as_weak(), 40);
}

fn retry_window_icon<C: slint::ComponentHandle + 'static>(weak: slint::Weak<C>, left: u32) {
    let Some(ui) = weak.upgrade() else { return };
    if apply_window_icon(&ui) {
        return;
    }
    if left == 0 {
        tracing::warn!("the window icon could not be set");
        return;
    }
    slint::Timer::single_shot(std::time::Duration::from_millis(50), move || retry_window_icon(weak, left - 1));
}

/// `true` once the icon is set; `false` while the winit window does not exist yet or no icon could be made.
fn apply_window_icon<C: slint::ComponentHandle>(ui: &C) -> bool {
    use slint::winit_030::WinitWindowAccessor;
    ui.window()
        .with_winit_window(|window| {
            #[cfg(windows)]
            {
                use slint::winit_030::winit::{dpi::PhysicalSize, platform::windows::{IconExtWindows, WindowExtWindows}, window::Icon};
                if let (Ok(small), Ok(big)) = (Icon::from_resource(1, Some(PhysicalSize::new(16, 16))), Icon::from_resource(1, None)) {
                    window.set_window_icon(Some(small));
                    window.set_taskbar_icon(Some(big));
                    return true;
                }
            }
            match crate::assets::app_icon_rgba().and_then(|(rgba, w, h)| slint::winit_030::winit::window::Icon::from_rgba(rgba, w, h).ok()) {
                Some(icon) => {
                    window.set_window_icon(Some(icon));
                    true
                }
                None => false,
            }
        })
        .unwrap_or(false)
}

/// Desktop pickers answer through `pick_file`, so nothing is ever waiting here.
pub fn take_picked() -> Option<(bool, PathBuf)> {
    None
}

/// The clicked toast's target (empty when it had no chat).
pub fn take_open_target() -> Option<String> {
    CLICKED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
}

// The rest only matters on Android.

#[allow(dead_code)]
pub fn take_back() -> bool {
    false
}

#[allow(dead_code)]
pub fn back_at_top() {}

#[allow(dead_code)]
pub fn vibrate() {}

/// Desktop: `false` while minimized, which Slint still calls visible. (A hidden window says so itself;
/// Wayland does not tell, so it counts as in front there.)
pub fn app_in_foreground<C: slint::ComponentHandle>(ui: &C) -> bool {
    use slint::winit_030::WinitWindowAccessor;
    ui.window().with_winit_window(|w| w.is_minimized() != Some(true)).unwrap_or(true)
}

pub fn request_permission(_permission: Permission) {}

pub fn acquire_multicast_lock() {}

/// `None`: received files go to `<data dir>/downloads`.
pub fn downloads_dir() -> Option<PathBuf> {
    None
}

pub fn set_keep_alive(_on: bool, _microphone: bool) {}

pub fn set_notification_labels(_messages: &str, _calls: &str, _background: &str, _running: &str) {}

pub fn safe_insets() -> (i32, i32) {
    (0, 0)
}

/// Windows timers tick every ~15.6 ms by default, so a 20 ms tokio interval fires late and unevenly (audible as
/// stutter in calls). Ask for 1 ms only while a call runs, as it costs power; other systems already have fine timers.
#[cfg(windows)]
pub fn set_call_audio(on: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(ms: u32) -> u32;
        fn timeEndPeriod(ms: u32) -> u32;
    }
    // every begin needs exactly one end, however often this is called
    static RAISED: AtomicBool = AtomicBool::new(false);
    if RAISED.swap(on, Ordering::SeqCst) == on {
        return;
    }
    // SAFETY: plain Win32 calls without pointers
    unsafe {
        if on {
            timeBeginPeriod(1);
        } else {
            timeEndPeriod(1);
        }
    }
}

#[cfg(not(windows))]
pub fn set_call_audio(_on: bool) {}
