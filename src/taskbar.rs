//! The task bar, along the bottom of every screen. A prototype, to go with `crate::layouts`.
//!
//! On its left is a cell for each layout, with the one that's up filled in, and a + that makes
//! another. Then come the windows: the ones the current layout shows first, in their apps'
//! colours, then a rule, then every other window, paler and narrower, each with the number of
//! the layout a click on it goes to. When there isn't room for them all at full width, the
//! other windows give theirs up first, down to just their icons, before the current layout's
//! windows lose any.
//!
//! Each window's button is drawn on its own, over the bar, so that when the windows change
//! places, as they do when another layout comes up, the buttons slide to where they belong
//! rather than jumping there. They take as long over it as the windows take to glide.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use cosmic_text::Weight;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::SolidColorRenderElement,
                Id, Kind,
            },
            gles::GlesRenderer,
            Color32F,
        },
    },
    desktop::Window,
    utils::{Logical, Physical, Point, Rectangle, Size, Transform},
};

use crate::{
    backend::Element,
    icons::{self, Icon},
    switcher::{draw_icon, icon_key},
    titlebar::{
        self, app_color, rgb, wash_out, Canvas, Rgb, TitlebarPainter, INK, OUTLINE, TITLE_TRACKING,
    },
    transition,
};

// Sizes are in logical pixels.
/// The bar's height, including the rule along its top.
pub const HEIGHT: i32 = 40;
/// Space between the bar's ends and what's on it.
const PADDING: i32 = 8;
/// Space above and below the cells.
const INSET: i32 = 4;
const LAYOUT_CELL: i32 = 24;
const LAYOUT_GAP: i32 = 2;
/// Space between the layouts and the windows.
const SECTION_GAP: i32 = 14;
/// Space between two windows' buttons.
const ENTRY_GAP: i32 = 3;
/// Space between the current layout's windows and the rest, which has a rule down the middle.
const GROUP_GAP: i32 = 18;
/// How wide a button is for a window the current layout shows, with room to spare and without.
const HERE_WIDTH: i32 = 190;
const HERE_MIN: i32 = 38;
/// The same for a window the current layout doesn't show.
const OTHER_WIDTH: i32 = 130;
const OTHER_MIN: i32 = 34;
/// A button narrower than this has only its icon on it.
const TITLE_FROM: i32 = 80;
const ICON: i32 = 18;
/// Space between a button's icon and its edge, and its title.
const ICON_GAP: i32 = 10;
/// Space between a button's far edge and what's nearest it.
const END_GAP: i32 = 7;
/// How thick the line round a cell is. Thinner than a window's outline.
const CELL_LINE: f32 = 1.5;
/// How thick the foot is under the button of the window that has the keyboard.
const FOOT: i32 = 3;
const TITLE_SIZE: f32 = 10.5;
const DIGIT_SIZE: f32 = 11.0;
const BADGE_SIZE: f32 = 9.5;

const PAPER: Rgb = rgb(0xf4f1ea);
/// The layout that's up.
const CURRENT: Rgb = rgb(0xffd84a);
/// A button for a window the current layout doesn't show.
const ELSEWHERE: Rgb = rgb(0xe6e2d8);
const ELSEWHERE_LINE: Rgb = rgb(0x9a968c);
const ELSEWHERE_TEXT: f32 = 0.55;
const EMPTY_LAYOUT_TEXT: f32 = 0.3;
const NEW_LAYOUT_TEXT: f32 = 0.55;

/// How many screen sizes' worth of bars to keep, before starting over.
const STRIPS_KEPT: usize = 4;

/// The part of the bar at some point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BarPart {
    /// A layout's cell.
    Layout(usize),
    /// The + that makes a new layout.
    NewLayout,
    /// The button of the window this far along `TaskbarView::entries`.
    Entry(usize),
    /// The bar around them.
    Bar,
}

/// A window on the bar.
pub struct Entry {
    pub window: Window,
    /// Whether the current layout shows it.
    pub here: bool,
    pub focused: bool,
    /// The layout a click goes to for a window that isn't here.
    pub home: Option<usize>,
}

/// What the bar shows.
pub struct TaskbarView {
    /// The windows the current layout shows, then the rest.
    pub entries: Vec<Entry>,
    pub current: usize,
    /// Whether each of the layouts there are shows any windows.
    pub occupied: Vec<bool>,
    /// Whether there can be more layouts than there are.
    pub can_add: bool,
}

