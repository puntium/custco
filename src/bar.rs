//! The bar along the bottom of every screen, which lists the layouts (`crate::layouts`).
//!
//! Each layout has a button, in the order they're numbered: its primary window's icon and
//! name, over the number that Win and a digit brings it up with, which is a big digit a shade
//! lighter than the button, behind the text at its right end. The digit lights up while one of
//! the layout's windows is asking for attention. Every button is the same colour but the one
//! for the layout that's up, which has a colour of its own. Those two colours and the bar's
//! are the config file's (`layout-bar`). The buttons sit in the middle of the bar.
//!
//! The bar fits itself to the screen. On a big one, where windows are unlikely to need the
//! whole height, it's about twice as tall, with big icons and the window's title under its
//! app's name. On a laptop's it's a slim strip. Either way, when there are too many layouts
//! for full buttons, they all narrow. The text is in a narrow font and stays for as long as
//! a few letters of it fit, and after that a button is just its icon, with its number on a
//! little tag in the corner, since the icon would hide the big digit.
//!
//! Each button is drawn on its own, over the bar, so that when the layouts change places, as
//! they do when one is dragged along the bar or one goes, the buttons slide to where they
//! belong rather than jumping there.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                Kind,
            },
            gles::GlesRenderer,
        },
    },
    desktop::Window,
    utils::{Logical, Physical, Point, Rectangle, Size, Transform},
};

use crate::{
    backend::Element,
    config::{Color, LayoutBar},
    layouts::LayoutId,
    switcher::{draw_icon, find_icon, forget_icons_past, icon_key, Icons, ICONS_KEPT},
    titlebar::{
        self, app_color, rgb, wash_out, Canvas, Rgb, TitlebarPainter, INK, OUTLINE, TITLE_TRACKING,
    },
    toplevel_icon::{self, OwnIcon},
    transition,
};

/// How big everything on the bar is, in logical pixels.
#[derive(Debug, PartialEq)]
pub struct Metrics {
    /// The bar's height, including the rule along its top.
    pub height: i32,
    /// Space above and below the buttons.
    inset: i32,
    /// How wide a button is with room to spare, and with none.
    button: i32,
    button_min: i32,
    /// Space between two buttons.
    gap: i32,
    icon: i32,
    /// How wide and tall the tag with the layout's number is, in the top-right corner of a
    /// button with no room for a name.
    tag: i32,
    tag_size: f32,
    /// The size of the big digit behind a button's text, which fits inside the button.
    ghost_size: f32,
    /// Space between the things on a button.
    pad: i32,
    /// The size of the initial that stands in for an icon.
    digit_size: f32,
    /// The size of the app's name, when it has a line to itself over the title.
    name_size: Option<f32>,
    title_size: f32,
}

/// For a laptop's screen.
const SLIM: Metrics = Metrics {
    height: 40,
    inset: 4,
    button: 210,
    button_min: 30,
    gap: 2,
    icon: 16,
    tag: 10,
    tag_size: 8.0,
    ghost_size: 27.0,
    pad: 6,
    digit_size: 11.0,
    name_size: None,
    title_size: 10.5,
};

/// For a big screen.
const TALL: Metrics = Metrics {
    height: 78,
    inset: 8,
    button: 330,
    button_min: 56,
    gap: 4,
    icon: 36,
    tag: 16,
    tag_size: 11.0,
    ghost_size: 60.0,
    pad: 9,
    digit_size: 16.0,
    name_size: Some(14.0),
    title_size: 11.0,
};

/// A screen at least this big, in logical pixels, gets the tall bar. A 5K or 6K display at
/// twice scale is, and a laptop's panel isn't.
const TALL_FROM: (i32, i32) = (2200, 1200);

/// Space between the bar's ends and what's on it.
const PADDING: i32 = 8;
/// How thick the line round a button is. Thinner than a window's outline.
const CELL_LINE: f32 = 1.5;
/// How far the pointer has to go along the bar with the button down to be dragging a layout
/// rather than clicking it.
pub const DRAG_FROM: f64 = 8.0;

