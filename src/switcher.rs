//! The window switcher. Alt+Tab steps through the windows from the most recently used, with
//! a strip of their icons across the screen and every window but the chosen one faded, and
//! letting go of Alt lands on the chosen one. The windows the current layout shows come first,
//! as they do in the task bar, and the rest come after them. Landing on one of the rest brings
//! up the layout it was most recently used in.
//!
//! The pointer works the strip too. Moving it over an icon chooses that window, and clicking
//! an icon lands on it. A pointer that's merely sitting where the strip comes up chooses
//! nothing until it's moved.

use std::{cell::Cell, cmp::Reverse, collections::HashMap, time::Instant};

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
    desktop::Window,
    utils::{Logical, Point, Rectangle, Size, Transform},
};

use crate::{
    fade,
    icons::{self, Icon},
    state::State,
    titlebar::{
        self, app_color, rgb, wash_out, Canvas, Rgb, TitlebarPainter, INK, OUTLINE, TITLE_TRACKING,
    },
};
use cosmic_text::Weight;

// Sizes are in logical pixels.
const PADDING: i32 = 16;
/// A cell in the strip, holding one window's icon.
const CELL: i32 = 72;
const CELL_GAP: i32 = 8;
/// The room the divider takes between the windows on screen and the others, which is a rule
/// with a cell gap either side of it, less the one gap that's between any two cells.
const DIVIDER: i32 = OUTLINE + CELL_GAP;
/// How far the divider stops short of the top and bottom of the cells.
const DIVIDER_INSET: i32 = 8;
const ICON: i32 = 48;
/// Space between the strip and the chosen window's title under it.
const CAPTION_GAP: i32 = 10;
const CAPTION_HEIGHT: i32 = 14;
const CAPTION_SIZE: f32 = 12.0;
/// The letter on a tile standing in for an icon that couldn't be found.
const INITIAL_SIZE: f32 = 24.0;
/// The slab's colour.
const PAPER: Rgb = rgb(0xf4f1ea);
/// How far the pointer has to get from where it was resting before it chooses windows, so
/// that a nudge too small to be meant doesn't.
const POINTER_SLOP: f64 = 6.0;

/// Which windows are being switched between, and which one the cursor is on. The windows on
/// screen come first and the others after, each lot most recently used first.
pub struct Switcher {
    windows: Vec<Window>,
    /// How many of them, from the start, were on screen when the switcher came up.
    here: usize,
    cursor: usize,
    /// Where the pointer was when the keyboard last moved the cursor. Until it gets away from
    /// there it chooses nothing, however it's nudged, so the strip coming up under the pointer
    /// leaves the choice with the keyboard.
    pointer_rest: Option<Point<f64, Logical>>,
}

/// The part of the strip at some point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StripPart {
    /// The cell of the window this far along the strip.
    Cell(usize),
    /// The slab around the cells.
    Slab,
}

/// Where the strip's parts are, in logical pixels.
struct Layout {
    count: i32,
    /// How many cells come before the divider, when there are cells on both sides of one.
    split: Option<i32>,
    /// The slab's size.
    size: Size<i32, Logical>,
    /// The first cell's left edge, from the slab's. The row sits centred, so this is off the
    /// slab when the slab was cut down to fit the screen.
    row_left: i32,
}

impl Layout {
    /// The strip for `count` windows, the first `here` of them on screen, on an output
    /// `output_width` wide.
    fn new(count: usize, here: usize, output_width: i32) -> Self {
        let (count, here) = (count as i32, here as i32);
        let split = (0 < here && here < count).then_some(here);
        let divider = if split.is_some() { DIVIDER } else { 0 };
        let row_width = count * CELL + (count - 1).max(0) * CELL_GAP + divider;
        let max_width = output_width - 2 * PADDING;
        let width = (row_width + 2 * PADDING).min(max_width.max(CELL));
        let height = PADDING + CELL + CAPTION_GAP + CAPTION_HEIGHT + PADDING;
        Self {
            count,
            split,
            size: (width, height).into(),
            row_left: (width - row_width) / 2,
        }
    }

    /// The slab's top-left corner on an output `output_size` big, which it's in the middle of.
    fn location(&self, output_size: Size<i32, Logical>) -> Point<i32, Logical> {
        (
            (output_size.w - self.size.w) / 2,
            (output_size.h - self.size.h) / 2,
        )
            .into()
    }