impl TaskbarView {
    fn cells(&self, width: i32) -> Cells {
        let here = self.entries.iter().filter(|entry| entry.here).count();
        let others = self.entries.len() - here;
        Cells::new(self.occupied.len(), self.can_add, here, others, width)
    }

    /// The part of the bar at `pos`, on an output `output_size` big, if the bar is there.
    /// Buttons that are still sliding count as being where they're going.
    pub fn part_at(
        &self,
        output_size: Size<i32, Logical>,
        pos: Point<f64, Logical>,
    ) -> Option<BarPart> {
        let top = f64::from(output_size.h - HEIGHT);
        if pos.y < top || pos.y >= f64::from(output_size.h) || pos.x < 0.0 {
            return None;
        }
        let pos = Point::<f64, Logical>::from((pos.x, pos.y - top));
        Some(self.cells(output_size.w).part_at(pos))
    }
}

/// Where the bar's parts are, from its top-left corner.
struct Cells {
    layouts: Vec<Rectangle<i32, Logical>>,
    /// The + that makes a new layout, when there can be more.
    new_layout: Option<Rectangle<i32, Logical>>,
    /// The windows' buttons, in the view's order. The ones there's no room for at all are
    /// left out.
    entries: Vec<Rectangle<i32, Logical>>,
    /// Where the rule between the two lots of windows is, when there are both.
    rule: Option<i32>,
}

/// The top of the cells, from the bar's, and how tall they are.
const CELL_TOP: i32 = OUTLINE + INSET;
const CELL_HEIGHT: i32 = HEIGHT - OUTLINE - 2 * INSET;

impl Cells {
    /// The bar for `layouts` layouts, and a + if `can_add`, then `here` windows that the
    /// current layout shows and `others` that it doesn't, on an output `width` wide.
    fn new(layouts: usize, can_add: bool, here: usize, others: usize, width: i32) -> Self {
        let cell = |x: i32, w: i32| Rectangle::new((x, CELL_TOP).into(), (w, CELL_HEIGHT).into());
        let layout_cell =
            |i: usize| cell(PADDING + i as i32 * (LAYOUT_CELL + LAYOUT_GAP), LAYOUT_CELL);

        let layout_cells = layouts + usize::from(can_add);
        let start =
            PADDING + layout_cells as i32 * (LAYOUT_CELL + LAYOUT_GAP) - LAYOUT_GAP + SECTION_GAP;

        let (here, others) = (here as i32, others as i32);
        let both = here > 0 && others > 0;
        let gaps = (here - 1).max(0) * ENTRY_GAP
            + (others - 1).max(0) * ENTRY_GAP
            + if both { GROUP_GAP } else { 0 };
        let room = width - PADDING - start - gaps;
        let (here_width, other_width) = entry_widths(here, others, room);

        let mut entries = Vec::new();
        let mut rule = None;
        let mut x = start;
        for index in 0..here + others {
            let is_here = index < here;
            if index == here && both {
                rule = Some(x - ENTRY_GAP + GROUP_GAP / 2);
                x += GROUP_GAP - ENTRY_GAP;
            }
            let entry_width = if is_here { here_width } else { other_width };
            if x + entry_width > width - PADDING {
                break;
            }
            entries.push(cell(x, entry_width));
            x += entry_width + ENTRY_GAP;
        }
        Self {
            layouts: (0..layouts).map(layout_cell).collect(),
            new_layout: can_add.then(|| layout_cell(layouts)),
            entries,
            rule,
        }
    }

    fn part_at(&self, pos: Point<f64, Logical>) -> BarPart {
        let on = |cell: &Rectangle<i32, Logical>| cell.to_f64().contains(pos);
        if let Some(layout) = self.layouts.iter().position(on) {
            BarPart::Layout(layout)
        } else if self.new_layout.as_ref().is_some_and(on) {
            BarPart::NewLayout
        } else if let Some(entry) = self.entries.iter().position(on) {
            BarPart::Entry(entry)
        } else {
            BarPart::Bar
        }
    }
}