/// The tag a layout's number is on, on a button with no room for a name.
const NUMBER_TAG: Rgb = rgb(0xdad5c8);
/// A layout's number while one of its windows is asking for attention.
const ATTENTION: Rgb = rgb(0xffd84a);
/// How far towards white the big digit behind a button's text is from the button's colour.
const GHOST_LIGHTER: f32 = 0.45;
/// Space between the big digit and the button's right end.
const GHOST_PAD: i32 = 4;
/// The least room a button's text is worth showing in: a few letters' worth.
const TEXT_ROOM_MIN: i32 = 24;
/// How faint everything is on the button of a layout that isn't up.
const ELSEWHERE_TEXT: f32 = 0.6;
const TITLE_TEXT: f32 = 0.7;

/// How many screen sizes' worth of bars to keep, before starting over.
const STRIPS_KEPT: usize = 4;

/// The sizes for the bar on an output `size` big.
pub fn metrics_for(size: Size<i32, Logical>) -> &'static Metrics {
    if size.w >= TALL_FROM.0 && size.h >= TALL_FROM.1 {
        &TALL
    } else {
        &SLIM
    }
}

/// How tall the bar is on an output `size` big.
pub fn height_for(size: Size<i32, Logical>) -> i32 {
    metrics_for(size).height
}

/// The part of the bar at some point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BarPart {
    /// The button of the layout this far along `BarView::entries`.
    Entry(usize),
    /// The bar around them.
    Bar,
}

/// A layout on the bar.
pub struct BarEntry {
    pub id: LayoutId,
    /// The layout's primary window.
    pub window: Window,
    /// What to call it: the window's title, or what a window rule says in its place.
    pub title: String,
    /// What a window rule says to call its app, in place of its process name.
    pub name: Option<String>,
    /// The digit that brings it up with Win, for the layouts that have one.
    pub number: Option<usize>,
    /// Whether it's the layout that's up.
    pub current: bool,
    /// Whether any of its windows is asking for attention (`crate::attention`).
    pub attention: bool,
}

/// What the bar shows.
pub struct BarView {
    /// The layouts in the order they're numbered.
    pub entries: Vec<BarEntry>,
    pub colors: BarColors,
}

/// The bar's colours, which the config file sets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarColors {
    /// The bar itself.
    background: Rgb,
    /// A layout's button, and the button of the layout that's up.
    button: Rgb,
    active_button: Rgb,
}

impl From<&LayoutBar> for BarColors {
    fn from(config: &LayoutBar) -> Self {
        let rgb = |Color(r, g, b): Color| [r, g, b].map(|part| f32::from(part) / 255.0);
        Self {
            background: rgb(config.background),
            button: rgb(config.button),
            active_button: rgb(config.active_button),
        }
    }
}

impl BarView {
    /// The part of the bar at `pos`, on an output `output_size` big, if the bar is there.
    /// Buttons that are still sliding count as being where they're going.
    pub fn part_at(
        &self,
        output_size: Size<i32, Logical>,
        pos: Point<f64, Logical>,
    ) -> Option<BarPart> {
        let metrics = metrics_for(output_size);
        let top = f64::from(output_size.h - metrics.height);
        if pos.y < top || pos.y >= f64::from(output_size.h) || pos.x < 0.0 {
            return None;
        }
        let pos = Point::<f64, Logical>::from((pos.x, pos.y - top));
        let cells = Cells::new(self.entries.len(), output_size.w, metrics);
        Some(cells.part_at(pos))
    }

    /// Where along the order a layout dragged to `x`, from the output's left edge, belongs.
    pub fn index_at(&self, output_size: Size<i32, Logical>, x: f64) -> usize {
        let metrics = metrics_for(output_size);
        Cells::new(self.entries.len(), output_size.w, metrics).index_at(x)
    }
}

/// Where the bar's buttons are, from its top-left corner.
struct Cells {
    /// In the view's order. The ones there's no room for at all are left out.
    entries: Vec<Rectangle<i32, Logical>>,
    /// The left edge of the first, how wide each is, and the space between two.
    start: i32,
    width: i32,
    gap: i32,
}