    /// A cell's left edge, from the slab's.
    fn cell_left(&self, index: i32) -> i32 {
        let past_divider = self.split.is_some_and(|split| index >= split);
        let divider = if past_divider { DIVIDER } else { 0 };
        self.row_left + index * (CELL + CELL_GAP) + divider
    }

    /// The divider's left edge, from the slab's, if there is one.
    fn divider_left(&self) -> Option<i32> {
        self.split
            .map(|split| self.cell_left(split) - CELL_GAP - OUTLINE)
    }

    /// The part of the strip at `pos` on an output `output_size` big.
    fn part_at(
        &self,
        output_size: Size<i32, Logical>,
        pos: Point<f64, Logical>,
    ) -> Option<StripPart> {
        let slab = Rectangle::new(self.location(output_size), self.size).to_f64();
        if !slab.contains(pos) {
            return None;
        }
        let x = pos.x - slab.loc.x;
        let y = pos.y - slab.loc.y - PADDING as f64;
        let cell = (0..self.count).find(|&index| {
            let left = self.cell_left(index) as f64;
            (left..left + CELL as f64).contains(&x)
        });
        Some(match cell {
            Some(index) if (0.0..CELL as f64).contains(&y) => StripPart::Cell(index as usize),
            _ => StripPart::Slab,
        })
    }
}

/// Whether a pointer that was resting at `rest` has got far enough away by `location` to
/// start choosing windows.
fn has_left(rest: Point<f64, Logical>, location: Point<f64, Logical>) -> bool {
    let offset = location - rest;
    offset.x.hypot(offset.y) >= POINTER_SLOP
}

/// What the switcher shows: the windows in order, and the one chosen.
pub struct SwitcherView {
    pub windows: Vec<Window>,
    /// How many of them, from the start, the current layout shows. The rest come after a
    /// divider.
    pub here: usize,
    pub cursor: usize,
}

/// When a window was last focused, kept in its user data.
#[derive(Default)]
struct LastFocused(Cell<Option<Instant>>);

/// Call when `window` gets the focus, for the switcher to know how recently it was used.
pub fn note_focused(window: &Window) {
    let last = window.user_data().get_or_insert(LastFocused::default);
    last.0.set(Some(Instant::now()));
}

fn last_focused(window: &Window) -> Option<Instant> {
    window.user_data().get::<LastFocused>()?.0.get()
}

/// Sorts `windows` into the most recently used first, by when each was last used, leaving the
/// ones never used at the end in the order they came.
fn most_recent_first<T>(windows: &mut [T], last_used: impl Fn(&T) -> Option<Instant>) {
    windows.sort_by_key(|window| Reverse(last_used(window)));
}

impl SwitcherView {
    /// The window under the cursor.
    pub fn chosen(&self) -> Option<&Window> {
        self.windows.get(self.cursor)
    }
}

impl State {
    /// Alt+Tab: starts switching with the cursor on the next most recently used window, or
    /// moves the cursor along if already switching. Shift+Tab goes the other way.
    pub fn switch_window(&mut self, backwards: bool) {
        if self.switcher.is_none() {
            // The stack can't say which was used last, because a window that's always on top
            // is above the rest whether it was or not.
            let mut windows: Vec<Window> = self.space.elements().rev().cloned().collect();
            most_recent_first(&mut windows, last_focused);
            let on_screen = windows.len();
            // Then the windows this layout doesn't show.
            let others = self.layouts.windows().iter();
            let mut others: Vec<Window> = others
                .filter(|window| !self.is_on_screen(window))
                .cloned()
                .collect();
            most_recent_first(&mut others, last_focused);
            windows.extend(others);
            if windows.is_empty() {
                return;
            }
            // The cursor starts on the window in use, to step off it. With nothing on screen
            // there isn't one, and the first step forwards is onto the first window.
            let cursor = if on_screen == 0 && !backwards {
                windows.len() - 1
            } else {
                0
            };
            self.switcher = Some(Switcher {
                windows,
                here: on_screen,
                cursor,
                pointer_rest: None,
            });
            // The strip is over whatever the pointer was on.
            self.refresh_pointer_focus();
        }
        self.move_switch_cursor(if backwards { -1 } else { 1 });
    }

    /// Moves the cursor along from the keyboard.
    pub fn move_switch_cursor(&mut self, by: isize) {
        self.prune_switcher();
        let pointer = self.pointer_location();
        if let Some(switcher) = &mut self.switcher {
            let len = switcher.windows.len() as isize;
            switcher.cursor = (switcher.cursor as isize + by).rem_euclid(len) as usize;
            switcher.pointer_rest = Some(pointer);
        }
    }

