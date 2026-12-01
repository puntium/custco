//! What custco's own graphics are painted with: its colours and fonts, text laid out and drawn
//! in them, a canvas of pixels to draw on, and a way to turn a finished canvas into something
//! to draw on screen. The title bars (`crate::ui::titlebar`), the task bar, the switchers and the
//! rest each paint their own thing with these.

use std::{collections::HashMap, sync::Arc};

use cosmic_text::{
    fontdb, Attrs, Buffer, Color, Family, FontSystem, LayoutGlyph, Metrics, Shaping, SwashCache,
    Weight, Wrap,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                Kind,
            },
            gles::{GlesError, GlesRenderer},
        },
    },
    utils::{Logical, Physical, Point, Transform},
};

/// Thickness of the outline around a window, and of the rules inside its title bar and
/// round everything else custco paints.
pub const OUTLINE: i32 = 2;

const EXTRA_BOLD: &[u8] = include_bytes!(concat!(
    env!("CUSTCO_FONTS"),
    "/JetBrainsMono-ExtraBold.otf"
));
const SEMI_BOLD: &[u8] =
    include_bytes!(concat!(env!("CUSTCO_FONTS"), "/JetBrainsMono-SemiBold.otf"));
const FAMILY: &str = "JetBrains Mono";
/// Iosevka, which is narrower, for where room is short. Half an em a letter where JetBrains
/// Mono takes 0.6.
const NARROW_EXTRA_BOLD: &[u8] =
    include_bytes!(concat!(env!("CUSTCO_FONTS"), "/Iosevka-ExtraBold.ttf"));
const NARROW_FAMILY: &str = "Iosevka";

pub(crate) type Rgb = [f32; 3];

pub(crate) const fn rgb(hex: u32) -> Rgb {
    [
        ((hex >> 16) & 0xff) as f32 / 255.0,
        ((hex >> 8) & 0xff) as f32 / 255.0,
        (hex & 0xff) as f32 / 255.0,
    ]
}

pub(crate) const INK: Rgb = rgb(0x0d0d0d);
/// The off-white that custco's own panels and labels are drawn on.
pub(crate) const PAPER: Rgb = rgb(0xf4f1ea);
/// The orange that marks out what custco is saying something about: a window that scrolling
/// would move right now, and the notices.
pub(crate) const ORANGE: Rgb = rgb(0xff7a1a);
/// Bar colours, picked by app. None of them is close to the orange.
pub(crate) const PALETTE: [Rgb; 8] = [
    rgb(0xc4b5ff),
    rgb(0x9fe3c0),
    rgb(0x8fd3ff),
    rgb(0xffb8d9),
    rgb(0xf6e08a),
    rgb(0xc9e6a0),
    rgb(0xa9b8ff),
    rgb(0x8fe6dc),
];

/// Extra space between the letters of a title, as a fraction of the font size.
pub(crate) const TITLE_TRACKING: f32 = 0.08;
/// Height of JetBrains Mono's capitals as a fraction of the font size, for centring them.
pub(crate) const CAP_HEIGHT: f32 = 0.73;

/// Text, whether it's in the narrow font, weight, size and tracking.
type ShapeKey = (String, bool, u16, u32, u32);

/// How many laid out strings to keep before starting over.
const SHAPED_LIMIT: usize = 64;

/// Lays text out in custco's fonts and draws it, which every painter of custco's own
/// graphics needs.
pub struct TextPainter {
    font_system: FontSystem,
    swash_cache: SwashCache,
    /// Text already laid out, since a window being resized or squeezed repaints its title bar
    /// every frame without its title changing.
    shaped: HashMap<ShapeKey, Text>,
}

impl TextPainter {
    pub fn new() -> Self {
        let fonts = [EXTRA_BOLD, SEMI_BOLD, NARROW_EXTRA_BOLD]
            .map(|data| fontdb::Source::Binary(Arc::new(data)));
        Self {
            font_system: FontSystem::new_with_fonts(fonts),
            swash_cache: SwashCache::new(),
            shaped: HashMap::new(),
        }
    }

