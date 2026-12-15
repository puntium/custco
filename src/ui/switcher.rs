//! The window switcher. Alt+Tab steps through the windows from the most recently used, with
//! a strip of their icons across the screen and every window but the chosen one faded, and
//! letting go of Alt lands on the chosen one. Which layout a window is in makes no difference
//! to the order, so Alt+Tab goes back and forth between two windows in different layouts.
//! A configured Super+letter focuses the last used member of its group. From within the
//! group it runs this same switcher, with just those windows, until Super is released.
//!
//! The chosen window is always there to look at. When the layout that's up doesn't show it,
//! the layout it lives in comes up for as long as it's chosen, without anything being focused
//! or either layout counting as used. Releasing the modifier keeps that layout, and Escape goes
//! back to the one the switcher started in.
//!
//! The strip takes up to `WIDEST` of the screen's width, and with more icons than fit across
//! that, wraps them into as many rows as they need. It's never narrower than `NARROWEST`,
//! where the screen has room for that, so that a few icons still leave room for a title.
//!
//! The pointer works the strip too. Moving it over an icon chooses that window, and clicking
//! an icon lands on it. A pointer that's merely sitting where the strip comes up chooses
//! nothing until it's moved.

use std::{cell::Cell, cmp::Reverse, time::Instant};

use smithay::{
    backend::renderer::{
        element::memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
        gles::{GlesError, GlesRenderer},
    },
    desktop::{find_popup_root_surface, Window},
    input::keyboard::{keysyms, ModifiersState},
    utils::{Logical, Point, Rectangle, Size},
};

use smithay::utils::SERIAL_COUNTER;

use crate::{
    protocols::toplevel_icon,
    state::State,
    ui::badges,
    ui::fade,
    ui::icons::{draw_icon, IconCache, Lookup, WindowIcon},
    ui::paint::{self, app_color, wash_out, Canvas, Rgb, TextPainter, INK, OUTLINE, PAPER},
    wm::identity,
    wm::layouts::Workspace,
};
use cosmic_text::Weight;

// Sizes are in logical pixels.
const PADDING: i32 = 16;
/// A cell in the strip, holding one window's icon.
const CELL: i32 = 72;
const CELL_GAP: i32 = 8;
/// The most of the screen's width the strip takes, as a fraction, before its icons wrap.
const WIDEST: (i32, i32) = (4, 5);
/// The least width the strip has, on a screen that `WIDEST` leaves room for it on, so that the
/// title under a few icons isn't cut short. The icons go in the middle of it.
const NARROWEST: i32 = 480;
const ICON: i32 = 48;
/// Space between the strip and the chosen window's title under it.
const CAPTION_GAP: i32 = 10;
const CAPTION_HEIGHT: i32 = 14;
const CAPTION_SIZE: f32 = 12.0;
/// The letter on a tile standing in for an icon that couldn't be found.
const INITIAL_SIZE: f32 = 24.0;
/// How far the pointer has to get from where it was resting before it chooses windows, so
/// that a nudge too small to be meant doesn't.
const POINTER_SLOP: f64 = 6.0;

/// Which windows are being switched between, most recently used first, and which one the
/// cursor is on.
pub struct Switcher {
    /// The letter to tap while holding Super, or None for Alt+Tab.
    group_key: Option<char>,
    windows: Vec<Window>,
    cursor: usize,
    /// Where the pointer was when the keyboard last moved the cursor. Until it gets away from
    /// there it chooses nothing, however it's nudged, so the strip coming up under the pointer
    /// leaves the choice with the keyboard.
    pointer_rest: Option<Point<f64, Logical>>,
    /// What was up before the first preview, to go back to on Escape.
    origin: Workspace,
    original_focus: Option<Window>,
}

/// The part of the strip at some point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StripPart {
    /// The cell of the window this far along the strip.
    Cell(usize),
    /// The slab around the cells.
    Slab,
}

impl StripPart {
    /// Which window's cell it is, if it's one.
    pub fn cell(self) -> Option<usize> {
        match self {
            StripPart::Cell(index) => Some(index),
            StripPart::Slab => None,
        }
    }
}

/// What a key press means to the switcher.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    /// Alt+Tab, or Alt+Shift+Tab going backwards.
    Switch {
        backwards: bool,
    },
    /// A configured Super+letter, with Shift going backwards.
    Group {
        letter: char,
        backwards: bool,
    },
    /// Move the cursor this many windows along.
    Move(isize),
    Cancel,
    /// A key that means nothing to it, and that the client doesn't get either.
    Nothing,
}