    /// Call when the user moves the pointer to `location`: over a window's cell in the strip,
    /// that chooses the window. Only the pointer being moved does, and not by a nudge, so one
    /// that's just sitting where the strip is leaves the choice alone.
    pub fn switcher_pointer_moved(&mut self, location: Point<f64, Logical>) {
        // A drag that's still going isn't aimed at the strip.
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if pointer.is_grabbed() {
            return;
        }
        let part = self.switcher_under(location);
        let Some(switcher) = &mut self.switcher else {
            return;
        };
        if let Some(rest) = switcher.pointer_rest {
            if !has_left(rest, location) {
                return;
            }
            switcher.pointer_rest = None;
        }
        if let Some(StripPart::Cell(index)) = part {
            switcher.cursor = index;
        }
    }

    /// A click on the strip: on a window's cell, it lands on that window, as letting go of
    /// Alt with the cursor there would. Anywhere else on the strip it does nothing.
    pub fn click_switcher(&mut self, part: StripPart) {
        let StripPart::Cell(index) = part else {
            return;
        };
        if let Some(switcher) = &mut self.switcher {
            switcher.cursor = index.min(switcher.windows.len() - 1);
        }
        self.finish_switch();
    }

    /// The part of the switcher's strip at `pos`, if the switcher is up and its strip is there.
    pub fn switcher_under(&self, pos: Point<f64, Logical>) -> Option<StripPart> {
        let switcher = self.switcher.as_ref()?;
        // Every output shows the strip.
        let geometry = self.space.output_geometry(self.output_at(pos)?)?;
        Layout::new(switcher.windows.len(), switcher.here, geometry.size.w)
            .part_at(geometry.size, pos - geometry.loc.to_f64())
    }

    /// Puts the switcher away without changing anything.
    pub fn cancel_switch(&mut self) {
        if self.switcher.take().is_some() {
            // The strip was over whatever the pointer is on now.
            self.refresh_pointer_focus();
        }
    }

    /// Letting go of Alt: focuses the window under the cursor, bringing up a layout that shows
    /// it if this one doesn't.
    pub fn finish_switch(&mut self) {
        self.prune_switcher();
        if let Some(switcher) = self.switcher.take() {
            let window = switcher.windows[switcher.cursor].clone();
            self.show_window(&window);
            // The strip has gone from over the pointer, and the windows under it have moved.
            self.refresh_pointer_focus();
        }
    }

    pub fn is_switching(&self) -> bool {
        self.switcher.is_some()
    }

    /// Drops windows that closed while the switcher was up, keeping the cursor on the same
    /// window if it's still there, and puts the switcher away once no windows are left.
    fn prune_switcher(&mut self) {
        let Some(switcher) = &mut self.switcher else {
            return;
        };
        let chosen = switcher.windows[switcher.cursor].clone();
        let open = self.layouts.windows();
        let before = &switcher.windows[..switcher.here];
        switcher.here = before.iter().filter(|w| open.contains(w)).count();
        switcher.windows.retain(|window| open.contains(window));
        if switcher.windows.is_empty() {
            self.switcher = None;
            self.refresh_pointer_focus();
            return;
        }
        switcher.cursor = switcher
            .windows
            .iter()
            .position(|window| *window == chosen)
            .unwrap_or_else(|| switcher.cursor.min(switcher.windows.len() - 1));
    }

    /// Call each frame: keeps the switcher's list current, and sends every window fading
    /// the way it should be going.
    pub fn switcher_tick(&mut self, now: Instant) {
        self.prune_switcher();
        let chosen = self
            .switcher
            .as_ref()
            .map(|switcher| switcher.windows[switcher.cursor].clone());
        for window in self.space.elements() {
            let faded = chosen.as_ref().is_some_and(|chosen| chosen != window);
            fade::set_target(window, if faded { 1.0 } else { 0.0 }, now);
        }
    }

    /// How faded each window is at `now`, leaving out the ones that aren't at all.
    pub fn window_fades(&self, now: Instant) -> Vec<(Window, f32)> {
        self.space
            .elements()
            .map(|window| (window.clone(), fade::amount(window, now)))
            .filter(|(_, amount)| *amount > 0.0)
            .collect()
    }

    pub fn switcher_view(&self) -> Option<SwitcherView> {
        self.switcher.as_ref().map(|switcher| SwitcherView {
            windows: switcher.windows.clone(),
            here: switcher.here,
            cursor: switcher.cursor,
        })
    }
}