impl Cells {
    /// The bar for `count` layouts on an output `output_width` wide.
    fn new(count: usize, output_width: i32, metrics: &Metrics) -> Self {
        let room = output_width - 2 * PADDING;
        let n = count as i32;
        let gaps = (n - 1).max(0) * metrics.gap;
        let width = if n > 0 {
            ((room - gaps) / n).clamp(metrics.button_min, metrics.button)
        } else {
            metrics.button
        };
        let total = n * width + gaps;
        let start = ((output_width - total) / 2).max(PADDING);
        let top = OUTLINE + metrics.inset;
        let height = metrics.height - OUTLINE - 2 * metrics.inset;
        let entries = (0..n)
            .map(|index| start + index * (width + metrics.gap))
            .take_while(|x| x + width <= output_width - PADDING)
            .map(|x| Rectangle::new((x, top).into(), (width, height).into()))
            .collect();
        Self {
            entries,
            start,
            width,
            gap: metrics.gap,
        }
    }

    fn part_at(&self, pos: Point<f64, Logical>) -> BarPart {
        let on = |cell: &Rectangle<i32, Logical>| cell.to_f64().contains(pos);
        match self.entries.iter().position(on) {
            Some(entry) => BarPart::Entry(entry),
            None => BarPart::Bar,
        }
    }

    /// The button whose share of the bar `x` is in, with the first and last taking everything
    /// beyond them.
    fn index_at(&self, x: f64) -> usize {
        let pitch = f64::from(self.width + self.gap);
        let along = (x - f64::from(self.start) + f64::from(self.gap) / 2.0) / pitch;
        let last = self.entries.len().saturating_sub(1);
        (along.floor().max(0.0) as usize).min(last)
    }
}

/// How thick the line round a button is, in pixels, at a buffer scale.
fn cell_line(scale: i32) -> i32 {
    ((CELL_LINE * scale as f32) as i32).max(1)
}

/// Something sliding along the bar: where its left edge is and how wide it is, on the way
/// from one place to another.
struct Slide {
    from: (f64, f64),
    to: (i32, i32),
    start: Instant,
}

impl Slide {
    /// Something that's at `place` and always was.
    fn at(place: (i32, i32), now: Instant) -> Self {
        Self {
            from: (f64::from(place.0), f64::from(place.1)),
            to: place,
            start: now,
        }
    }

    /// Sends it to `place`, from wherever it has got to, unless it's on its way there already.
    fn head_for(&mut self, place: (i32, i32), now: Instant) {
        if self.to != place {
            self.from = self.place(now);
            self.to = place;
            self.start = now;
        }
    }

    fn elapsed(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.start)
    }

    fn place(&self, now: Instant) -> (f64, f64) {
        let t = transition::progress(self.elapsed(now));
        let lerp = |from: f64, to: i32| from + (f64::from(to) - from) * t;
        (lerp(self.from.0, self.to.0), lerp(self.from.1, self.to.1))
    }

    fn is_moving(&self, now: Instant) -> bool {
        let there = (f64::from(self.to.0), f64::from(self.to.1));
        self.from != there && self.elapsed(now) < transition::DURATION
    }
}

/// What a layout's button was painted from.
#[derive(PartialEq)]
struct ButtonLook {
    title: String,
    name: Option<String>,
    app_id: Option<String>,
    process: String,
    /// The icon the window has set for itself, if any.
    own_icon: Option<OwnIcon>,
    number: Option<usize>,
    current: bool,
    attention: bool,
    colors: BarColors,
    width: i32,
    metrics: &'static Metrics,
    buffer_scale: i32,
}

/// A layout's button on one bar.
struct Button {
    id: LayoutId,
    slide: Slide,
    painted: Option<(ButtonLook, MemoryRenderBuffer)>,
}

/// The bar as it's drawn on outputs of one size and scale.
#[derive(Default)]
struct Strip {
    /// The bar itself, and the colour it was painted in.
    back: Option<(Rgb, MemoryRenderBuffer)>,
    buttons: Vec<Button>,
}

