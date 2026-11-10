//! The window switcher. Alt+Tab steps through the windows from the most recently used, with
//! a strip of their icons across the screen and every window but the chosen one faded, and
//! letting go of Alt lands on the chosen one. Minimized windows come after the rest, and
//! landing on one brings it back.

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
    utils::{Logical, Point, Size, Transform},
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
const ICON: i32 = 48;
/// Space between the strip and the chosen window's title under it.
const CAPTION_GAP: i32 = 10;
const CAPTION_HEIGHT: i32 = 14;
const CAPTION_SIZE: f32 = 12.0;
/// The letter on a tile standing in for an icon that couldn't be found.
const INITIAL_SIZE: f32 = 24.0;
/// The slab's colour.
const PAPER: Rgb = rgb(0xf4f1ea);

/// Which windows are being switched between, most recently used first, and which one the
/// cursor is on.
pub struct Switcher {
    windows: Vec<Window>,
    cursor: usize,
}

/// What the switcher shows: the windows in order, and the one chosen.
pub struct SwitcherView {
    pub windows: Vec<Window>,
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
            windows.extend(self.minimized_windows().cloned());
            if windows.is_empty() {
                return;
            }
            self.switcher = Some(Switcher { windows, cursor: 0 });
        }
        self.move_switch_cursor(if backwards { -1 } else { 1 });
    }

    pub fn move_switch_cursor(&mut self, by: isize) {
        self.prune_switcher();
        if let Some(switcher) = &mut self.switcher {
            let len = switcher.windows.len() as isize;
            switcher.cursor = (switcher.cursor as isize + by).rem_euclid(len) as usize;
        }
    }

    /// Puts the switcher away without changing anything.
    pub fn cancel_switch(&mut self) {
        self.switcher = None;
    }

    /// Letting go of Alt: focuses the window under the cursor.
    pub fn finish_switch(&mut self) {
        self.prune_switcher();
        if let Some(switcher) = self.switcher.take() {
            let window = switcher.windows[switcher.cursor].clone();
            self.show_window(&window);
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
        let space = &self.space;
        let minimized = &self.minimized;
        switcher.windows.retain(|window| {
            space.elements().any(|element| element == window)
                || minimized.iter().any(|m| m.window == *window)
        });
        if switcher.windows.is_empty() {
            self.switcher = None;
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
            cursor: switcher.cursor,
        })
    }
}

/// What the strip showed last time, to know whether to paint it again.
#[derive(PartialEq)]
struct Appearance {
    /// Each window's title, app ID and process name.
    entries: Vec<(String, Option<String>, String)>,
    cursor: usize,
    max_width: i32,
    buffer_scale: i32,
}

/// Paints the strip of icons. Icons are kept once looked up, since finding one means reading
/// through the icon themes.
pub struct SwitcherPainter {
    painted: Option<(Appearance, Size<i32, Logical>, MemoryRenderBuffer)>,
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
            cursor: view.cursor,
            max_width: size.w - 2 * PADDING,
            buffer_scale: scale.ceil() as i32,
        };
        if self.painted.as_ref().map(|(a, ..)| a) != Some(&appearance) {
            let (strip_size, buffer) = self.paint(text, &appearance);
            self.painted = Some((appearance, strip_size, buffer));
        }
        let (_, strip_size, buffer) = self.painted.as_ref().expect("just painted");

        let location =
            Point::<i32, Logical>::from(((size.w - strip_size.w) / 2, (size.h - strip_size.h) / 2));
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

    /// A paper slab outlined in black, with a cell per window across it and the chosen
    /// window's title underneath. The chosen cell is filled in its app's colour, and the other
    /// icons are washed out like the windows behind them.
    fn paint(
        &mut self,
        text: &mut TitlebarPainter,
        appearance: &Appearance,
    ) -> (Size<i32, Logical>, MemoryRenderBuffer) {
        let scale = appearance.buffer_scale;
        let s = scale as f32;
        let count = appearance.entries.len() as i32;

        let icon_pixels = ICON * scale;
        for (_, app_id, process) in &appearance.entries {
            self.icon(app_id.as_deref(), process, icon_pixels);
        }

        let row_width = count * CELL + (count - 1).max(0) * CELL_GAP;
        let logical_width = (row_width + 2 * PADDING).min(appearance.max_width.max(CELL));
        let logical_height = PADDING + CELL + CAPTION_GAP + CAPTION_HEIGHT + PADDING;
        let (width, height) = (logical_width * scale, logical_height * scale);

        let mut canvas = Canvas::new(width, height, PAPER);
        let line = OUTLINE * scale;
        canvas.fill(0, 0, width, line, INK);
        canvas.fill(0, height - line, width, height, INK);
        canvas.fill(0, 0, line, height, INK);
        canvas.fill(width - line, 0, width, height, INK);

        // The row sits centred, which only matters when it was cut down to fit the screen.
        let row_left = (logical_width - row_width) / 2 * scale;
        let row_top = PADDING * scale;
        for (i, (_, app_id, process)) in appearance.entries.iter().enumerate() {
            let chosen = i == appearance.cursor;
            let cell_left = row_left + i as i32 * (CELL + CELL_GAP) * scale;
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

        let buffer = MemoryRenderBuffer::from_slice(
            &canvas.into_argb(),
            Fourcc::Argb8888,
            (width, height),
            scale,
            Transform::Normal,
            None,
        );
        ((logical_width, logical_height).into(), buffer)
    }
}

/// What an app's icon is kept under.
fn icon_key(app_id: Option<&str>, process: &str) -> String {
    format!("{}\0{process}", app_id.unwrap_or_default())
}

/// Blends `icon` onto the canvas with its top-left corner at (`left`, `top`), with its colours
/// put through `tint` if there is one.
fn draw_icon(canvas: &mut Canvas, icon: &Icon, left: i32, top: i32, tint: Option<fn(Rgb) -> Rgb>) {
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
}
