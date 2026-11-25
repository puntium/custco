//! What the screen can be showing, which stands where workspaces do on other desktops: the
//! desktop, or one of the layouts.
//!
//! The desktop is the one place that works the way other desktops do. Its windows float
//! wherever they're put, a new one opens among the rest, and a task bar (`crate::bar`) along
//! the bottom lists them, minimized ones included. Every window goes there unless it's one of
//! the kinds below, so any ordinary app finds what it expects. There's always a desktop, and
//! only the one.
//!
//! A layout is a screenful of its own, with no task bar, and there are two kinds.
//!
//! A view holds one window that looks into another system, like a remote machine's screen,
//! which fills all the room the panels leave. A window is a view's when a window rule in the
//! config file says so, and it gets a view to itself as it opens.
//!
//! A managed layout has windows that custco arranges, and takes only the windows that are
//! meant for it. For now those are terminals, and windows whose apps ask for one to join a
//! layout (`crate::join`). A terminal opened with Win+Enter joins the managed layout that's
//! up, as a sub window of it, and gets a layout of its own when it's asked for one with
//! Win+Shift+Enter or there's no managed layout up for it to join. A window that asked to
//! join goes in the layout of the window its app named, or with none named, the one a
//! terminal would, and with no layout to join it goes on the desktop. A window can also be
//! summoned into other managed layouts, as a guest, to have it side by side with what's
//! there, and it goes on living in its own.
//!
//! Where a layout's windows go isn't the user's to say: `crate::arrange` works it out from
//! the sizes the windows would like, whenever the layout comes up and whenever what it shows
//! changes. A window can still be dragged about, but it's back in its place the next time
//! that happens.
//!
//! Two kinds of window are outside all this. One that names a parent, as a dialog does, is
//! shown wherever its parent is. One that's modal with no parent, or that a window rule makes
//! always on top, like a picture-in-picture window, is shown whatever is up. Both are left
//! where they open.
//!
//! When a layout's primary window closes, the first of its sub windows becomes the primary
//! one. With none, the layout goes, and its guests go on living where they did.
//!
//! The desktop is numbered 1, and the layouts follow in the order they were made.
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

/// What the screen can be showing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Workspace {
    /// The desktop, where windows float and the task bar lists them.
    #[default]
    Desktop,
    Layout(LayoutId),
}

impl Workspace {
    fn layout(self) -> Option<LayoutId> {
        match self {
            Workspace::Desktop => None,
            Workspace::Layout(id) => Some(id),
        }
    }
}

/// What kind of layout one is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Its windows are arranged side by side, and others can join them.
    Managed,
    /// Its one window looks into another system, and fills the screen under the panels, with
    /// no title bar.
    View,
}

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
    kind: Kind,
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
}

/// A layout that shows a window, as the window finder (`crate::finder`) shows it.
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
    current: Workspace,
    recent: &[Workspace],
) {
    layouts.sort_by_key(|layout| {
        let workspace = Workspace::Layout(id(layout));
        if workspace == current {
            return 0;
        }
        let rank = recent.iter().position(|other| *other == workspace);
        rank.map_or(usize::MAX, |rank| rank + 1)
    });
}

/// The number of the layout `index` along the order, counting from 1. The desktop is the
/// first, so the layouts start at 2.
fn number_of_layout(index: usize) -> usize {
    index + 2
}

/// The layout a new window joins as a sub window, or none when there isn't one for it.
/// `named` is a managed layout it's known to go with. Short of that, `joins` is whether it
/// joins whatever managed layout it finds, which is the one that was up when its command was
/// started, or the one that's up now.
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
    /// Lives on the desktop, wherever the user has it.
    Desktop,
    /// Shown wherever its parent is.
    Child,
    /// Shown whatever is up.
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
    /// What was up when the command behind the window was started.
    launched_in: Cell<Workspace>,
    /// Where the window is always on top: the desktop, and whichever layouts.
    on_top: RefCell<Vec<Workspace>>,
    /// Whether it's always on top whatever is up.
    on_top_everywhere: Cell<bool>,
    /// Whether it's minimized, which only a window on the desktop can be: it's off the
    /// screen, and still on the task bar.
    minimized: Cell<bool>,
    /// Whether it's the window of a full screen view.
    view: Cell<bool>,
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
fn is_on_top_in(window: &Window, current: Workspace) -> bool {
    let data = in_layouts(window);
    data.on_top_everywhere.get() || data.on_top.borrow().contains(&current)
}

/// Whether `window` lives on the desktop, where it floats wherever the user has it.
pub fn is_desktop_window(window: &Window) -> bool {
    role(window) == Role::Desktop
}

