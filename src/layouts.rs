//! Layouts, which stand where workspaces do on other desktops.
//!
//! A window gets a layout of its own as it opens, which it's the primary window of, unless
//! it's one of three kinds that join a layout there already is, as a sub window of it. A
//! terminal opened with Win+Enter joins the layout that's up, and only gets a layout of its
//! own when it's asked for one with Win+Shift+Enter or there's no layout for it to join. A tab
//! pulled out of a window (`crate::tear_off`) joins the layout it was pulled out in. And a
//! window whose app asked for it to join one (`crate::join`) joins the layout of the window
//! the app named, or with none named, the one a terminal would. Whichever it is, that's the
//! layout the window lives in. A window can also be summoned into other layouts, as a guest,
//! to have it side by side with what's there, and it goes on living in its own.
//!
//! Where a layout's windows go isn't the user's to say: `crate::arrange` works it out from
//! the sizes the windows would like, whenever the layout comes up and whenever what it shows
//! changes. A window can still be dragged about, but it's back in its place the next time
//! that happens.
//!
//! Two kinds of window are outside all this. One that names a parent, as a dialog does, is
//! shown wherever its parent is. One that's modal with no parent, or that a window rule makes
//! always on top, like a picture-in-picture window, is shown whatever layout is up. Both are
//! left where they open.
//!
//! When a layout's primary window closes, the first of its sub windows becomes the primary
//! one. With none, the layout goes, and its guests go on living where they did.
//!
//! The layouts are numbered in the order the bar (`crate::bar`) lists them, which is the order
//! they were made in until the user drags them into another.
//!
//! A window that isn't shown right now is out of the `Space`, so it isn't drawn, can't be
//! clicked and gets no frame callbacks. `Layouts::windows` has every window there is, on
//! screen or off.

use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};

use smithay::{
    desktop::Window,
    output::Output,
    utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER},
};

use crate::{
    arrange::{arrange, Wanted},
    attention,
    backend::is_activated,
    bar::{BarEntry, BarView},
    config::WindowNames,
    dialogs, fullscreen,
    join::Joining,
    launch,
    layout_switcher::{self, Card, LayoutSwitcherView},
    squeeze::inset_for_moves,
    state::State,
    titlebar, transition,
};

/// Which layout, whatever its number is at the moment.
pub type LayoutId = u64;

/// How long a window takes to fade in as its layout comes up, or out as it goes.
const FADE: Duration = Duration::from_millis(180);

/// How long a command can take to show a window and still have it open in the layout that was
/// up when the command started. Past this the process is taken for something that was running
/// anyway, like a daemon, and its window is taken for something the user has just asked for.
const SLOWEST_LAUNCH: Duration = Duration::from_secs(5 * 60);

/// How long after Win+Shift+Enter a terminal that opens is taken for the one it asked for.
const OWN_LAYOUT_WAIT: Duration = Duration::from_secs(10);

/// The size a window would like, title bar included, when no window rule gives one.
const APP_SIZE: (i32, i32) = (1400, 900);
/// The same for a terminal, which is a sub window more often than not.
const TERMINAL_SIZE: (i32, i32) = (800, 560);
/// Ghostty's app ID, which makes a window a terminal whatever the config file's `terminal` is.
const GHOSTTY: &str = "com.mitchellh.ghostty";

struct Layout {
    id: LayoutId,
    primary: Window,
    /// The other windows that live here, in the order they joined: the terminals opened here,
    /// the tabs pulled out of windows here and the windows that asked to join.
    subs: Vec<Window>,
    /// The windows summoned here from the layouts they live in.
    guests: Vec<Window>,
    /// The windows on screen from bottom to top, as they were when this was last up.
    stack: Vec<Window>,
    /// The screen it was made on, which is where its windows go while that screen is there.
    output: Option<Output>,
}

impl Layout {
    fn lives_here(&self, window: &Window) -> bool {
        self.primary == *window || self.subs.contains(window)
    }

    fn shows(&self, window: &Window) -> bool {
        self.lives_here(window) || self.guests.contains(window)
    }

    /// Every window it shows: the ones that live here and the ones summoned here.
    fn shown(&self) -> impl Iterator<Item = &Window> {
        let lodgers = self.subs.iter().chain(&self.guests);
        std::iter::once(&self.primary).chain(lodgers)
    }
}

/// A layout that shows a window, as the window search (`crate::search`) lists it.
pub struct Place {
    pub layout: LayoutId,
    /// The layout's number, counting from 1.
    pub number: usize,
    /// The layout's primary window, when the window is a guest there rather than living there.
    pub host: Option<Window>,
}

/// Sorts `layouts` into the most recently up first: the one that's up, then the rest as
/// `recent` has them, and last any that have never been up, in the order they came.
fn most_recently_up_first<T>(
    layouts: &mut [T],
    id: impl Fn(&T) -> LayoutId,
    current: Option<LayoutId>,
    recent: &[LayoutId],
) {
    layouts.sort_by_key(|layout| {
        let id = id(layout);
        if Some(id) == current {
            return 0;
        }
        let rank = recent.iter().position(|other| *other == id);
        rank.map_or(usize::MAX, |rank| rank + 1)
    });
}

/// How many layouts have a key: Win+1 to Win+9, and Win+0 for the tenth.
const NUMBERED: usize = 10;

/// The digit that brings up the layout `index` along the order with Win, if it has one.
fn digit_of(index: usize) -> Option<usize> {
    (index < NUMBERED).then_some((index + 1) % 10)
}

/// The layout a new window joins as a sub window, or none when it gets one of its own.
/// `named` is a layout it's known to go with, whatever kind of window it is. Short of that,
/// `joins` is whether it's a kind that joins a layout, and it joins the one that was up when
/// its command was started, or the one that's up now.
fn layout_to_join(
    named: Option<LayoutId>,
    joins: bool,
    launched_in: Option<LayoutId>,
    current: Option<LayoutId>,
) -> Option<LayoutId> {
    named.or_else(|| launched_in.or(current).filter(|_| joins))
}

/// How a window stands with the layouts.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Role {
    /// Too new to say: its client hasn't said enough about it yet.
    #[default]
    New,
    /// Lives in a layout, which puts it in its place.
    Tiled,
    /// Shown wherever its parent is.
    Child,
    /// Shown whatever layout is up.
    Everywhere,
}

