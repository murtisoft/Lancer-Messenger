//! Internal graphics are lossless WebP, embedded with `include_bytes!`. Slint cannot load WebP from
//! `@image-url`, so they are decoded here (pure Rust, `image` with the `webp` feature) and handed to
//! the `Icons` global at startup. A graphic that fails to decode leaves its property empty (no icon,
//! a warning in the log) instead of stopping the program.

use image::{ImageFormat, RgbaImage};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use crate::emoji::{icons, render, tint, to_slint};
use crate::toggle::{self, Activity};
use crate::{Icons, MainWindow};

/// Size (logical px, square) of the emoji icons: the sidebar toggles and settings button, and the
/// chat buttons. `Icons.size-small` / `size-large` carry the same numbers to the Slint buttons.
const ICON_SIZE_SMALL: f32 = 18.0;
const ICON_SIZE_LARGE: f32 = 20.0;
/// The 📄 of a file card (a file without a preview).
const ICON_SIZE_FILE: f32 = 50.0;
/// How strongly the "on" toggles lean towards the accent colour (0..1).
const TOGGLE_TINT: f32 = 0.35;
/// Opacity of greyscale (disabled) button icons.
const DISABLED_FADE: f32 = 0.5;
/// Opacity of the greyscale icon of a toggle that is switched off (with the red slash).
const OFF_FADE: f32 = 0.8;

/// The application icon (window and tray): 64x64, accent-coloured rounded square with a white L.
const APP: &[u8] = include_bytes!("../../resources/icons/app.webp");

/// Decode WebP bytes into a Slint image (straight alpha). `None` for bytes that are not WebP.
pub fn decode(bytes: &[u8]) -> Option<Image> {
    let rgba = decode_rgba(bytes)?;
    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height());
    Some(Image::from_rgba8(buffer))
}

fn decode_rgba(bytes: &[u8]) -> Option<RgbaImage> {
    Some(image::load_from_memory_with_format(bytes, ImageFormat::WebP).ok()?.to_rgba8())
}

/// Pixels (straight RGBA), width and height of the application icon, for the tray. `None` if it cannot be decoded.
pub fn app_icon_rgba() -> Option<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory_with_format(APP, ImageFormat::WebP).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Some((img.into_raw(), w, h))
}

/// Fill the `Icons` global. Call once, before the window is shown.
pub fn install(ui: &MainWindow) {
    let icons = ui.global::<Icons>();
    let load = |name: &str, bytes: &[u8]| {
        decode(bytes).unwrap_or_else(|| {
            tracing::warn!("icon {name}.webp could not be decoded");
            Image::default()
        })
    };
    icons.set_app(load("app", APP));
    icons.on_toggle_state(|off, call_active, settings_open, testing| {
        toggle::state(off, Activity { call_active, settings_open, testing }).code()
    });
    icons.on_toggle_next(|off, call_active, settings_open, testing| {
        toggle::clicked(off, Activity { call_active, settings_open, testing }).unwrap_or(off)
    });
    // Text glyphs: need no font handling, so they are always set.
    icons.set_fallback_nudge(icons::button::NUDGE.into());
    icons.set_fallback_call_voice(icons::button::CALL_VOICE.into());
    icons.set_fallback_call_video(icons::button::CALL_VIDEO.into());
    icons.set_fallback_attach(icons::button::ATTACH.into());
    icons.set_fallback_drawer(icons::button::DRAWER.into());
    icons.set_glyph_file(icons::misc::FILE.into());
    icons.set_glyph_delivered(icons::status::DELIVERED.into());
    icons.set_glyph_read(icons::status::READ.into());
    icons.set_glyph_failed(icons::status::FAILED.into());
    icons.set_glyph_unknown(icons::status::UNKNOWN.into());
    icons.set_glyph_check(icons::symbol::CHECK.into());
    icons.set_glyph_mixed(icons::symbol::MIXED.into());
    icons.set_glyph_close(icons::symbol::CLOSE.into());
    icons.set_glyph_send(icons::symbol::SEND.into());
    icons.set_glyph_expanded(icons::symbol::EXPANDED.into());
    icons.set_glyph_collapsed(icons::symbol::COLLAPSED.into());
    let quick: Vec<SharedString> = icons::QUICK.iter().map(|e| (*e).into()).collect();
    icons.set_quick_emojis(ModelRc::new(VecModel::from(quick)));
}

/// One emoji as a centred `size` x `size` icon, also trying it with the emoji presentation selector.
fn emoji_bitmap(emoji: &str, size: u32) -> Option<RgbaImage> {
    render::render_icon(emoji, size).or_else(|| render::render_icon(&format!("{emoji}\u{FE0F}"), size))
}