    /// Lays `text` out on one line, `size` pixels high, with `tracking` (a fraction of the size)
    /// between letters.
    pub(crate) fn shape(&mut self, text: &str, weight: Weight, size: f32, tracking: f32) -> Text {
        self.shape_in(false, text, weight, size, tracking)
    }

    /// The same in the narrow font, which only comes extra bold.
    pub(crate) fn shape_narrow(&mut self, text: &str, size: f32, tracking: f32) -> Text {
        self.shape_in(true, text, Weight::EXTRA_BOLD, size, tracking)
    }

    /// `text` the way titles are set, extra bold with their tracking, and cut short with an
    /// ellipsis if it's wider than `room`.
    pub(crate) fn shape_to_fit(&mut self, text: &str, size: f32, room: f32) -> Text {
        self.shape_in_to_fit(false, text, size, room)
    }

    /// The same in the narrow font.
    pub(crate) fn shape_narrow_to_fit(&mut self, text: &str, size: f32, room: f32) -> Text {
        self.shape_in_to_fit(true, text, size, room)
    }

    fn shape_in_to_fit(&mut self, narrow: bool, text: &str, size: f32, room: f32) -> Text {
        let ellipsis = self.shape_in(narrow, "…", Weight::EXTRA_BOLD, size, TITLE_TRACKING);
        self.shape_in(narrow, text, Weight::EXTRA_BOLD, size, TITLE_TRACKING)
            .fit(room, &ellipsis)
    }

    fn shape_in(
        &mut self,
        narrow: bool,
        text: &str,
        weight: Weight,
        size: f32,
        tracking: f32,
    ) -> Text {
        let key = (
            text.to_string(),
            narrow,
            weight.0,
            size.to_bits(),
            tracking.to_bits(),
        );
        if let Some(shaped) = self.shaped.get(&key) {
            return shaped.clone();
        }
        if self.shaped.len() >= SHAPED_LIMIT {
            self.shaped.clear();
        }
        let shaped = self.shape_uncached(narrow, text, weight, size, tracking);
        self.shaped.insert(key, shaped.clone());
        shaped
    }

    fn shape_uncached(
        &mut self,
        narrow: bool,
        text: &str,
        weight: Weight,
        size: f32,
        tracking: f32,
    ) -> Text {
        let font_system = &mut self.font_system;
        let mut buffer = Buffer::new(font_system, Metrics::new(size, size));
        buffer.set_wrap(font_system, Wrap::None);
        buffer.set_size(font_system, None, None);
        let family = if narrow { NARROW_FAMILY } else { FAMILY };
        let attrs = Attrs::new().family(Family::Name(family)).weight(weight);
        let text = text.replace(['\n', '\r'], " ");
        buffer.set_text(font_system, &text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(font_system, false);
        let glyphs = buffer
            .layout_runs()
            .next()
            .map(|run| run.glyphs.to_vec())
            .unwrap_or_default();
        Text {
            glyphs,
            tracking: size * tracking,
        }
    }

    pub(crate) fn draw_text(
        &mut self,
        canvas: &mut Canvas,
        text: &Text,
        x: f32,
        baseline: f32,
        opacity: f32,
    ) {
        self.draw_text_in(canvas, text, x, baseline, INK, opacity);
    }

    /// Draws `text` in `color` rather than ink.
    pub(crate) fn draw_text_in(
        &mut self,
        canvas: &mut Canvas,
        text: &Text,
        x: f32,
        baseline: f32,
        color: Rgb,
        opacity: f32,
    ) {
        for (i, glyph) in text.glyphs.iter().enumerate() {
            let physical = glyph.physical((x + i as f32 * text.tracking, baseline), 1.0);
            self.swash_cache.with_pixels(
                &mut self.font_system,
                physical.cache_key,
                Color::rgb(0, 0, 0),
                |gx, gy, coverage| {
                    let alpha = coverage.a() as f32 / 255.0 * opacity;
                    canvas.blend(physical.x + gx, physical.y + gy, color, alpha);
                },
            );
        }
    }
}

/// `buffer` as something to draw with its top left corner at `location`, on an output at
/// `scale`.
pub(crate) fn buffer_element(
    renderer: &mut GlesRenderer,
    buffer: &MemoryRenderBuffer,
    location: Point<i32, Logical>,
    scale: f64,
    alpha: Option<f32>,
) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
    let corner = location.to_physical_precise_round::<_, i32>(scale).to_f64();
    buffer_element_at(renderer, buffer, corner, alpha)
}

