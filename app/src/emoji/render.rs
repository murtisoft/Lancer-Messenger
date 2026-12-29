//! One emoji cluster -> RGBA bitmap, via `cosmic-text` (fontdb finds the font, swash draws COLR /
//! CBDT / sbix glyphs). The font system is not `Send`, so the renderer lives per thread (the UI one).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use cosmic_text::fontdb::Source;
use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache};
use image::{imageops, Rgba, RgbaImage};

const MIN_PX: u32 = 8;
const MAX_PX: u32 = 256;
const CACHE_LIMIT: usize = 512;

/// Emoji font families, first installed one wins.
pub fn emoji_families() -> &'static [&'static str] {
    if cfg!(target_os = "windows") {
        &["Segoe UI Emoji", "Noto Color Emoji"]
    } else if cfg!(target_os = "macos") {
        &["Apple Color Emoji", "Noto Color Emoji"]
    } else {
        &["Noto Color Emoji", "Twemoji Mozilla", "Segoe UI Emoji"]
    }
}

/// Samsung phones: their own emoji font, preferred because the system Noto one draws blank (likely
/// COLRv1, which swash cannot paint). Found by file name; the family name is read from the font.
fn samsung_family(fonts: &FontSystem) -> Option<&'static str> {
    static NAME: OnceLock<Option<String>> = OnceLock::new();
    if !cfg!(target_os = "android") {
        return None;
    }
    NAME.get_or_init(|| {
        fonts
            .db()
            .faces()
            .find(|face| matches!(&face.source, Source::File(p) if p.ends_with("SamsungColorEmoji.ttf")))
            .and_then(|face| face.families.first().map(|(name, _)| name.clone()))
    })
    .as_deref()
}

pub struct Renderer {
    pub(super) fonts: FontSystem,
    pub(super) swash: SwashCache,
    pub(super) family: Option<&'static str>,
    cache: HashMap<(String, u32), Option<RgbaImage>>,
}

impl Renderer {
    pub fn new() -> Self {
        let mut fonts = FontSystem::new();
        // fontdb finds no system fonts on Android, and cosmic-text panics when it has none.
        if cfg!(target_os = "android") {
            let db = fonts.db_mut();
            db.load_fonts_dir("/system/fonts");
            db.set_sans_serif_family("Roboto");
        }
        let family = samsung_family(&fonts).or_else(|| {
            emoji_families().iter().copied().find(|f| {
                fonts.db().faces().any(|face| face.families.iter().any(|(name, _)| name == f))
            })
        });
        Self { fonts, swash: SwashCache::new(), family, cache: HashMap::new() }
    }

    /// False when no emoji font is installed; every `render` then returns `None`.
    #[cfg(test)]
    pub fn has_font(&self) -> bool {
        self.family.is_some()
    }

    /// The cluster at font size `px`, tightly sized to its line box; `None` without a font, for an
    /// empty cluster, or when the font has no glyph for it (notdef box) or it draws nothing.
    pub fn render(&mut self, cluster: &str, px: u32) -> Option<RgbaImage> {
        let family = self.family?;
        if cluster.is_empty() {
            return None;
        }
        let px = px.clamp(MIN_PX, MAX_PX);
        let key = (cluster.to_owned(), px);
        if let Some(hit) = self.cache.get(&key) {
            return hit.clone();
        }
        let img = self.draw(family, cluster, px);
        if self.cache.len() >= CACHE_LIMIT {
            self.cache.clear();
        }
        self.cache.insert(key, img.clone());
        img
    }

    /// True when the font has a glyph for `cluster`. Shapes only, so it is cheap enough to run
    /// over a whole picker category.
    pub fn supports(&mut self, cluster: &str) -> bool {
        let Some(family) = self.family else { return false };
        let mut buf = Buffer::new(&mut self.fonts, Metrics::new(16.0, 20.0));
        buf.set_size(&mut self.fonts, None, None);
        buf.set_text(&mut self.fonts, cluster, &Attrs::new().family(Family::Name(family)), Shaping::Advanced);
        buf.shape_until_scroll(&mut self.fonts, true);
        let ok = buf.layout_runs().all(|run| run.glyphs.iter().all(|g| g.glyph_id != 0));
        ok
    }

    fn draw(&mut self, family: &str, cluster: &str, px: u32) -> Option<RgbaImage> {
        let size = px as f32;
        let mut buf = Buffer::new(&mut self.fonts, Metrics::new(size, size * 1.2));
        buf.set_size(&mut self.fonts, None, None);
        buf.set_text(&mut self.fonts, cluster, &Attrs::new().family(Family::Name(family)), Shaping::Advanced);
        buf.shape_until_scroll(&mut self.fonts, true);

        let (mut width, mut height) = (0.0f32, 0.0f32);
        for run in buf.layout_runs() {
            if run.glyphs.iter().any(|g| g.glyph_id == 0) {
                return None;
            }
            width = width.max(run.line_w);
            height = height.max(run.line_height);
        }
        let (w, h) = (width.ceil() as u32, height.ceil() as u32);
        if w == 0 || h == 0 {
            return None;
        }
        let mut img = RgbaImage::new(w, h);
        paint(self, &mut buf, Color::rgb(255, 255, 255), &mut img).then_some(img)
    }
}