/// How wide the buttons are for `here` windows that the current layout shows and `others`
/// that it doesn't, with `room` to share between them. The others narrow first, and only once
/// they're down to their icons do the current layout's windows narrow too.
fn entry_widths(here: i32, others: i32, room: i32) -> (i32, i32) {
    let mut here_width = HERE_WIDTH;
    let mut other_width = OTHER_WIDTH;
    if here * here_width + others * other_width > room {
        if others > 0 {
            other_width = ((room - here * here_width) / others).clamp(OTHER_MIN, OTHER_WIDTH);
        }
        if here > 0 && here * here_width + others * other_width > room {
            here_width = ((room - others * other_width) / here).clamp(HERE_MIN, HERE_WIDTH);
        }
    }
    (here_width, other_width)
}

/// How thick the line round a cell is, in pixels, at a buffer scale.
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

/// What a window's button was painted from.
#[derive(PartialEq)]
struct ButtonLook {
    title: String,
    app_id: Option<String>,
    process: String,
    here: bool,
    focused: bool,
    home: Option<usize>,
    width: i32,
    buffer_scale: i32,
}

/// A window's button on one bar.
struct Button {
    window: Window,
    slide: Slide,
    painted: Option<(ButtonLook, MemoryRenderBuffer)>,
}

/// What the bar under the buttons was painted from.
#[derive(PartialEq)]
struct BackLook {
    current: usize,
    occupied: Vec<bool>,
    can_add: bool,
    width: i32,
    buffer_scale: i32,
}

/// The bar as it's drawn on outputs of one width and scale.
struct Strip {
    back: Option<(BackLook, MemoryRenderBuffer)>,
    buttons: Vec<Button>,
    /// The rule between the two lots of windows, which slides along with them.
    rule: Option<Slide>,
    rule_id: Id,
}

impl Default for Strip {
    fn default() -> Self {
        Self {
            back: None,
            buttons: Vec::new(),
            rule: None,
            rule_id: Id::new(),
        }
    }
}

/// By the name looked up and the size in pixels.
type Icons = HashMap<(String, i32), Option<Icon>>;

/// Paints the bar, and keeps where its buttons have got to. Icons are kept once looked up,
/// as the switcher's are.
pub struct TaskbarPainter {
    /// By output width and buffer scale.
    strips: HashMap<(i32, i32), Strip>,
    icons: Icons,
}

impl TaskbarPainter {
    pub fn new() -> Self {
        Self {
            strips: HashMap::new(),
            icons: HashMap::new(),
        }
    }

    /// Whether any button is still sliding to its place at `now`.
    pub fn is_moving(&self, now: Instant) -> bool {
        self.strips.values().any(|strip| {
            let buttons = strip.buttons.iter().map(|button| &button.slide);
            buttons.chain(&strip.rule).any(|slide| slide.is_moving(now))
        })
    }

    /// The bar, along the bottom of an output `size` big, front to back: the buttons where
    /// they've got to at `now`, with the ones on the move in front of the ones staying put,
    /// then the rule between them, and the bar they're on.
    pub fn elements(
        &mut self,
        renderer: &mut GlesRenderer,
        text: &mut TitlebarPainter,
        view: &TaskbarView,
        size: Size<i32, Logical>,
        scale: f64,
        now: Instant,
    ) -> Vec<Element> {
        let buffer_scale = scale.ceil() as i32;
        let key = (size.w, buffer_scale);
        // A screen that's being resized has a new width every frame.
        if !self.strips.contains_key(&key) && self.strips.len() >= STRIPS_KEPT {
            self.strips.clear();
        }
        let Self { strips, icons } = self;
        let strip = strips.entry(key).or_default();
        let cells = view.cells(size.w);
        let bar_top = size.h - HEIGHT;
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
            .inspect_err(|error| tracing::error!(?error, "failed to draw the task bar"))
            .ok()
        };

