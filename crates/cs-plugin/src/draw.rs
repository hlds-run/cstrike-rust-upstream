//! Drawing on the screen without knowing how the game draws ([`Plugin::on_draw`]): texts,
//! boxes, lines and images over the HUD, in the units of a screen 1080 high, so that it looks the
//! same on every one.
//!
//! [`Plugin::on_draw`]: crate::Plugin::on_draw

use std::collections::HashMap;
use std::ops::Deref;

use gs_assets::RgbaImage;
use gs_draw::{Image, Screen};
use gs_render::Renderer;

use crate::Game;

/// The screen's height, whatever it is in pixels.
const HEIGHT: i32 = 1080;
/// A text's shadow: how dark, and how far off a text of what size.
const SHADOW: f32 = 0.75;
const SHADOW_OFF: i32 = 14;

/// Red, green, blue and how opaque, 0 to 255.
pub type Color = [u8; 4];

pub const WHITE: Color = [255; 4];
pub const BLACK: Color = [0, 0, 0, 255];
pub const RED: Color = [255, 70, 60, 255];
pub const GREEN: Color = [90, 220, 90, 255];
pub const BLUE: Color = [100, 160, 255, 255];
pub const YELLOW: Color = [255, 210, 60, 255];

/// How a text looks: `Style::new(24).bold().color(YELLOW).right()`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    family: &'static str,
    size: i32,
    color: Color,
    bold: bool,
    outline: bool,
    /// The part of its width it goes left of its place, in halves.
    back: i32,
}

impl Default for Style {
    fn default() -> Style {
        Style::new(22)
    }
}

impl Style {
    /// White, with a shadow, `size` high, to the right of its place.
    pub const fn new(size: i32) -> Style {
        Style { family: "Tahoma", size, color: WHITE, bold: false, outline: false, back: 0 }
    }

    pub const fn color(self, color: Color) -> Style {
        Style { color, ..self }
    }

    pub const fn bold(self) -> Style {
        Style { bold: true, ..self }
    }

    /// An outline in place of the shadow.
    pub const fn outlined(self) -> Style {
        Style { outline: true, ..self }
    }

    /// A font installed, or one a plugin brings ([`Plugin::fonts`](crate::Plugin::fonts)).
    pub const fn font(self, family: &'static str) -> Style {
        Style { family, ..self }
    }

    /// Its middle at its place.
    pub const fn center(self) -> Style {
        Style { back: 1, ..self }
    }

    /// Its end at its place.
    pub const fn right(self) -> Style {
        Style { back: 2, ..self }
    }
}

/// The images a plugin draws, by the names it has for them (`None`: there is none).
pub(crate) type Images = HashMap<String, Option<Image>>;

/// The screen for a plugin to draw on, and the [`Game`], which it reads as.
pub struct Draw<'a> {
    pub game: Game<'a>,
    pub(crate) screen: &'a mut Screen,
    pub(crate) renderer: &'a mut Renderer,
    pub(crate) images: &'a mut Images,
    /// The view the frame shows (projection · view, by columns).
    pub(crate) view: &'a [f32; 16],
}

impl<'a> Deref for Draw<'a> {
    type Target = Game<'a>;

    fn deref(&self) -> &Game<'a> {
        &self.game
    }
}