/// Draw a shaped `buf` in `color` onto `img` (clipped to it); true when at least one pixel was drawn.
pub(super) fn paint(r: &mut Renderer, buf: &mut Buffer, color: Color, img: &mut RgbaImage) -> bool {
    paint_band(r, buf, color, img, 0)
}

/// `paint` for the part of `buf` that starts `top` pixels down: one tile of a tall text.
pub(super) fn paint_band(r: &mut Renderer, buf: &mut Buffer, color: Color, img: &mut RgbaImage, top: u32) -> bool {
    let (w, h) = (img.width() as i32, img.height() as i32);
    let mut drawn = false;
    buf.draw(&mut r.fonts, &mut r.swash, color, |x, y, rw, rh, c| {
        if c.a() == 0 {
            return;
        }
        let y = y - top as i32;
        for yy in y.max(0)..(y + rh as i32).min(h) {
            for xx in x.max(0)..(x + rw as i32).min(w) {
                over(img.get_pixel_mut(xx as u32, yy as u32), c);
                drawn = true;
            }
        }
    });
    drawn
}

/// Source-over of `c` onto a straight-alpha pixel.
fn over(dst: &mut Rgba<u8>, c: Color) {
    let sa = c.a() as f32 / 255.0;
    let da = dst.0[3] as f32 / 255.0;
    let oa = sa + da * (1.0 - sa);
    if oa <= 0.0 {
        return;
    }
    for (k, s) in [c.r(), c.g(), c.b()].into_iter().enumerate() {
        let v = (s as f32 * sa + dst.0[k] as f32 * da * (1.0 - sa)) / oa;
        dst.0[k] = v.round() as u8;
    }
    dst.0[3] = (oa * 255.0).round() as u8;
}

/// The cluster as a `size` x `size` icon: drawn at twice the size, cropped to its visible pixels,
/// scaled to fit the square (so `size` really is the icon size, whatever the font's padding) and
/// centred. `None` as for `render`.
pub fn render_icon(cluster: &str, size: u32) -> Option<RgbaImage> {
    let size = size.clamp(MIN_PX, MAX_PX);
    fit_center(&render(cluster, (size * 2).min(MAX_PX))?, size)
}

/// Crop `src` to the pixels that are not (nearly) transparent, scale that to fit a `size` square
/// keeping its proportions, and centre it on a transparent `size` x `size` canvas.
pub fn fit_center(src: &RgbaImage, size: u32) -> Option<RgbaImage> {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, p) in src.enumerate_pixels() {
        if p.0[3] > 8 {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
    }
    if size == 0 || x0 > x1 {
        return None;
    }
    let (bw, bh) = (x1 - x0 + 1, y1 - y0 + 1);
    let crop = imageops::crop_imm(src, x0, y0, bw, bh).to_image();
    let k = size as f32 / bw.max(bh) as f32;
    let (nw, nh) = (((bw as f32 * k).round() as u32).clamp(1, size), ((bh as f32 * k).round() as u32).clamp(1, size));
    let scaled = imageops::resize(&crop, nw, nh, imageops::FilterType::Lanczos3);
    let mut canvas = RgbaImage::new(size, size);
    imageops::replace(&mut canvas, &scaled, ((size - nw) / 2) as i64, ((size - nh) / 2) as i64);
    Some(canvas)
}

thread_local! {
    static RENDERER: RefCell<Option<Renderer>> = const { RefCell::new(None) };
}

/// Render with this thread's shared renderer (created, and system fonts scanned, on first use).
pub fn render(cluster: &str, px: u32) -> Option<RgbaImage> {
    RENDERER.with(|r| r.borrow_mut().get_or_insert_with(Renderer::new).render(cluster, px))
}

/// Run `f` with this thread's shared renderer (created on first use).
pub fn with<R>(f: impl FnOnce(&mut Renderer) -> R) -> R {
    RENDERER.with(|r| f(r.borrow_mut().get_or_insert_with(Renderer::new)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_center_centres_the_visible_pixels_and_fills_the_square() {
        // 20 x 20 canvas with an opaque 4 x 2 block in the top left corner.
        let mut src = RgbaImage::new(20, 20);
        for y in 0..2 {
            for x in 0..4 {
                src.put_pixel(x, y, Rgba([255, 0, 0, 255]));
            }
        }
        let out = fit_center(&src, 16).expect("has pixels");
        assert_eq!(out.dimensions(), (16, 16));
        let rows: Vec<u32> = (0..16).filter(|&y| (0..16).any(|x| out.get_pixel(x, y).0[3] > 128)).collect();
        let cols: Vec<u32> = (0..16).filter(|&x| (0..16).any(|y| out.get_pixel(x, y).0[3] > 128)).collect();
        assert_eq!((*cols.first().unwrap(), *cols.last().unwrap()), (0, 15), "width fills the square");
        assert_eq!((rows.first().unwrap() + rows.last().unwrap()), 15, "vertically centred");
    }

    #[test]
    fn icons_are_square_and_drawn_when_an_emoji_font_exists() {
        if !with(|r| r.has_font()) {
            return; // no emoji font on this machine
        }
        let icon = render_icon("\u{1F600}", 24).expect("renders");
        assert_eq!(icon.dimensions(), (24, 24));
        assert!(icon.pixels().any(|p| p.0[3] > 200));
        assert!(render_icon("", 24).is_none());
    }

    #[test]
    fn fit_center_of_an_empty_image_is_none() {
        assert!(fit_center(&RgbaImage::new(8, 8), 16).is_none());
    }
}