/// What the strip showed last time, to know whether to paint it again.
#[derive(PartialEq)]
struct Appearance {
    /// Each window's title, app ID and process name.
    entries: Vec<(String, Option<String>, String)>,
    /// How many of them come before the divider.
    here: usize,
    cursor: usize,
    output_width: i32,
    buffer_scale: i32,
}

/// Paints the strip of icons. Icons are kept once looked up, since finding one means reading
/// through the icon themes.
pub struct SwitcherPainter {
    painted: Option<(Appearance, MemoryRenderBuffer)>,
    /// By the name looked up and the size in pixels.
    icons: HashMap<(String, i32), Option<Icon>>,
}

impl SwitcherPainter {
    pub fn new() -> Self {
        Self {
            painted: None,
            icons: HashMap::new(),
        }
    }

    /// The strip, in the middle of an output `size` big.
    pub fn element(
        &mut self,
        renderer: &mut GlesRenderer,
        text: &mut TitlebarPainter,
        view: &SwitcherView,
        size: Size<i32, Logical>,
        scale: f64,
    ) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
        let appearance = Appearance {
            entries: view
                .windows
                .iter()
                .map(|window| {
                    let (title, app_id) = titlebar::toplevel_names(window);
                    (title, app_id, titlebar::process_name_of(window))
                })
                .collect(),
            here: view.here,
            cursor: view.cursor,
            output_width: size.w,
            buffer_scale: scale.ceil() as i32,
        };
        let layout = Layout::new(appearance.entries.len(), appearance.here, size.w);
        if self.painted.as_ref().map(|(a, ..)| a) != Some(&appearance) {
            let buffer = self.paint(text, &appearance, &layout);
            self.painted = Some((appearance, buffer));
        }
        let (_, buffer) = self.painted.as_ref().expect("just painted");

        let location = layout.location(size);
        MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            location.to_physical_precise_round::<_, i32>(scale).to_f64(),
            buffer,
            None,
            None,
            None,
            Kind::Unspecified,
        )
    }

    /// The icon for an app, `pixels` across, if one can be found.
    fn icon(&mut self, app_id: Option<&str>, process: &str, pixels: i32) -> Option<&Icon> {
        self.icons
            .entry((icon_key(app_id, process), pixels))
            .or_insert_with(|| icons::find(app_id, process, pixels))
            .as_ref()
    }

    /// A paper slab outlined in black, with a cell per window across it, a rule between the
    /// windows the current layout shows and the others, and the chosen window's title
    /// underneath. The chosen cell is filled in its app's colour, and the other
    /// icons are washed out like the windows behind them.
    fn paint(
        &mut self,
        text: &mut TitlebarPainter,
        appearance: &Appearance,
        layout: &Layout,
    ) -> MemoryRenderBuffer {
        let scale = appearance.buffer_scale;
        let s = scale as f32;

        let icon_pixels = ICON * scale;
        for (_, app_id, process) in &appearance.entries {
            self.icon(app_id.as_deref(), process, icon_pixels);
        }

        let (width, height) = (layout.size.w * scale, layout.size.h * scale);

        let mut canvas = Canvas::new(width, height, PAPER);
        let line = OUTLINE * scale;
        canvas.fill(0, 0, width, line, INK);
        canvas.fill(0, height - line, width, height, INK);
        canvas.fill(0, 0, line, height, INK);
        canvas.fill(width - line, 0, width, height, INK);

        let row_top = PADDING * scale;
        if let Some(left) = layout.divider_left() {
            let inset = DIVIDER_INSET * scale;
            canvas.fill(
                left * scale,
                row_top + inset,
                (left + OUTLINE) * scale,
                row_top + CELL * scale - inset,
                INK,
            );
        }
        for (i, (_, app_id, process)) in appearance.entries.iter().enumerate() {
            let chosen = i == appearance.cursor;
            let cell_left = layout.cell_left(i as i32) * scale;
            let color = app_color(app_id.as_deref().unwrap_or(process));
            let cell_size = CELL * scale;
            if chosen {
                canvas.fill(
                    cell_left,
                    row_top,
                    cell_left + cell_size,
                    row_top + cell_size,
                    INK,
                );
                canvas.fill(
                    cell_left + line,
                    row_top + line,
                    cell_left + cell_size - line,
                    row_top + cell_size - line,
                    color,
                );
            }

            let icon_left = cell_left + (cell_size - icon_pixels) / 2;
            let icon_top = row_top + (cell_size - icon_pixels) / 2;
            let tint = if chosen {
                None
            } else {
                Some(wash_out as fn(Rgb) -> Rgb)
            };
            match self
                .icons
                .get(&(icon_key(app_id.as_deref(), process), icon_pixels))
            {
                Some(Some(icon)) => {
                    // Centred in the room the icon has, in case it isn't square.
                    let left = icon_left + (icon_pixels - icon.width) / 2;
                    let top = icon_top + (icon_pixels - icon.height) / 2;
                    draw_icon(&mut canvas, icon, left, top, tint);
                }
                _ => {
                    let initial = app_id
                        .as_deref()
                        .filter(|_| process.is_empty())
                        .unwrap_or(process)
                        .chars()
                        .next()
                        .map(|c| c.to_uppercase().to_string())
                        .unwrap_or_else(|| "?".to_string());
                    let tile = tint.map_or(color, |wash| wash(color));
                    paint_tile(
                        &mut canvas,
                        text,
                        &initial,
                        icon_left,
                        icon_top,
                        icon_pixels,
                        tile,
                        s,
                    );
                }
            }
        }

        // The chosen window's title, or its process when it has no title yet.
        let (title, _, process) = &appearance.entries[appearance.cursor];
        let caption = if title.is_empty() { process } else { title };
        let ellipsis = text.shape("…", Weight::EXTRA_BOLD, CAPTION_SIZE * s, TITLE_TRACKING);
        let caption = text
            .shape(
                &caption.to_uppercase(),
                Weight::EXTRA_BOLD,
                CAPTION_SIZE * s,
                TITLE_TRACKING,
            )
            .fit((width - 2 * PADDING * scale) as f32, &ellipsis);
        let caption_top = (row_top + CELL * scale + CAPTION_GAP * scale) as f32;
        let baseline = caption_top
            + (CAPTION_HEIGHT as f32 * s + titlebar::CAP_HEIGHT * CAPTION_SIZE * s) / 2.0;
        let left = (width as f32 - caption.width()) / 2.0;
        text.draw_text(&mut canvas, &caption, left, baseline, 1.0);

        MemoryRenderBuffer::from_slice(
            &canvas.into_argb(),
            Fourcc::Argb8888,
            (width, height),
            scale,
            Transform::Normal,
            None,
        )
    }
}