/// The same, for a corner that's already in the output's pixels.
pub(crate) fn buffer_element_at(
    renderer: &mut GlesRenderer,
    buffer: &MemoryRenderBuffer,
    corner: Point<f64, Physical>,
    alpha: Option<f32>,
) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
    MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        corner,
        buffer,
        alpha,
        None,
        None,
        Kind::Unspecified,
    )
}

/// Where the baseline of text `size` high goes for its capitals to sit in the middle between
/// `top` and `bottom`. `s` is the canvas's scale.
pub(crate) fn baseline(top: i32, bottom: i32, size: f32, s: f32) -> f32 {
    (top + bottom) as f32 / 2.0 + CAP_HEIGHT * size * s / 2.0
}

/// A line of laid out glyphs, spread apart by `tracking` pixels.
#[derive(Default, Clone)]
pub(crate) struct Text {
    glyphs: Vec<LayoutGlyph>,
    tracking: f32,
}

impl Text {
    pub(crate) fn width(&self) -> f32 {
        self.width_of(self.glyphs.len())
    }

    /// Whether there's nothing of it to draw.
    pub(crate) fn is_empty(&self) -> bool {
        self.glyphs.is_empty()
    }

    /// Width of the first `n` glyphs.
    fn width_of(&self, n: usize) -> f32 {
        match n.checked_sub(1).map(|last| &self.glyphs[last]) {
            Some(last) => last.x + last.w + (n - 1) as f32 * self.tracking,
            None => 0.0,
        }
    }

    /// Cuts the text down to `max` pixels wide, ending it with `ellipsis` if anything had to go.
    fn fit(mut self, max: f32, ellipsis: &Text) -> Text {
        if self.width() <= max {
            return self;
        }
        let kept = (0..self.glyphs.len()).rev().find(|&n| {
            let room = if n == 0 { 0.0 } else { self.tracking };
            self.width_of(n) + room + ellipsis.width() <= max
        });
        let Some(kept) = kept else {
            return Text::default();
        };
        self.glyphs.truncate(kept);
        // Each glyph is drawn `tracking` further right than the one before, so the ellipsis
        // only has to start where the kept glyphs end without it.
        let end = self.glyphs.last().map_or(0.0, |last| last.x + last.w);
        self.glyphs
            .extend(ellipsis.glyphs.iter().cloned().map(|mut glyph| {
                glyph.x += end;
                glyph
            }));
        self
    }
}

/// An unfocused window's bar: mostly desaturated, and a little darker.
pub(crate) fn wash_out([r, g, b]: Rgb) -> Rgb {
    const SATURATION: f32 = 0.25;
    const BRIGHTNESS: f32 = 0.85;
    // The luminance weights CSS's saturate() uses.
    let (wr, wg, wb) = (0.213, 0.715, 0.072);
    let luma = wr * r + wg * g + wb * b;
    [r, g, b].map(|c| (luma + SATURATION * (c - luma)) * BRIGHTNESS)
}

/// A bar colour for an app, the same one every time.
pub(crate) fn app_color(app: &str) -> Rgb {
    // FNV-1a, which unlike the standard library's hasher is the same from run to run.
    let hash = app.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ byte as u64).wrapping_mul(0x0100_0000_01b3)
    });
    PALETTE[(hash % PALETTE.len() as u64) as usize]
}

/// The pixels of a title bar, or another slab, while it's being painted.
pub(crate) struct Canvas {
    width: i32,
    height: i32,
    pixels: Vec<Rgb>,
}

impl Canvas {
    pub(crate) fn new(width: i32, height: i32, color: Rgb) -> Self {
        Self {
            width,
            height,
            pixels: vec![color; (width.max(0) * height.max(0)) as usize],
        }
    }

    pub(crate) fn fill(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: Rgb) {
        for y in y0.max(0)..y1.min(self.height) {
            for x in x0.max(0)..x1.min(self.width) {
                self.pixels[(y * self.width + x) as usize] = color;
            }
        }
    }

