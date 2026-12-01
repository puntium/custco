//! Win+/: the window finder, for going to a window by looking for it, by typing some of its
//! name, or both.
//!
//! The screen it's called up on dims, and a grid of cards comes up over it, one for every
//! window there is, the desktop's and the layouts', the most recently used first. A card is
//! a small picture of its window, with the window's icon, app and title under it. A window
//! that's in more than one layout, because it was summoned into another, has a card for each,
//! and the card for whichever of those layouts was up most recently comes first.
//!
//! Typing narrows the grid down. Every word typed has to be somewhere in a window's app or
//! title, in any case. The cards that don't match fade away and the ones left close up round
//! the gaps, without changing their order. Enter goes to the chosen card's window, bringing
//! up the desktop or that layout, and so does a click on a card. The arrows and Tab move the
//! choice, and Escape, Win+/ again or a click off the cards puts the finder away.
//!
//! The cards are sized so that all of them fit on the screen. When there are too many for
//! that at the smallest size, the rows that don't fit are left off, and come into view as the
//! choice moves down to them.

use std::time::Instant;

use smithay::{
    backend::renderer::{
        element::{memory::MemoryRenderBuffer, solid::SolidColorRenderElement, Id, Kind},
        gles::GlesRenderer,
        Color32F,
    },
    desktop::Window,
    input::keyboard::{keysyms, Keysym, ModifiersState},
    output::Output,
    utils::{IsAlive, Logical, Physical, Point, Rectangle, Size},
};

use cosmic_text::Weight;

use crate::{
    backend::Element,
    input::win_alone,
    protocols::toplevel_icon,
    state::State,
    ui::badges,
    ui::bar::slab,
    ui::icons::{IconCache, WindowIcon},
    ui::layout_switcher::{
        card_size, paint_card, solid, window_elements, CardLook, Mini, CARD_PAD,
    },
    ui::paint::{
        self, app_color, baseline, Canvas, TextPainter, INK, OUTLINE, PAPER, TITLE_TRACKING,
    },
    ui::switcher,
    ui::titlebar,
    wm::geometry::{border_rects, grown},
    wm::identity,
    wm::layouts::LayoutId,
};

// Sizes are in logical pixels.
/// Space between the finder and the edges of the screen.
const MARGIN: i32 = 40;
/// The box that shows what's been typed, along the top.
const QUERY_WIDTH: i32 = 560;
const QUERY_HEIGHT: i32 = 44;
const QUERY_PAD: i32 = 16;
const QUERY_SIZE: f32 = 14.0;
/// Space between two cards, and between the box and the cards.
const GAP: i32 = 18;
/// How wide a card gets, and how narrow before rows are left off the screen instead.
const CARD_MAX: i32 = 420;
const CARD_MIN: i32 = 180;
/// The frame round the chosen card: how far out from the card it is, and how thick.
const FRAME_GAP: i32 = 3;
const FRAME: i32 = 4;
/// What the screens are dimmed with behind the cards.
const DIM: [f32; 4] = [0.0, 0.0, 0.0, 0.62];
/// How long a card takes to cover most of the way to where it's going, or to fade most of
/// the way in or out, in seconds.
const GLIDE: f64 = 0.055;
/// How faint the words in the box are before anything is typed.
const HINT_TEXT: f32 = 0.45;

/// What a key press means to the finder: `Open` when it brings it up, and the rest while
/// it's up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Open,
    Close,
    /// Go to the chosen window.
    Go,
    /// Move the choice this many cards on, or back.
    Step(isize),
    /// Move the choice this many rows down, or up.
    Rows(isize),
    Type(char),
    /// Take back the last thing typed.
    Erase,
    /// Take back everything typed.
    Clear,
    /// A key that means nothing to it, and that the client doesn't get either.
    Nothing,
}

/// What a key press does as the shortcut that brings the finder up, which is Win+/.
pub fn shortcut(modifiers: &ModifiersState, keysym: u32) -> Option<Key> {
    (win_alone(modifiers) && keysym == keysyms::KEY_slash).then_some(Key::Open)
}

/// What pressing `keysym` with `modifiers` held means to the finder while it's up.
pub fn key_pressed(modifiers: &ModifiersState, keysym: Keysym) -> Key {
    let plain = !modifiers.ctrl && !modifiers.alt && !modifiers.logo;
    match keysym.raw() {
        keysyms::KEY_Escape => Key::Close,
        keysyms::KEY_slash if modifiers.logo => Key::Close,
        keysyms::KEY_Return | keysyms::KEY_KP_Enter => Key::Go,
        keysyms::KEY_Left => Key::Step(-1),
        keysyms::KEY_Right => Key::Step(1),
        keysyms::KEY_Up => Key::Rows(-1),
        keysyms::KEY_Down => Key::Rows(1),
        keysyms::KEY_ISO_Left_Tab => Key::Step(-1),
        keysyms::KEY_Tab if modifiers.shift => Key::Step(-1),
        keysyms::KEY_Tab => Key::Step(1),
        keysyms::KEY_BackSpace if modifiers.ctrl => Key::Clear,
        keysyms::KEY_u if modifiers.ctrl => Key::Clear,
        keysyms::KEY_BackSpace => Key::Erase,
        _ if plain => match keysym.key_char() {
            Some(typed) if !typed.is_control() => Key::Type(typed),
            _ => Key::Nothing,
        },
        _ => Key::Nothing,
    }
}

