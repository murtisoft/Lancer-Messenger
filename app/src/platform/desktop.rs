//! Desktop implementation of `platform` (Windows, Linux, macOS).

use std::{io, path::{Path, PathBuf}};

use crate::settings::WindowGeometry;

thread_local! {
    /// Makes a dialog owned by the main window (UI thread only).
    static DIALOG: std::cell::RefCell<Option<Box<dyn Fn() -> rfd::FileDialog>>> = const { std::cell::RefCell::new(None) };
}

/// Make `ui` the owner of later file dialogs, so they open over it and stay in front of it.
pub fn set_dialog_parent<C: slint::ComponentHandle + 'static>(ui: &C) {
    use slint::winit_030::WinitWindowAccessor;
    let weak = ui.as_weak();
    let make = move || {
        weak.upgrade()
            .and_then(|ui| ui.window().with_winit_window(|w| rfd::FileDialog::new().set_parent(w)))
            .unwrap_or_else(rfd::FileDialog::new)
    };
    DIALOG.with_borrow_mut(|slot| *slot = Some(Box::new(make)));
}

/// File chooser. `images_only` limits it to png/jpg/jpeg (avatar). `None` when cancelled.
pub fn pick_file(images_only: bool) -> Option<PathBuf> {
    let dialog = DIALOG.with_borrow(|make| make.as_ref().map_or_else(rfd::FileDialog::new, |make| make()));
    let dialog = if images_only { dialog.add_filter("Images", &["png", "jpg", "jpeg"]) } else { dialog };
    dialog.pick_file()
}

/// Open a file with the OS default program (the caller has already decided that this is safe).
pub fn open_path(path: &Path) -> io::Result<()> {
    open::that_detached(path)
}

/// Open a web address or network path with the OS.
pub fn open_url(target: &str) -> io::Result<()> {
    open::that_detached(target)
}

/// System notification without blocking the UI (D-Bus / OS calls can take a moment). Failures are logged only.
pub fn notify(title: &str, body: &str) {
    let (title, body) = (title.to_string(), body.to_string());
    std::thread::spawn(move || {
        if let Err(e) = notify_rust::Notification::new().appname("Lancer").summary(&title).body(&body).show() {
            tracing::debug!("notification failed: {e}");
        }
    });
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