/// A window's opacity on its way from one value to another.
#[derive(Clone, Copy)]
struct Ramp {
    from: f32,
    to: f32,
    since: Instant,
}

impl Ramp {
    fn at(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.since);
        let t = (elapsed.as_secs_f32() / FADE.as_secs_f32()).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * t * t * (3.0 - 2.0 * t)
    }

    fn is_done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= FADE
    }
}

/// What the layouts have of a window, kept in its user data.
#[derive(Default)]
struct InLayouts {
    role: Cell<Role>,
    /// The layout that was up when the command behind the window was started.
    launched_in: Cell<Option<LayoutId>>,
    /// The layouts in which the window is always on top.
    on_top: RefCell<Vec<LayoutId>>,
    /// Whether it's always on top whatever layout is up.
    on_top_everywhere: Cell<bool>,
    /// Where the window was when it last went off screen.
    hidden_at: Cell<Option<Point<i32, Logical>>>,
    /// Fading in or out. A window that never has is fully opaque.
    opacity: Cell<Option<Ramp>>,
}

fn in_layouts(window: &Window) -> &InLayouts {
    window.user_data().get_or_insert(InLayouts::default)
}

fn role(window: &Window) -> Role {
    in_layouts(window).role.get()
}

fn opacity(window: &Window, now: Instant) -> f32 {
    in_layouts(window)
        .opacity
        .get()
        .map_or(1.0, |ramp| ramp.at(now))
}

/// Sends `window` fading towards `target`, from however opaque it is now.
fn fade_to(window: &Window, target: f32, now: Instant) {
    let from = opacity(window, now);
    in_layouts(window).opacity.set(Some(Ramp {
        from,
        to: target,
        since: now,
    }));
}

/// Has a window that isn't on screen yet fade in when it gets there, like the windows around
/// it.
fn start_hidden(window: &Window, location: Point<i32, Logical>) {
    let hidden = in_layouts(window);
    hidden.hidden_at.set(Some(location));
    hidden.opacity.set(Some(Ramp {
        from: 0.0,
        to: 0.0,
        since: Instant::now(),
    }));
}

/// Whether `window` is always on top with `current` up.
fn is_on_top_in(window: &Window, current: Option<LayoutId>) -> bool {
    let data = in_layouts(window);
    data.on_top_everywhere.get()
        || current.is_some_and(|current| data.on_top.borrow().contains(&current))
}

/// A window that's fading out where it was, having gone off screen.
struct Leaving {
    window: Window,
    location: Point<i32, Logical>,
}

/// Super+Tab going through the layouts, while Super is held, which is while the layout
/// switcher (`crate::layout_switcher`) is up.
struct Cycle {
    /// The layouts as they were ordered when it started, most recently used first.
    order: Vec<LayoutId>,
    index: usize,
    /// The layout that was up when it started, which is the one to go back to if it's called
    /// off.
    origin: Option<LayoutId>,
    /// How far along the order the switcher's selection had slid when `index` last changed,
    /// and when that was. It slides on to `index` from there.
    slid_from: f64,
    slid_at: Instant,
}

impl Cycle {
    /// How far along the order the switcher's selection is at `now`.
    fn position(&self, now: Instant) -> f64 {
        let along = transition::progress(now.saturating_duration_since(self.slid_at));
        self.slid_from + (self.index as f64 - self.slid_from) * along
    }
}

pub struct Layouts {
    next_id: LayoutId,
    /// The layouts in the order they're numbered and listed in.
    order: Vec<Layout>,
    /// The layout that's up, when there are any.
    current: Option<LayoutId>,
    /// The layouts that have been up, most recently first.
    recent: Vec<LayoutId>,
    /// Every window, in the order they opened.
    windows: Vec<Window>,
    leaving: Vec<Leaving>,
    cycle: Option<Cycle>,
    /// What was up and since when, as a time since boot, oldest first.
    history: Vec<(Duration, Option<LayoutId>)>,
    /// When Win+Shift+Enter last asked for a terminal with a layout of its own, until one
    /// opens.
    own_layout_asked: Option<Instant>,
    /// Where the windows were last put, title bars left out, to tell when the arrangement
    /// has changed.
    placed: Vec<(Window, Rectangle<i32, Logical>)>,
}

impl Layouts {
    pub fn new() -> Self {
        Self {
            next_id: 0,
            order: Vec::new(),
            current: None,
            recent: Vec::new(),
            windows: Vec::new(),
            leaving: Vec::new(),
            cycle: None,
            history: vec![(Duration::ZERO, None)],
            own_layout_asked: None,
            placed: Vec::new(),
        }
    }

    /// Every window there is, shown or not, in the order they opened.
    pub fn windows(&self) -> &[Window] {
        &self.windows
    }

    /// Has the next terminal to open, if it's soon, get a layout of its own.
    pub fn ask_for_own_layout(&mut self) {
        self.own_layout_asked = Some(Instant::now());
    }

    fn take_own_layout_ask(&mut self) -> bool {
        self.own_layout_asked
            .take()
            .is_some_and(|asked| asked.elapsed() < OWN_LAYOUT_WAIT)
    }

    fn get(&self, id: LayoutId) -> Option<&Layout> {
        self.order.iter().find(|layout| layout.id == id)
    }

    fn get_mut(&mut self, id: LayoutId) -> Option<&mut Layout> {
        self.order.iter_mut().find(|layout| layout.id == id)
    }

    fn current_layout(&self) -> Option<&Layout> {
        self.get(self.current?)
    }

    /// The layout `window` lives in.
    fn home_of(&self, window: &Window) -> Option<LayoutId> {
        let home = self.order.iter().find(|layout| layout.lives_here(window));
        home.map(|layout| layout.id)
    }

    fn touch(&mut self, layout: LayoutId) {
        self.recent.retain(|other| *other != layout);
        self.recent.insert(0, layout);
    }

    /// What was up at `when`, a time since boot.
    fn up_at(&self, when: Duration) -> Option<LayoutId> {
        let later = self.history.partition_point(|(since, _)| *since <= when);
        self.history[later.saturating_sub(1)].1
    }