/// Whether what's been typed, `query`, finds `haystack`, which is in lower case: every word
/// of it has to be in there somewhere.
fn matches(haystack: &str, query: &str) -> bool {
    let query = query.to_lowercase();
    query.split_whitespace().all(|word| haystack.contains(word))
}

/// A card: a window, and the layout to show it in.
struct Entry {
    /// Which card this is, for the painter to keep its picture by.
    id: usize,
    window: Window,
    /// A window that no layout places, like one of the desktop's or a dialog, has none.
    layout: Option<LayoutId>,
    /// What the card says: the app, after the number of the layout the card is for if it's
    /// for one, and the window's title.
    name: String,
    title: String,
    /// The icon a window rule gives the window.
    icon: Option<String>,
    /// What typed words are looked for in, in lower case.
    haystack: String,
    matches: bool,
    /// Where the card's corner is, from the screen's, on its way to where it goes. It has
    /// none until it's first given a place.
    at: Option<Point<f64, Logical>>,
    /// How much of the way to being fully there it is, from 0 to 1.
    shown: f64,
}

/// The finder, while it's up.
pub struct Finder {
    /// Every window, most recently used first.
    entries: Vec<Entry>,
    query: String,
    /// The chosen card, counting only the ones that match.
    cursor: usize,
    /// The row at the top of the screen, when there are more rows than fit.
    first_row: usize,
    /// The screen it's on.
    output: Output,
    /// Where the pointer was when the keyboard last had a say. Until it gets away from there
    /// it chooses nothing, so the grid closing up under a still pointer leaves the choice
    /// alone.
    pointer_rest: Option<Point<f64, Logical>>,
    /// When the cards were last moved along.
    ticked: Instant,
}

impl Finder {
    fn matched(&self) -> usize {
        self.entries.iter().filter(|entry| entry.matches).count()
    }

    /// Call when what's typed has changed: works out which cards match it, and chooses the
    /// first of them.
    fn requery(&mut self) {
        for entry in &mut self.entries {
            entry.matches = matches(&entry.haystack, &self.query);
        }
        self.cursor = 0;
        self.first_row = 0;
    }
}

/// Where a choice at `cursor` of `matched` cards goes when it's moved `by` cards along, going
/// round at the ends.
fn stepped(cursor: usize, matched: usize, by: isize) -> usize {
    if matched == 0 {
        return 0;
    }
    (cursor as isize + by).rem_euclid(matched as isize) as usize
}

/// Where a choice at `cursor` of `matched` cards, `columns` to a row, goes when it's moved
/// `by` rows down. It stops at the first and last rows, and under a last row that's short it
/// goes to that row's last card.
fn rowed(cursor: usize, matched: usize, columns: usize, by: isize) -> usize {
    if matched == 0 {
        return 0;
    }
    let columns = columns.max(1) as isize;
    let last_row = (matched as isize - 1) / columns;
    let row = (cursor as isize / columns + by).clamp(0, last_row);
    let target = row * columns + cursor as isize % columns;
    target.min(matched as isize - 1) as usize
}

/// Where the finder's parts are on a screen, from its top-left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Grid {
    output: Size<i32, Logical>,
    /// A card's picture of its window.
    preview: Size<i32, Logical>,
    card: Size<i32, Logical>,
    columns: usize,
    /// How many rows fit down the screen.
    rows: usize,
}

impl Grid {
    /// The grid for `count` cards on a screen `output` big: the biggest cards that all fit,
    /// in as few rows as that takes. When they don't all fit at the smallest size, it's the
    /// smallest size, and some rows are left off.
    fn new(output: Size<i32, Logical>, count: usize) -> Self {
        let width = (output.w - 2 * MARGIN).max(1);
        let height = (output.h - MARGIN - Self::top()).max(1);
        let with = |columns: usize| {
            let card_width = ((width + GAP) / columns as i32 - GAP).min(CARD_MAX);
            let preview_width = (card_width - 2 * CARD_PAD).max(1);
            // The screen's shape, within reason.
            let preview_height = (preview_width * output.h / output.w.max(1))
                .clamp(preview_width / 3, preview_width)
                .max(1);
            let preview = Size::from((preview_width, preview_height));
            let card = card_size(preview);
            Grid {
                output,
                preview,
                card,
                columns,
                rows: ((height + GAP) / (card.h + GAP)).max(1) as usize,
            }
        };
        let count = count.max(1);
        let mut smallest = with(1);
        let mut best: Option<Grid> = None;
        for columns in 2..=count {
            let grid = with(columns);
            if grid.card.w < CARD_MIN {
                break;
            }
            smallest = grid;
        }
        for columns in 1..=smallest.columns {
            let grid = with(columns);
            let fits = grid.columns * grid.rows >= count;
            // Of two that are as big, the one with more across, which has fewer rows.
            if fits && best.is_none_or(|best| grid.card.w >= best.card.w) {
                best = Some(grid);
            }
        }
        best.unwrap_or(smallest)
    }

    /// How far down the screen the cards start.
    fn top() -> i32 {
        MARGIN + QUERY_HEIGHT + GAP
    }

