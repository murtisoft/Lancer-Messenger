//! Desktop tray icon (not built for Android). Closing or minimizing the window hides it to the
//! tray. A left click on the icon brings the window forward (never hides it); the menu ("Show/Hide",
//! "Exit") opens on right click. Linux trays report no clicks, so there only the menu works.

use std::{
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context, Result};
use slint::{CloseRequestResponse, ComponentHandle, Timer, TimerMode};
use tray_icon::{
    menu::{Menu, MenuEvent, MenuItem},
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};

use crate::{assets, i18n::tr, MainWindow, Pane};

const ID_TOGGLE: &str = "toggle";
const ID_EXIT: &str = "exit";

/// Keeps the tray alive; dropping it removes the icon.
pub struct Tray {
    _timer: Timer,
    #[cfg(not(target_os = "linux"))]
    _icon: Rc<TrayIcon>,
}

/// Unread messages exist: the tray icon carries a red dot (set from the UI thread, read where the icon lives).
static UNREAD: AtomicBool = AtomicBool::new(false);

pub fn set_unread(on: bool) {
    UNREAD.store(on, Ordering::Relaxed);
}

/// What the tray shows now, kept where the icon lives.
struct Shown {
    unread: bool,
    /// The menu items, in the order of `menu_labels`.
    items: [MenuItem; 2],
    labels: [String; 2],
}

/// The menu texts in the language in use.
fn menu_labels() -> [String; 2] {
    [tr("Show/Hide"), tr("Exit")]
}

/// Swap the icon when `UNREAD` changed, and the menu texts when the language did.
fn sync(tray: &TrayIcon, shown: &mut Shown) {
    let want = UNREAD.load(Ordering::Relaxed);
    if want != shown.unread {
        if let Ok(icon) = tray_icon_image(want) {
            let _ = tray.set_icon(Some(icon));
            shown.unread = want;
        }
    }
    let labels = menu_labels();
    if labels != shown.labels {
        for (item, label) in shown.items.iter().zip(&labels) {
            item.set_text(label);
        }
        shown.labels = labels;
    }
}

/// The tray icon: the application icon (embedded WebP, see `assets.rs`), with a red dot at the top right
/// while there are unread messages.
fn tray_icon_image(unread: bool) -> Result<Icon> {
    let (mut rgba, w, h) = assets::app_icon_rgba().context("the application icon could not be decoded")?;
    if unread {
        draw_dot(&mut rgba, w as usize, h as usize);
    }
    Ok(Icon::from_rgba(rgba, w, h)?)
}

/// A red dot in the top right corner, a fifth of the width in radius, with a smooth edge. Nothing about the
/// icon's own colours or layout is assumed: the dot is painted over whatever is there.
fn draw_dot(rgba: &mut [u8], w: usize, h: usize) {
    const RED: [f32; 3] = [229.0, 57.0, 53.0];
    let r = w as f32 * 0.2;
    let margin = w as f32 / 32.0;
    let (cx, cy) = (w as f32 - r - margin, r + margin);
    for y in 0..h.min((cy + r + 2.0) as usize) {
        for x in (cx - r - 2.0).max(0.0) as usize..w {
            let dist = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            let a = (r + 0.5 - dist).clamp(0.0, 1.0); // coverage of the dot in this pixel
            if a == 0.0 {
                continue;
            }
            let px = &mut rgba[(y * w + x) * 4..][..4];
            let below = px[3] as f32 / 255.0;
            let out = a + below * (1.0 - a);
            for c in 0..3 {
                px[c] = ((RED[c] * a + px[c] as f32 * below * (1.0 - a)) / out).round() as u8;
            }
            px[3] = (out * 255.0).round() as u8;
        }
    }
}

fn build_tray() -> Result<(TrayIcon, Shown)> {
    let menu = Menu::new();
    let labels = menu_labels();
    let items = [MenuItem::with_id(ID_TOGGLE, &labels[0], true, None), MenuItem::with_id(ID_EXIT, &labels[1], true, None)];
    for item in &items {
        menu.append(item)?;
    }
    let icon = tray_icon_image(false)?;
    let tray = TrayIconBuilder::new().with_menu(Box::new(menu)).with_menu_on_left_click(false).with_tooltip("Lancer").with_icon(icon).build()?;
    Ok((tray, Shown { unread: false, items, labels }))
}