/// Paints the bar, and keeps where its buttons have got to. Icons are kept once looked up,
/// as the switcher's are.
pub struct BarPainter {
    /// By output width, bar height and buffer scale.
    strips: HashMap<(i32, i32, i32), Strip>,
    icons: Icons,
}

impl BarPainter {
    pub fn new() -> Self {
        Self {
            strips: HashMap::new(),
            icons: HashMap::new(),
        }
    }

    /// Whether any button is still sliding to its place at `now`.
    pub fn is_moving(&self, now: Instant) -> bool {
        let mut strips = self.strips.values();
        strips.any(|strip| strip.buttons.iter().any(|b| b.slide.is_moving(now)))
    }

    /// The bar, along the bottom of an output `size` big, front to back: the buttons where
    /// they've got to at `now`, with the ones on the move in front of the ones staying put,
    /// and the bar they're on.
    pub fn elements(
        &mut self,
        renderer: &mut GlesRenderer,
        text: &mut TitlebarPainter,
        view: &BarView,
        size: Size<i32, Logical>,
        scale: f64,
        now: Instant,
    ) -> Vec<Element> {
        let metrics = metrics_for(size);
        let buffer_scale = scale.ceil() as i32;
        let key = (size.w, metrics.height, buffer_scale);
        // A screen that's being resized has a new width every frame.
        if !self.strips.contains_key(&key) && self.strips.len() >= STRIPS_KEPT {
            self.strips.clear();
        }
        let Self { strips, icons } = self;
        forget_icons_past(icons, ICONS_KEPT);
        let strip = strips.entry(key).or_default();
        let cells = Cells::new(view.entries.len(), size.w, metrics);
        let bar_top = size.h - metrics.height;
        let cell_top = OUTLINE + metrics.inset;
        let physical = |x: f64, y: i32| -> Point<f64, Physical> {
            Point::<f64, Logical>::from((x, f64::from(y)))
                .to_physical_precise_round::<_, i32>(scale)
                .to_f64()
        };
        let mut draw = |buffer: &MemoryRenderBuffer, location: Point<f64, Physical>| {
            MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                location,
                buffer,
                None,
                None,
                None,
                Kind::Unspecified,
            )
            .map(Element::from)
            .inspect_err(|error| tracing::error!(?error, "failed to draw the bar"))
            .ok()
        };

        // Each layout's button heads for its cell, from wherever it was. A layout that's new
        // to the bar starts out in its cell, and one with no cell has no button.
        let mut buttons = Vec::with_capacity(cells.entries.len());
        let mut flying = Vec::new();
        let mut resting = Vec::new();
        for (entry, cell) in view.entries.iter().zip(&cells.entries) {
            let place = (cell.loc.x, cell.size.w);
            let had = strip.buttons.iter().position(|b| b.id == entry.id);
            let mut button = match had {
                Some(index) => strip.buttons.swap_remove(index),
                None => Button {
                    id: entry.id,
                    slide: Slide::at(place, now),
                    painted: None,
                },
            };
            button.slide.head_for(place, now);

            let (x, width) = button.slide.place(now);
            let (_, app_id) = titlebar::toplevel_names(&entry.window);
            let look = ButtonLook {
                title: entry.title.clone(),
                name: entry.name.clone(),
                app_id,
                process: titlebar::process_name_of(&entry.window),
                own_icon: toplevel_icon::of(&entry.window),
                number: entry.number,
                current: entry.current,
                attention: entry.attention,
                colors: view.colors,
                width: (width.round() as i32).max(1),
                metrics,
                buffer_scale,
            };
            if button.painted.as_ref().map(|(painted, _)| painted) != Some(&look) {
                let buffer = paint_button(text, icons, &look);
                button.painted = Some((look, buffer));
            }
            let (_, buffer) = button.painted.as_ref().expect("just painted");
            let drawn = draw(buffer, physical(x, bar_top + cell_top));
            if button.slide.is_moving(now) {
                flying.extend(drawn);
            } else {
                resting.extend(drawn);
            }
            buttons.push(button);
        }
        strip.buttons = buttons;

