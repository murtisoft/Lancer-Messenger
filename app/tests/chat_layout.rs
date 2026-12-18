//! The chat log asks Rust for a layout as wide as the list: the whole window when narrow, less the
//! sidebar when wide. Headless: software renderer, no display needed.

use std::{cell::Cell, rc::Rc};

use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel},
        Platform, WindowAdapter,
    },
    ComponentHandle, PhysicalSize, PlatformError,
};

slint::include_modules!();

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

/// Resize, then draw until the `changed width` handlers have taken effect (drawing is what makes
/// Slint evaluate the layout binding).
fn draw_at(window: &MinimalSoftwareWindow, w: u32, h: u32) {
    window.set_size(PhysicalSize::new(w, h));
    let mut buffer = vec![Rgb565Pixel::default(); (w * h) as usize];
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|renderer| {
            renderer.render(buffer.as_mut_slice(), w as usize);
        });
    }
}

/// One test function: the platform can be set once per process.
#[test]
fn the_chat_log_is_laid_out_at_the_list_width() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    window.set_size(PhysicalSize::new(400, 800));

    let ui = MainWindow::new().unwrap();
    let width = Rc::new(Cell::new(0.0));
    let seen = width.clone();
    ui.global::<ChatLayout>().on_layout(move |_, width, _, _| {
        seen.set(width);
        ChatPlaces::default()
    });
    ui.show().unwrap();
    ui.set_show_chat(true);

    draw_at(&window, 400, 800);
    let narrow = width.get();
    assert!(narrow > 300.0 && narrow <= 400.0, "narrow: {narrow}");
    draw_at(&window, 960, 640);
    let wide = width.get();
    assert!(wide > 300.0 && wide < 860.0, "wide: {wide}");
}