impl Draw<'_> {
    /// How wide the screen is where it is 1080 high.
    pub fn width(&self) -> i32 {
        self.units(self.screen.width as i32)
    }

    pub fn height(&self) -> i32 {
        HEIGHT
    }

    fn pixels(&self, units: i32) -> i32 {
        (units as f32 * self.screen.height as f32 / HEIGHT as f32).round() as i32
    }

    fn units(&self, pixels: i32) -> i32 {
        (pixels as f32 * HEIGHT as f32 / self.screen.height.max(1) as f32).round() as i32
    }

    /// `text` with its top at `(x, y)`; how wide it is.
    pub fn text(&mut self, x: i32, y: i32, text: impl AsRef<str>) -> i32 {
        self.styled(&Style::default(), x, y, text)
    }

    /// `text` looking like `style`, with its top at `(x, y)`; how wide it is.
    pub fn styled(&mut self, style: &Style, x: i32, y: i32, text: impl AsRef<str>) -> i32 {
        let text = text.as_ref();
        let font = self.font(style);
        let width = self.screen.text_width(font, text);
        let (x, y) = (self.pixels(x) - width * style.back / 2, self.pixels(y));
        if !style.outline {
            let off = (self.pixels(style.size) / SHADOW_OFF).max(1);
            let shadow = [0, 0, 0, (f32::from(style.color[3]) * SHADOW) as u8];
            self.screen.draw_text(font, x + off, y + off, text, shadow);
        }
        self.screen.draw_text(font, x, y, text, style.color);
        self.units(width)
    }

    /// How wide and high `text` in `style` is.
    pub fn measure(&mut self, style: &Style, text: impl AsRef<str>) -> (i32, i32) {
        let font = self.font(style);
        let (width, height) = (self.screen.text_width(font, text.as_ref()), self.screen.font_tall(font));
        (self.units(width), self.units(height))
    }

    fn font(&mut self, style: &Style) -> gs_draw::FontId {
        let tall = self.pixels(style.size).max(1);
        self.screen.plain_font(style.family, tall, if style.bold { 700 } else { 500 }, style.outline)
    }

    /// A box, filled.
    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        let (x0, y0) = (self.pixels(x), self.pixels(y));
        let (x1, y1) = (self.pixels(x + w), self.pixels(y + h));
        self.fill(x0, y0, x1 - x0, y1 - y0, color);
    }

    fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        let [r, g, b, a] = color.map(i32::from);
        if w > 0 && h > 0 {
            self.screen.fill_rgba_blend(x, y, w, h, r, g, b, a);
        }
    }

    /// A box's edge, `thick` wide, inside it.
    pub fn frame(&mut self, x: i32, y: i32, w: i32, h: i32, thick: i32, color: Color) {
        let (x0, y0) = (self.pixels(x), self.pixels(y));
        let (w, h) = (self.pixels(x + w) - x0, self.pixels(y + h) - y0);
        let t = self.pixels(thick).max(1);
        self.fill(x0, y0, w, t, color);
        self.fill(x0, y0 + h - t, w, t, color);
        self.fill(x0, y0 + t, t, h - 2 * t, color);
        self.fill(x0 + w - t, y0 + t, t, h - 2 * t, color);
    }

    /// A line between two points, `thick` wide.
    pub fn line(&mut self, from: (i32, i32), to: (i32, i32), thick: i32, color: Color) {
        let [from, to] = [from, to].map(|(x, y)| (self.pixels(x), self.pixels(y)));
        let t = self.pixels(thick).max(1);
        let Some([from, to]) = clipped(from, to, (self.screen.width as i32, self.screen.height as i32)) else { return };
        for [x, y, w, h] in steps(from, to, t) {
            self.fill(x, y, w, h, color);
        }
    }

    /// Image `name` stretched over the box: a PNG, TGA or BMP file of the plugin's folder, else of
    /// the game's files (`gfx/vgui/ak47.tga`). Whether there is one.
    pub fn image(&mut self, name: &str, x: i32, y: i32, w: i32, h: i32) -> bool {
        self.tinted(name, x, y, w, h, WHITE)
    }

    /// The same, its colours times `color`.
    pub fn tinted(&mut self, name: &str, x: i32, y: i32, w: i32, h: i32, color: Color) -> bool {
        let image = match self.images.get(name) {
            Some(image) => *image,
            None => {
                let image = self.upload(name);
                self.images.insert(name.to_owned(), image);
                image
            }
        };
        let Some(image) = image else { return false };
        let (x0, y0) = (self.pixels(x), self.pixels(y));
        let (w, h) = (self.pixels(x + w) - x0, self.pixels(y + h) - y0);
        self.screen.draw_image(image, x0, y0, w, h, color);
        true
    }

    fn upload(&mut self, name: &str) -> Option<Image> {
        let bytes = self.game.load(name)?;
        let RgbaImage { width, height, pixels } = RgbaImage::named(name, &bytes).inspect_err(|e| log::warn!("plugin {}: {e}", self.game.own.id)).ok()?;
        let texture = self.renderer.upload_overlay_image(name, width, height, &pixels);
        Some(Image { texture, width, height })
    }

    /// Where a point of the map is on the screen, when it is before the eye.
    pub fn on_screen(&self, point: [f32; 3]) -> Option<(i32, i32)> {
        let (x, y) = projected(self.view, point)?;
        let (w, h) = (self.width() as f32, HEIGHT as f32);
        Some((((x + 1.0) / 2.0 * w).round() as i32, ((1.0 - y) / 2.0 * h).round() as i32))
    }
}

/// `point` as `view` shows it, -1 to 1 across the picture and up it; `None` behind the eye.
fn projected(view: &[f32; 16], point: [f32; 3]) -> Option<(f32, f32)> {
    let row = |r: usize| view[r] * point[0] + view[r + 4] * point[1] + view[r + 8] * point[2] + view[r + 12];
    let w = row(3);
    (w > f32::EPSILON).then(|| (row(0) / w, row(1) / w))
}