/// Linux: the tray needs a GTK main loop, which Slint does not run, so give it its own thread.
#[cfg(target_os = "linux")]
fn start() -> Result<()> {
    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
    std::thread::Builder::new().name("tray".into()).spawn(move || {
        if let Err(e) = gtk::init() {
            let _ = tx.send(Err(format!("gtk init failed: {e}")));
            return;
        }
        match build_tray() {
            Ok((tray, mut shown)) => {
                let _ = tx.send(Ok(()));
                // the icon lives on this thread: look for changes of what it shows from here
                gtk::glib::timeout_add_local(Duration::from_millis(300), move || {
                    sync(&tray, &mut shown); // the closure also keeps `tray` alive
                    gtk::glib::ControlFlow::Continue
                });
                gtk::main();
            }
            Err(e) => {
                let _ = tx.send(Err(format!("{e:#}")));
            }
        }
    })?;
    rx.recv().context("tray thread died")?.map_err(anyhow::Error::msg)
}

#[cfg(not(target_os = "linux"))]
fn start() -> Result<(TrayIcon, Shown)> {
    build_tray()
}

/// Hide to the tray. The Settings page closes first: its microphone test and camera preview run only
/// while that page is open, so they stop (and release the devices) with the window.
fn hide_window(ui: &MainWindow) {
    if ui.get_pane() == Pane::Settings {
        ui.set_pane(Pane::Chat);
    }
    let _ = ui.hide();
}

fn toggle(ui: &MainWindow) {
    if ui.window().is_visible() {
        hide_window(ui);
    } else {
        ui.window().set_minimized(false);
        let _ = ui.show();
        crate::platform::set_window_icon(ui);
    }
}

/// Left click on the icon: show, restore and focus the window.
fn bring_forward(ui: &MainWindow) {
    use slint::winit_030::WinitWindowAccessor;
    if !ui.window().is_visible() {
        let _ = ui.show();
        crate::platform::set_window_icon(ui);
    }
    ui.window().set_minimized(false);
    ui.window().with_winit_window(|w| w.focus_window());
}

/// Bring the window to the front for a second instance's request: unhide it, restore it if
/// minimized and, when it was already on screen, show it again so the window manager raises and
/// focuses it (Slint has no direct raise call; a second launch is user-initiated, so focus is
/// normally granted).
pub fn show_window(ui: &MainWindow) {
    let was_visible = ui.window().is_visible();
    ui.window().set_minimized(false);
    if was_visible {
        let _ = ui.hide();
    }
    let _ = ui.show();
    crate::platform::set_window_icon(ui);
}

/// Create the tray and hook window close/minimize. On error nothing is changed: the caller keeps
/// the normal "close = quit" behaviour.
pub fn install(ui: &MainWindow) -> Result<Tray> {
    #[cfg(target_os = "linux")]
    start().context("could not create the tray icon")?;
    #[cfg(not(target_os = "linux"))]
    let (icon, mut shown) = start().context("could not create the tray icon")?;
    #[cfg(not(target_os = "linux"))]
    let icon = Rc::new(icon);
    #[cfg(not(target_os = "linux"))]
    let tray_icon = icon.clone();

    let weak = ui.as_weak();
    ui.window().on_close_requested({
        let weak = weak.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                hide_window(&ui);
            }
            CloseRequestResponse::KeepWindowShown
        }
    });

    // Tray events arrive on global channels; poll them (and the minimized state) from the UI thread.
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(150), move || {
        let Some(ui) = weak.upgrade() else { return };
        #[cfg(not(target_os = "linux"))]
        sync(&tray_icon, &mut shown);
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            match ev.id.0.as_str() {
                ID_TOGGLE => toggle(&ui),
                ID_EXIT => {
                    let _ = slint::quit_event_loop();
                }
                _ => {}
            }
        }
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                bring_forward(&ui);
            }
        }
        if ui.window().is_visible() && ui.window().is_minimized() {
            ui.window().set_minimized(false);
            hide_window(&ui);
        }
    });

    Ok(Tray {
        _timer: timer,
        #[cfg(not(target_os = "linux"))]
        _icon: icon,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tray_accepts_the_application_icon() {
        assert!(tray_icon_image(false).is_ok());
        assert!(tray_icon_image(true).is_ok());
    }

    #[test]
    fn the_dot_is_red_at_the_top_right_and_touches_nothing_else() {
        let (plain, w, h) = assets::app_icon_rgba().expect("decodes");
        let (w, h) = (w as usize, h as usize);
        let mut dotted = plain.clone();
        draw_dot(&mut dotted, w, h);
        let at = |px: &[u8], x: usize, y: usize| px[(y * w + x) * 4..][..4].to_vec();
        assert_eq!(at(&dotted, w - 13, 14), [229, 57, 53, 255], "the middle of the dot");
        assert_eq!(at(&dotted, 25, 30), at(&plain, 25, 30), "the white L is untouched");
        assert_eq!(at(&dotted, 0, h - 1), at(&plain, 0, h - 1), "the far corner is untouched");
        let changed = (0..w * h).filter(|i| dotted[i * 4..][..4] != plain[i * 4..][..4]).count();
        assert!(changed > 0 && changed < w * h / 6, "{changed} pixels changed");
    }
}