    /// Puts the layout `id` at `index` in the order, which renumbers the ones it passes.
    fn move_to(&mut self, id: LayoutId, index: usize) -> bool {
        let Some(from) = self.order.iter().position(|layout| layout.id == id) else {
            return false;
        };
        let index = index.min(self.order.len() - 1);
        if from == index {
            return false;
        }
        let layout = self.order.remove(from);
        self.order.insert(index, layout);
        true
    }
}

impl State {
    /// Call for a new window, before anything is known about it but the process it belongs
    /// to. `first` is whether it's that client's first window. It isn't shown anywhere until
    /// `admit_window` has seen what it is.
    pub fn track_window(&mut self, window: &Window, pid: Option<i32>, first: bool) {
        let launched_in = self.launch_layout(pid, first);
        in_layouts(window).launched_in.set(launched_in);
        self.layouts.windows.push(window.clone());
    }

    /// The layout that was up when the command behind a new window was started, so that a
    /// terminal that's slow to start joins the layout it was asked for in, wherever the user
    /// has gone since. A client that has had a window before is opening this one because of
    /// something that happened just now, and so is a process that has been running a long
    /// while, and for those it's the layout that's up.
    fn launch_layout(&self, pid: Option<i32>, first: bool) -> Option<LayoutId> {
        let current = self.layouts.current;
        if !first {
            return current;
        }
        let Some(started) = pid.and_then(launch::command_started) else {
            return current;
        };
        if launch::since_boot().saturating_sub(started) > SLOWEST_LAUNCH {
            return current;
        }
        self.layouts.up_at(started).or(current)
    }

    /// Call when a new window's client first commits, which is when it has said what the
    /// window is and before it's told what size to be. This decides how the window stands
    /// with the layouts, and shows it if it belongs on screen.
    pub fn admit_window(&mut self, window: &Window) {
        let data = in_layouts(window);
        if data.role.get() != Role::New {
            return;
        }
        if self.parent_of(window).is_some() {
            data.role.set(Role::Child);
            self.open_floating(window);
            return;
        }
        let on_top = self.window_properties_of(window).always_on_top;
        if on_top || dialogs::is_modal(window) {
            data.role.set(Role::Everywhere);
            data.on_top_everywhere.set(on_top);
            self.open_floating(window);
            return;
        }

        data.role.set(Role::Tiled);
        // The layout it was pulled out in may have gone since, if the tab was its window's
        // last and took the window with it.
        let torn_off_from = self.torn_off_from(window);
        let is_there = |id: &LayoutId| self.layouts.get(*id).is_some();
        let torn_off_from = torn_off_from.filter(is_there);
        if let Some(layout) = torn_off_from {
            tracing::info!(
                layout,
                "the tab's window joins the layout it was pulled out in"
            );
        }
        let asked = self.asked_to_join(window);
        let beside = match asked {
            Some(Joining::Beside(layout)) => Some(layout),
            Some(Joining::Wherever) | None => None,
        };
        let named = torn_off_from.or(beside);
        let launched_in = data.launched_in.get().filter(is_there);
        let joins = named.is_none()
            && (asked.is_some()
                || (self.is_terminal(window) && !self.layouts.take_own_layout_ask()));
        match layout_to_join(named, joins, launched_in, self.layouts.current) {
            Some(host) => {
                if let Some(layout) = self.layouts.get_mut(host) {
                    layout.subs.push(window.clone());
                }
                if self.layouts.current == Some(host) {
                    self.sync_screen(None);
                    self.focus_window(window, SERIAL_COUNTER.next_serial());
                } else {
                    start_hidden(window, Point::default());
                    self.queue_redraw();
                }
            }
            None => {
                let id = self.layouts.next_id;
                self.layouts.next_id += 1;
                let output = self.output_at(self.pointer_location()).cloned();
                self.layouts.order.push(Layout {
                    id,
                    primary: window.clone(),
                    subs: Vec::new(),
                    guests: Vec::new(),
                    stack: Vec::new(),
                    output,
                });
                self.layouts.cycle = None;
                self.show_layout(Some(id), true);
                self.layouts.touch(id);
            }
        }
    }

    /// Shows a new window that no layout puts in its place, if it belongs on screen now.
    fn open_floating(&mut self, window: &Window) {
        let location = self.next_window_location();
        if self.belongs_on_screen(window) {
            self.map_window(window, location, true);
            let on_top = is_on_top_in(window, self.layouts.current);
            self.set_always_on_top(window, on_top);
            self.focus_window(window, SERIAL_COUNTER.next_serial());
        } else {
            start_hidden(window, location);
        }
        self.queue_redraw();
    }

    /// What the config file's window rules give `window`, as it is now.
    pub fn window_properties_of(&self, window: &Window) -> crate::config::WindowProperties {
        let (title, app_id) = titlebar::toplevel_names(window);
        let app_id = app_id.unwrap_or_default();
        let command = titlebar::command_of(window);
        self.config.window_properties(&WindowNames {
            title: &title,
            app_id: &app_id,
            command: &command,
        })
    }

    /// Whether `window` is a terminal: Ghostty, or whatever the config file's `terminal` runs.
    fn is_terminal(&self, window: &Window) -> bool {
        let (_, app_id) = titlebar::toplevel_names(window);
        if app_id.as_deref() == Some(GHOSTTY) {
            return true;
        }
        let process = titlebar::process_name_of(window);
        let terminal = self.config.terminal.first().map(|program| {
            let name = program.rsplit('/').next().unwrap_or(program);
            name.to_owned()
        });
        !process.is_empty() && terminal.as_deref() == Some(&process)
    }

    /// What `window` asks of its layout, title bar included. The size it would like is what a
    /// window rule's `preferred-size` gives it, or else a size for the kind of window it is,
    /// and the least it should be is what a rule's `minimum-width` and `minimum-height` give.
    fn wanted(&self, window: &Window) -> Wanted {
        let properties = self.window_properties_of(window);
        let size = properties
            .preferred_size
            .unwrap_or(if self.is_terminal(window) {
                TERMINAL_SIZE
            } else {
                APP_SIZE
            });
        let least = (
            properties.minimum_width.unwrap_or(0),
            properties.minimum_height.unwrap_or(0),
        );
        Wanted {
            size: size.into(),
            least: least.into(),
        }
    }

