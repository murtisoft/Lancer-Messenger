//! Desktop tray icon (not built for Android). Closing or minimizing the window hides it to the
//! tray. A left click on the icon brings the window forward (never hides it); the menu ("Show/Hide",
//! "Exit") opens on right click. Linux trays report no clicks, so there only the menu works.

use std::time::Duration;

use anyhow::{Context, Result};
use slint::{CloseRequestResponse, ComponentHandle, Timer, TimerMode};
use tray_icon::{
    menu::{Menu, MenuEvent, MenuItem},
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};

use crate::{assets, MainWindow, Pane};

const ID_TOGGLE: &str = "toggle";
const ID_EXIT: &str = "exit";

/// Keeps the tray alive; dropping it removes the icon.
pub struct Tray {
    _timer: Timer,
    #[cfg(not(target_os = "linux"))]
    _icon: TrayIcon,
}

/// The tray icon: the application icon (embedded WebP, see `assets.rs`).
fn tray_icon_image() -> Result<Icon> {
    let (rgba, w, h) = assets::app_icon_rgba().context("the application icon could not be decoded")?;
    Ok(Icon::from_rgba(rgba, w, h)?)
}

fn build_tray() -> Result<TrayIcon> {
    let menu = Menu::new();
    menu.append(&MenuItem::with_id(ID_TOGGLE, "Show/Hide", true, None))?;
    menu.append(&MenuItem::with_id(ID_EXIT, "Exit", true, None))?;
    let icon = tray_icon_image()?;
    Ok(TrayIconBuilder::new().with_menu(Box::new(menu)).with_menu_on_left_click(false).with_tooltip("Lancer").with_icon(icon).build()?)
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
            Ok(_tray) => {
                let _ = tx.send(Ok(()));
                gtk::main(); // keeps `_tray` alive
            }
            Err(e) => {
                let _ = tx.send(Err(format!("{e:#}")));
            }
        }
    })?;
    rx.recv().context("tray thread died")?.map_err(anyhow::Error::msg)
}

#[cfg(not(target_os = "linux"))]
fn start() -> Result<TrayIcon> {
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
    let icon = start().context("could not create the tray icon")?;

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
        assert!(tray_icon_image().is_ok());
    }
}
