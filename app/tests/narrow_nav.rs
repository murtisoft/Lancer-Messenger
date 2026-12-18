//! The Escape key (Android's back key) in `MainWindow`: on a window under 600px wide it goes from the open
//! chat back to the chat list; a page (settings, new group chat, invite) closes back to the chat, on any width.
//! Headless: software renderer, no display needed.

use std::rc::Rc;

use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        Key, Platform, WindowAdapter, WindowEvent,
    },
    ComponentHandle, PhysicalSize, PlatformError, SharedString,
};

slint::include_modules!();

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

fn press_escape(ui: &MainWindow) {
    let text: SharedString = Key::Escape.into();
    ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window().dispatch_event(WindowEvent::KeyReleased { text });
}

/// One test function: the platform can be set once per process and the UI lives on this thread.
#[test]
fn back_key_returns_to_the_list_only_on_a_narrow_window() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();

    // phone width: the list shows first, the back key leaves a page
    window.set_size(PhysicalSize::new(400, 800));
    let narrow = MainWindow::new().unwrap();
    narrow.show().unwrap();
    assert!(!narrow.get_show_chat(), "starts on the list");
    narrow.set_show_chat(true);
    press_escape(&narrow);
    assert!(!narrow.get_show_chat(), "Escape goes back to the list");
    press_escape(&narrow);
    assert!(!narrow.get_show_chat(), "and stays there");
    // a page is open on top of the chat: the first Escape goes to the list, the page stays open
    narrow.set_show_chat(true);
    narrow.set_pane(Pane::Settings);
    press_escape(&narrow);
    assert!(!narrow.get_show_chat(), "the list comes first");
    assert_eq!(narrow.get_pane(), Pane::Settings, "the page itself is left alone");
    narrow.hide().unwrap();

    // desktop width: both panes are visible, Escape leaves `show-chat` alone
    window.set_size(PhysicalSize::new(960, 640));
    let wide = MainWindow::new().unwrap();
    wide.show().unwrap();
    wide.set_show_chat(true);
    press_escape(&wide);
    assert!(wide.get_show_chat(), "no back navigation on a wide window");

    // a page closes back to the chat
    wide.set_pane(Pane::Settings);
    press_escape(&wide);
    assert_eq!(wide.get_pane(), Pane::Chat, "Escape closes the settings page");
    press_escape(&wide);
    assert_eq!(wide.get_pane(), Pane::Chat, "and does nothing more");
}