        // Each window's button heads for its cell, from wherever it was. A window that's new
        // to the bar starts out in its cell, and one with no cell has no button.
        let mut buttons = Vec::with_capacity(cells.entries.len());
        let mut flying = Vec::new();
        let mut resting = Vec::new();
        for (entry, cell) in view.entries.iter().zip(&cells.entries) {
            let place = (cell.loc.x, cell.size.w);
            let had = strip.buttons.iter().position(|b| b.window == entry.window);
            let mut button = match had {
                Some(index) => strip.buttons.swap_remove(index),
                None => Button {
                    window: entry.window.clone(),
                    slide: Slide::at(place, now),
                    painted: None,
                },
            };
            button.slide.head_for(place, now);

            let (x, width) = button.slide.place(now);
            let (title, app_id) = titlebar::toplevel_names(&entry.window);
            let look = ButtonLook {
                title,
                app_id,
                process: titlebar::process_name_of(&entry.window),
                here: entry.here,
                focused: entry.focused,
                home: entry.home,
                width: (width.round() as i32).max(1),
                buffer_scale,
            };
            if button.painted.as_ref().map(|(painted, _)| painted) != Some(&look) {
                let buffer = paint_button(text, icons, &look);
                button.painted = Some((look, buffer));
            }
            let (_, buffer) = button.painted.as_ref().expect("just painted");
            let drawn = draw(buffer, physical(x, bar_top + CELL_TOP));
            if button.slide.is_moving(now) {
                flying.extend(drawn);
            } else {
                resting.extend(drawn);
            }
            buttons.push(button);
        }
        strip.buttons = buttons;

        strip.rule = cells.rule.map(|x| {
            let mut slide = strip.rule.take().unwrap_or_else(|| Slide::at((x, 0), now));
            slide.head_for((x, 0), now);
            slide
        });
        let rule = strip.rule.as_ref().map(|slide| {
            let line = OUTLINE * buffer_scale;
            let (x, _) = slide.place(now);
            let top = physical(x, bar_top + CELL_TOP).to_i32_round::<i32>();
            let bottom = physical(x, bar_top + CELL_TOP + CELL_HEIGHT).to_i32_round::<i32>();
            let area = Rectangle::new(
                (top.x - line / 2, top.y).into(),
                (line, bottom.y - top.y).into(),
            );
            let ink = Color32F::new(INK[0], INK[1], INK[2], 1.0);
            SolidColorRenderElement::new(strip.rule_id.clone(), area, 0, ink, Kind::Unspecified)
        });

        let look = BackLook {
            current: view.current,
            occupied: view.occupied.clone(),
            can_add: view.can_add,
            width: size.w,
            buffer_scale,
        };
        if strip.back.as_ref().map(|(painted, _)| painted) != Some(&look) {
            let buffer = paint_back(text, &look, &cells);
            strip.back = Some((look, buffer));
        }
        let (_, back) = strip.back.as_ref().expect("just painted");
        let back = draw(back, physical(0.0, bar_top));

        let mut elements = flying;
        elements.extend(resting);
        elements.extend(rule.map(Element::from));
        elements.extend(back);
        elements
    }
}

/// Where text `size` high sits to be centred between `top` and `bottom`, at a scale of `s`.
fn baseline(top: i32, bottom: i32, size: f32, s: f32) -> f32 {
    (top + bottom) as f32 / 2.0 + titlebar::CAP_HEIGHT * size * s / 2.0
}

/// Outlines the rectangle from (`x0`, `y0`) to (`x1`, `y1`) in `edge`, `line` thick, and fills
/// it with `fill`.
#[allow(clippy::too_many_arguments)]
fn slab(canvas: &mut Canvas, x0: i32, y0: i32, x1: i32, y1: i32, line: i32, edge: Rgb, fill: Rgb) {
    canvas.fill(x0, y0, x1, y1, edge);
    canvas.fill(x0 + line, y0 + line, x1 - line, y1 - line, fill);
}