    pub(crate) fn blend(&mut self, x: i32, y: i32, color: Rgb, alpha: f32) {
        if !(0..self.width).contains(&x) || !(0..self.height).contains(&y) {
            return;
        }
        let pixel = &mut self.pixels[(y * self.width + x) as usize];
        for (existing, new) in pixel.iter_mut().zip(color) {
            *existing += (new - *existing) * alpha;
        }
    }

    /// Paints the part of `bounds` (left, top, right, bottom) where `inside` holds, in
    /// whatever colour `color_at` gives for each spot.
    pub(crate) fn paint(
        &mut self,
        bounds: [f32; 4],
        inside: impl Fn(f32, f32) -> bool,
        color_at: impl Fn(f32, f32) -> Rgb,
    ) {
        rasterize(bounds, inside, color_at, |x, y, color, alpha| {
            self.blend(x, y, color, alpha)
        });
    }

    pub(crate) fn stamp(&mut self, stamp: &Stamp, dx: i32, dy: i32) {
        for &(x, y, color, alpha) in &stamp.0 {
            self.blend(x + dx, y + dy, color, alpha);
        }
    }

    pub(crate) fn map(&mut self, f: impl Fn(Rgb) -> Rgb) {
        self.pixels.iter_mut().for_each(|pixel| *pixel = f(*pixel));
    }

    /// The pixels as a buffer to draw at `scale`. It's Argb8888, which is stored as
    /// little-endian B, G, R, A.
    pub(crate) fn into_buffer(self, scale: i32) -> MemoryRenderBuffer {
        let byte = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
        let pixels: Vec<u8> = self
            .pixels
            .into_iter()
            .flat_map(|[r, g, b]| [byte(b), byte(g), byte(r), 0xff])
            .collect();
        MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Argb8888,
            (self.width, self.height),
            scale,
            Transform::Normal,
            None,
        )
    }
}

/// Samples per pixel along each axis, for antialiasing shapes.
const SAMPLES: usize = 4;

/// Hands `put` each pixel in `bounds` (left, top, right, bottom) that the shape where `inside`
/// holds covers, with the average of the colours `color_at` gives across it, and how much of
/// the pixel the shape covers.
fn rasterize(
    [left, top, right, bottom]: [f32; 4],
    inside: impl Fn(f32, f32) -> bool,
    color_at: impl Fn(f32, f32) -> Rgb,
    mut put: impl FnMut(i32, i32, Rgb, f32),
) {
    let n = SAMPLES;
    for y in top.floor() as i32..bottom.ceil() as i32 {
        for x in left.floor() as i32..right.ceil() as i32 {
            let mut sum = [0.0; 3];
            let mut hits = 0;
            for i in 0..n * n {
                let sx = x as f32 + ((i % n) as f32 + 0.5) / n as f32;
                let sy = y as f32 + ((i / n) as f32 + 0.5) / n as f32;
                if inside(sx, sy) {
                    let color = color_at(sx, sy);
                    sum.iter_mut().zip(color).for_each(|(s, c)| *s += c);
                    hits += 1;
                }
            }
            if hits > 0 {
                let average = sum.map(|s| s / hits as f32);
                put(x, y, average, hits as f32 / (n * n) as f32);
            }
        }
    }
}

/// A shape drawn once, as the pixels it covers with their colours and coverage, to be stamped
/// onto canvases at whole-pixel offsets.
pub(crate) struct Stamp(Vec<(i32, i32, Rgb, f32)>);

impl Stamp {
    /// The shape where `inside` holds within `bounds` (left, top, right, bottom), in whatever
    /// colour `color_at` gives for each spot.
    pub(crate) fn of(
        bounds: [f32; 4],
        inside: impl Fn(f32, f32) -> bool,
        color_at: impl Fn(f32, f32) -> Rgb,
    ) -> Self {
        let mut pixels = Vec::new();
        rasterize(bounds, inside, color_at, |x, y, color, alpha| {
            pixels.push((x, y, color, alpha))
        });
        Self(pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_keeps_its_colour() {
        assert_eq!(
            app_color("com.mitchellh.ghostty"),
            app_color("com.mitchellh.ghostty")
        );
    }
}