    /// The box that shows what's been typed.
    fn query_box(&self) -> Rectangle<i32, Logical> {
        let width = QUERY_WIDTH.min(self.output.w - 2 * MARGIN).max(1);
        Rectangle::new(
            ((self.output.w - width) / 2, MARGIN).into(),
            (width, QUERY_HEIGHT).into(),
        )
    }

    /// Where the card `index` along goes, of `matched` cards, with the row `first` at the
    /// top. A card in a row that's off the screen goes nowhere. The cards are in the middle
    /// of the screen, as many across as there are, up to a full row.
    fn slot(&self, index: usize, matched: usize, first: usize) -> Option<Point<i32, Logical>> {
        let (row, column) = (index / self.columns, index % self.columns);
        if row < first || row >= first + self.rows {
            return None;
        }
        let pitch = self.card.w + GAP;
        let across = matched.min(self.columns) as i32;
        let left = (self.output.w - (across * pitch - GAP)) / 2;
        Some(Point::from((
            left + column as i32 * pitch,
            Self::top() + (row - first) as i32 * (self.card.h + GAP),
        )))
    }

    /// The row to have at the top, given that `first` was, so that the row the card `cursor`
    /// is in is on the screen, and no room is left under the last row that rows above it
    /// could use.
    fn first_row(&self, first: usize, cursor: usize, matched: usize) -> usize {
        let row = cursor / self.columns;
        let last_first = matched.div_ceil(self.columns).saturating_sub(self.rows);
        first
            .clamp(row.saturating_sub(self.rows - 1), row)
            .min(last_first)
    }

    /// Which of `matched` cards is at `pos`, with the row `first` at the top.
    fn card_at(&self, matched: usize, first: usize, pos: Point<f64, Logical>) -> Option<usize> {
        (0..matched).find(|&index| {
            self.slot(index, matched, first)
                .is_some_and(|corner| Rectangle::new(corner, self.card).to_f64().contains(pos))
        })
    }
}

/// How much of the way something gets to where it's going in `seconds`.
fn progress(seconds: f64) -> f64 {
    1.0 - (-seconds / GLIDE).exp()
}

impl State {
    pub fn is_finding(&self) -> bool {
        self.overlays.finder.is_some()
    }