/// What an app's icon is kept under.
pub(crate) fn icon_key(app_id: Option<&str>, process: &str) -> String {
    format!("{}\0{process}", app_id.unwrap_or_default())
}

/// Blends `icon` onto the canvas with its top-left corner at (`left`, `top`), with its colours
/// put through `tint` if there is one.
pub(crate) fn draw_icon(
    canvas: &mut Canvas,
    icon: &Icon,
    left: i32,
    top: i32,
    tint: Option<fn(Rgb) -> Rgb>,
) {
    for y in 0..icon.height {
        for x in 0..icon.width {
            let [r, g, b, a] = icon.pixels[(y * icon.width + x) as usize];
            if a <= 0.0 {
                continue;
            }
            let color = tint.map_or([r, g, b], |tint| tint([r, g, b]));
            canvas.blend(left + x, top + y, color, a);
        }
    }
}

/// A tile standing in for an icon that couldn't be found: a square in the app's colour,
/// outlined, with the app's initial on it.
#[allow(clippy::too_many_arguments)]
fn paint_tile(
    canvas: &mut Canvas,
    text: &mut TitlebarPainter,
    initial: &str,
    left: i32,
    top: i32,
    size: i32,
    color: Rgb,
    s: f32,
) {
    let line = (OUTLINE as f32 * s) as i32;
    canvas.fill(left, top, left + size, top + size, INK);
    canvas.fill(
        left + line,
        top + line,
        left + size - line,
        top + size - line,
        color,
    );
    let letter = text.shape(initial, Weight::EXTRA_BOLD, INITIAL_SIZE * s, 0.0);
    let x = left as f32 + (size as f32 - letter.width()) / 2.0;
    let baseline = top as f32 + (size as f32 + titlebar::CAP_HEIGHT * INITIAL_SIZE * s) / 2.0;
    text.draw_text(canvas, &letter, x, baseline, 1.0);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_switcher_goes_by_when_windows_were_used_not_where_they_are() {
        let start = Instant::now();
        let at = |seconds| Some(start + Duration::from_secs(seconds));
        // From the top of the stack down. The first is always on top, and was used before the
        // one under it. The last two have never been used.
        let mut windows = [
            ("pip", at(1)),
            ("editor", at(3)),
            ("new", None),
            ("terminal", at(2)),
            ("old", None),
        ];
        most_recent_first(&mut windows, |(_, used)| *used);
        assert_eq!(
            windows.map(|(name, _)| name),
            ["editor", "terminal", "pip", "new", "old"]
        );
    }

    #[test]
    fn the_strip_knows_which_cell_a_point_is_on() {
        // Three windows make a slab 264 by 128, which on this output is at (368, 336), with
        // cells 72 across and 8 apart starting 16 in from its corner.
        let output = Size::from((1000, 800));
        let layout = Layout::new(3, 3, output.w);
        let part_at = |x: f64, y: f64| layout.part_at(output, (x, y).into());
        assert_eq!(part_at(384.0, 352.0), Some(StripPart::Cell(0)));
        assert_eq!(part_at(455.5, 423.5), Some(StripPart::Cell(0)));
        assert_eq!(part_at(500.0, 380.0), Some(StripPart::Cell(1)));
        assert_eq!(part_at(615.0, 380.0), Some(StripPart::Cell(2)));
        // Between two cells, on the padding, and on the caption.
        assert_eq!(part_at(460.0, 380.0), Some(StripPart::Slab));
        assert_eq!(part_at(370.0, 380.0), Some(StripPart::Slab));
        assert_eq!(part_at(620.0, 380.0), Some(StripPart::Slab));
        assert_eq!(part_at(500.0, 440.0), Some(StripPart::Slab));
        // Off the slab.
        assert_eq!(part_at(360.0, 380.0), None);
        assert_eq!(part_at(500.0, 470.0), None);
    }

    #[test]
    fn a_strip_cut_down_to_fit_only_has_the_cells_that_show() {
        // Five windows want 424 across, and get 168, at 16 from the left. The row stays
        // centred, so the middle cell is whole and its neighbours are cut off at the edges.
        let output = Size::from((200, 400));
        let layout = Layout::new(5, 5, output.w);
        let part_at = |x: f64| layout.part_at(output, (x, 200.0).into());
        assert_eq!(part_at(10.0), None);
        assert_eq!(part_at(20.0), Some(StripPart::Cell(1)));
        assert_eq!(part_at(60.0), Some(StripPart::Slab));
        assert_eq!(part_at(100.0), Some(StripPart::Cell(2)));
        assert_eq!(part_at(180.0), Some(StripPart::Cell(3)));
        assert_eq!(part_at(190.0), None);
    }

    #[test]
    fn a_resting_pointer_has_to_be_moved_to_choose() {
        let rest = Point::from((500.0, 380.0));
        assert!(!has_left(rest, rest));
        assert!(!has_left(rest, (503.0, 378.0).into()));
        assert!(has_left(rest, (500.0, 386.0).into()));
        assert!(has_left(rest, (460.0, 380.0).into()));
    }

    #[test]
    fn a_divider_parts_the_windows_on_screen_from_the_others() {
        let output: Size<i32, Logical> = (1000, 600).into();
        let layout = Layout::new(4, 2, output.w);
        let plain = Layout::new(4, 4, output.w);
        assert_eq!(layout.size.w, plain.size.w + DIVIDER);
        // The gap between the second and third cells is wider by the divider, which is in the
        // middle of it.
        let gap = layout.cell_left(2) - (layout.cell_left(1) + CELL);
        assert_eq!(gap, CELL_GAP + DIVIDER);
        let divider = layout.divider_left().unwrap();
        assert_eq!(divider - (layout.cell_left(1) + CELL), CELL_GAP);
        assert_eq!(layout.cell_left(2) - (divider + OUTLINE), CELL_GAP);

        // The cells past it are still where a click finds them.
        let at = |x: i32| {
            let origin = layout.location(output);
            let pos = (f64::from(origin.x + x), f64::from(origin.y + PADDING + 5));
            layout.part_at(output, pos.into())
        };
        assert_eq!(at(layout.cell_left(1) + 1), Some(StripPart::Cell(1)));
        assert_eq!(at(divider), Some(StripPart::Slab));
        assert_eq!(at(layout.cell_left(2) + 1), Some(StripPart::Cell(2)));
        assert_eq!(at(layout.cell_left(3) + CELL - 1), Some(StripPart::Cell(3)));

        // With every window on one side there's nothing to part.
        assert!(Layout::new(4, 0, output.w).divider_left().is_none());
        assert!(plain.divider_left().is_none());
    }
}