    /// Whether the layout that's up says where `window` goes.
    pub fn is_placed_by_layout(&self, window: &Window) -> bool {
        role(window) == Role::Tiled && self.belongs_on_screen(window)
    }

    /// Whether `window` should be on screen with the layout that's up.
    fn belongs_on_screen(&self, window: &Window) -> bool {
        let mut window = window.clone();
        // No more parents deep than there are windows, should a client name them in a ring.
        for _ in 0..=self.layouts.windows.len() {
            match role(&window) {
                Role::New => return false,
                Role::Everywhere => return true,
                Role::Tiled => {
                    let current = self.layouts.current_layout();
                    return current.is_some_and(|layout| layout.shows(&window));
                }
                Role::Child => match self.parent_of(&window) {
                    Some(parent) => window = parent,
                    // Its parent has closed, and there's nowhere else it would be found.
                    None => return true,
                },
            }
        }
        false
    }

    /// The window that `window` goes with: itself, or for a dialog, the window at the top of
    /// its line of parents.
    fn root_of(&self, window: &Window) -> Window {
        let mut root = window.clone();
        for _ in 0..=self.layouts.windows.len() {
            match self.parent_of(&root).filter(|_| role(&root) == Role::Child) {
                Some(parent) => root = parent,
                None => break,
            }
        }
        root
    }

    /// The layout to look for `window` in: the one that's up if it shows there, as a guest
    /// even, since that's where the user has it in front of them, and otherwise the one it
    /// lives in. A dialog goes by the window it belongs to.
    pub fn layout_showing(&self, window: &Window) -> Option<LayoutId> {
        let root = self.root_of(window);
        let up = self.layouts.current_layout();
        let up = up.filter(|layout| layout.shows(&root));
        up.map(|layout| layout.id)
            .or_else(|| self.layouts.home_of(&root))
    }

    /// Where the windows the current layout puts in place go, each with its frame, in the
    /// order they'd be stacked from the bottom if they overlapped.
    fn arrangement(&self) -> Vec<(Window, Rectangle<i32, Logical>)> {
        let current = self.layouts.current_layout();
        current.map_or_else(Vec::new, |layout| self.arrangement_of(layout))
    }

    /// The screen `layout`'s windows go on: the one it was made on while that's there, and
    /// otherwise the one the pointer is on.
    fn output_of<'a>(&'a self, layout: &'a Layout) -> Option<&'a Output> {
        let made_on = layout.output.as_ref();
        made_on
            .filter(|output| self.space.output_geometry(output).is_some())
            .or_else(|| self.output_at(self.pointer_location()))
    }

    /// Where `layout` puts its windows when it's up, each with its frame, in the order they'd
    /// be stacked from the bottom if they overlapped.
    fn arrangement_of(&self, layout: &Layout) -> Vec<(Window, Rectangle<i32, Logical>)> {
        let output = self.output_of(layout);
        let area = output.map_or_else(Rectangle::default, |output| self.usable_area(output));
        if area.size.is_empty() {
            return Vec::new();
        }
        let margin = self.config.window_margin;
        let room = inset_for_moves(area, margin);

        // A sub window that isn't a terminal is as much of a window as the primary one, and
        // gets a column of its own as that does, rather than a place in the terminals' stack.
        let (subs, beside): (Vec<&Window>, Vec<&Window>) =
            layout.subs.iter().partition(|sub| self.is_terminal(sub));
        let mains: Vec<&Window> = std::iter::once(&layout.primary)
            .chain(beside)
            .chain(&layout.guests)
            .collect();
        let sizes = |windows: &[&Window]| -> Vec<Wanted> {
            windows.iter().map(|w| self.wanted(w)).collect()
        };
        let arranged = arrange(room, margin, &sizes(&mains), &sizes(&subs));

        let placed = |windows: &[&Window], frames: &[Rectangle<i32, Logical>]| {
            let pairs = windows.iter().zip(frames);
            pairs
                .map(|(window, frame)| ((*window).clone(), *frame))
                .collect::<Vec<_>>()
        };
        let mut all = placed(&subs, &arranged.subs);
        all.extend(placed(&mains[1..], &arranged.mains[1..]));
        all.extend(placed(&mains[..1], &arranged.mains[..1]));
        all
    }

    /// Where the current layout puts each of its windows, title bar left out.
    fn placements(&self) -> Vec<(Window, Rectangle<i32, Logical>)> {
        let below_titlebar = |(window, frame): (Window, Rectangle<i32, Logical>)| {
            let titlebar = titlebar::height(&window);
            let target = Rectangle::new(
                (frame.loc.x, frame.loc.y + titlebar).into(),
                (frame.size.w.max(1), (frame.size.h - titlebar).max(1)).into(),
            );
            (window, target)
        };
        self.arrangement().into_iter().map(below_titlebar).collect()
    }

    /// Call when the room for the current layout's windows or what they'd like may have
    /// changed, to put them where they belong now if that's somewhere else. When nothing has
    /// changed, the windows stay wherever the user has since taken them.
    pub fn arrange_layout(&mut self) {
        if self.placements() != self.layouts.placed {
            self.sync_screen(None);
        }
    }