        let paper = view.colors.background;
        if strip.back.as_ref().map(|(painted, _)| *painted) != Some(paper) {
            let buffer = paint_back(size.w, metrics.height, buffer_scale, paper);
            strip.back = Some((paper, buffer));
        }
        let (_, back) = strip.back.as_ref().expect("just painted");
        let back = draw(back, physical(0.0, bar_top));

        let mut elements = flying;
        elements.extend(resting);
        elements.extend(back);
        elements
    }
}

/// Where text `size` high sits to be centred between `top` and `bottom`, at a scale of `s`.
pub(crate) fn baseline(top: i32, bottom: i32, size: f32, s: f32) -> f32 {
    (top + bottom) as f32 / 2.0 + titlebar::CAP_HEIGHT * size * s / 2.0
}

/// Outlines the rectangle from (`x0`, `y0`) to (`x1`, `y1`) in `edge`, `line` thick, and fills
/// it with `fill`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn slab(
    canvas: &mut Canvas,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    line: i32,
    edge: Rgb,
    fill: Rgb,
) {
    canvas.fill(x0, y0, x1, y1, edge);
    canvas.fill(x0 + line, y0 + line, x1 - line, y1 - line, fill);
}

/// The bar itself: `paper` with a rule along its top.
fn paint_back(width: i32, height: i32, scale: i32, paper: Rgb) -> MemoryRenderBuffer {
    let (width, height) = (width * scale, height * scale);
    let mut canvas = Canvas::new(width, height, paper);
    canvas.fill(0, 0, width, OUTLINE * scale, INK);
    MemoryRenderBuffer::from_slice(
        &canvas.into_argb(),
        Fourcc::Argb8888,
        (width, height),
        scale,
        Transform::Normal,
        None,
    )
}