    /// Brings the finder up on the screen the pointer is on, unless something else that
    /// takes the keyboard is up or there are no windows.
    fn open_window_finder(&mut self) {
        if self.is_finding() || self.picker_is_open() || self.is_cycling_layouts() {
            return;
        }
        let pointer = self.pointer_location();
        let Some(output) = self.output_at(pointer).cloned() else {
            return;
        };
        let mut windows = self.findable_windows();
        switcher::most_recent_first(&mut windows, |(window, _)| switcher::last_focused(window));

        let mut entries = Vec::new();
        for (window, places) in windows {
            let places: Vec<Option<_>> = if places.is_empty() {
                vec![None]
            } else {
                places.into_iter().map(Some).collect()
            };
            for place in places {
                let (title, app_id) = identity::toplevel_names(&window);
                let process = identity::process_name_of(&window);
                let properties = self.window_properties_of(&window);
                let app = match &properties.layout_name {
                    Some(name) => name.clone(),
                    None if process.is_empty() => app_id.clone().unwrap_or_default(),
                    None => process.clone(),
                };
                let number = place.as_ref().map(|place| place.number);
                let name = match number {
                    Some(number) => format!("{number}  {app}"),
                    None => app.clone(),
                };
                let mut title = properties.title_in_layout_list(&title);
                // Where it's a guest in the layout, whose layout that is.
                if let Some(host) = place.as_ref().and_then(|place| place.host.as_ref()) {
                    let host_process = identity::process_name_of(host);
                    let (host_title, host_app_id) = identity::toplevel_names(host);
                    let host = [host_process, host_app_id.unwrap_or_default(), host_title]
                        .into_iter()
                        .find(|name| !name.is_empty());
                    title.push_str(&match host {
                        Some(host) => format!("  (beside {host})"),
                        None => "  (summoned)".to_owned(),
                    });
                }
                let haystack = [
                    &app,
                    &process,
                    app_id.as_deref().unwrap_or_default(),
                    &title,
                ]
                .join(" ")
                .to_lowercase();
                entries.push(Entry {
                    id: entries.len(),
                    window: window.clone(),
                    layout: place.map(|place| place.layout),
                    name,
                    title,
                    icon: properties.icon,
                    haystack,
                    matches: true,
                    at: None,
                    shown: 0.0,
                });
            }
        }
        if entries.is_empty() {
            return;
        }
        // The switcher would otherwise be left up under it, with nothing to put it away.
        self.cancel_switch();
        self.overlays.finder = Some(Finder {
            entries,
            query: String::new(),
            cursor: 0,
            first_row: 0,
            output,
            pointer_rest: Some(pointer),
            ticked: Instant::now(),
        });
        // The finder is over whatever the pointer was on.
        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    /// Puts the finder away without going anywhere.
    pub fn close_finder(&mut self) {
        if self.overlays.finder.take().is_some() {
            self.refresh_pointer_focus();
            self.queue_redraw();
        }
    }

    /// The finder's grid on its screen, if it's up and the screen is still there.
    fn finder_grid(&self) -> Option<(Grid, Rectangle<i32, Logical>)> {
        let finder = self.overlays.finder.as_ref()?;
        let geometry = self.space.output_geometry(&finder.output)?;
        Some((Grid::new(geometry.size, finder.entries.len()), geometry))
    }

    /// Does what a key press means to the finder.
    pub fn finder_key(&mut self, key: Key) {
        if key == Key::Open {
            return self.open_window_finder();
        }
        let columns = self.finder_grid().map_or(1, |(grid, _)| grid.columns);
        let pointer = self.pointer_location();
        let Some(finder) = &mut self.overlays.finder else {
            return;
        };
        finder.pointer_rest = Some(pointer);
        let matched = finder.matched();
        match key {
            Key::Open | Key::Nothing => {}
            Key::Close => return self.close_finder(),
            Key::Go => return self.finder_go(),
            Key::Step(by) => finder.cursor = stepped(finder.cursor, matched, by),
            Key::Rows(by) => finder.cursor = rowed(finder.cursor, matched, columns, by),
            Key::Type(typed) => {
                finder.query.push(typed);
                finder.requery();
            }
            Key::Erase => {
                if finder.query.pop().is_some() {
                    finder.requery();
                }
            }
            Key::Clear => {
                if !finder.query.is_empty() {
                    finder.query.clear();
                    finder.requery();
                }
            }
        }
        self.queue_redraw();
    }

    /// Goes to the chosen card's window, in the layout the card is for, and puts the finder
    /// away. With nothing chosen, because nothing matches, the finder stays.
    fn finder_go(&mut self) {
        let Some(finder) = &self.overlays.finder else {
            return;
        };
        let mut matched = finder.entries.iter().filter(|entry| entry.matches);
        let Some(chosen) = matched.nth(finder.cursor) else {
            return;
        };
        let (window, layout) = (chosen.window.clone(), chosen.layout);
        self.overlays.finder = None;
        self.show_window_in(&window, layout);
        // The finder has gone from over the pointer, and the windows under it have changed.
        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    /// Which of the cards that match is at `pos`, if the finder is up and one is there.
    pub fn finder_under(&self, pos: Point<f64, Logical>) -> Option<usize> {
        let finder = self.overlays.finder.as_ref()?;
        let (grid, geometry) = self.finder_grid()?;
        let pos = pos - geometry.loc.to_f64();
        grid.card_at(finder.matched(), finder.first_row, pos)
    }

    /// A click while the finder is up: on a card, it goes to that window, and anywhere else
    /// it puts the finder away.
    pub fn click_finder(&mut self, card: Option<usize>) {
        match (card, &mut self.overlays.finder) {
            (Some(card), Some(finder)) => {
                finder.cursor = card;
                self.finder_go();
            }
            _ => self.close_finder(),
        }
    }

    /// Call when the user moves the pointer to `location`: over a card, that chooses it. Only
    /// the pointer being moved does, and not by a nudge.
    pub fn finder_pointer_moved(&mut self, location: Point<f64, Logical>) {
        let card = self.finder_under(location);
        let Some(finder) = &mut self.overlays.finder else {
            return;
        };
        if let Some(rest) = finder.pointer_rest {
            if !switcher::has_left(rest, location) {
                return;
            }
            finder.pointer_rest = None;
        }
        if let Some(card) = card {
            finder.cursor = card;
        }
    }

    /// Call each frame: drops the cards of windows that have closed, and moves every card
    /// along towards where it goes.
    pub fn finder_tick(&mut self, now: Instant) {
        let Some(finder) = &mut self.overlays.finder else {
            return;
        };
        let open: Vec<&Window> = self.layouts.windows().collect();
        let alive = |entry: &Entry| entry.window.alive() && open.contains(&&entry.window);
        if !finder.entries.iter().all(alive) {
            let chosen = finder.entries.iter().filter(|entry| entry.matches);
            let chosen = chosen.map(|entry| entry.id).nth(finder.cursor);
            finder.entries.retain(alive);
            let matched = finder.entries.iter().filter(|entry| entry.matches);
            let kept = matched
                .map(|entry| entry.id)
                .position(|id| Some(id) == chosen);
            finder.cursor = kept.unwrap_or(finder.cursor);
        }
        if finder.entries.is_empty() {
            return self.close_finder();
        }
        // A screen that's gone leaves the finder to the one the pointer is on now.
        if self.space.output_geometry(&finder.output).is_none() {
            let pointer = self.pointer_location();
            match self.output_at(pointer).cloned() {
                Some(output) => self.overlays.finder.as_mut().expect("it's up").output = output,
                None => return self.close_finder(),
            }
        }
        let Some((grid, _)) = self.finder_grid() else {
            return self.close_finder();
        };
        let finder = self.overlays.finder.as_mut().expect("it's up");
        let matched = finder.matched();
        finder.cursor = finder.cursor.min(matched.saturating_sub(1));
        finder.first_row = grid.first_row(finder.first_row, finder.cursor, matched);

        let by = progress(now.saturating_duration_since(finder.ticked).as_secs_f64());
        finder.ticked = now;
        let mut index = 0;
        for entry in &mut finder.entries {
            let slot = entry.matches.then(|| {
                index += 1;
                grid.slot(index - 1, matched, finder.first_row)
            });
            let Some(slot) = slot.flatten().map(|slot| slot.to_f64()) else {
                // It fades away where it is.
                entry.shown -= entry.shown * by;
                if entry.shown < 0.01 {
                    entry.shown = 0.0;
                }
                continue;
            };
            entry.at = Some(match entry.at {
                // One that's there to see glides over, and one that isn't comes up in place.
                Some(at) if entry.shown > 0.0 => {
                    let left = slot - at;
                    if left.x.abs() < 0.5 && left.y.abs() < 0.5 {
                        slot
                    } else {
                        at + Point::from((left.x * by, left.y * by))
                    }
                }
                _ => slot,
            });
            entry.shown += (1.0 - entry.shown) * by;
            if entry.shown > 0.99 {
                entry.shown = 1.0;
            }
        }
    }

    /// What the finder shows.
    pub fn finder_view(&self) -> Option<FinderView> {
        let finder = self.overlays.finder.as_ref()?;
        let (grid, _) = self.finder_grid()?;
        let mut index = 0;
        let mut cards = Vec::new();
        for entry in &finder.entries {
            let chosen = entry.matches && index == finder.cursor;
            index += usize::from(entry.matches);
            let Some(at) = entry.at.filter(|_| entry.shown > 0.0) else {
                continue;
            };
            cards.push(CardView {
                id: entry.id,
                window: entry.window.clone(),
                name: entry.name.clone(),
                title: entry.title.clone(),
                icon: entry.icon.clone(),
                at,
                shown: entry.shown as f32,
                chosen,
            });
        }
        Some(FinderView {
            output: finder.output.clone(),
            query: finder.query.clone(),
            matched: finder.matched(),
            total: finder.entries.len(),
            cards,
            grid,
        })
    }
}

/// A card as the finder shows it this frame.
pub struct CardView {
    id: usize,
    window: Window,
    name: String,
    title: String,
    icon: Option<String>,
    /// Where its corner is, from the screen's.
    at: Point<f64, Logical>,
    /// How opaque it is.
    shown: f32,
    chosen: bool,
}

/// What the finder shows.
pub struct FinderView {
    /// The screen the cards are on. The others are only dimmed.
    pub output: Output,
    query: String,
    /// How many windows match what's typed, and how many there are.
    matched: usize,
    total: usize,
    /// The cards there's anything to see of, most recently used first.
    cards: Vec<CardView>,
    grid: Grid,
}

/// Where a window `window` big, title bar included, goes in a picture `preview` big: shrunk
/// to fit and in the middle, and never blown up. With it, how tall its title bar, `bar` tall,
/// is there.
fn fit(
    window: Size<i32, Logical>,
    bar: i32,
    preview: Size<i32, Logical>,
) -> (Rectangle<i32, Logical>, i32) {
    let (w, h) = (f64::from(window.w.max(1)), f64::from(window.h.max(1)));
    let by = (f64::from(preview.w) / w)
        .min(f64::from(preview.h) / h)
        .min(1.0);
    let size = Size::from((
        ((w * by).round() as i32).clamp(1, preview.w.max(1)),
        ((h * by).round() as i32).clamp(1, preview.h.max(1)),
    ));
    let corner = Point::from(((preview.w - size.w) / 2, (preview.h - size.h) / 2));
    let bar = if bar > 0 {
        let shrunk = (f64::from(bar) * by).round() as i32;
        shrunk.max(2).min((size.h - 1).max(0))
    } else {
        0
    };
    (Rectangle::new(corner, size), bar)
}

/// What the box was painted from.
#[derive(PartialEq)]
struct QueryLook {
    query: String,
    matched: usize,
    total: usize,
    size: Size<i32, Logical>,
    buffer_scale: i32,
}

/// Paints the finder. A card's picture is kept until it'd look different.
pub struct FinderPainter {
    cards: Vec<(usize, CardLook, Option<u64>, MemoryRenderBuffer)>,
    query: Option<(QueryLook, MemoryRenderBuffer)>,
    /// The frame round the chosen card.
    frame: [Id; 4],
    dim: Id,
}

impl FinderPainter {
    pub fn new() -> Self {
        Self {
            cards: Vec::new(),
            query: None,
            frame: std::array::from_fn(|_| Id::new()),
            dim: Id::new(),
        }
    }

    /// Call when the finder isn't up, to let go of the cards it had.
    pub fn put_away(&mut self) {
        self.cards.clear();
        self.query = None;
    }

    /// What dims a screen `size` big, in physical pixels, behind the cards.
    pub fn dim_element(&self, size: Size<i32, Physical>) -> Element {
        let area = Rectangle::new(Point::default(), size);
        let color = Color32F::from(DIM);
        SolidColorRenderElement::new(self.dim.clone(), area, 0, color, Kind::Unspecified).into()
    }

    /// The finder on its screen, front to back: the box with what's typed, the frame round
    /// the chosen card, and the cards with their windows' contents over them.
    pub fn elements(
        &mut self,
        renderer: &mut GlesRenderer,
        text: &mut TextPainter,
        icons: &mut IconCache,
        view: &FinderView,
        scale: f64,
    ) -> Vec<Element> {
        let buffer_scale = scale.ceil() as i32;
        let physical = |rect: Rectangle<i32, Logical>| -> Rectangle<i32, Physical> {
            rect.to_physical_precise_round(scale)
        };
        let grid = &view.grid;
        let mut elements = Vec::new();

        let query_box = grid.query_box();
        let look = QueryLook {
            query: view.query.clone(),
            matched: view.matched,
            total: view.total,
            size: query_box.size,
            buffer_scale,
        };
        if self.query.as_ref().map(|(painted, _)| painted) != Some(&look) {
            let buffer = paint_query(text, &look);
            self.query = Some((look, buffer));
        }
        let (_, buffer) = self.query.as_ref().expect("just painted");
        let corner = physical(query_box).loc.to_f64();
        push_buffer(&mut elements, renderer, buffer, corner, 1.0);

        self.cards
            .retain(|(id, ..)| view.cards.iter().any(|card| card.id == *id));
        let icons_revision = icons.revision();
        for card in &view.cards {
            let window = &card.window;
            let (_, app_id) = identity::toplevel_names(window);
            let process = identity::process_name_of(window);
            let bar = titlebar::height(window);
            let size = window.geometry().size;
            let (mut frame, bar) = fit((size.w, size.h + bar).into(), bar, grid.preview);
            frame.loc += Point::from((CARD_PAD, CARD_PAD));
            let look = CardLook {
                title: card.title.clone(),
                name: Some(card.name.clone()),
                badge: badges::of(app_id.as_deref()),
                icon: WindowIcon {
                    ruled: card.icon.clone(),
                    own: toplevel_icon::of(window),
                },
                chosen: card.chosen,
                preview: grid.preview,
                size: grid.card,
                minis: vec![Mini {
                    frame,
                    bar,
                    color: app_color(app_id.as_deref().unwrap_or(&process)),
                }],
                app_id,
                process,
                buffer_scale,
            };
            let kept = match self.cards.iter().position(|(id, ..)| *id == card.id) {
                Some(kept)
                    if self.cards[kept].1 == look
                        && self.cards[kept].2.is_none_or(|rev| rev == icons_revision) =>
                {
                    kept
                }
                kept => {
                    let (buffer, pending) = paint_card(text, icons, &look);
                    let pending_at = pending.then_some(icons.revision());
                    if let Some(kept) = kept {
                        self.cards.swap_remove(kept);
                    }
                    self.cards.push((card.id, look, pending_at, buffer));
                    self.cards.len() - 1
                }
            };
            let (_, look, _, buffer) = &self.cards[kept];

            let corner: Point<i32, Physical> = card.at.to_physical_precise_round(scale);
            if card.chosen {
                let out = FRAME_GAP + FRAME;
                let around = grown(Rectangle::new(card.at.to_i32_round(), grid.card), out);
                let sides = border_rects(around, FRAME).into_iter().zip(&self.frame);
                // In front of every card, so that one gliding by doesn't cut through it.
                let sides: Vec<Element> = sides
                    .map(|(side, id)| solid(id, physical(side), PAPER))
                    .collect();
                elements.splice(1..1, sides);
            }
            let body = look.minis[0].body();
            elements.extend(window_elements(
                renderer, window, corner, body, scale, card.shown,
            ));
            push_buffer(&mut elements, renderer, buffer, corner.to_f64(), card.shown);
        }
        elements
    }
}

fn push_buffer(
    elements: &mut Vec<Element>,
    renderer: &mut GlesRenderer,
    buffer: &MemoryRenderBuffer,
    corner: Point<f64, Physical>,
    alpha: f32,
) {
    match paint::buffer_element_at(renderer, buffer, corner, Some(alpha)) {
        Ok(element) => elements.push(element.into()),
        Err(error) => tracing::error!(?error, "failed to draw part of the window finder"),
    }
}

/// The box along the top: what's been typed, with a block after it where the next letter
/// goes, and on the right how many of the windows match.
fn paint_query(text: &mut TextPainter, look: &QueryLook) -> MemoryRenderBuffer {
    let scale = look.buffer_scale;
    let s = scale as f32;
    let (width, height) = (look.size.w * scale, look.size.h * scale);
    let line = OUTLINE * scale;
    let pad = (QUERY_PAD * scale) as f32;
    let mut canvas = Canvas::new(width, height, INK);
    slab(&mut canvas, 0, 0, width, height, line, PAPER);
    let y = baseline(0, height, QUERY_SIZE, s);
    let mut shape =
        |words: &str| text.shape(words, Weight::EXTRA_BOLD, QUERY_SIZE * s, TITLE_TRACKING);

    let count = if look.query.is_empty() {
        look.total.to_string()
    } else {
        format!("{}/{}", look.matched, look.total)
    };
    let count = shape(&count);
    let count_left = width as f32 - pad - count.width();
    let room = count_left - 2.0 * pad;

    if look.query.is_empty() {
        let hint = text.shape_to_fit("TYPE TO FIND A WINDOW", QUERY_SIZE * s, room);
        text.draw_text(&mut canvas, &hint, pad, y, HINT_TEXT);
    } else {
        // A space at the end is typed like any letter, so the block has to move for it.
        let spaces = look.query.len() - look.query.trim_end_matches(' ').len();
        let typed = shape(&look.query.trim_end_matches(' ').to_uppercase());
        let space = shape("N").width() + QUERY_SIZE * s * TITLE_TRACKING;
        let caret_width = (QUERY_SIZE * s * 0.6).round();
        // What's typed keeps its end in view, where the typing is going on.
        let end = typed.width() + spaces as f32 * space;
        let left = pad + (room - caret_width - end).min(0.0);
        text.draw_text(&mut canvas, &typed, left, y, 1.0);
        canvas.fill(0, line, pad as i32, height - line, PAPER);
        canvas.fill(0, 0, line, height, INK);
        let caret = (left + end + QUERY_SIZE * s * 0.15).round() as i32;
        let cap = (paint::CAP_HEIGHT * QUERY_SIZE * s).round() as i32;
        let bottom = y.round() as i32 + scale;
        canvas.fill(
            caret,
            bottom - cap - 2 * scale,
            caret + caret_width as i32,
            bottom,
            INK,
        );
        // Nothing typed runs on under the count.
        let edge = (count_left - pad) as i32;
        canvas.fill(edge, line, width - line, height - line, PAPER);
    }
    text.draw_text(&mut canvas, &count, count_left, y, HINT_TEXT);

    canvas.into_buffer(scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modifiers(logo: bool, ctrl: bool, shift: bool) -> ModifiersState {
        ModifiersState {
            logo,
            ctrl,
            shift,
            ..Default::default()
        }
    }

    #[test]
    fn win_and_slash_brings_the_finder_up() {
        let win = modifiers(true, false, false);
        assert_eq!(shortcut(&win, keysyms::KEY_slash), Some(Key::Open));
        assert_eq!(shortcut(&win, keysyms::KEY_a), None);
        let none = modifiers(false, false, false);
        assert_eq!(shortcut(&none, keysyms::KEY_slash), None);
        let win_shift = modifiers(true, false, true);
        assert_eq!(shortcut(&win_shift, keysyms::KEY_slash), None);
    }

    #[test]
    fn every_word_typed_has_to_be_in_the_windows_name() {
        let haystack = "chrome google-chrome inbox - mail";
        assert!(matches(haystack, ""));
        assert!(matches(haystack, "inb"));
        assert!(matches(haystack, "Mail CHROME"));
        assert!(matches(haystack, "  mail  "));
        assert!(!matches(haystack, "mail slack"));
        assert!(!matches(haystack, "inbx"));
    }

    #[test]
    fn letters_are_typed_and_the_other_keys_work_the_finder() {
        let none = modifiers(false, false, false);
        let key = |keysym: u32| key_pressed(&none, Keysym::new(keysym));
        assert_eq!(key(keysyms::KEY_a), Key::Type('a'));
        assert_eq!(key(keysyms::KEY_space), Key::Type(' '));
        assert_eq!(key(keysyms::KEY_slash), Key::Type('/'));
        assert_eq!(key(keysyms::KEY_Escape), Key::Close);
        assert_eq!(key(keysyms::KEY_Return), Key::Go);
        assert_eq!(key(keysyms::KEY_Right), Key::Step(1));
        assert_eq!(key(keysyms::KEY_Up), Key::Rows(-1));
        assert_eq!(key(keysyms::KEY_Tab), Key::Step(1));
        assert_eq!(key(keysyms::KEY_BackSpace), Key::Erase);
        assert_eq!(key(keysyms::KEY_F5), Key::Nothing);

        let shift = modifiers(false, false, true);
        assert_eq!(
            key_pressed(&shift, Keysym::new(keysyms::KEY_A)),
            Key::Type('A')
        );
        assert_eq!(
            key_pressed(&shift, Keysym::new(keysyms::KEY_Tab)),
            Key::Step(-1)
        );
        let ctrl = modifiers(false, true, false);
        assert_eq!(key_pressed(&ctrl, Keysym::new(keysyms::KEY_u)), Key::Clear);
        assert_eq!(
            key_pressed(&ctrl, Keysym::new(keysyms::KEY_BackSpace)),
            Key::Clear
        );
        assert_eq!(
            key_pressed(&ctrl, Keysym::new(keysyms::KEY_a)),
            Key::Nothing
        );
        // Win+/ again puts it away, and Win with anything else types nothing.
        let win = modifiers(true, false, false);
        assert_eq!(
            key_pressed(&win, Keysym::new(keysyms::KEY_slash)),
            Key::Close
        );
        assert_eq!(key_pressed(&win, Keysym::new(keysyms::KEY_a)), Key::Nothing);
    }

    #[test]
    fn the_choice_goes_round_the_ends_and_stops_at_the_top_and_bottom_rows() {
        assert_eq!(stepped(0, 5, 1), 1);
        assert_eq!(stepped(4, 5, 1), 0);
        assert_eq!(stepped(0, 5, -1), 4);
        assert_eq!(stepped(3, 0, 1), 0);
        // Eight cards, three to a row: the last row has two.
        assert_eq!(rowed(1, 8, 3, 1), 4);
        assert_eq!(rowed(4, 8, 3, 1), 7);
        assert_eq!(rowed(5, 8, 3, 1), 7);
        assert_eq!(rowed(7, 8, 3, 1), 7);
        assert_eq!(rowed(4, 8, 3, -1), 1);
        assert_eq!(rowed(1, 8, 3, -1), 1);
        assert_eq!(rowed(0, 0, 3, 1), 0);
    }

    #[test]
    fn a_few_cards_are_as_big_as_they_get_in_one_row() {
        let grid = Grid::new((1600, 1000).into(), 3);
        assert_eq!((grid.columns, grid.card.w), (3, CARD_MAX));
        // In the middle of the screen, under the box.
        let pitch = CARD_MAX + GAP;
        let left = (1600 - (3 * pitch - GAP)) / 2;
        assert_eq!(grid.slot(0, 3, 0), Some((left, Grid::top()).into()));
        assert_eq!(
            grid.slot(2, 3, 0),
            Some((left + 2 * pitch, Grid::top()).into())
        );
        let query = grid.query_box();
        assert_eq!(query.loc.x + query.size.w / 2, 800);
    }

    #[test]
    fn many_cards_shrink_until_they_all_fit() {
        let output = Size::from((1600, 1000));
        let grid = Grid::new(output, 20);
        assert!(grid.card.w < CARD_MAX && grid.card.w >= CARD_MIN);
        assert!(grid.columns * grid.rows >= 20);
        let rows = 20_usize.div_ceil(grid.columns) as i32;
        assert!(Grid::top() + rows * (grid.card.h + GAP) - GAP <= output.h - MARGIN);
        assert!(grid.columns as i32 * (grid.card.w + GAP) - GAP <= output.w - 2 * MARGIN);
        // One more column would do with smaller cards, so this is as big as they get.
        let fewer = grid.columns - 1;
        assert!(fewer * grid.rows < 20 || Grid::new(output, fewer * grid.rows).card.w > 0);
    }

    #[test]
    fn the_cards_left_close_up_in_the_middle() {
        let grid = Grid::new((1600, 1000).into(), 12);
        let pitch = grid.card.w + GAP;
        // All twelve: a full row starts where a full row does.
        let full = grid.slot(0, 12, 0).unwrap();
        assert_eq!(full.x, (1600 - (grid.columns as i32 * pitch - GAP)) / 2);
        // Two left: they're side by side about the middle.
        let (first, second) = (grid.slot(0, 2, 0).unwrap(), grid.slot(1, 2, 0).unwrap());
        assert_eq!(first.y, second.y);
        assert!((first.x + grid.card.w + GAP / 2 - 800).abs() <= 1);
        assert_eq!(second.x, first.x + pitch);
        // One left: it's in the middle.
        assert!((grid.slot(0, 1, 0).unwrap().x + grid.card.w / 2 - 800).abs() <= 1);
    }

    #[test]
    fn rows_that_dont_fit_come_into_view_with_the_choice() {
        // A hundred windows on a small screen.
        let grid = Grid::new((1000, 700).into(), 100);
        assert_eq!(grid.card.w.max(CARD_MIN), grid.card.w);
        assert!(grid.columns * grid.rows < 100);
        let per_screen = grid.columns * grid.rows;
        // The first row past the screen is off it until the choice gets there.
        assert_eq!(grid.slot(per_screen, 100, 0), None);
        assert_eq!(grid.first_row(0, per_screen - 1, 100), 0);
        assert_eq!(grid.first_row(0, per_screen, 100), 1);
        assert!(grid.slot(per_screen, 100, 1).is_some());
        assert_eq!(grid.slot(0, 100, 1), None);
        // Going back up brings the rows back, one at a time.
        assert_eq!(grid.first_row(3, 2 * grid.columns, 100), 2);
        // The last rows fill the screen rather than leaving room under them.
        let last_first = 100_usize.div_ceil(grid.columns) - grid.rows;
        assert_eq!(grid.first_row(0, 99, 100), last_first);
        // Fewer matches than a screenful start from the top again.
        assert_eq!(grid.first_row(5, 0, 3), 0);
    }

    #[test]
    fn the_finder_knows_which_card_a_point_is_on() {
        let grid = Grid::new((1600, 1000).into(), 3);
        let at = |index: usize| grid.slot(index, 3, 0).unwrap().to_f64();
        let inside = Point::from((10.0, 10.0));
        assert_eq!(grid.card_at(3, 0, at(0) + inside), Some(0));
        assert_eq!(grid.card_at(3, 0, at(2) + inside), Some(2));
        // Between two cards, and where a card was before the two left closed up.
        let between = at(1) - Point::from((GAP as f64 / 2.0, -10.0));
        assert_eq!(grid.card_at(3, 0, between), None);
        assert_eq!(grid.card_at(2, 0, at(0) + inside), None);
    }

    #[test]
    fn a_window_fits_in_its_picture_without_being_blown_up() {
        let preview = Size::from((400, 250));
        // A wide window is as wide as the picture, and in the middle of it down the way.
        let (frame, bar) = fit((2000, 1000).into(), 30, preview);
        assert_eq!(frame, Rectangle::new((0, 25).into(), (400, 200).into()));
        assert_eq!(bar, 6);
        // A tall one is as tall as it.
        let (frame, _) = fit((500, 1000).into(), 0, preview);
        assert_eq!(frame, Rectangle::new((137, 0).into(), (125, 250).into()));
        // A small one stays its own size.
        let (frame, bar) = fit((200, 100).into(), 30, preview);
        assert_eq!(frame, Rectangle::new((100, 75).into(), (200, 100).into()));
        assert_eq!(bar, 30);
    }

    #[test]
    fn a_card_covers_most_of_the_way_quickly_and_all_of_it_in_the_end() {
        assert_eq!(progress(0.0), 0.0);
        assert!(progress(GLIDE) > 0.6);
        assert!(progress(1.0) > 0.999);
    }
}