/// What a key press does to the window switcher: Alt+Tab brings it up or moves it along, and
/// while it's up the other keys are for it too, so none of them reach the client.
pub fn key(switching: bool, modifiers: &ModifiersState, keysym: u32) -> Option<Key> {
    let tab = keysym == keysyms::KEY_Tab || keysym == keysyms::KEY_ISO_Left_Tab;
    if modifiers.alt && !modifiers.ctrl && !modifiers.logo && tab {
        return Some(Key::Switch {
            backwards: modifiers.shift,
        });
    }
    if !switching {
        return None;
    }
    Some(match keysym {
        keysyms::KEY_Escape => Key::Cancel,
        keysyms::KEY_Left => Key::Move(-1),
        keysyms::KEY_Right => Key::Move(1),
        _ => Key::Nothing,
    })
}

/// Where the strip's parts are, in logical pixels.
struct Layout {
    count: i32,
    /// How many cells go across. The windows fill the rows in order, so only the last row can
    /// be short.
    columns: i32,
    /// The slab's size.
    size: Size<i32, Logical>,
}

impl Layout {
    /// The strip for `count` windows, on an output `output_width` wide. With more windows
    /// than fit across `WIDEST` of that, they go in as few rows as hold them, about as many
    /// to a row.
    fn new(count: usize, output_width: i32) -> Self {
        let count = count as i32;
        let pitch = CELL + CELL_GAP;
        let widest = output_width * WIDEST.0 / WIDEST.1;
        let fit = ((widest - 2 * PADDING + CELL_GAP) / pitch).max(1);
        let rows = ((count + fit - 1) / fit).max(1);
        let columns = ((count + rows - 1) / rows).max(1);
        let width = (columns * pitch - CELL_GAP + 2 * PADDING).max(NARROWEST.min(widest));
        let height = PADDING + rows * pitch - CELL_GAP + CAPTION_GAP + CAPTION_HEIGHT + PADDING;
        Self {
            count,
            columns,
            size: (width, height).into(),
        }
    }

    fn rows(&self) -> i32 {
        (self.count + self.columns - 1) / self.columns
    }

    /// The slab's top-left corner on an output `output_size` big, which it's in the middle of.
    fn location(&self, output_size: Size<i32, Logical>) -> Point<i32, Logical> {
        (
            (output_size.w - self.size.w) / 2,
            (output_size.h - self.size.h) / 2,
        )
            .into()
    }

    /// How far in from the slab's left side the cells start. They're in the middle of it,
    /// which is further in than the padding when the slab is wider than they need.
    fn inset(&self) -> i32 {
        (self.size.w - (self.columns * (CELL + CELL_GAP) - CELL_GAP)) / 2
    }

    /// A cell's top-left corner, from the slab's.
    fn cell(&self, index: i32) -> Point<i32, Logical> {
        let pitch = CELL + CELL_GAP;
        (
            self.inset() + index % self.columns * pitch,
            PADDING + index / self.columns * pitch,
        )
            .into()
    }

    /// The top of the caption under the cells, from the slab's.
    fn caption_top(&self) -> i32 {
        PADDING + self.rows() * (CELL + CELL_GAP) - CELL_GAP + CAPTION_GAP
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
        let pitch = (CELL + CELL_GAP) as f64;
        let x = pos.x - slab.loc.x - self.inset() as f64;
        let y = pos.y - slab.loc.y - PADDING as f64;
        if x < 0.0 || y < 0.0 {
            return Some(StripPart::Slab);
        }
        let (column, row) = ((x / pitch) as i32, (y / pitch) as i32);
        let on_cell =
            x - column as f64 * pitch < CELL as f64 && y - row as f64 * pitch < CELL as f64;
        let index = row * self.columns + column;
        Some(if on_cell && column < self.columns && index < self.count {
            StripPart::Cell(index as usize)
        } else {
            StripPart::Slab
        })
    }
}

/// Whether a pointer that was resting at `rest` has got far enough away by `location` to
/// start choosing windows.
pub(crate) fn has_left(rest: Point<f64, Logical>, location: Point<f64, Logical>) -> bool {
    let offset = location - rest;
    offset.x.hypot(offset.y) >= POINTER_SLOP
}