/// A layout's button: its primary window's icon and, if there's room, the window's name over
/// the layout's number, a big digit a shade lighter than the button. With no room, the number
/// is on a tag in the corner. Either lights up while a window of the layout's is asking for
/// attention. The button of the layout that's up has a colour of its own, and on the rest the
/// icon and the text are washed out.
fn paint_button(
    text: &mut TitlebarPainter,
    icons: &mut Icons,
    look: &ButtonLook,
) -> MemoryRenderBuffer {
    let metrics = look.metrics;
    let scale = look.buffer_scale;
    let s = scale as f32;
    let cell_height = metrics.height - OUTLINE - 2 * metrics.inset;
    let (width, height) = (look.width * scale, cell_height * scale);
    let line = cell_line(scale);
    let pad = metrics.pad * scale;

    let app = look.app_id.as_deref().unwrap_or(&look.process);
    let color = app_color(app);
    let (fill, opacity) = if look.current {
        (look.colors.active_button, 1.0)
    } else {
        (look.colors.button, ELSEWHERE_TEXT)
    };
    let mut canvas = Canvas::new(width, height, INK);
    canvas.fill(line, line, width - line, height - line, fill);

    // With no room for a name, the icon has the button to itself.
    let icon_pixels = metrics.icon * scale;
    let text_room_min = (TEXT_ROOM_MIN * scale) as f32;
    let text_left = (line + pad + icon_pixels + pad) as f32;
    let text_right = (width - line - pad) as f32;
    let with_name = text_right - text_left >= text_room_min;
    let icon_left = if with_name {
        line + pad
    } else {
        ((width - icon_pixels) / 2).max(0)
    };
    let icon_top = (height - icon_pixels) / 2;

    // The number goes under everything else, as part of the button's background.
    let number_paint = |plain: Rgb| if look.attention { ATTENTION } else { plain };
    if let (Some(number), true) = (look.number, with_name) {
        let size = metrics.ghost_size;
        let digit = text.shape_narrow(&number.to_string(), size * s, 0.0);
        let digit_x = (width - line - GHOST_PAD * scale) as f32 - digit.width();
        let y = baseline(0, height, size, s);
        let paint = number_paint(fill.map(|part| part + (1.0 - part) * GHOST_LIGHTER));
        text.draw_text_in(&mut canvas, &digit, digit_x, y, paint, 1.0);
    }
    let tint = (!look.current).then_some(wash_out as fn(Rgb) -> Rgb);
    let (own, app_id) = (look.own_icon.as_ref(), look.app_id.as_deref());
    let key = (icon_key(own, app_id, &look.process), icon_pixels);
    let icon = icons
        .entry(key)
        .or_insert_with(|| find_icon(own, app_id, &look.process, icon_pixels));
    match icon {
        Some(icon) => {
            let left = icon_left + (icon_pixels - icon.width) / 2;
            let top = icon_top + (icon_pixels - icon.height) / 2;
            draw_icon(&mut canvas, icon, left, top, tint);
        }
        None => {
            // A tile with the app's initial stands in for an icon that wasn't found.
            let tile = tint.map_or(color, |wash| wash(color));
            let (right, bottom) = (icon_left + icon_pixels, icon_top + icon_pixels);
            slab(
                &mut canvas,
                icon_left,
                icon_top,
                right,
                bottom,
                scale,
                INK,
                tile,
            );
            let initial: String = app.chars().next().map_or_else(
                || "?".to_string(),
                |initial| initial.to_uppercase().to_string(),
            );
            let letter = text.shape_narrow(&initial, metrics.digit_size * s, 0.0);
            let letter_x = (icon_left + right) as f32 / 2.0 - letter.width() / 2.0;
            let y = baseline(icon_top, bottom, metrics.digit_size, s);
            text.draw_text(&mut canvas, &letter, letter_x, y, opacity);
        }
    }

    // With no room for a name the icon would hide a big digit, so the number is on a tag in
    // the button's top-right corner, over the icon's corner.
    if let (Some(number), false) = (look.number, with_name) {
        let tag = metrics.tag * scale;
        let tag_left = width - tag - line;
        let paint = number_paint(NUMBER_TAG);
        slab(
            &mut canvas,
            tag_left,
            0,
            width,
            tag + line,
            line,
            INK,
            paint,
        );
        let digit = text.shape_narrow(&number.to_string(), metrics.tag_size * s, 0.0);
        let digit_x = (tag_left + line) as f32 + ((tag - line) as f32 - digit.width()) / 2.0;
        let y = baseline(line, tag, metrics.tag_size, s);
        text.draw_text(&mut canvas, &digit, digit_x, y, 1.0);
    }

    if with_name {
        let room = text_right - text_left;
        let mut line_of = |canvas: &mut Canvas, words: &str, size: f32, y: f32, opacity: f32| {
            let ellipsis = text.shape_narrow("…", size * s, TITLE_TRACKING);
            let words = text
                .shape_narrow(&words.to_uppercase(), size * s, TITLE_TRACKING)
                .fit(room, &ellipsis);
            text.draw_text(canvas, &words, text_left, y, opacity);
        };
        let title = if look.title.is_empty() {
            &look.process
        } else {
            &look.title
        };
        match metrics.name_size {
            // The app's name over the window's title.
            Some(name_size) => {
                let name = match &look.name {
                    Some(name) => name,
                    None if look.process.is_empty() => app,
                    None => &look.process,
                };
                let middle = height / 2;
                let name_y = baseline(middle - (name_size * 1.5 * s) as i32, middle, name_size, s);
                line_of(&mut canvas, name, name_size, name_y, opacity);
                let title_size = metrics.title_size;
                let title_y = baseline(
                    middle,
                    middle + (title_size * 1.9 * s) as i32,
                    title_size,
                    s,
                );
                line_of(
                    &mut canvas,
                    title,
                    title_size,
                    title_y,
                    opacity * TITLE_TEXT,
                );
            }
            None => {
                let y = baseline(0, height, metrics.title_size, s);
                line_of(&mut canvas, title, metrics.title_size, y, opacity);
            }
        }
    }

    MemoryRenderBuffer::from_slice(
        &canvas.into_argb(),
        Fourcc::Argb8888,
        (width, height),
        scale,
        Transform::Normal,
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_big_screen_gets_the_tall_bar_and_a_laptop_the_slim_one() {
        assert_eq!(metrics_for((3008, 1692).into()), &TALL);
        assert_eq!(metrics_for((2560, 1440).into()), &TALL);
        assert_eq!(metrics_for((1512, 982).into()), &SLIM);
        assert_eq!(metrics_for((1280, 800).into()), &SLIM);
    }

    #[test]
    fn with_room_to_spare_the_buttons_are_full_width_in_the_middle() {
        let cells = Cells::new(2, 1280, &SLIM);
        assert_eq!(cells.width, SLIM.button);
        let total = 2 * SLIM.button + SLIM.gap;
        assert_eq!(cells.entries[0].loc.x, (1280 - total) / 2);
        let last = cells.entries[1];
        assert_eq!(last.loc.x + last.size.w, (1280 - total) / 2 + total);
    }

    #[test]
    fn buttons_narrow_to_fit_but_not_past_their_number_and_icon() {
        let cells = Cells::new(10, 1280, &SLIM);
        assert_eq!(cells.entries.len(), 10);
        assert!(cells.width < SLIM.button && cells.width > SLIM.button_min);
        let last = cells.entries[9];
        assert!(last.loc.x + last.size.w <= 1280 - PADDING);

        let crowded = Cells::new(40, 1280, &SLIM);
        assert_eq!(crowded.width, SLIM.button_min);
        // The ones there's no room for are left off.
        assert!(crowded.entries.len() < 40);
    }

    #[test]
    fn the_bar_knows_what_a_point_is_on() {
        let view_size = Size::<i32, Logical>::from((1280, 800));
        let cells = Cells::new(3, view_size.w, &SLIM);
        let second = cells.entries[1];
        let inside = Point::from((f64::from(second.loc.x + 5), f64::from(second.loc.y + 5)));
        assert_eq!(cells.part_at(inside), BarPart::Entry(1));
        assert_eq!(cells.part_at((2.0, 10.0).into()), BarPart::Bar);
        // The rule along the top isn't a button.
        let above = Point::from((f64::from(second.loc.x + 5), 0.0));
        assert_eq!(cells.part_at(above), BarPart::Bar);
    }

    #[test]
    fn a_dragged_layout_belongs_where_the_pointer_is_along_the_bar() {
        let cells = Cells::new(3, 1280, &SLIM);
        let middle = |index: usize| {
            let cell = cells.entries[index];
            f64::from(cell.loc.x) + f64::from(cell.size.w) / 2.0
        };
        assert_eq!(cells.index_at(middle(0)), 0);
        assert_eq!(cells.index_at(middle(1)), 1);
        assert_eq!(cells.index_at(middle(2)), 2);
        // Past either end it's the first or the last.
        assert_eq!(cells.index_at(0.0), 0);
        assert_eq!(cells.index_at(1279.0), 2);
    }

    #[test]
    fn a_button_slides_from_where_it_is_to_where_its_going() {
        let start = Instant::now();
        let mut slide = Slide::at((100, 190), start);
        assert!(!slide.is_moving(start));
        slide.head_for((300, 130), start);
        assert!(slide.is_moving(start));
        assert_eq!(slide.place(start), (100.0, 190.0));
        let end = start + transition::DURATION;
        assert_eq!(slide.place(end), (300.0, 130.0));
        assert!(!slide.is_moving(end));
    }

    #[test]
    fn a_button_sent_somewhere_else_mid_slide_sets_out_from_where_it_had_got_to() {
        let start = Instant::now();
        let mut slide = Slide::at((0, 100), start);
        slide.head_for((200, 100), start);
        let midway = start + transition::DURATION / 2;
        let (x, _) = slide.place(midway);
        assert!(x > 0.0 && x < 200.0);
        slide.head_for((0, 100), midway);
        assert_eq!(slide.place(midway).0, x);
        // Asking again for where it's already going doesn't start it over.
        slide.head_for((0, 100), midway + transition::DURATION / 4);
        assert_eq!(slide.start, midway);
    }

    #[test]
    fn cell_lines_are_thinner_than_outlines() {
        assert_eq!(cell_line(1), 1);
        assert_eq!(cell_line(2), 3);
        assert!(cell_line(2) < OUTLINE * 2);
    }
}