/// The bar itself: paper with a rule along its top, the layouts' cells, and the +.
fn paint_back(text: &mut TitlebarPainter, look: &BackLook, cells: &Cells) -> MemoryRenderBuffer {
    let scale = look.buffer_scale;
    let s = scale as f32;
    let (width, height) = (look.width * scale, HEIGHT * scale);
    let line = cell_line(scale);

    let mut canvas = Canvas::new(width, height, PAPER);
    canvas.fill(0, 0, width, OUTLINE * scale, INK);

    let corners = |cell: &Rectangle<i32, Logical>| {
        let (x0, y0) = (cell.loc.x * scale, cell.loc.y * scale);
        (x0, y0, x0 + cell.size.w * scale, y0 + cell.size.h * scale)
    };
    let mut label = |canvas: &mut Canvas, cell, label: &str, opacity: f32| {
        let (x0, y0, x1, y1) = corners(cell);
        let label = text.shape(label, Weight::EXTRA_BOLD, DIGIT_SIZE * s, 0.0);
        let x = (x0 + x1) as f32 / 2.0 - label.width() / 2.0;
        let y = baseline(y0, y1, DIGIT_SIZE, s);
        text.draw_text(canvas, &label, x, y, opacity);
    };
    for (layout, cell) in cells.layouts.iter().enumerate() {
        let current = layout == look.current;
        let occupied = look.occupied[layout];
        let (x0, y0, x1, y1) = corners(cell);
        if current {
            slab(&mut canvas, x0, y0, x1, y1, line, INK, CURRENT);
        } else if occupied {
            slab(&mut canvas, x0, y0, x1, y1, line, INK, PAPER);
        }
        let opacity = if current || occupied {
            1.0
        } else {
            EMPTY_LAYOUT_TEXT
        };
        label(&mut canvas, cell, &(layout + 1).to_string(), opacity);
    }
    if let Some(cell) = &cells.new_layout {
        label(&mut canvas, cell, "+", NEW_LAYOUT_TEXT);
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

/// A window's button: its icon, and if there's room its title, on its app's colour if the
/// current layout shows it and on grey if not. A window that isn't here has the number of
/// the layout a click goes to at its far end.
fn paint_button(
    text: &mut TitlebarPainter,
    icons: &mut Icons,
    look: &ButtonLook,
) -> MemoryRenderBuffer {
    let scale = look.buffer_scale;
    let s = scale as f32;
    let (width, height) = (look.width * scale, CELL_HEIGHT * scale);
    let line = cell_line(scale);

    let app = look.app_id.as_deref().unwrap_or(&look.process);
    let color = app_color(app);
    let (edge, fill, opacity) = match (look.here, look.focused) {
        (true, true) => (INK, color, 1.0),
        (true, false) => (INK, wash_out(color), 1.0),
        (false, _) => (ELSEWHERE_LINE, ELSEWHERE, ELSEWHERE_TEXT),
    };
    let mut canvas = Canvas::new(width, height, edge);
    canvas.fill(line, line, width - line, height - line, fill);
    if look.focused {
        canvas.fill(0, height - FOOT * scale, width, height, INK);
    }

    let icon_pixels = ICON * scale;
    let with_title = look.width >= TITLE_FROM;
    let icon_left = if with_title {
        ICON_GAP * scale
    } else {
        (width - icon_pixels) / 2
    };
    let icon_top = (height - icon_pixels) / 2;
    let tint = (!look.here).then_some(wash_out as fn(Rgb) -> Rgb);
    let key = (icon_key(look.app_id.as_deref(), &look.process), icon_pixels);
    let icon = icons
        .entry(key)
        .or_insert_with(|| icons::find(look.app_id.as_deref(), &look.process, icon_pixels));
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
            let letter = text.shape(&initial, Weight::EXTRA_BOLD, DIGIT_SIZE * s, 0.0);
            let x = (icon_left + right) as f32 / 2.0 - letter.width() / 2.0;
            let y = baseline(icon_top, bottom, DIGIT_SIZE, s);
            text.draw_text(&mut canvas, &letter, x, y, opacity);
        }
    }

    if with_title {
        let mut text_right = (width - END_GAP * scale) as f32;
        if let Some(home) = look.home.filter(|_| !look.here) {
            let badge = text.shape(
                &(home + 1).to_string(),
                Weight::EXTRA_BOLD,
                BADGE_SIZE * s,
                0.0,
            );
            let x = text_right - badge.width();
            let y = baseline(0, height, BADGE_SIZE, s);
            text.draw_text(&mut canvas, &badge, x, y, 1.0);
            text_right = x - END_GAP as f32 * s;
        }

        let title = if look.title.is_empty() {
            &look.process
        } else {
            &look.title
        };
        let text_left = (icon_left + icon_pixels + ICON_GAP * scale) as f32;
        let ellipsis = text.shape("…", Weight::EXTRA_BOLD, TITLE_SIZE * s, TITLE_TRACKING);
        let title = text
            .shape(
                &title.to_uppercase(),
                Weight::EXTRA_BOLD,
                TITLE_SIZE * s,
                TITLE_TRACKING,
            )
            .fit(text_right - text_left, &ellipsis);
        let y = baseline(0, height, TITLE_SIZE, s);
        text.draw_text(&mut canvas, &title, text_left, y, opacity);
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
    fn with_room_to_spare_every_button_is_full_width() {
        assert_eq!(entry_widths(2, 3, 2000), (HERE_WIDTH, OTHER_WIDTH));
        assert_eq!(entry_widths(0, 0, 100), (HERE_WIDTH, OTHER_WIDTH));
    }

    #[test]
    fn the_other_windows_narrow_before_the_current_layouts_do() {
        // Two here want 380, leaving 220 for four others.
        assert_eq!(entry_widths(2, 4, 600), (HERE_WIDTH, 55));
        // The others are down to their icons, and the two here share what's left.
        assert_eq!(entry_widths(2, 4, 400), (132, OTHER_MIN));
    }

    #[test]
    fn nothing_narrows_past_its_icon() {
        assert_eq!(entry_widths(10, 10, 100), (HERE_MIN, OTHER_MIN));
    }

    #[test]
    fn the_bar_knows_what_a_point_is_on() {
        // Four layouts and the + are 24 across and 2 apart from 8 in. The windows start at
        // 150: two here at 190 across and 3 apart, a gap with a rule in it, then one more at
        // 130.
        let cells = Cells::new(4, true, 2, 1, 1280);
        let part_at = |x: f64, y: f64| cells.part_at((x, y).into());
        assert_eq!(part_at(10.0, 20.0), BarPart::Layout(0));
        assert_eq!(part_at(33.0, 20.0), BarPart::Bar);
        assert_eq!(part_at(35.0, 20.0), BarPart::Layout(1));
        assert_eq!(part_at(100.0, 20.0), BarPart::Layout(3));
        assert_eq!(part_at(120.0, 20.0), BarPart::NewLayout);
        assert_eq!(part_at(140.0, 20.0), BarPart::Bar);
        assert_eq!(part_at(152.0, 20.0), BarPart::Entry(0));
        assert_eq!(part_at(344.0, 20.0), BarPart::Entry(1));
        assert_eq!(cells.rule, Some(542));
        assert_eq!(part_at(542.0, 20.0), BarPart::Bar);
        assert_eq!(part_at(552.0, 20.0), BarPart::Entry(2));
        // Above the cells, on the rule along the bar's top.
        assert_eq!(part_at(152.0, 3.0), BarPart::Bar);
    }

    #[test]
    fn with_every_layout_there_can_be_there_is_no_plus() {
        let cells = Cells::new(9, false, 0, 0, 1280);
        assert_eq!(cells.layouts.len(), 9);
        assert!(cells.new_layout.is_none());
        // Where a tenth cell would be.
        assert_eq!(cells.part_at((250.0, 20.0).into()), BarPart::Bar);
    }

    #[test]
    fn buttons_with_no_room_at_all_are_left_off() {
        // 150 in, with 8 kept clear at the end, leaves room for two icons and a gap.
        let cells = Cells::new(4, true, 5, 0, 150 + HERE_MIN + ENTRY_GAP + HERE_MIN + 8);
        assert_eq!(cells.entries.len(), 2);
    }

    #[test]
    fn a_button_slides_from_where_it_is_to_where_its_going() {
        let start = Instant::now();
        let mut slide = Slide::at((100, 190), start);
        assert!(!slide.is_moving(start));
        slide.head_for((400, 130), start);
        assert!(slide.is_moving(start));
        assert_eq!(slide.place(start), (100.0, 190.0));
        let end = start + transition::DURATION;
        assert_eq!(slide.place(end), (400.0, 130.0));
        assert!(!slide.is_moving(end));
    }

    #[test]
    fn a_button_sent_somewhere_else_mid_slide_sets_out_from_where_it_had_got_to() {
        let start = Instant::now();
        let mut slide = Slide::at((100, 190), start);
        slide.head_for((400, 190), start);
        let midway = start + transition::DURATION / 2;
        let (x, _) = slide.place(midway);
        assert!(x > 100.0 && x < 400.0);
        slide.head_for((100, 190), midway);
        assert_eq!(slide.place(midway), (x, 190.0));
        // Heading where it's already going doesn't start it over.
        slide.head_for((100, 190), midway + Duration::from_millis(50));
        assert_eq!(slide.start, midway);
    }

    #[test]
    fn cell_lines_are_thinner_than_outlines() {
        assert_eq!(cell_line(1), 1);
        assert_eq!(cell_line(2), 3);
        assert!(cell_line(2) < OUTLINE * 2);
    }
}