/// Whether `window` is the window of a full screen view. It fills the screen under the panels
/// there, so it has no title bar, which would only offer what makes no sense for it.
pub fn is_view_window(window: &Window) -> bool {
    in_layouts(window).view.get()
}

/// Changes where a window that's off screen comes back when it's next shown.
pub fn set_whereabouts(window: &Window, location: Point<i32, Logical>) {
    in_layouts(window).hidden_at.set(Some(location));
}

/// Whether `window` is minimized.
pub fn is_minimized(window: &Window) -> bool {
    in_layouts(window).minimized.get()
}

/// A window that's fading out where it was, having gone off screen.
struct Leaving {
    window: Window,
    location: Point<i32, Logical>,
}

/// Super+Tab going through the desktop and the layouts, while Super is held, which is while
/// the layout switcher (`crate::layout_switcher`) is up.
struct Cycle {
    /// The desktop and the layouts as they were ordered when it started, most recently used
    /// first.
    order: Vec<Workspace>,
    index: usize,
    /// What was up when it started, which is what to go back to if it's called off.
    origin: Workspace,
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
    /// The layouts in the order they're numbered in.
    order: Vec<Layout>,
    /// What's up.
    current: Workspace,
    /// What has been up, most recently first.
    recent: Vec<Workspace>,
    /// Every window, in the order they opened.
    windows: Vec<Window>,
    /// The windows that live on the desktop, in the order the task bar lists them, which is
    /// the order they opened in until the user drags them into another.
    desktop: Vec<Window>,
    /// The desktop's windows on screen from bottom to top, as they were when it was last up.
    desktop_stack: Vec<Window>,
    leaving: Vec<Leaving>,
    cycle: Option<Cycle>,
    /// What was up and since when, as a time since boot, oldest first.
    history: Vec<(Duration, Workspace)>,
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
            current: Workspace::Desktop,
            recent: vec![Workspace::Desktop],
            windows: Vec::new(),
            desktop: Vec::new(),
            desktop_stack: Vec::new(),
            leaving: Vec::new(),
            cycle: None,
            history: vec![(Duration::ZERO, Workspace::Desktop)],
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

    /// The layout that's up, when it's one of those and not the desktop.
    fn current_layout(&self) -> Option<&Layout> {
        self.get(self.current.layout()?)
    }

    /// Whether `workspace` is still there to bring up, which the desktop always is.
    fn has(&self, workspace: Workspace) -> bool {
        workspace.layout().is_none_or(|id| self.get(id).is_some())
    }

    /// What has that number, counting from 0, if anything has: the desktop is the first, and
    /// the layouts follow in the order they're numbered in.
    fn numbered(&self, index: usize) -> Option<Workspace> {
        match index.checked_sub(1) {
            None => Some(Workspace::Desktop),
            Some(index) => {
                let layout = self.order.get(index);
                layout.map(|layout| Workspace::Layout(layout.id))
            }
        }
    }

    /// What has that number, unless it's what's up already.
    fn numbered_elsewhere(&self, index: usize) -> Option<Workspace> {
        self.numbered(index)
            .filter(|workspace| *workspace != self.current)
    }

    /// The layout `id`, if it's a managed one, which is the kind a window can join.
    fn managed(&self, id: LayoutId) -> Option<LayoutId> {
        let layout = self.get(id).filter(|layout| layout.kind == Kind::Managed);
        layout.map(|layout| layout.id)
    }

    /// The layout `window` lives in.
    fn home_of(&self, window: &Window) -> Option<LayoutId> {
        let home = self.order.iter().find(|layout| layout.lives_here(window));
        home.map(|layout| layout.id)
    }

    fn touch(&mut self, workspace: Workspace) {
        self.recent.retain(|other| *other != workspace);
        self.recent.insert(0, workspace);
    }

    /// What was up at `when`, a time since boot.
    fn up_at(&self, when: Duration) -> Workspace {
        let later = self.history.partition_point(|(since, _)| *since <= when);
        self.history[later.saturating_sub(1)].1
    }

    /// Puts `window` at `index` along the task bar, which moves along the ones it passes.
    fn move_on_desktop(&mut self, window: &Window, index: usize) -> bool {
        let Some(from) = self.desktop.iter().position(|other| other == window) else {
            return false;
        };
        let index = index.min(self.desktop.len() - 1);
        if from == index {
            return false;
        }
        let window = self.desktop.remove(from);
        self.desktop.insert(index, window);
        true
    }
}

impl State {
    /// Call for a new window, before anything is known about it but the process it belongs
    /// to. `first` is whether it's that client's first window. It isn't shown anywhere until
    /// `admit_window` has seen what it is.
    pub fn track_window(&mut self, window: &Window, pid: Option<i32>, first: bool) {
        let launched_in = self.launched_in(pid, first);
        in_layouts(window).launched_in.set(launched_in);
        self.layouts.windows.push(window.clone());
    }