    /// Makes the screen what the layout that's up has it: takes off the windows that don't
    /// belong, puts on the ones that do, and glides each window the layout places to where it
    /// goes. `stack` is the order to leave the windows in, from the bottom, with any it doesn't
    /// have on top. Without one they stay in the order they're in.
    fn sync_screen(&mut self, stack: Option<Vec<Window>>) {
        let now = Instant::now();
        let before: Vec<Window> = self.space.elements().cloned().collect();
        let all = self.layouts.windows.clone();
        let current = self.layouts.current;

        for window in &all {
            if self.is_on_screen(window) && !self.belongs_on_screen(window) {
                self.take_off_screen(window, now);
            }
        }

        let placements = self.placements();
        self.layouts.placed = placements.clone();
        // A window that was off screen while the screens changed still has the room of the
        // screen it was last on as its bounds, and some clients, GTK's among them, won't be
        // made bigger than their bounds.
        let layout = self.layouts.current_layout();
        let area = layout
            .and_then(|layout| self.output_of(layout))
            .map_or_else(Rectangle::default, |output| self.usable_area(output));
        for (window, target) in placements {
            self.set_bounds(&window, area);
            let on_screen = self.is_on_screen(&window);
            // A fullscreen window is fullscreen whatever the layout, on the screen it was on.
            if fullscreen::is_fullscreen(&window) {
                if !on_screen {
                    let hidden_at = in_layouts(&window).hidden_at.get();
                    self.map_window(&window, hidden_at.unwrap_or_default(), false);
                    self.refit_fullscreen(&window);
                    self.fade_in(&window, now);
                }
                continue;
            }
            if !on_screen {
                self.put_at(&window, target);
                self.fade_in(&window, now);
            } else if !self.is_at(&window, target) {
                self.glide(&window, |state| state.put_at(&window, target));
            } else {
                send_changes(&window);
            }
        }

        // The windows that no layout places come back where they were.
        for window in &all {
            let floats = matches!(role(window), Role::Child | Role::Everywhere);
            if !floats || self.is_on_screen(window) || !self.belongs_on_screen(window) {
                continue;
            }
            let hidden_at = in_layouts(window).hidden_at.get();
            let location = hidden_at.unwrap_or_else(|| self.next_window_location());
            self.map_window(window, location, false);
            self.set_bounds(window, self.usable_area_of(window));
            if fullscreen::is_fullscreen(window) {
                self.refit_fullscreen(window);
            } else {
                self.fit_window(window);
            }
            send_changes(window);
            self.fade_in(window, now);
        }

        // Placing a window raises it, so the stack is put right last.
        let on_screen: Vec<Window> = self.space.elements().cloned().collect();
        let had = stack.unwrap_or(before);
        let mut order: Vec<Window> = had
            .into_iter()
            .filter(|window| on_screen.contains(window))
            .collect();
        let new: Vec<Window> = on_screen
            .iter()
            .filter(|window| !order.contains(window))
            .cloned()
            .collect();
        order.extend(new);
        for window in &order {
            crate::stack::set_on_top_quietly(window, is_on_top_in(window, current));
        }
        self.restore_stack(&order);

        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    /// Takes whatever is up down and brings `target` up. Returns whether it did, which it
    /// doesn't in the middle of a drag unless it's made to with `force`.
    fn show_layout(&mut self, target: Option<LayoutId>, force: bool) -> bool {
        if !self.bring_up(target, force) {
            return false;
        }
        // Whatever the window switcher was showing, this is what's up now.
        self.drop_switch();
        self.focus_topmost_window(SERIAL_COUNTER.next_serial());
        self.refresh_pointer_focus();
        true
    }

    /// Has the screen show `target` in place of whatever is up, without focusing anything.
    /// Returns whether it did, which it doesn't in the middle of a drag unless it's made to
    /// with `force`.
    fn bring_up(&mut self, target: Option<LayoutId>, force: bool) -> bool {
        if target == self.layouts.current {
            return false;
        }
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if pointer.is_grabbed() && !force {
            return false;
        }

        let stack: Vec<Window> = self.space.elements().cloned().collect();
        if let Some(from) = self.layouts.current {
            if let Some(layout) = self.layouts.get_mut(from) {
                layout.stack = stack;
            }
        }
        self.layouts.current = target;
        self.layouts.history.push((launch::since_boot(), target));

        let had = self.layouts.current_layout().map(|l| l.stack.clone());
        self.sync_screen(Some(had.unwrap_or_default()));
        true
    }

    /// The layout that's up.
    pub fn layout_up(&self) -> Option<LayoutId> {
        self.layouts.current
    }

    /// The layout `window` lives in, or for a dialog, the one its parent does.
    pub fn home_layout_of(&self, window: &Window) -> Option<LayoutId> {
        self.layouts.home_of(&self.root_of(window))
    }

    /// Has the screen show `target` for the window switcher (`crate::switcher`) to show a
    /// window in, or with none, no layout at all. Nothing is focused, and the layout doesn't
    /// count as used until `settle_on_layout` says so. Returns whether the screen changed.
    pub fn preview_layout(&mut self, target: Option<LayoutId>) -> bool {
        if target.is_some_and(|id| self.layouts.get(id).is_none()) {
            return false;
        }
        let changed = self.bring_up(target, false);
        if changed {
            self.refresh_pointer_focus();
        }
        changed
    }

    /// Counts the layout that's up as the one in use, after `preview_layout` brought it up.
    pub fn settle_on_layout(&mut self) {
        if let Some(current) = self.layouts.current {
            self.layouts.touch(current);
        }
    }

    /// Brings the layout `id` up, as the one in use from now on.
    fn go_to(&mut self, id: LayoutId) {
        if self.layouts.get(id).is_none() {
            return;
        }
        self.layouts.cycle = None;
        if self.show_layout(Some(id), false) {
            self.layouts.touch(id);
        }
    }

    /// Super+1 and so on: brings up the layout with that number, counting from 0, if there
    /// is one.
    pub fn go_to_layout(&mut self, index: usize) {
        if let Some(id) = self.layouts.order.get(index).map(|layout| layout.id) {
            self.go_to(id);
        }
    }

    /// Super+Tab: brings up the layout that was up before this one, and with Super still held,
    /// the one before that, and so on round. Shift goes the other way.
    pub fn cycle_layouts(&mut self, backwards: bool) {
        if self.layouts.cycle.is_none() {
            let mut order = self.layouts.recent.clone();
            // Every layout has been up, since each comes up as it's made, but in case.
            for layout in &self.layouts.order {
                if !order.contains(&layout.id) {
                    order.push(layout.id);
                }
            }
            if order.len() < 2 {
                return;
            }
            let current = self.layouts.current;
            let index = order.iter().position(|id| Some(*id) == current);
            let index = index.unwrap_or(0);
            self.layouts.cycle = Some(Cycle {
                order,
                index,
                origin: current,
                slid_from: index as f64,
                slid_at: Instant::now(),
            });
        }
        let Some(cycle) = &self.layouts.cycle else {
            return;
        };
        let now = Instant::now();
        let slid = cycle.position(now);
        let len = cycle.order.len() as isize;
        let step = if backwards { -1 } else { 1 };
        let index = (cycle.index as isize + step).rem_euclid(len) as usize;
        let target = cycle.order[index];
        if self.show_layout(Some(target), false) {
            if let Some(cycle) = &mut self.layouts.cycle {
                cycle.index = index;
                cycle.slid_from = slid;
                cycle.slid_at = now;
            }
        }
        // The switcher is over whatever the pointer was on.
        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    pub fn is_cycling_layouts(&self) -> bool {
        self.layouts.cycle.is_some()
    }

    /// Letting go of Super: the layout that Super+Tab got to is the one in use now.
    pub fn finish_layout_cycle(&mut self) {
        if self.layouts.cycle.take().is_none() {
            return;
        }
        if let Some(current) = self.layouts.current {
            self.layouts.touch(current);
        }
        // The switcher has gone from over the pointer.
        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    /// Escape while Super+Tab is going through the layouts: goes back to the layout that was
    /// up when it started.
    pub fn cancel_layout_cycle(&mut self) {
        let Some(cycle) = self.layouts.cycle.take() else {
            return;
        };
        if let Some(origin) = cycle.origin.filter(|id| self.layouts.get(*id).is_some()) {
            self.show_layout(Some(origin), false);
        }
        if let Some(current) = self.layouts.current {
            self.layouts.touch(current);
        }
        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    /// A click on the layout switcher: on a layout's card, that layout is the one in use
    /// now, as letting go of Super with it chosen would make it. Anywhere else on the
    /// switcher it does nothing.
    pub fn click_layout_switcher(&mut self, part: layout_switcher::Part) {
        let layout_switcher::Part::Card(index) = part else {
            return;
        };
        let cycle = self.layouts.cycle.as_ref();
        let Some(target) = cycle.and_then(|cycle| cycle.order.get(index).copied()) else {
            return;
        };
        self.show_layout(Some(target), false);
        self.finish_layout_cycle();
    }

    /// The part of the layout switcher at `pos`, if the switcher is up and is there.
    pub fn layout_switcher_under(&self, pos: Point<f64, Logical>) -> Option<layout_switcher::Part> {
        let cycle = self.layouts.cycle.as_ref()?;
        // Every output shows the switcher.
        let geometry = self.space.output_geometry(self.output_at(pos)?)?;
        let position = cycle.position(Instant::now());
        let pos = pos - geometry.loc.to_f64();
        layout_switcher::part_at(geometry.size, cycle.order.len(), position, pos)
    }

    /// What the layout switcher shows at `now`, while Super+Tab is going through the layouts:
    /// each one with where it puts its windows.
    pub fn layout_switcher_view(&self, now: Instant) -> Option<LayoutSwitcherView> {
        let cycle = self.layouts.cycle.as_ref()?;
        let card = |id: &LayoutId| {
            let layout = self.layouts.get(*id)?;
            let screen = self.space.output_geometry(self.output_of(layout)?)?;
            let properties = self.window_properties_of(&layout.primary);
            let title = titlebar::toplevel_names(&layout.primary).0;
            Some(Card {
                id: layout.id,
                window: layout.primary.clone(),
                title: properties.title_in_layout_list(&title),
                name: properties.layout_name,
                screen,
                windows: self.arrangement_of(layout),
            })
        };
        Some(LayoutSwitcherView {
            cards: cycle.order.iter().filter_map(card).collect(),
            cursor: cycle.index,
            position: cycle.position(now),
        })
    }

    /// Takes `window` out of every layout. One it was the primary window of gets the first of
    /// its sub windows as its primary instead, and with none, goes. If that was the layout
    /// that's up, the one that was up before it comes up.
    fn evict(&mut self, window: &Window) {
        let layouts = &mut self.layouts;
        let mut gone = Vec::new();
        for layout in &mut layouts.order {
            layout.subs.retain(|other| other != window);
            layout.guests.retain(|other| other != window);
            layout.stack.retain(|other| other != window);
            if layout.primary == *window {
                if layout.subs.is_empty() {
                    gone.push(layout.id);
                } else {
                    layout.primary = layout.subs.remove(0);
                }
            }
        }
        if !gone.is_empty() {
            layouts.order.retain(|layout| !gone.contains(&layout.id));
            layouts.recent.retain(|id| !gone.contains(id));
            layouts.cycle = None;
        }
        let current_gone = layouts.current.is_some_and(|id| gone.contains(&id));
        if current_gone {
            layouts.current = None;
            layouts.history.push((launch::since_boot(), None));
            let recent = layouts.recent.first().copied();
            let next = recent.or_else(|| layouts.order.last().map(|layout| layout.id));
            if let Some(next) = next {
                self.show_layout(Some(next), true);
                self.layouts.touch(next);
                return;
            }
        }
        self.sync_screen(None);
    }

    /// Call for a window that has closed.
    pub fn forget_in_layouts(&mut self, window: &Window) {
        self.layouts.windows.retain(|other| other != window);
        self.layouts.leaving.retain(|l| l.window != *window);
        self.evict(window);
    }

    /// Has `window` shown whatever layout is up and always on top, as a window rule asks. One
    /// that had a layout of its own by then, because it took its title late, gives it up.
    pub fn show_everywhere_on_top(&mut self, window: &Window) {
        let data = in_layouts(window);
        data.on_top_everywhere.set(true);
        if data.role.get() == Role::Tiled {
            data.role.set(Role::Everywhere);
            self.evict(window);
        }
        if self.is_on_screen(window) {
            self.set_always_on_top(window, true);
        }
    }

    /// Makes `window` always on top in the current layout if it isn't there, and not if it
    /// is. The other layouts keep it as they have it.
    pub fn toggle_always_on_top(&mut self, window: &Window) {
        let data = in_layouts(window);
        match self
            .layouts
            .current
            .filter(|_| role(window) != Role::Everywhere)
        {
            Some(current) => {
                let mut on_top = data.on_top.borrow_mut();
                if on_top.contains(&current) {
                    on_top.retain(|id| *id != current);
                } else {
                    on_top.push(current);
                }
            }
            None => data.on_top_everywhere.set(!data.on_top_everywhere.get()),
        }
        let on_top = is_on_top_in(window, self.layouts.current);
        self.set_always_on_top(window, on_top);
    }

    pub fn is_on_screen(&self, window: &Window) -> bool {
        self.space.element_location(window).is_some()
    }

    /// Takes `window` off the screen, leaving it to fade out where it was.
    fn take_off_screen(&mut self, window: &Window, now: Instant) {
        let Some(location) = self.space.element_location(window) else {
            return;
        };
        // It fades from where it's drawn, which mid-glide isn't where it is.
        let drawn_at = self
            .current_rect(window)
            .map_or(location, |rect| rect.loc.to_i32_round());
        self.drop_resize_anchor(window);
        self.drop_squeeze(window);
        transition::cancel(window);
        self.space.unmap_elem(window);
        window.set_activated(false);
        if let Some(toplevel) = window.toplevel() {
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        }
        in_layouts(window).hidden_at.set(Some(location));
        fade_to(window, 0.0, now);
        let leaving = &mut self.layouts.leaving;
        leaving.retain(|leaving| leaving.window != *window);
        leaving.push(Leaving {
            window: window.clone(),
            location: drawn_at,
        });
    }

    fn fade_in(&mut self, window: &Window, now: Instant) {
        self.layouts
            .leaving
            .retain(|leaving| leaving.window != *window);
        fade_to(window, 1.0, now);
    }

    /// Brings `window` to the front, wherever it is: straight away if it's on screen, and
    /// otherwise by bringing up the layout it lives in, or for a dialog, the one its parent
    /// does.
    pub fn reveal_window(&mut self, window: &Window) {
        if !self.is_on_screen(window) {
            let root = self.root_of(window);
            if let Some(home) = self.layouts.home_of(&root) {
                self.go_to(home);
            }
        }
        if self.is_on_screen(window) {
            self.focus_window(window, SERIAL_COUNTER.next_serial());
        }
    }

    /// The layouts that show `window`, the most recently up first.
    fn places_of(&self, window: &Window) -> Vec<Place> {
        let layouts = self.layouts.order.iter().enumerate();
        let mut places: Vec<Place> = layouts
            .filter(|(_, layout)| layout.shows(window))
            .map(|(index, layout)| Place {
                layout: layout.id,
                number: index + 1,
                host: (!layout.lives_here(window)).then(|| layout.primary.clone()),
            })
            .collect();
        let (current, recent) = (self.layouts.current, &self.layouts.recent);
        most_recently_up_first(&mut places, |place| place.layout, current, recent);
        places
    }

    /// Every window there is to go to, in the order they opened, each with the layouts that
    /// show it, the most recently up first. A window that no layout places has none.
    pub fn findable_windows(&self) -> Vec<(Window, Vec<Place>)> {
        self.known_windows()
            .map(|window| (window.clone(), self.places_of(window)))
            .collect()
    }

    /// Every window that has got as far as being shown somewhere, in the order they opened,
    /// whether the layout that's up shows it or not.
    pub fn known_windows(&self) -> impl Iterator<Item = &Window> {
        let windows = self.layouts.windows.iter();
        windows.filter(|window| window.alive() && role(window) != Role::New)
    }

    /// Brings `window` to the front in `layout`, bringing that layout up if it isn't. When
    /// the layout no longer shows it, or none is named, it's brought to the front wherever
    /// it is.
    pub fn show_window_in(&mut self, window: &Window, layout: Option<LayoutId>) {
        let layout = layout.and_then(|id| self.layouts.get(id));
        match layout.filter(|layout| layout.shows(window)).map(|l| l.id) {
            Some(id) => {
                self.go_to(id);
                if self.is_on_screen(window) {
                    self.focus_window(window, SERIAL_COUNTER.next_serial());
                }
            }
            None => self.reveal_window(window),
        }
    }

    /// Whether `window` could be summoned into the layout that's up: it lives in a layout,
    /// and this one doesn't show it already.
    pub fn can_summon(&self, window: &Window) -> bool {
        let current = self.layouts.current_layout();
        role(window) == Role::Tiled
            && window.alive()
            && current.is_some_and(|layout| !layout.shows(window))
    }

    /// Has the layout that's up show `window` as well, beside what it has, and focuses it. It
    /// goes on living in its own layout. With no layout up, its own comes up instead.
    pub fn summon(&mut self, window: &Window) {
        if !self.can_summon(window) {
            self.reveal_window(window);
            return;
        }
        let current = self.layouts.current.and_then(|id| self.layouts.get_mut(id));
        if let Some(layout) = current {
            layout.guests.push(window.clone());
        }
        self.sync_screen(None);
        self.focus_window(window, SERIAL_COUNTER.next_serial());
    }

    /// Sends `window` back from the layout that's up, if it's only a guest there. Returns
    /// whether it was. A window in the layout it lives in stays.
    pub fn dismiss(&mut self, window: &Window) -> bool {
        let current = self.layouts.current.and_then(|id| self.layouts.get_mut(id));
        let Some(layout) = current.filter(|layout| layout.guests.contains(window)) else {
            return false;
        };
        layout.guests.retain(|other| other != window);
        let was_focused = is_activated(window);
        self.sync_screen(None);
        if was_focused {
            self.focus_topmost_window(SERIAL_COUNTER.next_serial());
        }
        true
    }

    /// What the X in custco's title bars does: a window that's a guest in the layout that's
    /// up goes back to its own, and any other is asked to close.
    pub fn close_or_dismiss(&mut self, window: &Window) {
        if self.dismiss(window) {
            return;
        }
        if let Some(toplevel) = window.toplevel() {
            toplevel.send_close();
        }
    }

    /// The primary window of the layout `id`.
    pub fn primary_of(&self, id: LayoutId) -> Option<Window> {
        self.layouts.get(id).map(|layout| layout.primary.clone())
    }

    /// Puts the layout `id` at `index` in the bar's order, which renumbers the layouts.
    pub fn move_layout(&mut self, id: LayoutId, index: usize) {
        if self.layouts.move_to(id, index) {
            self.queue_redraw();
        }
    }

    /// A click on a layout's entry in the bar: brings the layout up, or with Super held,
    /// summons its primary window into the one that's up.
    pub fn click_layout(&mut self, id: LayoutId, with_super: bool) {
        match self.primary_of(id).filter(|_| with_super) {
            Some(primary) => self.summon(&primary),
            None => self.go_to(id),
        }
    }

    /// What the bar shows: the layouts in order, each with its number while there are keys
    /// for it.
    pub fn bar_view(&self) -> BarView {
        let current = self.layouts.current;
        let entry = |(index, layout): (usize, &Layout)| {
            let properties = self.window_properties_of(&layout.primary);
            let title = titlebar::toplevel_names(&layout.primary).0;
            BarEntry {
                id: layout.id,
                title: properties.title_in_layout_list(&title),
                name: properties.layout_name,
                window: layout.primary.clone(),
                number: digit_of(index),
                attention: layout.shown().any(attention::wanted_by),
                others: layout.subs.len() + layout.guests.len(),
                current: Some(layout.id) == current,
            }
        };
        BarView {
            entries: self.layouts.order.iter().enumerate().map(entry).collect(),
        }
    }

    /// The number of the layout `window` lives in, counting from 1.
    pub fn home_number(&self, window: &Window) -> Option<usize> {
        let home = self.layouts.home_of(window)?;
        let index = self.layouts.order.iter().position(|l| l.id == home)?;
        Some(index + 1)
    }

    /// Call each frame: forgets the windows that have finished fading out.
    pub fn layouts_tick(&mut self, now: Instant) {
        self.layouts.leaving.retain(|leaving| {
            let fading = in_layouts(&leaving.window)
                .opacity
                .get()
                .is_some_and(|ramp| !ramp.is_done(now));
            fading && leaving.window.alive()
        });
    }

    /// Whether any window is still fading in or out.
    pub fn layouts_animating(&self, now: Instant) -> bool {
        !self.layouts.leaving.is_empty()
            || self.space.elements().any(|window| {
                in_layouts(window)
                    .opacity
                    .get()
                    .is_some_and(|ramp| !ramp.is_done(now))
            })
    }

    /// How opaque each window on screen is at `now`, leaving out the ones that fully are.
    pub fn window_opacities(&self, now: Instant) -> Vec<(Window, f32)> {
        self.space
            .elements()
            .map(|window| (window.clone(), opacity(window, now)))
            .filter(|(_, opacity)| *opacity < 1.0)
            .collect()
    }

    /// The windows fading out after going off screen, each with where it's drawn and how
    /// opaque it is at `now`.
    pub fn leaving_windows(&self, now: Instant) -> Vec<(Window, Point<i32, Logical>, f32)> {
        self.layouts
            .leaving
            .iter()
            .filter(|leaving| leaving.window.alive())
            .map(|leaving| {
                let opacity = opacity(&leaving.window, now);
                (leaving.window.clone(), leaving.location, opacity)
            })
            .collect()
    }
}

/// Sends `window`'s client whatever it hasn't been told yet, if there's anything, once it has
/// had its first configure.
fn send_changes(window: &Window) {
    if let Some(toplevel) = window.toplevel() {
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_ten_layouts_have_a_digit_and_the_tenth_has_zero() {
        assert_eq!(digit_of(0), Some(1));
        assert_eq!(digit_of(8), Some(9));
        assert_eq!(digit_of(9), Some(0));
        assert_eq!(digit_of(10), None);
    }

    #[test]
    fn a_window_joins_the_layout_it_goes_with_whatever_kind_it_is() {
        assert_eq!(layout_to_join(Some(4), false, Some(2), Some(1)), Some(4));
        assert_eq!(layout_to_join(Some(4), true, None, None), Some(4));
    }

    #[test]
    fn a_window_that_joins_goes_where_its_command_was_started_or_else_whats_up() {
        assert_eq!(layout_to_join(None, true, Some(2), Some(1)), Some(2));
        assert_eq!(layout_to_join(None, true, None, Some(1)), Some(1));
    }

    #[test]
    fn a_window_gets_its_own_layout_when_it_doesnt_join_or_theres_none_to_join() {
        assert_eq!(layout_to_join(None, false, Some(2), Some(1)), None);
        assert_eq!(layout_to_join(None, true, None, None), None);
    }

    #[test]
    fn a_fade_runs_from_one_opacity_to_the_other() {
        let start = Instant::now();
        let ramp = Ramp {
            from: 0.0,
            to: 1.0,
            since: start,
        };
        assert_eq!(ramp.at(start), 0.0);
        assert!((ramp.at(start + FADE / 2) - 0.5).abs() < 1e-5);
        assert_eq!(ramp.at(start + FADE), 1.0);
        assert!(!ramp.is_done(start + FADE / 2));
        assert!(ramp.is_done(start + FADE));
    }

    #[test]
    fn layouts_are_ordered_by_when_they_were_last_up() {
        let mut layouts = Layouts::new();
        layouts.touch(2);
        layouts.touch(4);
        layouts.touch(2);
        assert_eq!(layouts.recent, [2, 4]);
    }

    #[test]
    fn a_windows_layouts_go_by_when_each_was_last_up() {
        // In the order the bar has them. 7 is up, and 3 has never been.
        let mut layouts = [3, 5, 7, 9];
        most_recently_up_first(&mut layouts, |id| *id, Some(7), &[9, 7, 5]);
        assert_eq!(layouts, [7, 9, 5, 3]);
        // Mid Win+Tab, what's up isn't the first of the recent ones yet.
        let mut layouts = [3, 5, 7, 9];
        most_recently_up_first(&mut layouts, |id| *id, Some(5), &[9, 7, 5]);
        assert_eq!(layouts, [5, 9, 7, 3]);
    }

    #[test]
    fn what_was_up_at_a_time_is_the_last_thing_to_come_up_before_it() {
        let mut layouts = Layouts::new();
        layouts.history.push((Duration::from_secs(100), Some(2)));
        layouts.history.push((Duration::from_secs(200), Some(1)));
        assert_eq!(layouts.up_at(Duration::from_secs(50)), None);
        assert_eq!(layouts.up_at(Duration::from_secs(100)), Some(2));
        assert_eq!(layouts.up_at(Duration::from_secs(150)), Some(2));
        assert_eq!(layouts.up_at(Duration::from_secs(250)), Some(1));
    }
}