/// The part of a line that is on a screen of `size`, if any.
fn clipped(from: (i32, i32), to: (i32, i32), size: (i32, i32)) -> Option<[(i32, i32); 2]> {
    let [(x, y), (tx, ty)] = [from, to].map(|(x, y)| (f64::from(x), f64::from(y)));
    let (dx, dy) = (tx - x, ty - y);
    let (mut start, mut end) = (0.0_f64, 1.0_f64);
    for (at, step, most) in [(x, dx, f64::from(size.0)), (y, dy, f64::from(size.1))] {
        if step == 0.0 {
            if at < 0.0 || at > most {
                return None;
            }
            continue;
        }
        let (a, b) = (-at / step, (most - at) / step);
        (start, end) = (start.max(a.min(b)), end.min(a.max(b)));
    }
    (start <= end).then(|| [start, end].map(|t| ((x + t * dx).round() as i32, (y + t * dy).round() as i32)))
}

/// The boxes (`x y w h`) a line is drawn of, `t` wide: one for each step it makes aside.
fn steps(from: (i32, i32), to: (i32, i32), t: i32) -> Vec<[i32; 4]> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let flat = dx.abs() >= dy.abs();
    let (along, aside) = if flat { (dx, dy) } else { (dy, dx) };
    // Its pixels, shared among the steps.
    let (pixels, n) = (along.abs() + 1, aside.abs() + 1);
    let half = t / 2;
    (0..n)
        .map(|k| {
            let (a, b, off) = (pixels * k / n, pixels * (k + 1) / n, k * aside.signum());
            let (start, len) = (if along < 0 { 1 - b } else { a }, b - a);
            if flat { [from.0 + start, from.1 + off - half, len, t] } else { [from.0 + off - half, from.1 + start, t, len] }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_goes_from_end_to_end_without_a_gap() {
        assert_eq!(steps((0, 5), (10, 5), 2), [[0, 4, 11, 2]], "a flat one is one box");
        assert_eq!(steps((3, 9), (3, 0), 1), [[3, 0, 1, 10]]);
        for to in [(10, 4), (-10, 4), (4, -10), (-7, -7), (0, 0)] {
            let boxes = steps((0, 0), to, 1);
            let covers = |(x, y): (i32, i32)| boxes.iter().any(|b| (b[0]..b[0] + b[2]).contains(&x) && (b[1]..b[1] + b[3]).contains(&y));
            assert!(covers((0, 0)) && covers(to), "{to:?}: {boxes:?}");
            assert!(boxes.len() as i32 == to.0.abs().min(to.1.abs()) + 1, "{to:?}: {boxes:?}");
            let length: i32 = boxes.iter().map(|b| if to.0.abs() >= to.1.abs() { b[2] } else { b[3] }).sum();
            assert_eq!(length, to.0.abs().max(to.1.abs()) + 1, "{to:?}: {boxes:?}");
        }
    }

    #[test]
    fn a_line_is_drawn_only_where_the_screen_is() {
        let size = (1920, 1080);
        assert_eq!(clipped((10, 10), (50, 20), size), Some([(10, 10), (50, 20)]));
        assert_eq!(clipped((i32::MIN, 540), (i32::MAX, 540), size), Some([(0, 540), (1920, 540)]));
        assert_eq!(clipped((-100, -100), (100, 100), size), Some([(0, 0), (100, 100)]));
        assert_eq!(clipped((-10, 5), (-10, 900), size), None);
        assert_eq!(clipped((-500, 100), (100, -500), size), None, "it passes the corner by");
    }

    #[test]
    fn a_point_ahead_is_on_the_screen_and_one_behind_is_not() {
        let view = gs_render::View::new(glam::Vec3::ZERO, glam::Vec3::ZERO);
        let m = gs_render::camera::view_projection(&view, 1920, 1080).to_cols_array();
        let (x, y) = projected(&m, [100.0, 0.0, 0.0]).unwrap();
        assert!(x.abs() < 1e-4 && y.abs() < 1e-4, "straight ahead: {x} {y}");
        let (x, y) = projected(&m, [100.0, 20.0, 20.0]).unwrap();
        assert!(x < 0.0 && y > 0.0, "left of it and above: {x} {y}");
        assert_eq!(projected(&m, [-100.0, 0.0, 0.0]), None);
    }
}