/// What the switcher shows: the windows in order, and the one chosen.
pub struct SwitcherView {
    pub windows: Vec<Window>,
    /// The icon a window rule gives each of them, if one does.
    pub icons: Vec<Option<String>>,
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

pub(crate) fn last_focused(window: &Window) -> Option<Instant> {
    window.user_data().get::<LastFocused>()?.0.get()
}

/// Sorts `windows` into the most recently used first, by when each was last used, leaving the
/// ones never used at the end in the order they came.
pub(crate) fn most_recent_first<T>(windows: &mut [T], last_used: impl Fn(&T) -> Option<Instant>) {
    windows.sort_by_key(|window| Reverse(last_used(window)));
}

/// Collapse dialogs into their parent after sorting so a recently used dialog counts
/// as recent use of its parent. Each root is tested against the rules only once.
fn group_members<W: PartialEq>(
    recent: impl IntoIterator<Item = W>,
    mut belongs: impl FnMut(&W) -> bool,
) -> Vec<W> {
    let mut roots = Vec::new();
    for root in recent {
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots.retain(|root| belongs(root));
    roots
}

#[derive(Debug, PartialEq)]
enum GroupAction {
    Nothing,
    RevealFirst,
    CycleFrom(usize),
}

fn group_action<W: PartialEq>(members: &[W], focused: Option<&W>) -> GroupAction {
    let current = members.iter().position(|window| Some(window) == focused);
    match (members.len(), current) {
        (0, _) | (1, Some(_)) => GroupAction::Nothing,
        (_, None) => GroupAction::RevealFirst,
        (_, Some(index)) => GroupAction::CycleFrom(index),
    }
}

fn held(group_key: Option<char>, modifiers: &ModifiersState) -> bool {
    if group_key.is_some() {
        modifiers.logo
    } else {
        modifiers.alt
    }
}

impl SwitcherView {
    /// The window under the cursor.
    pub fn chosen(&self) -> Option<&Window> {
        self.windows.get(self.cursor)
    }
}

impl State {
    /// Does what a key press means to the switcher.
    pub fn switcher_key(&mut self, key: Key) {
        match key {
            Key::Switch { backwards } => self.switch_window(backwards),
            Key::Group { letter, backwards } => self.switch_group(letter, backwards),
            Key::Move(by) => self.move_switch_cursor(by),
            Key::Cancel => self.cancel_switch(),
            Key::Nothing => {}
        }
    }

    /// The never-used windows come last, on screen from the top of the stack down
    /// followed by the rest in opening order.
    fn recent_windows(&self) -> Vec<Window> {
        let on_screen = self.space.elements().rev();
        let others = self
            .known_windows()
            .filter(|window| !self.is_on_screen(window));
        let mut windows: Vec<_> = on_screen.chain(others).cloned().collect();
        most_recent_first(&mut windows, last_focused);
        windows
    }

    /// Set for the duration of a group preview, independent of the live bindings.
    pub fn switching_group(&self) -> Option<char> {
        self.overlays.switcher.as_ref()?.group_key
    }

    pub fn switch_modifier_changed(&mut self, modifiers: &ModifiersState) {
        if self
            .overlays
            .switcher
            .as_ref()
            .is_some_and(|s| !held(s.group_key, modifiers))
        {
            self.finish_switch();
        }
    }

    fn switch_group(&mut self, letter: char, backwards: bool) {
        if self.overlays.switcher.is_none() {
            let Some(group) = self.config.group_shortcuts.get(&letter) else {
                return;
            };
            let recent = self.recent_windows();
            let windows = group_members(recent.iter().map(|window| self.root_of(window)), |root| {
                self.window_properties_of(root).groups.contains(group)
            });
            let focused = self.focused_toplevel().map(|window| self.root_of(&window));
            match group_action(&windows, focused.as_ref()) {
                GroupAction::Nothing => return,
                GroupAction::RevealFirst => {
                    self.reveal_window(&windows[0]);
                    return;
                }
                GroupAction::CycleFrom(cursor) => self.start_switch(windows, cursor, Some(letter)),
            }
        }
        self.move_switch_cursor(if backwards { -1 } else { 1 });
    }

    fn focused_toplevel(&self) -> Option<Window> {
        let surface = self.keyboard().current_focus()?;
        let root = match self.popups.find_popup(&surface) {
            Some(popup) => find_popup_root_surface(&popup).ok()?,
            None => surface,
        };
        self.window_for_surface(&root)
    }

    fn start_switch(&mut self, windows: Vec<Window>, cursor: usize, group_key: Option<char>) {
        self.overlays.switcher = Some(Switcher {
            group_key,
            windows,
            cursor,
            pointer_rest: None,
            origin: self.workspace_up(),
            original_focus: self.focused_toplevel(),
        });
        self.refresh_pointer_focus();
    }

    /// Alt+Tab: starts switching with the cursor on the next most recently used window, or
    /// moves the cursor along if already switching. Shift+Tab goes the other way.
    fn switch_window(&mut self, backwards: bool) {
        if self.overlays.switcher.is_none() {
            let windows = self.recent_windows();
            let Some(first) = windows.first() else {
                return;
            };
            // The cursor starts on the window in use, to step off it. When the most recently
            // used window isn't on screen, as in a layout left with no windows, nothing is in
            // use, and the first step forwards is onto that window.
            let cursor = if !self.is_on_screen(first) && !backwards {
                windows.len() - 1
            } else {
                0
            };
            self.start_switch(windows, cursor, None);
        }
        self.move_switch_cursor(if backwards { -1 } else { 1 });
    }

    /// Moves the cursor along from the keyboard.
    fn move_switch_cursor(&mut self, by: isize) {
        self.prune_switcher();
        let pointer = self.pointer_location();
        if let Some(switcher) = &mut self.overlays.switcher {
            let len = switcher.windows.len() as isize;
            switcher.cursor = (switcher.cursor as isize + by).rem_euclid(len) as usize;
            switcher.pointer_rest = Some(pointer);
        }
        self.preview_chosen();
    }

    /// Preview a window where it lives. A window shown everywhere is previewed in the
    /// original workspace. A minimized window stays on screen only while selected.
    fn preview_chosen(&mut self) {
        let Some(switcher) = &self.overlays.switcher else {
            return;
        };
        let chosen = &switcher.windows[switcher.cursor];
        let target = self.home_of_window(chosen).unwrap_or(switcher.origin);
        self.preview_workspace(target);
    }

    /// Whether the switcher is up with `window` chosen, or one of its dialogs.
    pub fn switcher_has_chosen(&self, window: &Window) -> bool {
        let chosen = self
            .overlays
            .switcher
            .as_ref()
            .and_then(|s| s.windows.get(s.cursor));
        chosen.is_some_and(|chosen| {
            chosen == window || self.parent_of(chosen).as_ref() == Some(window)
        })
    }

    /// Call when the user moves the pointer to `location`: over a window's cell in the strip,
    /// that chooses the window. Only the pointer being moved does, and not by a nudge, so one
    /// that's just sitting where the strip is leaves the choice alone.
    pub fn switcher_pointer_moved(&mut self, location: Point<f64, Logical>) {
        // A drag that's still going isn't aimed at the strip.
        let pointer = self.pointer();
        if pointer.is_grabbed() {
            return;
        }
        let part = self.switcher_under(location);
        let Some(switcher) = &mut self.overlays.switcher else {
            return;
        };
        if let Some(rest) = switcher.pointer_rest {
            if !has_left(rest, location) {
                return;
            }
            switcher.pointer_rest = None;
        }
        if let Some(StripPart::Cell(index)) = part {
            let index = index.min(switcher.windows.len() - 1);
            if switcher.cursor != index {
                switcher.cursor = index;
                self.preview_chosen();
            }
        }
    }

    /// A click on the strip: on the cell of the window this far along, it lands on that window,
    /// as releasing the modifier there would. Anywhere else on the strip it does
    /// nothing.
    pub fn click_switcher(&mut self, cell: Option<usize>) {
        let Some(index) = cell else {
            return;
        };
        if let Some(switcher) = &mut self.overlays.switcher {
            switcher.cursor = index.min(switcher.windows.len() - 1);
        }
        self.finish_switch();
    }

    /// The part of the switcher's strip at `pos`, if the switcher is up and its strip is there.
    pub fn switcher_under(&self, pos: Point<f64, Logical>) -> Option<StripPart> {
        let switcher = self.overlays.switcher.as_ref()?;
        // Every output shows the strip.
        let geometry = self.output_geometry_at(pos)?;
        Layout::new(switcher.windows.len(), geometry.size.w)
            .part_at(geometry.size, pos - geometry.loc.to_f64())
    }

    /// Puts the switcher away without changing anything, which brings back what it started
    /// in if it was showing something else.
    pub fn cancel_switch(&mut self) {
        let Some(switcher) = self.overlays.switcher.take() else {
            return;
        };
        let changed = self.preview_workspace(switcher.origin);
        // The preview may already have wrapped back to the original workspace, but
        // going off screen took activation away from the window in use there.
        if let Some(window) = switcher.original_focus.filter(|w| self.is_on_screen(w)) {
            if !crate::backend::is_activated(&window) {
                self.focus_window(&window, SERIAL_COUNTER.next_serial());
            }
        } else if changed {
            self.focus_topmost_window(SERIAL_COUNTER.next_serial());
        }
        // The strip was over whatever the pointer is on now.
        self.refresh_pointer_focus();
    }

    /// Puts the switcher away and stays with what it's showing, for a click on something
    /// there.
    pub fn leave_switch(&mut self) {
        let Some(switcher) = self.overlays.switcher.take() else {
            return;
        };
        // A minimized window that was on screen to look at goes back off.
        self.sync_minimized();
        if self.workspace_up() != switcher.origin {
            self.settle_on_workspace();
            self.focus_topmost_window(SERIAL_COUNTER.next_serial());
        }
        self.refresh_pointer_focus();
    }

    /// Puts the switcher away where it is, for something else that's changing the layout.
    pub fn drop_switch(&mut self) {
        self.overlays.switcher = None;
    }

    /// Releasing the modifier commits the preview and focuses the selected window.
    pub fn finish_switch(&mut self) {
        self.prune_switcher();
        if let Some(switcher) = self.overlays.switcher.take() {
            let window = switcher.windows[switcher.cursor].clone();
            self.reveal_window(&window);
            // What was only being shown is what's in use now.
            self.settle_on_workspace();
            // The strip has gone from over the pointer, and the windows under it have moved.
            self.refresh_pointer_focus();
        }
    }

    pub fn is_switching(&self) -> bool {
        self.overlays.switcher.is_some()
    }

    /// Drops windows that closed while the switcher was up, keeping the cursor on the same
    /// window if it's still there, and puts the switcher away once no windows are left.
    fn prune_switcher(&mut self) {
        let Some(switcher) = &mut self.overlays.switcher else {
            return;
        };
        let chosen = switcher.windows[switcher.cursor].clone();
        let open: Vec<&Window> = self.layouts.windows().collect();
        switcher.windows.retain(|window| open.contains(&window));
        if switcher.windows.is_empty() {
            self.cancel_switch();
            return;
        }
        switcher.cursor = switcher
            .windows
            .iter()
            .position(|window| *window == chosen)
            .unwrap_or_else(|| switcher.cursor.min(switcher.windows.len() - 1));
        if switcher.windows[switcher.cursor] != chosen {
            self.preview_chosen();
        }
    }

    /// Call each frame: keeps the switcher's list current, and sends every window fading
    /// the way it should be going.
    pub fn switcher_tick(&mut self, now: Instant) {
        self.prune_switcher();
        let chosen = self
            .overlays
            .switcher
            .as_ref()
            .map(|switcher| switcher.windows[switcher.cursor].clone());
        // The ones off screen too, so that a window is already as it should look when the
        // switcher brings its layout up, and isn't left faded by one that went.
        for window in self.space.elements().chain(self.layouts.windows()) {
            let faded = chosen.as_ref().is_some_and(|chosen| chosen != window);
            fade::set_target(window, if faded { 1.0 } else { 0.0 }, now);
        }
    }

    /// How faded each window is at `now`, leaving out the ones that aren't at all. The windows
    /// off screen are in it, since one may still be drawn, fading out where it was.
    pub fn window_fades(&self, now: Instant) -> Vec<(Window, f32)> {
        let off_screen = self.layouts.windows();
        self.space
            .elements()
            .chain(off_screen.filter(|window| !self.is_on_screen(window)))
            .map(|window| (window.clone(), fade::amount(window, now)))
            .filter(|(_, amount)| *amount > 0.0)
            .collect()
    }

    pub fn switcher_view(&self) -> Option<SwitcherView> {
        self.overlays
            .switcher
            .as_ref()
            .map(|switcher| SwitcherView {
                icons: switcher
                    .windows
                    .iter()
                    .map(|window| self.window_properties_of(window).icon)
                    .collect(),
                windows: switcher.windows.clone(),
                cursor: switcher.cursor,
            })
    }
}

/// A window's title, app ID and process name, the icon a window rule gives it and the one it
/// has set, if any, and the count its app wants on its icon, if any (`crate::ui::badges`).
type Entry = (String, Option<String>, String, WindowIcon, Option<u32>);

/// What the strip showed last time, to know whether to paint it again.
#[derive(PartialEq)]
struct Appearance {
    entries: Vec<Entry>,
    cursor: usize,
    output_width: i32,
    buffer_scale: i32,
}

/// Paints the strip of icons.
pub struct SwitcherPainter {
    /// The look painted into the buffer, and the icon cache's revision if any icon was still
    /// loading when painted.
    painted: Option<(Appearance, Option<u64>, MemoryRenderBuffer)>,
}

impl SwitcherPainter {
    pub fn new() -> Self {
        Self { painted: None }
    }

    /// The strip, in the middle of an output `size` big.
    pub fn element(
        &mut self,
        renderer: &mut GlesRenderer,
        text: &mut TextPainter,
        icons: &mut IconCache,
        view: &SwitcherView,
        size: Size<i32, Logical>,
        scale: f64,
    ) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
        let appearance = Appearance {
            entries: view
                .windows
                .iter()
                .zip(view.icons.iter().cloned().chain(std::iter::repeat(None)))
                .map(|(window, ruled)| {
                    let (title, app_id) = identity::toplevel_names(window);
                    let process = identity::process_name_of(window);
                    let badge = badges::of(app_id.as_deref());
                    let own = toplevel_icon::of(window);
                    (title, app_id, process, WindowIcon { ruled, own }, badge)
                })
                .collect(),
            cursor: view.cursor,
            output_width: size.w,
            buffer_scale: scale.ceil() as i32,
        };
        let layout = Layout::new(appearance.entries.len(), size.w);
        let icons_revision = icons.revision();
        let fresh = self.painted.as_ref().is_some_and(|(a, pending, _)| {
            a == &appearance && pending.is_none_or(|rev| rev == icons_revision)
        });
        if !fresh {
            let (buffer, pending) = self.paint(text, icons, &appearance, &layout);
            let pending_at = pending.then_some(icons.revision());
            self.painted = Some((appearance, pending_at, buffer));
        }
        let (_, _, buffer) = self.painted.as_ref().expect("just painted");

        let location = layout.location(size);
        paint::buffer_element(renderer, buffer, location, scale, None)
    }

    /// A paper slab outlined in black, with a cell per window in rows across it and the chosen
    /// window's title underneath. The chosen cell is filled in its app's colour, and the
    /// other icons are washed out like the windows behind them.
    fn paint(
        &mut self,
        text: &mut TextPainter,
        icons: &mut IconCache,
        appearance: &Appearance,
        layout: &Layout,
    ) -> (MemoryRenderBuffer, bool) {
        let scale = appearance.buffer_scale;
        let s = scale as f32;

        let icon_pixels = ICON * scale;
        let mut icon_pending = false;

        let (width, height) = (layout.size.w * scale, layout.size.h * scale);

        let mut canvas = Canvas::new(width, height, PAPER);
        let line = OUTLINE * scale;
        canvas.fill(0, 0, width, line, INK);
        canvas.fill(0, height - line, width, height, INK);
        canvas.fill(0, 0, line, height, INK);
        canvas.fill(width - line, 0, width, height, INK);

        for (i, (_, app_id, process, own, badge)) in appearance.entries.iter().enumerate() {
            let chosen = i == appearance.cursor;
            let cell = layout.cell(i as i32);
            let (cell_left, row_top) = (cell.x * scale, cell.y * scale);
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
            match icons.lookup(own, app_id.as_deref(), process, icon_pixels) {
                Lookup::Ready(Some(icon)) => {
                    // Centred in the room the icon has, in case it isn't square.
                    let left = icon_left + (icon_pixels - icon.width) / 2;
                    let top = icon_top + (icon_pixels - icon.height) / 2;
                    draw_icon(&mut canvas, icon, left, top, tint);
                }
                lookup => {
                    icon_pending |= matches!(lookup, Lookup::Pending);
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
            if let Some(count) = *badge {
                let right = icon_left + icon_pixels;
                badges::paint(
                    &mut canvas,
                    text,
                    count,
                    right,
                    icon_top,
                    icon_pixels,
                    s,
                    tint,
                );
            }
        }

        // The chosen window's title, or its process when it has no title yet.
        let (title, _, process, ..) = &appearance.entries[appearance.cursor];
        let caption = if title.is_empty() { process } else { title };
        let room = (width - 2 * PADDING * scale) as f32;
        let caption = text.shape_to_fit(&caption.to_uppercase(), CAPTION_SIZE * s, room);
        let caption_top = (layout.caption_top() * scale) as f32;
        let baseline =
            caption_top + (CAPTION_HEIGHT as f32 * s + paint::CAP_HEIGHT * CAPTION_SIZE * s) / 2.0;
        let left = (width as f32 - caption.width()) / 2.0;
        text.draw_text(&mut canvas, &caption, left, baseline, 1.0);

        (canvas.into_buffer(scale), icon_pending)
    }
}

/// A tile standing in for an icon that couldn't be found: a square in the app's colour,
/// outlined, with the app's initial on it.
#[allow(clippy::too_many_arguments)]
fn paint_tile(
    canvas: &mut Canvas,
    text: &mut TextPainter,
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
    let baseline = top as f32 + (size as f32 + paint::CAP_HEIGHT * INITIAL_SIZE * s) / 2.0;
    text.draw_text(canvas, &letter, x, baseline, 1.0);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn modifiers(logo: bool, ctrl: bool, shift: bool, alt: bool) -> ModifiersState {
        ModifiersState {
            logo,
            ctrl,
            shift,
            alt,
            ..Default::default()
        }
    }

    #[test]
    fn alt_tab_switches_windows_and_shift_goes_backwards() {
        let alt = modifiers(false, false, false, true);
        assert_eq!(
            key(false, &alt, keysyms::KEY_Tab),
            Some(Key::Switch { backwards: false })
        );
        let alt_shift = modifiers(false, false, true, true);
        assert_eq!(
            key(true, &alt_shift, keysyms::KEY_ISO_Left_Tab),
            Some(Key::Switch { backwards: true })
        );
        let ctrl_alt = modifiers(false, true, false, true);
        assert_eq!(key(false, &ctrl_alt, keysyms::KEY_Tab), None);
        assert_eq!(key(false, &alt, keysyms::KEY_a), None);
    }

    #[test]
    fn while_switching_the_keyboard_belongs_to_the_switcher() {
        let alt = modifiers(false, false, false, true);
        assert_eq!(key(true, &alt, keysyms::KEY_Escape), Some(Key::Cancel));
        assert_eq!(key(true, &alt, keysyms::KEY_Right), Some(Key::Move(1)));
        assert_eq!(key(true, &alt, keysyms::KEY_a), Some(Key::Nothing));
        assert_eq!(key(false, &alt, keysyms::KEY_Escape), None);
    }

    #[test]
    fn a_group_has_one_entry_per_parent_including_a_recently_used_dialog() {
        let recent = ["b-dialog", "personal", "a", "other", "b", "c"];
        let roots = recent
            .into_iter()
            .map(|w| w.strip_suffix("-dialog").unwrap_or(w));
        let group = group_members(roots, |root| ["a", "b", "c"].contains(root));
        assert_eq!(group, ["b", "a", "c"]);
        assert_eq!(
            group_action(&group, Some(&"other")),
            GroupAction::RevealFirst
        );
        assert_eq!(group_action(&group, None), GroupAction::RevealFirst);
        assert_eq!(group_action(&group, Some(&"b")), GroupAction::CycleFrom(0));
        assert_eq!(group_action(&group, Some(&"a")), GroupAction::CycleFrom(1));
    }

    #[test]
    fn empty_and_single_window_groups_never_open_the_switcher() {
        assert_eq!(group_action(&[], Some(&1)), GroupAction::Nothing);
        assert_eq!(group_action(&[1], Some(&1)), GroupAction::Nothing);
        assert_eq!(group_action(&[1], Some(&2)), GroupAction::RevealFirst);
    }

    #[test]
    fn each_switcher_waits_for_its_own_modifier_to_be_released() {
        for logo in [false, true] {
            for alt in [false, true] {
                let mods = modifiers(logo, false, true, alt);
                assert_eq!(held(Some('k'), &mods), logo);
                assert_eq!(held(None, &mods), alt);
            }
        }
    }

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
        // Three windows need 264 across, so the slab is the narrowest it gets, 480 by 128,
        // which on this output is at (260, 336). Its cells are 72 across and 8 apart, in the
        // middle of it, starting 124 across and 16 down from its corner.
        let output = Size::from((1000, 800));
        let layout = Layout::new(3, output.w);
        let part_at = |x: f64, y: f64| layout.part_at(output, (x, y).into());
        assert_eq!(part_at(384.0, 352.0), Some(StripPart::Cell(0)));
        assert_eq!(part_at(455.5, 423.5), Some(StripPart::Cell(0)));
        assert_eq!(part_at(500.0, 380.0), Some(StripPart::Cell(1)));
        assert_eq!(part_at(615.0, 380.0), Some(StripPart::Cell(2)));
        // Between two cells, on either side of the cells, and on the caption.
        assert_eq!(part_at(460.0, 380.0), Some(StripPart::Slab));
        assert_eq!(part_at(370.0, 380.0), Some(StripPart::Slab));
        assert_eq!(part_at(270.0, 380.0), Some(StripPart::Slab));
        assert_eq!(part_at(620.0, 380.0), Some(StripPart::Slab));
        assert_eq!(part_at(730.0, 380.0), Some(StripPart::Slab));
        assert_eq!(part_at(500.0, 440.0), Some(StripPart::Slab));
        // Off the slab.
        assert_eq!(part_at(250.0, 380.0), None);
        assert_eq!(part_at(750.0, 380.0), None);
        assert_eq!(part_at(500.0, 470.0), None);
    }

    #[test]
    fn more_icons_than_fit_across_wrap_into_rows() {
        // Four fifths of this output is 800 across, which has room for nine cells.
        let output = Size::from((1000, 800));
        assert_eq!(Layout::new(9, output.w).size, Size::from((744, 128)));
        // Ten go in two rows of five, and twenty in three rows of seven, the last one short.
        let ten = Layout::new(10, output.w);
        assert_eq!((ten.columns, ten.rows()), (5, 2));
        assert_eq!(ten.size, Size::from((480, 208)));
        let twenty = Layout::new(20, output.w);
        assert_eq!((twenty.columns, twenty.rows()), (7, 3));
        assert!(twenty.size.w <= 800);

        // The slab for ten is at (260, 296), with its cells starting 44 across, and its second
        // row starts 80 below its first.
        let part_at = |x: f64, y: f64| ten.part_at(output, (x, y).into());
        assert_eq!(part_at(310.0, 320.0), Some(StripPart::Cell(0)));
        assert_eq!(part_at(310.0, 400.0), Some(StripPart::Cell(5)));
        assert_eq!(part_at(690.0, 400.0), Some(StripPart::Cell(9)));
        // Between the rows, and on the caption.
        assert_eq!(part_at(310.0, 388.0), Some(StripPart::Slab));
        assert_eq!(part_at(310.0, 480.0), Some(StripPart::Slab));
        // Where the short last row has no cell.
        let part_at = |x: f64, y: f64| twenty.part_at(output, (x, y).into());
        let slab = twenty.location(output);
        let last = twenty.cell(20) + slab;
        assert_eq!(
            part_at(last.x as f64 + 10.0, last.y as f64 + 10.0),
            Some(StripPart::Slab)
        );
        let nineteenth = twenty.cell(19) + slab;
        assert_eq!(
            part_at(nineteenth.x as f64 + 10.0, nineteenth.y as f64 + 10.0),
            Some(StripPart::Cell(19))
        );
    }

    #[test]
    fn a_screen_too_narrow_for_two_cells_still_gets_one() {
        let layout = Layout::new(3, 100);
        assert_eq!((layout.columns, layout.rows()), (1, 3));
        assert_eq!(layout.size.w, 104);
    }

    #[test]
    fn a_few_icons_still_leave_room_for_a_title() {
        // One window's cell is in the middle of a slab as wide as the narrowest.
        let one = Layout::new(1, 1000);
        assert_eq!(one.size.w, NARROWEST);
        assert_eq!(one.cell(0).x, (NARROWEST - CELL) / 2);
        // Enough windows to be wider than that are as wide as they need.
        assert_eq!(Layout::new(6, 1000).size.w, 504);
        // A screen without room for the narrowest gets what `WIDEST` allows.
        assert_eq!(Layout::new(1, 500).size.w, 400);
    }

    #[test]
    fn a_resting_pointer_has_to_be_moved_to_choose() {
        let rest = Point::from((500.0, 380.0));
        assert!(!has_left(rest, rest));
        assert!(!has_left(rest, (503.0, 378.0).into()));
        assert!(has_left(rest, (500.0, 386.0).into()));
        assert!(has_left(rest, (460.0, 380.0).into()));
    }
}