    /// What was up when the command behind a new window was started, so that a terminal
    /// that's slow to start joins the layout it was asked for in, wherever the user has gone
    /// since. A client that has had a window before is opening this one because of something
    /// that happened just now, and so is a process that has been running a long while, and
    /// for those it's whatever is up.
    fn launched_in(&self, pid: Option<i32>, first: bool) -> Workspace {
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
        self.layouts.up_at(started)
    }

    /// Call when a new window's client first commits, which is when it has said what the
    /// window is and before it's told what size to be. This decides where the window lives,
    /// and shows it if it belongs on screen.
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
        let properties = self.window_properties_of(window);
        let on_top = properties.always_on_top;
        if on_top || dialogs::is_modal(window) {
            data.role.set(Role::Everywhere);
            data.on_top_everywhere.set(on_top);
            self.open_floating(window);
            return;
        }
        if properties.full_screen_view {
            data.role.set(Role::Tiled);
            self.open_layout(window, Kind::View);
            return;
        }

        // Only what's meant for a managed layout goes in one: a terminal, or a window whose
        // app asked for it to join one.
        let asked = self.asked_to_join(window);
        let is_terminal = self.is_terminal(window);
        if asked.is_none() && !is_terminal {
            self.open_on_desktop(window);
            return;
        }
        // The layout it's to join may have gone since, or be a view, which has the one window.
        let managed = |id: LayoutId| self.layouts.managed(id);
        let beside = match asked {
            Some(Joining::Beside(layout)) => managed(layout),
            Some(Joining::Wherever) | None => None,
        };
        let launched_in = data.launched_in.get().layout().and_then(managed);
        let current = self.layouts.current.layout().and_then(managed);
        let joins = beside.is_none() && (asked.is_some() || !self.layouts.take_own_layout_ask());
        match layout_to_join(beside, joins, launched_in, current) {
            Some(host) => {
                data.role.set(Role::Tiled);
                if let Some(layout) = self.layouts.get_mut(host) {
                    layout.subs.push(window.clone());
                }
                if self.layouts.current == Workspace::Layout(host) {
                    self.sync_screen(None);
                    self.focus_window(window, SERIAL_COUNTER.next_serial());
                } else {
                    start_hidden(window, Point::default());
                    self.queue_redraw();
                }
            }
            None if is_terminal => {
                data.role.set(Role::Tiled);
                self.open_layout(window, Kind::Managed);
            }
            // It asked to join a layout, and there's none for it to join.
            None => self.open_on_desktop(window),
        }
    }

    /// Makes a layout for `window` to be the primary window of, and brings it up.
    fn open_layout(&mut self, window: &Window, kind: Kind) {
        let id = self.layouts.next_id;
        self.layouts.next_id += 1;
        let output = self.output_at(self.pointer_location()).cloned();
        in_layouts(window).view.set(kind == Kind::View);
        self.layouts.order.push(Layout {
            id,
            kind,
            primary: window.clone(),
            subs: Vec::new(),
            guests: Vec::new(),
            stack: Vec::new(),
            output,
        });
        self.layouts.cycle = None;
        self.show_workspace(Workspace::Layout(id), true);
        self.layouts.touch(Workspace::Layout(id));
    }

    /// Has a new window live on the desktop, at whatever size its client picks. With the
    /// desktop up it opens there and then. With a layout up it waits until it has something
    /// to show, which is when `window_appeared` brings the desktop up for it.
    fn open_on_desktop(&mut self, window: &Window) {
        in_layouts(window).role.set(Role::Desktop);
        self.layouts.desktop.push(window.clone());
        self.open_floating(window);
    }

    /// Call when a window first has something drawn, after the window rules have had their
    /// say on it. A new window of the desktop's that opened with a layout up brings the
    /// desktop up now, as a new window in a layout brings that layout up.
    pub fn window_appeared(&mut self, window: &Window) {
        let waiting = role(window) == Role::Desktop && !is_minimized(window);
        if waiting && !self.is_on_screen(window) {
            self.reveal_window(window);
        }
    }

    /// Has `window` be a full screen view, with a layout to itself, as a window rule asks. One
    /// that was the desktop's or in another layout by then, because it took its title late,
    /// gives that up.
    pub fn show_as_view(&mut self, window: &Window) {
        let home = self.layouts.home_of(window);
        let home = home.and_then(|id| self.layouts.get(id));
        if home.is_some_and(|layout| layout.kind == Kind::View) {
            return;
        }
        let data = in_layouts(window);
        if !matches!(data.role.get(), Role::Tiled | Role::Desktop) {
            return;
        }
        data.role.set(Role::Tiled);
        data.minimized.set(false);
        self.evict(window);
        self.open_layout(window, Kind::View);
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

    /// Whether `window` is a terminal of the kind that goes in managed layouts: Ghostty, or
    /// whatever the config file's `terminal` runs. The desktop's terminal is another program,
    /// and its windows are the desktop's like any other app's.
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
                // The window switcher has a minimized window on screen while it's the one
                // chosen, to look at.
                Role::Desktop => {
                    let shown = !is_minimized(&window) || self.switcher_has_chosen(&window);
                    return self.layouts.current == Workspace::Desktop && shown;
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
        let area = output.map_or_else(Rectangle::default, |o| self.area_under_panels(o));
        if area.size.is_empty() {
            return Vec::new();
        }
        // A view's window has all of it, with no margin round it.
        if layout.kind == Kind::View {
            return vec![(layout.primary.clone(), area)];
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
        let is_view = layout.is_some_and(|layout| layout.kind == Kind::View);
        let area = layout
            .and_then(|layout| self.output_of(layout))
            .map_or_else(Rectangle::default, |o| self.area_under_panels(o));
        for (window, target) in placements {
            if is_view {
                self.set_bounds_to_all_of(&window, area);
            } else {
                self.set_bounds(&window, area);
            }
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
            let floats = matches!(role(window), Role::Child | Role::Everywhere | Role::Desktop);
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
    fn show_workspace(&mut self, target: Workspace, force: bool) -> bool {
        if !self.bring_up(target, force) {
            return false;
        }
        // Whatever the window switcher was showing, this is what's up now.
        if self.switcher.is_some() {
            self.drop_switch();
            self.sync_minimized();
        }
        self.focus_topmost_window(SERIAL_COUNTER.next_serial());
        self.refresh_pointer_focus();
        true
    }

    /// Has the screen show `target` in place of whatever is up, without focusing anything.
    /// Returns whether it did, which it doesn't in the middle of a drag unless it's made to
    /// with `force`.
    fn bring_up(&mut self, target: Workspace, force: bool) -> bool {
        if target == self.layouts.current {
            return false;
        }
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if pointer.is_grabbed() && !force {
            return false;
        }

        let stack: Vec<Window> = self.space.elements().cloned().collect();
        match self.layouts.current {
            Workspace::Desktop => self.layouts.desktop_stack = stack,
            Workspace::Layout(from) => {
                if let Some(layout) = self.layouts.get_mut(from) {
                    layout.stack = stack;
                }
            }
        }
        self.layouts.current = target;
        self.layouts.history.push((launch::since_boot(), target));

        let had = match target {
            Workspace::Desktop => self.layouts.desktop_stack.clone(),
            Workspace::Layout(id) => {
                let layout = self.layouts.get(id);
                layout.map_or_else(Vec::new, |layout| layout.stack.clone())
            }
        };
        self.sync_screen(Some(had));
        // The task bar comes up with the desktop, which leaves less room for the windows
        // that are on screen whatever is up.
        if target == Workspace::Desktop {
            let staying: Vec<Window> = self.space.elements().cloned().collect();
            for window in &staying {
                if matches!(role(window), Role::Child | Role::Everywhere) {
                    self.fit_window(window);
                }
            }
        }
        true
    }

    /// Puts on screen the minimized window that the window switcher has chosen, to look at,
    /// and takes off the one it had chosen before. Call when what it has chosen may have
    /// changed without anything else being brought up.
    pub fn sync_minimized(&mut self) {
        if self.layouts.current == Workspace::Desktop {
            self.sync_screen(None);
        }
    }

    /// What's up.
    pub fn workspace_up(&self) -> Workspace {
        self.layouts.current
    }

    /// Whether the desktop is what's up, and so whether its task bar is on screen.
    pub fn desktop_is_up(&self) -> bool {
        self.layouts.current == Workspace::Desktop
    }

    /// Where `window` lives: on the desktop or in a layout. A dialog goes by the window it
    /// belongs to. A window that's shown whatever is up lives nowhere.
    pub fn home_of_window(&self, window: &Window) -> Option<Workspace> {
        let root = self.root_of(window);
        match role(&root) {
            Role::Desktop => Some(Workspace::Desktop),
            Role::Tiled => self.layouts.home_of(&root).map(Workspace::Layout),
            Role::New | Role::Child | Role::Everywhere => None,
        }
    }

    /// Has the screen show `target` for the window switcher (`crate::switcher`) to show a
    /// window in. Nothing is focused, and it doesn't count as used until
    /// `settle_on_workspace` says so. Returns whether something else came up.
    pub fn preview_workspace(&mut self, target: Workspace) -> bool {
        if !self.layouts.has(target) {
            return false;
        }
        let changed = self.bring_up(target, false);
        if changed {
            self.refresh_pointer_focus();
        } else {
            self.sync_minimized();
        }
        changed
    }

    /// Counts what's up as what's in use, after `preview_workspace` brought it up.
    pub fn settle_on_workspace(&mut self) {
        self.layouts.touch(self.layouts.current);
    }

    /// Brings `workspace` up, as what's in use from now on.
    fn go_to(&mut self, workspace: Workspace) {
        if !self.layouts.has(workspace) {
            return;
        }
        self.layouts.cycle = None;
        if self.show_workspace(workspace, false) {
            self.layouts.touch(workspace);
        }
    }

    /// Super+1 and so on: brings up whatever has that number, counting from 0, if anything
    /// has. The desktop is the first, and the layouts follow in the order they were made.
    pub fn go_to_numbered(&mut self, index: usize) {
        if let Some(workspace) = self.layouts.numbered(index) {
            self.go_to(workspace);
        }
    }

    /// Whether Super and that number would bring up something other than what's up. A client
    /// that inhibits custco's shortcuts gets the key when it wouldn't.
    pub fn goes_elsewhere(&self, index: usize) -> bool {
        self.layouts.numbered_elsewhere(index).is_some()
    }

    /// Super+Tab: brings up what was up before this, and with Super still held, what was up
    /// before that, and so on round the desktop and the layouts. Shift goes the other way.
    pub fn cycle_layouts(&mut self, backwards: bool) {
        if self.layouts.cycle.is_none() {
            let mut order = self.layouts.recent.clone();
            // Everything has been up, since each layout comes up as it's made, but in case.
            let layouts = self.layouts.order.iter();
            let layouts = layouts.map(|layout| Workspace::Layout(layout.id));
            for workspace in std::iter::once(Workspace::Desktop).chain(layouts) {
                if !order.contains(&workspace) {
                    order.push(workspace);
                }
            }
            if order.len() < 2 {
                return;
            }
            let current = self.layouts.current;
            let index = order.iter().position(|other| *other == current);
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
        if self.show_workspace(target, false) {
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

    /// Letting go of Super: what Super+Tab got to is what's in use now.
    pub fn finish_layout_cycle(&mut self) {
        if self.layouts.cycle.take().is_none() {
            return;
        }
        self.layouts.touch(self.layouts.current);
        // The switcher has gone from over the pointer.
        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    /// Escape while Super+Tab is going through the layouts: goes back to what was up when it
    /// started.
    pub fn cancel_layout_cycle(&mut self) {
        let Some(cycle) = self.layouts.cycle.take() else {
            return;
        };
        if self.layouts.has(cycle.origin) {
            self.show_workspace(cycle.origin, false);
        }
        self.layouts.touch(self.layouts.current);
        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    /// A click on the layout switcher: on a card, what the card is for is what's in use now,
    /// as letting go of Super with it chosen would make it. Anywhere else on the switcher it
    /// does nothing.
    pub fn click_layout_switcher(&mut self, part: layout_switcher::Part) {
        let layout_switcher::Part::Card(index) = part else {
            return;
        };
        let cycle = self.layouts.cycle.as_ref();
        let Some(target) = cycle.and_then(|cycle| cycle.order.get(index).copied()) else {
            return;
        };
        self.show_workspace(target, false);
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

    /// What the layout switcher shows at `now`, while Super+Tab is going through the desktop
    /// and the layouts: each one with where its windows are.
    pub fn layout_switcher_view(&self, now: Instant) -> Option<LayoutSwitcherView> {
        let cycle = self.layouts.cycle.as_ref()?;
        let card = |workspace: &Workspace| {
            let Workspace::Layout(id) = *workspace else {
                return self.desktop_card();
            };
            let layout = self.layouts.get(id)?;
            let screen = self.space.output_geometry(self.output_of(layout)?)?;
            let properties = self.window_properties_of(&layout.primary);
            let title = titlebar::toplevel_names(&layout.primary).0;
            Some(Card {
                workspace: *workspace,
                window: Some(layout.primary.clone()),
                title: properties.title_in_layout_list(&title),
                name: properties.layout_name,
                icon: properties.icon,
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

    /// The desktop's card in the layout switcher, with its windows where they are, or were
    /// when it was last up.
    fn desktop_card(&self) -> Option<Card> {
        let screen = self
            .space
            .output_geometry(self.output_at(self.pointer_location())?)?;
        let title = match self.layouts.desktop.len() {
            0 => "No windows".to_owned(),
            1 => "1 window".to_owned(),
            count => format!("{count} windows"),
        };
        Some(Card {
            workspace: Workspace::Desktop,
            window: None,
            title,
            name: Some("Desktop".to_owned()),
            icon: None,
            screen,
            windows: self.desktop_frames(),
        })
    }

    /// The desktop's windows that aren't minimized, from bottom to top, each with where it
    /// is, or was when the desktop was last up, title bar included.
    fn desktop_frames(&self) -> Vec<(Window, Rectangle<i32, Logical>)> {
        let stack: Vec<Window> = if self.desktop_is_up() {
            self.space.elements().cloned().collect()
        } else {
            self.layouts.desktop_stack.clone()
        };
        let frame = |window: &Window| {
            let on_screen = self.space.element_location(window);
            let location = on_screen.or_else(|| in_layouts(window).hidden_at.get())?;
            let size = window.geometry().size;
            let titlebar = titlebar::height(window);
            let frame = Rectangle::new(
                location - Point::from((0, titlebar)),
                (size.w, size.h + titlebar).into(),
            );
            Some((window.clone(), frame))
        };
        let windows = stack.iter();
        let windows = windows.filter(|w| role(w) == Role::Desktop && !is_minimized(w));
        windows.filter_map(frame).collect()
    }

    /// Takes `window` out of the desktop and every layout. A layout it was the primary window
    /// of gets the first of its sub windows as its primary instead, and with none, goes. If
    /// that was the layout that's up, what was up before it comes up.
    fn evict(&mut self, window: &Window) {
        in_layouts(window).view.set(false);
        let layouts = &mut self.layouts;
        layouts.desktop.retain(|other| other != window);
        layouts.desktop_stack.retain(|other| other != window);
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
        let is_gone =
            |workspace: &Workspace| workspace.layout().is_some_and(|id| gone.contains(&id));
        if !gone.is_empty() {
            layouts.order.retain(|layout| !gone.contains(&layout.id));
            layouts.recent.retain(|workspace| !is_gone(workspace));
            layouts.cycle = None;
        }
        if is_gone(&layouts.current) {
            let next = layouts.recent.first().copied().unwrap_or_default();
            self.show_workspace(next, true);
            self.layouts.touch(next);
            return;
        }
        self.sync_screen(None);
    }

    /// Call for a window that has closed.
    pub fn forget_in_layouts(&mut self, window: &Window) {
        self.layouts.windows.retain(|other| other != window);
        self.layouts.leaving.retain(|l| l.window != *window);
        self.evict(window);
    }

    /// Has `window` shown whatever is up and always on top, as a window rule asks. One that
    /// was the desktop's or had a layout by then, because it took its title late, gives that
    /// up.
    pub fn show_everywhere_on_top(&mut self, window: &Window) {
        let data = in_layouts(window);
        data.on_top_everywhere.set(true);
        if matches!(data.role.get(), Role::Tiled | Role::Desktop) {
            data.role.set(Role::Everywhere);
            data.minimized.set(false);
            self.evict(window);
        }
        if self.is_on_screen(window) {
            self.set_always_on_top(window, true);
        }
    }

    /// Makes `window` always on top where it is now, on the desktop or in the layout that's
    /// up, if it isn't there, and not if it is. Everywhere else keeps it as it has it.
    pub fn toggle_always_on_top(&mut self, window: &Window) {
        let data = in_layouts(window);
        let current = self.layouts.current;
        if role(window) == Role::Everywhere {
            data.on_top_everywhere.set(!data.on_top_everywhere.get());
        } else {
            let mut on_top = data.on_top.borrow_mut();
            if on_top.contains(&current) {
                on_top.retain(|other| *other != current);
            } else {
                on_top.push(current);
            }
        }
        let on_top = is_on_top_in(window, current);
        self.set_always_on_top(window, on_top);
    }

    pub fn is_on_screen(&self, window: &Window) -> bool {
        self.space.element_location(window).is_some()
    }

    /// Where `window` is, or for one that's off screen, where it was when it went.
    pub fn whereabouts(&self, window: &Window) -> Option<Point<i32, Logical>> {
        let on_screen = self.space.element_location(window);
        on_screen.or_else(|| in_layouts(window).hidden_at.get())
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
    /// otherwise by bringing up the desktop or the layout it lives in, or for a dialog, where
    /// its parent does. A minimized window comes back.
    pub fn reveal_window(&mut self, window: &Window) {
        let root = self.root_of(window);
        // Whether or not the window switcher had it on screen to look at.
        in_layouts(&root).minimized.set(false);
        if !self.is_on_screen(window) {
            match self.home_of_window(&root) {
                Some(Workspace::Desktop) => {
                    self.go_to(Workspace::Desktop);
                    // For when the desktop was up already.
                    self.sync_minimized();
                }
                Some(home) => self.go_to(home),
                None => {}
            }
        }
        if self.is_on_screen(window) {
            self.focus_window(window, SERIAL_COUNTER.next_serial());
        }
    }

    /// Minimizes `window`, if it's one of the desktop's: it goes off the screen, with its
    /// dialogs, and stays on the task bar, which brings it back. Returns whether it did.
    pub fn minimize(&mut self, window: &Window) -> bool {
        if role(window) != Role::Desktop || is_minimized(window) {
            return false;
        }
        in_layouts(window).minimized.set(true);
        self.sync_minimized();
        self.focus_topmost_window(SERIAL_COUNTER.next_serial());
        true
    }

    /// What minimizing a window does: one of the desktop's is minimized, and one that's a
    /// guest in the layout that's up goes back to its own. A window in the layout it lives in
    /// stays.
    pub fn minimize_or_dismiss(&mut self, window: &Window) {
        if !self.minimize(window) {
            self.dismiss(window);
        }
    }

    /// The layouts that show `window`, the most recently up first.
    fn places_of(&self, window: &Window) -> Vec<Place> {
        let layouts = self.layouts.order.iter().enumerate();
        let mut places: Vec<Place> = layouts
            .filter(|(_, layout)| layout.shows(window))
            .map(|(index, layout)| Place {
                layout: layout.id,
                number: number_of_layout(index),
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
    /// whether it's on screen now or not.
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
                self.go_to(Workspace::Layout(id));
                if self.is_on_screen(window) {
                    self.focus_window(window, SERIAL_COUNTER.next_serial());
                }
            }
            None => self.reveal_window(window),
        }
    }

    /// Whether `window` could be summoned into the layout that's up: both are managed, and
    /// this layout doesn't show the window already. A view keeps to its one window, and so
    /// does that window to its view.
    pub fn can_summon(&self, window: &Window) -> bool {
        let managed = |layout: &&Layout| layout.kind == Kind::Managed;
        let home = self.layouts.home_of(window);
        let home = home.and_then(|id| self.layouts.get(id));
        let current = self.layouts.current_layout().filter(managed);
        role(window) == Role::Tiled
            && window.alive()
            && home.filter(managed).is_some()
            && current.is_some_and(|layout| !layout.shows(window))
    }

    /// Has the layout that's up show `window` as well, beside what it has, and focuses it. It
    /// goes on living in its own layout. When it can't be summoned here, it's brought to the
    /// front where it lives instead.
    pub fn summon(&mut self, window: &Window) {
        if !self.can_summon(window) {
            self.reveal_window(window);
            return;
        }
        let current = self.layouts.current.layout();
        if let Some(layout) = current.and_then(|id| self.layouts.get_mut(id)) {
            layout.guests.push(window.clone());
        }
        self.sync_screen(None);
        self.focus_window(window, SERIAL_COUNTER.next_serial());
    }

    /// Sends `window` back from the layout that's up, if it's only a guest there. Returns
    /// whether it was. A window in the layout it lives in stays.
    pub fn dismiss(&mut self, window: &Window) -> bool {
        let current = self.layouts.current.layout();
        let current = current.and_then(|id| self.layouts.get_mut(id));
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

    /// Whether `window`, one of the desktop's, or a dialog of it has the keyboard.
    fn is_in_use(&self, window: &Window) -> bool {
        let mut on_screen = self.space.elements();
        on_screen.any(|other| is_activated(other) && self.root_of(other) == *window)
    }

    /// Puts `window` at `index` along the task bar.
    pub fn move_task(&mut self, window: &Window, index: usize) {
        if self.layouts.move_on_desktop(window, index) {
            self.queue_redraw();
        }
    }

    /// A click on a window's button in the task bar: a minimized window comes back, the
    /// window in use is minimized, and any other comes to the front.
    pub fn click_task(&mut self, window: &Window) {
        if is_minimized(window) || !self.is_in_use(window) {
            self.reveal_window(window);
        } else {
            self.minimize(window);
        }
    }

    /// What the task bar shows, while the desktop is up: the desktop's windows in order.
    pub fn bar_view(&self) -> Option<BarView> {
        if !self.desktop_is_up() {
            return None;
        }
        let entry = |window: &Window| {
            let properties = self.window_properties_of(window);
            let title = titlebar::toplevel_names(window).0;
            let mut on_screen = self.space.elements();
            let attention = attention::wanted_by(window)
                || on_screen
                    .any(|other| attention::wanted_by(other) && self.root_of(other) == *window);
            BarEntry {
                title: properties.title_in_layout_list(&title),
                name: properties.layout_name,
                icon: properties.icon,
                window: window.clone(),
                minimized: is_minimized(window),
                in_use: self.is_in_use(window),
                attention,
            }
        };
        Some(BarView {
            entries: self.layouts.desktop.iter().map(entry).collect(),
            colors: (&self.config.layout_bar).into(),
        })
    }

    /// The number that brings up where `window` lives, counting from 1: the desktop's, or
    /// its layout's.
    pub fn home_number(&self, window: &Window) -> Option<usize> {
        if role(window) == Role::Desktop {
            return Some(1);
        }
        let home = self.layouts.home_of(window)?;
        let index = self.layouts.order.iter().position(|l| l.id == home)?;
        Some(number_of_layout(index))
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
    fn the_layouts_are_numbered_after_the_desktop() {
        assert_eq!(number_of_layout(0), 2);
        assert_eq!(number_of_layout(8), 10);
    }

    #[test]
    fn a_window_joins_the_layout_its_known_to_go_with() {
        assert_eq!(layout_to_join(Some(4), false, Some(2), Some(1)), Some(4));
        assert_eq!(layout_to_join(Some(4), true, None, None), Some(4));
    }

    #[test]
    fn a_window_that_joins_goes_where_its_command_was_started_or_else_whats_up() {
        assert_eq!(layout_to_join(None, true, Some(2), Some(1)), Some(2));
        assert_eq!(layout_to_join(None, true, None, Some(1)), Some(1));
    }

    #[test]
    fn a_window_has_no_layout_to_join_when_it_doesnt_join_or_theres_none() {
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
    fn whats_been_up_is_ordered_by_when_it_was_last_up() {
        use Workspace::{Desktop, Layout};
        let mut layouts = Layouts::new();
        assert_eq!(layouts.recent, [Desktop]);
        layouts.touch(Layout(2));
        layouts.touch(Layout(4));
        layouts.touch(Layout(2));
        assert_eq!(layouts.recent, [Layout(2), Layout(4), Desktop]);
        layouts.touch(Desktop);
        assert_eq!(layouts.recent, [Desktop, Layout(2), Layout(4)]);
    }

    #[test]
    fn the_desktop_is_always_there_to_bring_up_and_a_layout_only_while_it_lasts() {
        let layouts = Layouts::new();
        assert!(layouts.has(Workspace::Desktop));
        assert!(!layouts.has(Workspace::Layout(3)));
        assert_eq!(layouts.current, Workspace::Desktop);
    }

    #[test]
    fn a_number_goes_elsewhere_only_when_something_else_has_it() {
        let mut layouts = Layouts::new();
        // On the desktop, with no layouts: its own number goes nowhere, and nor do the rest.
        assert_eq!(layouts.numbered_elsewhere(0), None);
        assert_eq!(layouts.numbered_elsewhere(1), None);
        // From a layout, the desktop's number goes back to it.
        layouts.current = Workspace::Layout(3);
        assert_eq!(layouts.numbered_elsewhere(0), Some(Workspace::Desktop));
        assert_eq!(layouts.numbered_elsewhere(1), None);
    }

    #[test]
    fn a_windows_layouts_go_by_when_each_was_last_up() {
        use Workspace::{Desktop, Layout};
        // In the order they're numbered. 7 is up, and 3 has never been.
        let recent = [Layout(9), Desktop, Layout(7), Layout(5)];
        let mut layouts = [3, 5, 7, 9];
        most_recently_up_first(&mut layouts, |id| *id, Layout(7), &recent);
        assert_eq!(layouts, [7, 9, 5, 3]);
        // Mid Win+Tab, what's up isn't the first of the recent ones yet.
        let mut layouts = [3, 5, 7, 9];
        most_recently_up_first(&mut layouts, |id| *id, Layout(5), &recent);
        assert_eq!(layouts, [5, 9, 7, 3]);
        // With the desktop up, they go by the recent ones alone.
        let mut layouts = [3, 5, 7, 9];
        most_recently_up_first(&mut layouts, |id| *id, Desktop, &recent);
        assert_eq!(layouts, [9, 7, 5, 3]);
    }

    #[test]
    fn what_was_up_at_a_time_is_the_last_thing_to_come_up_before_it() {
        use Workspace::{Desktop, Layout};
        let mut layouts = Layouts::new();
        layouts.history.push((Duration::from_secs(100), Layout(2)));
        layouts.history.push((Duration::from_secs(200), Layout(1)));
        layouts.history.push((Duration::from_secs(300), Desktop));
        assert_eq!(layouts.up_at(Duration::from_secs(50)), Desktop);
        assert_eq!(layouts.up_at(Duration::from_secs(100)), Layout(2));
        assert_eq!(layouts.up_at(Duration::from_secs(150)), Layout(2));
        assert_eq!(layouts.up_at(Duration::from_secs(250)), Layout(1));
        assert_eq!(layouts.up_at(Duration::from_secs(350)), Desktop);
    }
}