/// Fill the emoji icons of the `Icons` global for the window's current scale (call again when the
/// scale changes). The toggles are tinted here: light blue (on) and grey with a red slash (off).
/// Without an emoji font the icons stay empty and the UI shows text glyphs instead.
pub fn install_emoji(ui: &MainWindow) {
    let icons = ui.global::<Icons>();
    icons.set_size_small(ICON_SIZE_SMALL);
    icons.set_size_large(ICON_SIZE_LARGE);
    icons.set_size_file(ICON_SIZE_FILE);
    let scale = ui.window().scale_factor();
    let small = (ICON_SIZE_SMALL * scale).round().max(1.0) as u32;
    let large = (ICON_SIZE_LARGE * scale).round().max(1.0) as u32;
    let drawn = |emoji: &str, size: u32| emoji_bitmap(emoji, size);
    let image = |img: Option<RgbaImage>| img.as_ref().map(to_slint).unwrap_or_default();
    // on: bluer, not darker; off: faded grey with a red slash; disabled: faded grey, no slash
    let toggle = |emoji: &str| {
        let Some(base) = drawn(emoji, small) else { return (Image::default(), Image::default(), Image::default()) };
        let (mut on, mut off, mut disabled) = (base.clone(), base.clone(), base);
        tint::lightly_blue(&mut on, TOGGLE_TINT);
        tint::grey_with_red_slash(&mut off, OFF_FADE);
        tint::greyscale_faded(&mut disabled, DISABLED_FADE);
        (to_slint(&on), to_slint(&off), to_slint(&disabled))
    };
    let (on, off, disabled) = toggle(icons::toggle::MIC);
    icons.set_mic_on(on);
    icons.set_mic_off(off);
    icons.set_mic_disabled(disabled);
    let (on, off, disabled) = toggle(icons::toggle::SPEAKER);
    icons.set_speaker_on(on);
    icons.set_speaker_off(off);
    icons.set_speaker_disabled(disabled);
    let (on, off, disabled) = toggle(icons::toggle::CAMERA);
    icons.set_camera_on(on);
    icons.set_camera_off(off);
    icons.set_camera_disabled(disabled);
    icons.set_settings(image(drawn(icons::button::SETTINGS, small)));
    icons.set_file(image(drawn(icons::misc::FILE, (ICON_SIZE_FILE * scale).round().max(1.0) as u32)));
    // Enabled / disabled pairs: the disabled one is greyscale, faded; `blue` tints the enabled one.
    let pair = |emoji: &str, size: u32, blue: bool| {
        let Some(base) = drawn(emoji, size) else { return (Image::default(), Image::default()) };
        let (mut on, mut off) = (base.clone(), base);
        if blue {
            tint::lightly_blue(&mut on, TOGGLE_TINT);
        }
        tint::greyscale_faded(&mut off, DISABLED_FADE);
        (to_slint(&on), to_slint(&off))
    };
    let (on, off) = pair(icons::button::NUDGE, large, false);
    icons.set_nudge(on);
    icons.set_nudge_off(off);
    let (on, off) = pair(icons::button::CALL_VOICE, large, false);
    icons.set_call_voice(on);
    icons.set_call_voice_off(off);
    let (on, off) = pair(icons::button::CALL_VIDEO, large, false);
    icons.set_call_video(on);
    icons.set_call_video_off(off);
    let (on, off) = pair(icons::button::ATTACH, large, true);
    icons.set_attach(on);
    icons.set_attach_off(off);
    let (on, off) = pair(icons::button::DRAWER, large, false);
    icons.set_drawer(on);
    icons.set_drawer_off(off);
    let (on, off) = pair(icons::symbol::SEND, small, false);
    icons.set_send(on);
    icons.set_send_off(off);
    icons.set_autoscroll(image(drawn(icons::button::AUTOSCROLL, large)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_icon_is_a_64_square_with_transparent_corners_and_an_opaque_centre() {
        let (px, w, h) = app_icon_rgba().expect("decodes");
        assert_eq!((w, h), (64, 64));
        assert_eq!(px.len(), 64 * 64 * 4);
        let at = |x: usize, y: usize| &px[(y * 64 + x) * 4..][..4];
        assert_eq!(at(0, 0)[3], 0);
        assert_eq!(at(63, 63)[3], 0);
        assert_eq!(at(32, 32)[3], 255);
        assert_eq!(at(25, 30), &[255, 255, 255, 255], "the white L");
    }

    #[test]
    fn every_embedded_graphic_decodes() {
        let img = decode(APP).expect("the app icon decodes");
        assert!(img.size().width > 0 && img.size().height > 0);
        assert!(decode(b"not a webp").is_none());
    }
}
