//! Where every window lives and what's up, as rules with nothing of the compositor in them.
//!
//! This is the half of `crate::wm::layouts` that decides. Whoever has the facts about a window
//! hands them over as arguments, and what's decided comes back as plain values for the other
//! half to carry out. Nothing here looks at a window, a screen or a clock for itself. A
//! window is whatever `W` is, which is only ever compared and copied, and the screen a layout
//! was made on is whatever `S` is, which is only kept. Times are handed over too. So the
//! rules can be tried with numbers for windows, which is what the tests at the bottom do.
//!
//! What it keeps of a window is how the window stands with the layouts: where it lives,
//! where it's always on top, and whether it's minimized. Where a window is on the screen,
//! and how it gets there, is none of its business.

use std::time::{Duration, Instant};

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
    pub fn layout(self) -> Option<LayoutId> {
        match self {
            Workspace::Desktop => None,
            Workspace::Layout(id) => Some(id),
        }
    }
}

/// What kind of layout one is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Its windows are arranged side by side, and others can join them.
    Managed,
    /// Its one window looks into another system, and fills the screen under the panels, with
    /// no title bar.
    View,
}

/// How long a command can take to show a window and still have it open in the layout that was
/// up when the command started. Past this the process is taken for something that was running
/// anyway, like a daemon, and its window is taken for something the user has just asked for.
const SLOWEST_LAUNCH: Duration = Duration::from_secs(5 * 60);

/// How long after Win+Shift+Enter a terminal that opens is taken for the one it asked for.
const OWN_LAYOUT_WAIT: Duration = Duration::from_secs(10);

pub struct Layout<W, S> {
    id: LayoutId,
    kind: Kind,
    primary: W,
    /// The other windows that live here, in the order they joined: the terminals opened here,
    /// the tabs pulled out of windows here and the windows that asked to join.
    subs: Vec<W>,
    /// The windows summoned here from the layouts they live in.
    guests: Vec<W>,
    /// The windows on screen from bottom to top, as they were when this was last up.
    stack: Vec<W>,
    /// The screen it was made on, which is where its windows go while that screen is there.
    screen: Option<S>,
}

impl<W: PartialEq, S> Layout<W, S> {
    pub fn id(&self) -> LayoutId {
        self.id
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn primary(&self) -> &W {
        &self.primary
    }

    /// The screen it was made on.
    pub fn screen(&self) -> Option<&S> {
        self.screen.as_ref()
    }

    pub fn lives_here(&self, window: &W) -> bool {
        self.primary == *window || self.subs.contains(window)
    }

    pub fn shows(&self, window: &W) -> bool {
        self.lives_here(window) || self.guests.contains(window)
    }

    /// Its windows as they're arranged, given which of them are terminals. A sub window that
    /// isn't a terminal is as much of a window as the primary one, and gets a column of its
    /// own as that does, and as a guest does, rather than a place in the terminals' stack.
    pub fn columns(&self, is_terminal: impl Fn(&W) -> bool) -> Columns<'_, W> {
        let (subs, beside): (Vec<&W>, Vec<&W>) = self.subs.iter().partition(|sub| is_terminal(sub));
        let mains = std::iter::once(&self.primary)
            .chain(beside)
            .chain(&self.guests)
            .collect();
        Columns { mains, subs }
    }
}

/// A layout's windows as they're arranged.
pub struct Columns<'a, W> {
    /// The windows that each get a column: the primary one first.
    pub mains: Vec<&'a W>,
    /// The terminals that share what's left, stacked.
    pub subs: Vec<&'a W>,
}

/// A layout that shows a window, as the window finder (`crate::ui::finder`) shows it.
pub struct Place<W> {
    pub layout: LayoutId,
    /// The layout's number, counting from 1.
    pub number: usize,
    /// The layout's primary window, when the window is a guest there rather than living there.
    pub host: Option<W>,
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
pub enum Role {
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

/// What's known of a window.
struct Known<W> {
    window: W,
    role: Role,
    /// What was up when the command behind the window was started.
    launched_in: Workspace,
    /// Where the window is always on top: the desktop, and whichever layouts.
    on_top: Vec<Workspace>,
    /// Whether it's always on top whatever is up.
    on_top_everywhere: bool,
    /// Whether it's minimized, which only a window on the desktop can be: it's off the
    /// screen, and still on the task bar.
    minimized: bool,
}

/// How a new window asked to join a layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Joining {
    /// The layout a window it named is in.
    Beside(LayoutId),
    /// Whichever layout suits, since it named no window, or one that has no layout.
    Wherever,
}

/// What a new window's client and the config file have said about it by the time it first
/// commits, which is what decides where it lives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// It names another of custco's windows as its parent, as a dialog does.
    pub has_parent: bool,
    /// Its client says it's modal.
    pub modal: bool,
    /// A window rule makes it always on top.
    pub always_on_top: bool,
    /// A window rule makes it a full screen view.
    pub full_screen_view: bool,
    /// It's a managed window, by its app ID or a window rule. Only terminals are for now.
    pub terminal: bool,
    /// What its app asked about joining a layout, if it asked.
    pub asked: Option<Joining>,
}

/// Where a new window was taken in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// It goes wherever its parent is, where it opens.
    Child,
    /// It's shown whatever is up, where it opens.
    Everywhere,
    /// It lives on the desktop, where it opens.
    Desktop,
    /// It joined this layout as a sub window.
    Joined(LayoutId),
    /// It has this layout to itself, as its primary window. The layout is new, and has yet
    /// to come up.
    OwnLayout(LayoutId, Kind),
}

/// Super+Tab going through the desktop and the layouts, while Super is held.
pub struct Cycle {
    /// The desktop and the layouts as they were ordered when it started, most recently used
    /// first.
    order: Vec<Workspace>,
    index: usize,
    /// What was up when it started, which is what to go back to if it's called off.
    origin: Workspace,
}

impl Cycle {
    pub fn order(&self) -> &[Workspace] {
        &self.order
    }

    /// How far along the order it has got to.
    pub fn index(&self) -> usize {
        self.index
    }

    pub fn origin(&self) -> Workspace {
        self.origin
    }

    /// What comes after where it has got to, and how far along the order that is. It goes
    /// round from the last to the first, and `backwards` the other way.
    pub fn next(&self, backwards: bool) -> (usize, Workspace) {
        let len = self.order.len() as isize;
        let step = if backwards { -1 } else { 1 };
        let index = (self.index as isize + step).rem_euclid(len) as usize;
        (index, self.order[index])
    }
}

/// The desktop and the layouts, and how each window stands with them.
pub struct Model<W, S> {
    next_id: LayoutId,
    /// The layouts in the order they're numbered in.
    order: Vec<Layout<W, S>>,
    /// What's up.
    current: Workspace,
    /// What has been up, most recently first.
    recent: Vec<Workspace>,
    /// Every window, in the order they opened.
    windows: Vec<Known<W>>,
    /// The windows that live on the desktop, in the order the task bar lists them, which is
    /// the order they opened in until the user drags them into another.
    desktop: Vec<W>,
    /// The desktop's windows on screen from bottom to top, as they were when it was last up.
    desktop_stack: Vec<W>,
    cycle: Option<Cycle>,
    /// What was up and since when, as a time since boot, oldest first.
    history: Vec<(Duration, Workspace)>,
    /// When Win+Shift+Enter last asked for a terminal with a layout of its own, until one
    /// opens.
    own_layout_asked: Option<Instant>,
}

impl<W: Clone + PartialEq, S> Model<W, S> {
    pub fn new() -> Self {
        Self {
            next_id: 0,
            order: Vec::new(),
            current: Workspace::Desktop,
            recent: vec![Workspace::Desktop],
            windows: Vec::new(),
            desktop: Vec::new(),
            desktop_stack: Vec::new(),
            cycle: None,
            history: vec![(Duration::ZERO, Workspace::Desktop)],
            own_layout_asked: None,
        }
    }

    /// Every window there is, shown or not, in the order they opened.
    pub fn windows(&self) -> impl Iterator<Item = &W> {
        self.windows.iter().map(|known| &known.window)
    }

    /// Every window that has been taken in somewhere, in the order they opened.
    pub fn admitted(&self) -> impl Iterator<Item = &W> {
        let admitted = self.windows.iter().filter(|known| known.role != Role::New);
        admitted.map(|known| &known.window)
    }

    /// The windows that live on the desktop, in the order the task bar lists them.
    pub fn desktop(&self) -> &[W] {
        &self.desktop
    }

    /// The desktop's windows on screen from bottom to top, as they were when it was last up.
    pub fn desktop_stack(&self) -> &[W] {
        &self.desktop_stack
    }

    fn known(&self, window: &W) -> Option<&Known<W>> {
        self.windows.iter().find(|known| known.window == *window)
    }

    fn known_mut(&mut self, window: &W) -> Option<&mut Known<W>> {
        self.windows
            .iter_mut()
            .find(|known| known.window == *window)
    }

    /// How `window` stands with the layouts. One that was never heard of, or has closed, is
    /// as good as new.
    pub fn role(&self, window: &W) -> Role {
        self.known(window).map_or(Role::New, |known| known.role)
    }

    fn set_role(&mut self, window: &W, role: Role) {
        if let Some(known) = self.known_mut(window) {
            known.role = role;
        }
    }

    /// Has the next terminal to open, if it's soon after `now`, get a layout of its own.
    pub fn ask_for_own_layout(&mut self, now: Instant) {
        self.own_layout_asked = Some(now);
    }

    fn take_own_layout_ask(&mut self, now: Instant) -> bool {
        self.own_layout_asked
            .take()
            .is_some_and(|asked| now.saturating_duration_since(asked) < OWN_LAYOUT_WAIT)
    }

    pub fn layout(&self, id: LayoutId) -> Option<&Layout<W, S>> {
        self.order.iter().find(|layout| layout.id == id)
    }

    fn layout_mut(&mut self, id: LayoutId) -> Option<&mut Layout<W, S>> {
        self.order.iter_mut().find(|layout| layout.id == id)
    }

    /// What's up.
    pub fn current(&self) -> Workspace {
        self.current
    }

    /// The layout that's up, when it's one of those and not the desktop.
    pub fn current_layout(&self) -> Option<&Layout<W, S>> {
        self.layout(self.current.layout()?)
    }

    /// Whether `workspace` is still there to bring up, which the desktop always is.
    pub fn has(&self, workspace: Workspace) -> bool {
        workspace
            .layout()
            .is_none_or(|id| self.layout(id).is_some())
    }

    /// What has that number, counting from 0, if anything has: the desktop is the first, and
    /// the layouts follow in the order they're numbered in.
    pub fn numbered(&self, index: usize) -> Option<Workspace> {
        match index.checked_sub(1) {
            None => Some(Workspace::Desktop),
            Some(index) => {
                let layout = self.order.get(index);
                layout.map(|layout| Workspace::Layout(layout.id))
            }
        }
    }

    /// What has that number, unless it's what's up already.
    pub fn numbered_elsewhere(&self, index: usize) -> Option<Workspace> {
        self.numbered(index)
            .filter(|workspace| *workspace != self.current)
    }

    /// The layout `id`, if it's a managed one, which is the kind a window can join.
    fn managed(&self, id: LayoutId) -> Option<LayoutId> {
        let layout = self.layout(id);
        let layout = layout.filter(|layout| layout.kind == Kind::Managed);
        layout.map(|layout| layout.id)
    }

    /// The layout `window` lives in.
    fn home_of(&self, window: &W) -> Option<LayoutId> {
        let home = self.order.iter().find(|layout| layout.lives_here(window));
        home.map(|layout| layout.id)
    }

    /// Counts `workspace` as what's in use now.
    pub fn touch(&mut self, workspace: Workspace) {
        self.recent.retain(|other| *other != workspace);
        self.recent.insert(0, workspace);
    }

    /// What was up at `when`, a time since boot.
    fn up_at(&self, when: Duration) -> Workspace {
        let later = self.history.partition_point(|(since, _)| *since <= when);
        self.history[later.saturating_sub(1)].1
    }

    /// Has `target` be what's up from `when` on, a time since boot. `stack` is the windows on
    /// screen from bottom to top, which is kept for what was up until now. Returns the same
    /// for `target`, as it was when that was last up.
    pub fn switch_to(&mut self, target: Workspace, stack: Vec<W>, when: Duration) -> Vec<W> {
        match self.current {
            Workspace::Desktop => self.desktop_stack = stack,
            Workspace::Layout(from) => {
                if let Some(layout) = self.layout_mut(from) {
                    layout.stack = stack;
                }
            }
        }
        self.current = target;
        self.history.push((when, target));
        match target {
            Workspace::Desktop => self.desktop_stack.clone(),
            Workspace::Layout(id) => {
                let layout = self.layout(id);
                layout.map_or_else(Vec::new, |layout| layout.stack.clone())
            }
        }
    }

    /// Call for a new window, before anything is known about it but when the command behind
    /// it was started. `started` is that, as a time since boot, for a client's first window
    /// when its process can be told, and `now` is the time since boot now. The window lives
    /// nowhere until `admit` has been told what it is.
    pub fn track(&mut self, window: W, started: Option<Duration>, now: Duration) {
        let launched_in = self.launched_in(started, now);
        self.windows.push(Known {
            window,
            role: Role::New,
            launched_in,
            on_top: Vec::new(),
            on_top_everywhere: false,
            minimized: false,
        });
    }

    /// What was up when the command behind a new window was started, so that a terminal
    /// that's slow to start joins the layout it was asked for in, wherever the user has gone
    /// since. A client that has had a window before is opening this one because of something
    /// that happened just now, and so is a process that has been running a long while, and
    /// for those it's whatever is up.
    fn launched_in(&self, started: Option<Duration>, now: Duration) -> Workspace {
        let Some(started) = started else {
            return self.current;
        };
        if now.saturating_sub(started) > SLOWEST_LAUNCH {
            return self.current;
        }
        self.up_at(started)
    }

    /// Call when a new window's client has said what the window is. This decides where the
    /// window lives, and says where that is, for the caller to show it there. `screen` is
    /// where a layout made for it would go, and `now` is for telling whether Win+Shift+Enter
    /// asked for this one. A window that already lives somewhere is left there, with nothing
    /// to say.
    pub fn admit(
        &mut self,
        window: &W,
        facts: &Facts,
        screen: Option<S>,
        now: Instant,
    ) -> Option<Admission> {
        if self.known(window)?.role != Role::New {
            return None;
        }
        if facts.has_parent {
            self.set_role(window, Role::Child);
            return Some(Admission::Child);
        }
        if facts.always_on_top || facts.modal {
            let known = self.known_mut(window)?;
            known.role = Role::Everywhere;
            known.on_top_everywhere = facts.always_on_top;
            return Some(Admission::Everywhere);
        }
        if facts.full_screen_view {
            self.set_role(window, Role::Tiled);
            let id = self.open_layout(window, Kind::View, screen);
            return Some(Admission::OwnLayout(id, Kind::View));
        }

        // Only what's meant for a managed layout goes in one: a terminal, or a window whose
        // app asked for it to join one.
        if facts.asked.is_none() && !facts.terminal {
            return Some(self.admit_to_desktop(window));
        }
        // The layout it's to join may have gone since, or be a view, which has the one window.
        let beside = match facts.asked {
            Some(Joining::Beside(layout)) => self.managed(layout),
            Some(Joining::Wherever) | None => None,
        };
        let launched_in = self.known(window)?.launched_in.layout();
        let launched_in = launched_in.and_then(|id| self.managed(id));
        let current = self.current.layout().and_then(|id| self.managed(id));
        let joins = beside.is_none() && (facts.asked.is_some() || !self.take_own_layout_ask(now));
        match layout_to_join(beside, joins, launched_in, current) {
            Some(host) => {
                self.set_role(window, Role::Tiled);
                if let Some(layout) = self.layout_mut(host) {
                    layout.subs.push(window.clone());
                }
                Some(Admission::Joined(host))
            }
            None if facts.terminal => {
                self.set_role(window, Role::Tiled);
                let id = self.open_layout(window, Kind::Managed, screen);
                Some(Admission::OwnLayout(id, Kind::Managed))
            }
            // It asked to join a layout, and there's none for it to join.
            None => Some(self.admit_to_desktop(window)),
        }
    }

    fn admit_to_desktop(&mut self, window: &W) -> Admission {
        self.set_role(window, Role::Desktop);
        self.desktop.push(window.clone());
        Admission::Desktop
    }

    /// Makes a layout for `window` to be the primary window of, on `screen`. It has yet to
    /// come up.
    pub fn open_layout(&mut self, window: &W, kind: Kind, screen: Option<S>) -> LayoutId {
        let id = self.next_id;
        self.next_id += 1;
        self.order.push(Layout {
            id,
            kind,
            primary: window.clone(),
            subs: Vec::new(),
            guests: Vec::new(),
            stack: Vec::new(),
            screen,
        });
        self.cycle = None;
        id
    }

    /// Has `window` be one for a full screen view, as a window rule asks of one that took its
    /// title late. Returns whether it's to be one: a window that lives on the desktop or in a
    /// layout that isn't a view already. The caller then takes it out of where it lives with
    /// `evict` and gives it a view with `open_layout`.
    pub fn becomes_view(&mut self, window: &W) -> bool {
        let home = self.home_of(window).and_then(|id| self.layout(id));
        if home.is_some_and(|layout| layout.kind == Kind::View) {
            return false;
        }
        let Some(known) = self.known_mut(window) else {
            return false;
        };
        if !matches!(known.role, Role::Tiled | Role::Desktop) {
            return false;
        }
        known.role = Role::Tiled;
        known.minimized = false;
        true
    }

    /// Has `window` always on top whatever is up, as a window rule asks. Returns whether it
    /// lived on the desktop or in a layout until now, because it took its title late, and so
    /// has to be taken out of there with `evict`, to be shown whatever is up.
    pub fn put_on_top_everywhere(&mut self, window: &W) -> bool {
        let Some(known) = self.known_mut(window) else {
            return false;
        };
        known.on_top_everywhere = true;
        if !matches!(known.role, Role::Tiled | Role::Desktop) {
            return false;
        }
        known.role = Role::Everywhere;
        known.minimized = false;
        true
    }

    /// Makes `window` always on top where it is now, on the desktop or in the layout that's
    /// up, if it isn't there, and not if it is. Everywhere else keeps it as it has it. A
    /// window that's shown whatever is up is on top whatever is up, or isn't. Returns whether
    /// it's on top now.
    pub fn toggle_on_top(&mut self, window: &W) -> bool {
        let current = self.current;
        if let Some(known) = self.known_mut(window) {
            if known.role == Role::Everywhere {
                known.on_top_everywhere = !known.on_top_everywhere;
            } else if known.on_top.contains(&current) {
                known.on_top.retain(|other| *other != current);
            } else {
                known.on_top.push(current);
            }
        }
        self.is_on_top_in(window, current)
    }

    /// Whether `window` is always on top with `workspace` up.
    pub fn is_on_top_in(&self, window: &W, workspace: Workspace) -> bool {
        self.known(window)
            .is_some_and(|known| known.on_top_everywhere || known.on_top.contains(&workspace))
    }

    /// Whether `window` is minimized.
    pub fn is_minimized(&self, window: &W) -> bool {
        self.known(window).is_some_and(|known| known.minimized)
    }

    /// Minimizes `window`, if it's one of the desktop's and isn't already. Returns whether it
    /// did.
    pub fn minimize(&mut self, window: &W) -> bool {
        match self.known_mut(window) {
            Some(known) if known.role == Role::Desktop && !known.minimized => {
                known.minimized = true;
                true
            }
            _ => false,
        }
    }

    /// Has `window` not be minimized any more.
    pub fn unminimize(&mut self, window: &W) {
        if let Some(known) = self.known_mut(window) {
            known.minimized = false;
        }
    }

    /// Whether `window` should be on screen with what's up. `parent_of` gives the window that
    /// one names as its parent, and `looked_at` says whether the window switcher has a
    /// minimized window on screen for now, as the one it has chosen, to look at.
    pub fn belongs_on_screen(
        &self,
        window: &W,
        parent_of: impl Fn(&W) -> Option<W>,
        looked_at: impl Fn(&W) -> bool,
    ) -> bool {
        let mut window = window.clone();
        // No more parents deep than there are windows, should a client name them in a ring.
        for _ in 0..=self.windows.len() {
            match self.role(&window) {
                Role::New => return false,
                Role::Everywhere => return true,
                Role::Tiled => {
                    let current = self.current_layout();
                    return current.is_some_and(|layout| layout.shows(&window));
                }
                Role::Desktop => {
                    let shown = !self.is_minimized(&window) || looked_at(&window);
                    return self.current == Workspace::Desktop && shown;
                }
                Role::Child => match parent_of(&window) {
                    Some(parent) => window = parent,
                    // Its parent has closed, and there's nowhere else it would be found.
                    None => return true,
                },
            }
        }
        false
    }

    /// The window that `window` goes with: itself, or for a dialog, the window at the top of
    /// its line of parents, as `parent_of` gives them.
    pub fn root_of(&self, window: &W, parent_of: impl Fn(&W) -> Option<W>) -> W {
        let mut root = window.clone();
        for _ in 0..=self.windows.len() {
            match parent_of(&root).filter(|_| self.role(&root) == Role::Child) {
                Some(parent) => root = parent,
                None => break,
            }
        }
        root
    }

    /// The layout to look for `window` in: the one that's up if it shows there, as a guest
    /// even, since that's where the user has it in front of them, and otherwise the one it
    /// lives in. A dialog goes by the window it belongs to.
    pub fn layout_showing(
        &self,
        window: &W,
        parent_of: impl Fn(&W) -> Option<W>,
    ) -> Option<LayoutId> {
        let root = self.root_of(window, parent_of);
        let up = self.current_layout();
        let up = up.filter(|layout| layout.shows(&root));
        up.map(|layout| layout.id).or_else(|| self.home_of(&root))
    }

    /// Where `window` lives: on the desktop or in a layout. A dialog goes by the window it
    /// belongs to. A window that's shown whatever is up lives nowhere.
    pub fn home_of_window(
        &self,
        window: &W,
        parent_of: impl Fn(&W) -> Option<W>,
    ) -> Option<Workspace> {
        let root = self.root_of(window, parent_of);
        match self.role(&root) {
            Role::Desktop => Some(Workspace::Desktop),
            Role::Tiled => self.home_of(&root).map(Workspace::Layout),
            Role::New | Role::Child | Role::Everywhere => None,
        }
    }

    /// The number that brings up where `window` lives, counting from 1: the desktop's, or
    /// its layout's.
    pub fn home_number(&self, window: &W) -> Option<usize> {
        if self.role(window) == Role::Desktop {
            return Some(1);
        }
        let home = self.home_of(window)?;
        let index = self.order.iter().position(|layout| layout.id == home)?;
        Some(number_of_layout(index))
    }

    /// The layouts that show `window`, the most recently up first.
    pub fn places_of(&self, window: &W) -> Vec<Place<W>> {
        let layouts = self.order.iter().enumerate();
        let mut places: Vec<Place<W>> = layouts
            .filter(|(_, layout)| layout.shows(window))
            .map(|(index, layout)| Place {
                layout: layout.id,
                number: number_of_layout(index),
                host: (!layout.lives_here(window)).then(|| layout.primary.clone()),
            })
            .collect();
        most_recently_up_first(
            &mut places,
            |place| place.layout,
            self.current,
            &self.recent,
        );
        places
    }

    /// Takes `window` out of the desktop and every layout. A layout it was the primary window
    /// of gets the first of its sub windows as its primary instead, and with none, goes, and
    /// its guests go on living where they did. If that was the layout that's up, this returns
    /// what's to come up in its place, which is what was up before it.
    pub fn evict(&mut self, window: &W) -> Option<Workspace> {
        self.desktop.retain(|other| other != window);
        self.desktop_stack.retain(|other| other != window);
        let mut gone = Vec::new();
        for layout in &mut self.order {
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
            self.order.retain(|layout| !gone.contains(&layout.id));
            self.recent.retain(|workspace| !is_gone(workspace));
            self.cycle = None;
        }
        is_gone(&self.current).then(|| self.recent.first().copied().unwrap_or_default())
    }

    /// Call for a window that has closed: forgets it, and takes it out of wherever it lived,
    /// as `evict` does and with the same to say.
    pub fn forget(&mut self, window: &W) -> Option<Workspace> {
        self.windows.retain(|known| known.window != *window);
        self.evict(window)
    }

    /// Whether `window` could be summoned into the layout that's up: both are managed, and
    /// this layout doesn't show the window already. A view keeps to its one window, and so
    /// does that window to its view.
    pub fn can_summon(&self, window: &W) -> bool {
        let managed = |layout: &&Layout<W, S>| layout.kind == Kind::Managed;
        let home = self.home_of(window).and_then(|id| self.layout(id));
        let current = self.current_layout().filter(managed);
        self.role(window) == Role::Tiled
            && home.filter(managed).is_some()
            && current.is_some_and(|layout| !layout.shows(window))
    }

    /// Has the layout that's up show `window` as well, as a guest, beside what it has. The
    /// window goes on living in its own layout. Call only when `can_summon` says it can be.
    pub fn summon(&mut self, window: &W) {
        let current = self.current.layout();
        if let Some(layout) = current.and_then(|id| self.layout_mut(id)) {
            layout.guests.push(window.clone());
        }
    }

    /// Sends `window` back from the layout that's up, if it's only a guest there. Returns
    /// whether it was. A window in the layout it lives in stays, and closing or minimizing it
    /// there is meant for the window itself.
    pub fn dismiss(&mut self, window: &W) -> bool {
        let current = self.current.layout();
        let current = current.and_then(|id| self.layout_mut(id));
        let Some(layout) = current.filter(|layout| layout.guests.contains(window)) else {
            return false;
        };
        layout.guests.retain(|other| other != window);
        true
    }

    /// Puts `window` at `index` along the task bar, which moves along the ones it passes.
    /// Returns whether that moved it.
    pub fn move_on_desktop(&mut self, window: &W, index: usize) -> bool {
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

    /// Super+Tab going through the desktop and the layouts, while it is.
    pub fn cycle(&self) -> Option<&Cycle> {
        self.cycle.as_ref()
    }

    /// Starts going through the desktop and the layouts, most recently used first, from
    /// what's up, unless that's going on already or there's only the desktop to go through.
    /// Returns whether it started.
    pub fn begin_cycle(&mut self) -> bool {
        if self.cycle.is_some() {
            return false;
        }
        let mut order = self.recent.clone();
        // Everything has been up, since each layout comes up as it's made, but in case.
        let layouts = self.order.iter();
        let layouts = layouts.map(|layout| Workspace::Layout(layout.id));
        for workspace in std::iter::once(Workspace::Desktop).chain(layouts) {
            if !order.contains(&workspace) {
                order.push(workspace);
            }
        }
        if order.len() < 2 {
            return false;
        }
        let current = self.current;
        let index = order.iter().position(|other| *other == current);
        self.cycle = Some(Cycle {
            order,
            index: index.unwrap_or(0),
            origin: current,
        });
        true
    }

    /// Has Super+Tab be this far along the order it's going through, if it's going.
    pub fn cycle_to(&mut self, index: usize) {
        if let Some(cycle) = &mut self.cycle {
            cycle.index = index;
        }
    }

    /// Stops Super+Tab going through the desktop and the layouts, and returns how it stood,
    /// if it was going.
    pub fn end_cycle(&mut self) -> Option<Cycle> {
        self.cycle.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Workspace::Desktop;

    type Rules = Model<u32, &'static str>;

    /// A time since boot, for the tests where when things happened is of no account.
    const NOW: Duration = Duration::from_secs(1000);

    fn app() -> Facts {
        Facts::default()
    }

    fn terminal() -> Facts {
        Facts {
            terminal: true,
            ..Facts::default()
        }
    }

    fn asking(asked: Joining) -> Facts {
        Facts {
            asked: Some(asked),
            ..Facts::default()
        }
    }

    fn view() -> Facts {
        Facts {
            full_screen_view: true,
            ..Facts::default()
        }
    }

    /// A new window that's taken in straight away, at a time of no account.
    fn open(rules: &mut Rules, window: u32, facts: Facts) -> Option<Admission> {
        rules.track(window, None, NOW);
        rules.admit(&window, &facts, Some("screen"), Instant::now())
    }

    /// A new window that has to get a layout of its own, which then comes up, as it does
    /// when the admission is carried out.
    fn open_layout(rules: &mut Rules, window: u32, facts: Facts) -> LayoutId {
        let Some(Admission::OwnLayout(id, _)) = open(rules, window, facts) else {
            panic!("window {window} should have got a layout of its own");
        };
        go_to(rules, Workspace::Layout(id));
        id
    }

    fn go_to(rules: &mut Rules, workspace: Workspace) {
        go_to_at(rules, workspace, NOW);
    }

    /// The same, at a time since boot that matters to the test.
    fn go_to_at(rules: &mut Rules, workspace: Workspace, when: Duration) {
        rules.switch_to(workspace, Vec::new(), when);
        rules.touch(workspace);
    }

    /// A terminal that opens at `when`, a time since boot, and gets a layout of its own,
    /// which comes up then.
    fn open_terminal_layout_at(rules: &mut Rules, window: u32, when: Duration) -> LayoutId {
        rules.track(window, None, when);
        let admission = rules.admit(&window, &terminal(), None, Instant::now());
        let Some(Admission::OwnLayout(id, Kind::Managed)) = admission else {
            panic!("window {window} should have got a layout of its own");
        };
        go_to_at(rules, Workspace::Layout(id), when);
        id
    }

    fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    /// Closes `window`, bringing up whatever its closing calls for.
    fn close(rules: &mut Rules, window: u32) {
        if let Some(next) = rules.forget(&window) {
            go_to(rules, next);
        }
    }

    fn no_parents(_: &u32) -> Option<u32> {
        None
    }

    fn on_screen(rules: &Rules, window: u32) -> bool {
        rules.belongs_on_screen(&window, no_parents, |_| false)
    }

    fn primaries(rules: &Rules) -> Vec<u32> {
        rules.order.iter().map(|layout| layout.primary).collect()
    }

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
    fn whats_been_up_is_ordered_by_when_it_was_last_up() {
        use Workspace::Layout;
        let mut rules = Rules::new();
        assert_eq!(rules.recent, [Desktop]);
        rules.touch(Layout(2));
        rules.touch(Layout(4));
        rules.touch(Layout(2));
        assert_eq!(rules.recent, [Layout(2), Layout(4), Desktop]);
        rules.touch(Desktop);
        assert_eq!(rules.recent, [Desktop, Layout(2), Layout(4)]);
    }

    #[test]
    fn the_desktop_is_always_there_to_bring_up_and_a_layout_only_while_it_lasts() {
        let mut rules = Rules::new();
        assert!(rules.has(Desktop));
        assert!(!rules.has(Workspace::Layout(3)));
        assert_eq!(rules.current(), Desktop);
        let layout = open_layout(&mut rules, 1, terminal());
        assert!(rules.has(Workspace::Layout(layout)));
        close(&mut rules, 1);
        assert!(!rules.has(Workspace::Layout(layout)));
    }

    #[test]
    fn a_number_goes_elsewhere_only_when_something_else_has_it() {
        let mut rules = Rules::new();
        // On the desktop, with no layouts: its own number goes nowhere, and nor do the rest.
        assert_eq!(rules.numbered_elsewhere(0), None);
        assert_eq!(rules.numbered_elsewhere(1), None);
        // From a layout, the desktop's number goes back to it, and the layout's own goes
        // nowhere.
        let layout = open_layout(&mut rules, 1, terminal());
        assert_eq!(rules.numbered_elsewhere(0), Some(Desktop));
        assert_eq!(rules.numbered_elsewhere(1), None);
        assert_eq!(rules.numbered_elsewhere(2), None);
        // And from the desktop, the layout's number goes to it.
        go_to(&mut rules, Desktop);
        assert_eq!(rules.numbered_elsewhere(0), None);
        assert_eq!(rules.numbered_elsewhere(1), Some(Workspace::Layout(layout)));
    }

    #[test]
    fn the_numbers_follow_the_order_the_layouts_were_made_in_and_close_up_when_one_goes() {
        let mut rules = Rules::new();
        let first = open_layout(&mut rules, 1, terminal());
        go_to(&mut rules, Desktop);
        let second = open_layout(&mut rules, 2, terminal());
        go_to(&mut rules, Desktop);
        let third = open_layout(&mut rules, 3, view());
        assert_eq!(rules.numbered(0), Some(Desktop));
        assert_eq!(rules.numbered(1), Some(Workspace::Layout(first)));
        assert_eq!(rules.numbered(2), Some(Workspace::Layout(second)));
        assert_eq!(rules.numbered(3), Some(Workspace::Layout(third)));
        assert_eq!(rules.numbered(4), None);
        assert_eq!(rules.home_number(&3), Some(4));

        close(&mut rules, 2);
        assert_eq!(rules.numbered(2), Some(Workspace::Layout(third)));
        assert_eq!(rules.numbered(3), None);
        assert_eq!(rules.home_number(&3), Some(3));
        assert_eq!(rules.home_number(&1), Some(2));
    }

    #[test]
    fn a_windows_layouts_go_by_when_each_was_last_up() {
        use Workspace::Layout;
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
        use Workspace::Layout;
        let mut rules = Rules::new();
        rules.switch_to(Layout(2), Vec::new(), secs(100));
        rules.switch_to(Layout(1), Vec::new(), secs(200));
        rules.switch_to(Desktop, Vec::new(), secs(300));
        assert_eq!(rules.up_at(secs(50)), Desktop);
        assert_eq!(rules.up_at(secs(100)), Layout(2));
        assert_eq!(rules.up_at(secs(150)), Layout(2));
        assert_eq!(rules.up_at(secs(250)), Layout(1));
        assert_eq!(rules.up_at(secs(350)), Desktop);
    }

    // Where a new window is taken in.

    #[test]
    fn an_ordinary_window_lives_on_the_desktop_whatever_is_up() {
        let mut rules = Rules::new();
        assert_eq!(open(&mut rules, 1, app()), Some(Admission::Desktop));
        assert_eq!(rules.role(&1), Role::Desktop);
        assert_eq!(rules.desktop(), [1]);
        assert_eq!(rules.home_number(&1), Some(1));

        // With a layout up it's the desktop's all the same, and isn't on screen until the
        // desktop comes up.
        open_layout(&mut rules, 2, terminal());
        assert_eq!(open(&mut rules, 3, app()), Some(Admission::Desktop));
        assert_eq!(rules.desktop(), [1, 3]);
        assert!(!on_screen(&rules, 3));
        go_to(&mut rules, Desktop);
        assert!(on_screen(&rules, 3));
    }

    #[test]
    fn a_window_is_only_taken_in_once_and_only_if_its_been_heard_of() {
        let mut rules = Rules::new();
        assert_eq!(open(&mut rules, 1, app()), Some(Admission::Desktop));
        // What it says later changes nothing.
        let later = rules.admit(&1, &terminal(), Some("screen"), Instant::now());
        assert_eq!(later, None);
        assert_eq!(rules.role(&1), Role::Desktop);
        assert!(rules.order.is_empty());
        // A window that was never tracked isn't taken in.
        let unknown = rules.admit(&9, &app(), Some("screen"), Instant::now());
        assert_eq!(unknown, None);
        assert_eq!(rules.role(&9), Role::New);
    }

    #[test]
    fn a_window_isnt_on_screen_until_its_been_taken_in() {
        let mut rules = Rules::new();
        rules.track(1, None, NOW);
        assert_eq!(rules.role(&1), Role::New);
        assert!(!on_screen(&rules, 1));
        assert_eq!(rules.admitted().count(), 0);
        assert_eq!(rules.windows().collect::<Vec<_>>(), [&1]);
    }

    #[test]
    fn a_window_with_a_parent_goes_with_it_whatever_else_it_is() {
        let mut rules = Rules::new();
        open(&mut rules, 1, app());
        // Being a terminal, a view, always on top or asking to join counts for nothing in a
        // window that names a parent.
        let facts = Facts {
            has_parent: true,
            modal: true,
            always_on_top: true,
            full_screen_view: true,
            terminal: true,
            asked: Some(Joining::Wherever),
        };
        assert_eq!(open(&mut rules, 2, facts), Some(Admission::Child));
        assert_eq!(rules.role(&2), Role::Child);
        assert!(!rules.is_on_top_in(&2, Desktop));
        assert!(rules.order.is_empty());
        assert_eq!(rules.desktop(), [1]);
    }

    #[test]
    fn a_modal_window_with_no_parent_is_shown_whatever_is_up_and_isnt_on_top() {
        let mut rules = Rules::new();
        let facts = Facts {
            modal: true,
            ..terminal()
        };
        assert_eq!(open(&mut rules, 1, facts), Some(Admission::Everywhere));
        assert_eq!(rules.role(&1), Role::Everywhere);
        assert!(!rules.is_on_top_in(&1, Desktop));
        assert!(on_screen(&rules, 1));
        open_layout(&mut rules, 2, terminal());
        assert!(on_screen(&rules, 1));
        assert_eq!(rules.home_of_window(&1, no_parents), None);
        assert_eq!(rules.home_number(&1), None);
    }

    #[test]
    fn a_window_a_rule_puts_on_top_is_shown_and_on_top_whatever_is_up() {
        let mut rules = Rules::new();
        let layout = open_layout(&mut rules, 1, terminal());
        // The rule comes before the one for a full screen view.
        let facts = Facts {
            always_on_top: true,
            ..view()
        };
        assert_eq!(open(&mut rules, 2, facts), Some(Admission::Everywhere));
        assert!(rules.is_on_top_in(&2, Desktop));
        assert!(rules.is_on_top_in(&2, Workspace::Layout(layout)));
        assert!(on_screen(&rules, 2));
        assert_eq!(primaries(&rules), [1]);
    }

    #[test]
    fn a_full_screen_view_gets_a_layout_to_itself() {
        let mut rules = Rules::new();
        let managed = open_layout(&mut rules, 1, terminal());
        // Even a terminal, with a managed layout up for it to join.
        let facts = Facts {
            terminal: true,
            asked: Some(Joining::Beside(managed)),
            ..view()
        };
        let admission = open(&mut rules, 2, facts);
        let Some(Admission::OwnLayout(id, Kind::View)) = admission else {
            panic!("a view should get a layout of its own, not {admission:?}");
        };
        assert_ne!(id, managed);
        assert_eq!(rules.role(&2), Role::Tiled);
        let layout = rules.layout(id).unwrap();
        assert_eq!(layout.kind(), Kind::View);
        assert_eq!(layout.primary(), &2);
        assert_eq!(layout.screen(), Some(&"screen"));
        // It's there to bring up, and it's for whoever carries this out to do that.
        assert_eq!(rules.current(), Workspace::Layout(managed));
        assert!(!on_screen(&rules, 2));
    }

    #[test]
    fn a_terminal_with_no_managed_layout_to_join_gets_one_of_its_own() {
        let mut rules = Rules::new();
        // On the desktop.
        let first = open(&mut rules, 1, terminal());
        let Some(Admission::OwnLayout(id, Kind::Managed)) = first else {
            panic!("a terminal on the desktop should get a layout, not {first:?}");
        };
        assert_eq!(rules.layout(id).unwrap().primary(), &1);
        // With a view up, which keeps to its one window.
        let view = open_layout(&mut rules, 2, view());
        let second = open(&mut rules, 3, terminal());
        let Some(Admission::OwnLayout(own, Kind::Managed)) = second else {
            panic!("a terminal over a view should get a layout, not {second:?}");
        };
        assert_ne!(own, view);
        assert_eq!(primaries(&rules), [1, 2, 3]);
    }

    #[test]
    fn a_terminal_joins_the_managed_layout_thats_up() {
        let mut rules = Rules::new();
        let layout = open_layout(&mut rules, 1, terminal());
        assert_eq!(
            open(&mut rules, 2, terminal()),
            Some(Admission::Joined(layout))
        );
        assert_eq!(
            open(&mut rules, 3, terminal()),
            Some(Admission::Joined(layout))
        );
        assert_eq!(rules.role(&2), Role::Tiled);
        assert_eq!(rules.layout(layout).unwrap().subs, [2, 3]);
        assert!(rules.layout(layout).unwrap().lives_here(&3));
        assert!(on_screen(&rules, 3));
        assert_eq!(rules.home_number(&3), Some(2));
    }

    #[test]
    fn win_shift_enter_gives_the_next_terminal_a_layout_of_its_own() {
        let mut rules = Rules::new();
        let asked = Instant::now();
        let layout = open_layout(&mut rules, 1, terminal());
        rules.ask_for_own_layout(asked);
        rules.track(2, None, NOW);
        let soon = asked + secs(9);
        let admission = rules.admit(&2, &terminal(), None, soon);
        let Some(Admission::OwnLayout(own, Kind::Managed)) = admission else {
            panic!("the terminal asked for should get a layout, not {admission:?}");
        };
        assert_ne!(own, layout);
        // It was good for the one terminal: the next joins what's up.
        rules.track(3, None, NOW);
        assert_eq!(
            rules.admit(&3, &terminal(), None, soon),
            Some(Admission::Joined(layout))
        );
    }

    #[test]
    fn asking_for_an_own_layout_wears_off() {
        let mut rules = Rules::new();
        let asked = Instant::now();
        let layout = open_layout(&mut rules, 1, terminal());
        rules.ask_for_own_layout(asked);
        // A terminal that turns up too late is taken for another one, and joins.
        rules.track(2, None, NOW);
        let late = asked + OWN_LAYOUT_WAIT;
        assert_eq!(
            rules.admit(&2, &terminal(), None, late),
            Some(Admission::Joined(layout))
        );
        // And having been looked at, the ask has gone.
        rules.track(3, None, NOW);
        assert_eq!(
            rules.admit(&3, &terminal(), None, asked),
            Some(Admission::Joined(layout))
        );
    }

    #[test]
    fn only_a_terminal_that_might_join_uses_up_the_ask_for_an_own_layout() {
        let mut rules = Rules::new();
        let asked = Instant::now();
        let layout = open_layout(&mut rules, 1, terminal());
        rules.ask_for_own_layout(asked);
        // None of these is the terminal that was asked for: an ordinary window, a dialog, a
        // view, and windows that asked to join a layout themselves.
        open(&mut rules, 2, app());
        open(
            &mut rules,
            3,
            Facts {
                has_parent: true,
                ..terminal()
            },
        );
        go_to(&mut rules, Workspace::Layout(layout));
        assert_eq!(
            open(&mut rules, 4, asking(Joining::Beside(layout))),
            Some(Admission::Joined(layout))
        );
        assert_eq!(
            open(&mut rules, 5, asking(Joining::Wherever)),
            Some(Admission::Joined(layout))
        );
        let joiner = Facts {
            asked: Some(Joining::Wherever),
            ..terminal()
        };
        assert_eq!(open(&mut rules, 6, joiner), Some(Admission::Joined(layout)));
        // So it's still there for the terminal.
        rules.track(7, None, NOW);
        let admission = rules.admit(&7, &terminal(), None, asked);
        assert!(matches!(
            admission,
            Some(Admission::OwnLayout(_, Kind::Managed))
        ));
    }

    #[test]
    fn a_window_that_asks_joins_the_layout_of_the_window_it_named() {
        let mut rules = Rules::new();
        let first = open_layout(&mut rules, 1, terminal());
        go_to(&mut rules, Desktop);
        let second = open_layout(&mut rules, 2, terminal());
        // The layout it named, not the one that's up.
        assert_eq!(
            open(&mut rules, 3, asking(Joining::Beside(first))),
            Some(Admission::Joined(first))
        );
        assert_eq!(rules.current(), Workspace::Layout(second));
        assert!(!on_screen(&rules, 3));
        assert_eq!(rules.layout(first).unwrap().subs, [3]);
        // With the desktop up too.
        go_to(&mut rules, Desktop);
        assert_eq!(
            open(&mut rules, 4, asking(Joining::Beside(second))),
            Some(Admission::Joined(second))
        );
    }

    #[test]
    fn a_window_that_asks_with_no_layout_named_joins_one_as_a_terminal_would() {
        let mut rules = Rules::new();
        let layout = open_layout(&mut rules, 1, terminal());
        assert_eq!(
            open(&mut rules, 2, asking(Joining::Wherever)),
            Some(Admission::Joined(layout))
        );
        // A layout that has gone, or a view, is as good as none named.
        let view = open_layout(&mut rules, 3, view());
        go_to(&mut rules, Workspace::Layout(layout));
        assert_eq!(
            open(&mut rules, 4, asking(Joining::Beside(view))),
            Some(Admission::Joined(layout))
        );
        assert_eq!(
            open(&mut rules, 5, asking(Joining::Beside(77))),
            Some(Admission::Joined(layout))
        );
    }

    #[test]
    fn a_window_that_asks_with_no_layout_to_join_goes_on_the_desktop_unless_its_a_terminal() {
        let mut rules = Rules::new();
        assert_eq!(
            open(&mut rules, 1, asking(Joining::Wherever)),
            Some(Admission::Desktop)
        );
        // Nor is a view one to join.
        open_layout(&mut rules, 2, view());
        assert_eq!(
            open(&mut rules, 3, asking(Joining::Wherever)),
            Some(Admission::Desktop)
        );
        assert_eq!(rules.desktop(), [1, 3]);
        let joiner = Facts {
            asked: Some(Joining::Wherever),
            ..terminal()
        };
        assert!(matches!(
            open(&mut rules, 4, joiner),
            Some(Admission::OwnLayout(_, Kind::Managed))
        ));
    }

    // Where the command behind a window was started.

    #[test]
    fn a_window_joins_the_layout_its_command_was_started_in_wherever_the_user_has_gone() {
        let mut rules = Rules::new();
        let first = open_terminal_layout_at(&mut rules, 1, secs(100));
        // A terminal is started here at 150, and by the time it has a window, at 260, the
        // user has gone to the desktop at 200 and on to another layout at 250.
        go_to_at(&mut rules, Desktop, secs(200));
        let second = open_terminal_layout_at(&mut rules, 2, secs(250));
        rules.track(3, Some(secs(150)), secs(260));
        assert_eq!(
            rules.admit(&3, &terminal(), None, Instant::now()),
            Some(Admission::Joined(first))
        );
        assert!(!on_screen(&rules, 3));

        // A window whose command can't be told when it started, as when its client has had
        // a window before, goes by what's up.
        rules.track(4, None, secs(270));
        assert_eq!(
            rules.admit(&4, &terminal(), None, Instant::now()),
            Some(Admission::Joined(second))
        );
    }

    #[test]
    fn a_window_started_on_the_desktop_or_in_a_layout_thats_gone_goes_by_whats_up() {
        let mut rules = Rules::new();
        let first = open_terminal_layout_at(&mut rules, 1, secs(100));
        go_to_at(&mut rules, Desktop, secs(200));
        let second = open_terminal_layout_at(&mut rules, 2, secs(300));
        assert_ne!(first, second);
        // Started on the desktop, at 250, where there's no layout to join: it joins the one
        // that's up now.
        rules.track(3, Some(secs(250)), secs(310));
        assert_eq!(
            rules.admit(&3, &terminal(), None, Instant::now()),
            Some(Admission::Joined(second))
        );
        // Started in the first layout, at 150, which has closed since.
        rules.track(4, Some(secs(150)), secs(320));
        close(&mut rules, 1);
        assert_eq!(
            rules.admit(&4, &terminal(), None, Instant::now()),
            Some(Admission::Joined(second))
        );
    }

    #[test]
    fn a_process_thats_been_running_a_long_while_goes_by_whats_up() {
        let mut rules = Rules::new();
        let first = open_terminal_layout_at(&mut rules, 1, secs(100));
        go_to_at(&mut rules, Desktop, secs(200));
        let started = secs(150);
        // Right at the limit it still counts as the command that was started there.
        rules.track(2, Some(started), started + SLOWEST_LAUNCH);
        assert_eq!(
            rules.admit(&2, &terminal(), None, Instant::now()),
            Some(Admission::Joined(first))
        );
        // Past it, the process was running anyway, and its window is for where the user is
        // now, which is the desktop, so it gets a layout of its own.
        let late = started + SLOWEST_LAUNCH + secs(1);
        rules.track(3, Some(started), late);
        assert!(matches!(
            rules.admit(&3, &terminal(), None, Instant::now()),
            Some(Admission::OwnLayout(_, Kind::Managed))
        ));
    }

    // Full screen views.

    #[test]
    fn a_window_that_becomes_a_view_late_gives_up_the_desktop() {
        let mut rules = Rules::new();
        open(&mut rules, 1, app());
        open(&mut rules, 2, app());
        rules.minimize(&2);
        assert!(rules.becomes_view(&2));
        assert_eq!(rules.role(&2), Role::Tiled);
        assert!(!rules.is_minimized(&2));
        assert_eq!(rules.evict(&2), None);
        let id = rules.open_layout(&2, Kind::View, Some("screen"));
        assert_eq!(rules.desktop(), [1]);
        assert_eq!(rules.layout(id).unwrap().kind(), Kind::View);
        assert_eq!(
            rules.home_of_window(&2, no_parents),
            Some(Workspace::Layout(id))
        );
        // Once it's a view, the rule has nothing more to do.
        assert!(!rules.becomes_view(&2));
    }

    #[test]
    fn a_window_that_becomes_a_view_late_gives_up_its_layout() {
        let mut rules = Rules::new();
        let layout = open_layout(&mut rules, 1, terminal());
        open(&mut rules, 2, terminal());
        open(&mut rules, 3, terminal());
        // A sub window leaves the others where they were.
        assert!(rules.becomes_view(&2));
        assert_eq!(rules.evict(&2), None);
        let view = rules.open_layout(&2, Kind::View, None);
        assert_eq!(rules.layout(layout).unwrap().subs, [3]);
        assert_eq!(rules.layout(view).unwrap().primary(), &2);
        // The primary one leaves its layout to the first of its sub windows.
        assert!(rules.becomes_view(&1));
        assert_eq!(rules.evict(&1), None);
        rules.open_layout(&1, Kind::View, None);
        assert_eq!(primaries(&rules), [3, 2, 1]);
        assert_eq!(rules.layout(layout).unwrap().kind(), Kind::Managed);
    }

    #[test]
    fn only_a_window_that_lives_somewhere_can_become_a_view() {
        let mut rules = Rules::new();
        rules.track(1, None, NOW);
        assert!(!rules.becomes_view(&1));
        open(
            &mut rules,
            2,
            Facts {
                has_parent: true,
                ..app()
            },
        );
        assert!(!rules.becomes_view(&2));
        open(
            &mut rules,
            3,
            Facts {
                modal: true,
                ..app()
            },
        );
        assert!(!rules.becomes_view(&3));
        assert_eq!(rules.role(&3), Role::Everywhere);
        assert!(!rules.becomes_view(&9));
    }

    #[test]
    fn a_view_keeps_to_its_one_window() {
        let mut rules = Rules::new();
        let managed = open_layout(&mut rules, 1, terminal());
        open(&mut rules, 2, terminal());
        let view = open_layout(&mut rules, 3, view());
        // Nothing is summoned into a view, and with one up a terminal doesn't join it.
        assert!(!rules.can_summon(&2));
        assert!(matches!(
            open(&mut rules, 4, terminal()),
            Some(Admission::OwnLayout(_, Kind::Managed))
        ));
        // Nor is a view's window summoned anywhere else.
        go_to(&mut rules, Workspace::Layout(managed));
        assert!(!rules.can_summon(&3));
        assert_eq!(rules.layout(view).unwrap().subs, [] as [u32; 0]);
    }

    // Summoning a window into another layout, and sending it back.

    #[test]
    fn a_window_can_be_summoned_into_another_managed_layout() {
        let mut rules = Rules::new();
        let first = open_layout(&mut rules, 1, terminal());
        open(&mut rules, 2, terminal());
        go_to(&mut rules, Desktop);
        open(&mut rules, 3, app());
        // Nothing is summoned to the desktop.
        assert!(!rules.can_summon(&1));
        let second = open_layout(&mut rules, 4, terminal());
        // Into the second layout: the first one's windows, primary or not. Not the window
        // that lives here, nor one of the desktop's, nor one that was never heard of.
        assert!(rules.can_summon(&1));
        assert!(rules.can_summon(&2));
        assert!(!rules.can_summon(&4));
        assert!(!rules.can_summon(&3));
        assert!(!rules.can_summon(&9));

        rules.summon(&2);
        let here = rules.layout(second).unwrap();
        assert!(here.shows(&2));
        assert!(!here.lives_here(&2));
        assert!(on_screen(&rules, 2));
        // It's here already, so it can't be summoned again.
        assert!(!rules.can_summon(&2));
        // It goes on living in its own layout, which is what its number is.
        assert!(rules.layout(first).unwrap().lives_here(&2));
        assert_eq!(rules.home_number(&2), Some(2));
        assert_eq!(
            rules.home_of_window(&2, no_parents),
            Some(Workspace::Layout(first))
        );
    }

    #[test]
    fn a_summoned_window_is_found_where_its_in_front_of_the_user() {
        let mut rules = Rules::new();
        let first = open_layout(&mut rules, 1, terminal());
        open(&mut rules, 2, terminal());
        go_to(&mut rules, Desktop);
        let second = open_layout(&mut rules, 3, terminal());
        rules.summon(&2);
        // With the layout it's a guest in up, that's where it's looked for.
        assert_eq!(rules.layout_showing(&2, no_parents), Some(second));
        // The finder lists both, the one that's up first, with whose guest it is there.
        let places = rules.places_of(&2);
        let listed: Vec<_> = places
            .iter()
            .map(|place| (place.layout, place.number, place.host))
            .collect();
        assert_eq!(listed, [(second, 3, Some(3)), (first, 2, None)]);
        // From anywhere else, it's looked for where it lives.
        go_to(&mut rules, Desktop);
        assert_eq!(rules.layout_showing(&2, no_parents), Some(first));
        // And the finder lists the one that was up last first.
        go_to(&mut rules, Workspace::Layout(first));
        go_to(&mut rules, Desktop);
        let places = rules.places_of(&2);
        let listed: Vec<_> = places.iter().map(|place| place.layout).collect();
        assert_eq!(listed, [first, second]);
        // A window on the desktop is in no layout.
        open(&mut rules, 4, app());
        assert!(rules.places_of(&4).is_empty());
        assert_eq!(rules.layout_showing(&4, no_parents), None);
    }

    #[test]
    fn closing_or_minimizing_a_guest_sends_it_back_and_leaves_it_open() {
        let mut rules = Rules::new();
        let first = open_layout(&mut rules, 1, terminal());
        open(&mut rules, 2, terminal());
        go_to(&mut rules, Desktop);
        let second = open_layout(&mut rules, 3, terminal());
        rules.summon(&2);
        // As a guest in what's up, it's sent back, and that's all there is to do.
        assert!(rules.dismiss(&2));
        assert!(!rules.layout(second).unwrap().shows(&2));
        assert!(rules.layout(first).unwrap().lives_here(&2));
        assert!(!on_screen(&rules, 2));
        assert_eq!(rules.role(&2), Role::Tiled);
        // It can be summoned again.
        assert!(rules.can_summon(&2));
    }

    #[test]
    fn closing_or_minimizing_a_window_where_it_lives_is_meant_for_the_window() {
        let mut rules = Rules::new();
        let first = open_layout(&mut rules, 1, terminal());
        open(&mut rules, 2, terminal());
        // In the layout it lives in there's nothing to send back, primary or sub.
        assert!(!rules.dismiss(&1));
        assert!(!rules.dismiss(&2));
        assert!(rules.layout(first).unwrap().lives_here(&2));
        // Nor on the desktop.
        go_to(&mut rules, Desktop);
        open(&mut rules, 3, app());
        assert!(!rules.dismiss(&3));
        // A guest somewhere that isn't up isn't sent back from there either.
        let second = open_layout(&mut rules, 4, terminal());
        rules.summon(&2);
        go_to(&mut rules, Workspace::Layout(first));
        assert!(!rules.dismiss(&2));
        assert!(rules.layout(second).unwrap().shows(&2));
    }

    // Windows closing.

    #[test]
    fn when_a_primary_window_closes_its_first_sub_window_takes_its_place() {
        let mut rules = Rules::new();
        let layout = open_layout(&mut rules, 1, terminal());
        open(&mut rules, 2, terminal());
        open(&mut rules, 3, terminal());
        assert_eq!(rules.forget(&1), None);
        let left = rules.layout(layout).unwrap();
        assert_eq!(left.primary(), &2);
        assert_eq!(left.subs, [3]);
        // It's the same layout, with the same number, and it stays up.
        assert_eq!(rules.current(), Workspace::Layout(layout));
        assert_eq!(rules.home_number(&3), Some(2));
        assert_eq!(rules.windows().collect::<Vec<_>>(), [&2, &3]);
    }

    #[test]
    fn a_layout_whose_only_window_closes_goes_and_what_was_up_before_comes_up() {
        let mut rules = Rules::new();
        let first = open_layout(&mut rules, 1, terminal());
        go_to(&mut rules, Desktop);
        let second = open_layout(&mut rules, 2, terminal());
        go_to(&mut rules, Workspace::Layout(first));
        go_to(&mut rules, Workspace::Layout(second));
        // The second layout is up, and before it the first was.
        assert_eq!(rules.forget(&2), Some(Workspace::Layout(first)));
        assert!(!rules.has(Workspace::Layout(second)));
        assert_eq!(primaries(&rules), [1]);
        assert_eq!(rules.recent, [Workspace::Layout(first), Desktop]);
        go_to(&mut rules, Workspace::Layout(first));
        // With that one gone too, the desktop is all there is.
        assert_eq!(rules.forget(&1), Some(Desktop));
        assert!(rules.order.is_empty());
    }

    #[test]
    fn a_layout_that_goes_while_something_else_is_up_changes_nothing_on_screen() {
        let mut rules = Rules::new();
        let first = open_layout(&mut rules, 1, terminal());
        go_to(&mut rules, Desktop);
        assert_eq!(rules.forget(&1), None);
        assert_eq!(rules.current(), Desktop);
        assert!(!rules.has(Workspace::Layout(first)));
        assert_eq!(rules.recent, [Desktop]);
    }

    #[test]
    fn a_layout_left_with_only_guests_goes_and_they_go_on_living_where_they_did() {
        let mut rules = Rules::new();
        let first = open_layout(&mut rules, 1, terminal());
        open(&mut rules, 2, terminal());
        go_to(&mut rules, Desktop);
        let second = open_layout(&mut rules, 3, terminal());
        rules.summon(&2);
        // Guests aren't promoted: the layout goes, and the desktop, which was up before
        // it, comes back up.
        assert_eq!(rules.forget(&3), Some(Desktop));
        assert!(!rules.has(Workspace::Layout(second)));
        assert!(rules.layout(first).unwrap().lives_here(&2));
        assert_eq!(rules.places_of(&2).len(), 1);
        assert_eq!(rules.role(&2), Role::Tiled);
    }

    #[test]
    fn a_window_that_closes_is_gone_from_everywhere_it_was_shown() {
        let mut rules = Rules::new();
        let first = open_layout(&mut rules, 1, terminal());
        open(&mut rules, 2, terminal());
        go_to(&mut rules, Desktop);
        let second = open_layout(&mut rules, 3, terminal());
        rules.summon(&2);
        // A sub window that's a guest elsewhere.
        assert_eq!(rules.forget(&2), None);
        assert!(!rules.layout(first).unwrap().shows(&2));
        assert!(!rules.layout(second).unwrap().shows(&2));
        assert_eq!(rules.role(&2), Role::New);
        // One of the desktop's, minimized and on top there.
        go_to(&mut rules, Desktop);
        open(&mut rules, 4, app());
        rules.toggle_on_top(&4);
        rules.minimize(&4);
        assert_eq!(rules.forget(&4), None);
        assert!(rules.desktop().is_empty());
        assert!(!rules.is_minimized(&4));
        assert!(!rules.is_on_top_in(&4, Desktop));
    }

    #[test]
    fn a_layout_going_calls_off_super_tab() {
        let mut rules = Rules::new();
        open_layout(&mut rules, 1, terminal());
        go_to(&mut rules, Desktop);
        assert!(rules.begin_cycle());
        // A layout being made calls it off, since the order it was going through is out of
        // date.
        open_layout(&mut rules, 2, terminal());
        open(&mut rules, 3, terminal());
        go_to(&mut rules, Desktop);
        assert!(rules.cycle().is_none());
        // A sub window closing leaves it going, and a layout going calls it off.
        assert!(rules.begin_cycle());
        rules.forget(&3);
        assert!(rules.cycle().is_some());
        rules.forget(&2);
        assert!(rules.cycle().is_none());
    }

    // What belongs on screen.

    #[test]
    fn a_layouts_windows_are_on_screen_while_its_up_and_the_desktops_while_that_is() {
        let mut rules = Rules::new();
        open(&mut rules, 1, app());
        let layout = open_layout(&mut rules, 2, terminal());
        open(&mut rules, 3, terminal());
        assert!(!on_screen(&rules, 1));
        assert!(on_screen(&rules, 2));
        assert!(on_screen(&rules, 3));
        go_to(&mut rules, Desktop);
        assert!(on_screen(&rules, 1));
        assert!(!on_screen(&rules, 2));
        // Another layout doesn't show the first one's windows.
        let other = open_layout(&mut rules, 4, view());
        assert_ne!(other, layout);
        assert!(on_screen(&rules, 4));
        assert!(!on_screen(&rules, 2));
        assert!(!on_screen(&rules, 1));
    }

    #[test]
    fn a_dialog_is_on_screen_wherever_its_parent_is() {
        let mut rules = Rules::new();
        open(&mut rules, 1, app());
        let child = Facts {
            has_parent: true,
            ..app()
        };
        open(&mut rules, 2, child);
        open(&mut rules, 3, child);
        // 3 is a dialog of 2, which is a dialog of 1.
        let parent_of = |window: &u32| match window {
            3 => Some(2),
            2 => Some(1),
            _ => None,
        };
        let shown = |rules: &Rules| rules.belongs_on_screen(&3, parent_of, |_| false);
        assert!(shown(&rules));
        assert_eq!(rules.root_of(&3, parent_of), 1);
        assert_eq!(rules.home_of_window(&3, parent_of), Some(Desktop));
        // Its own number is nothing, since it lives nowhere itself.
        assert_eq!(rules.home_number(&3), None);
        open_layout(&mut rules, 4, terminal());
        assert!(!shown(&rules));
        go_to(&mut rules, Desktop);
        rules.minimize(&1);
        assert!(!shown(&rules));
        // A dialog whose parent has closed is shown whatever is up, having nowhere else to
        // be found.
        assert!(on_screen(&rules, 3));
    }

    #[test]
    fn a_dialog_of_a_window_in_a_layout_is_looked_for_in_that_layout() {
        let mut rules = Rules::new();
        let layout = open_layout(&mut rules, 1, terminal());
        let child = Facts {
            has_parent: true,
            ..app()
        };
        open(&mut rules, 2, child);
        let parent_of = |window: &u32| (*window == 2).then_some(1);
        assert_eq!(rules.layout_showing(&2, parent_of), Some(layout));
        assert_eq!(
            rules.home_of_window(&2, parent_of),
            Some(Workspace::Layout(layout))
        );
        // Only a dialog goes by its parent: a window that lives somewhere itself doesn't.
        open(&mut rules, 3, terminal());
        let parent_of = |window: &u32| (*window == 3).then_some(9);
        assert_eq!(rules.root_of(&3, parent_of), 3);
    }

    #[test]
    fn windows_that_name_each_other_as_parents_are_on_no_screen() {
        let mut rules = Rules::new();
        let child = Facts {
            has_parent: true,
            ..app()
        };
        open(&mut rules, 1, child);
        open(&mut rules, 2, child);
        let ring = |window: &u32| Some(if *window == 1 { 2 } else { 1 });
        assert!(!rules.belongs_on_screen(&1, ring, |_| false));
        // Looking for the top of the line comes to an end too.
        let root = rules.root_of(&1, ring);
        assert!(root == 1 || root == 2);
    }

    #[test]
    fn a_minimized_window_is_off_the_screen_unless_the_switcher_is_looking_at_it() {
        let mut rules = Rules::new();
        open(&mut rules, 1, app());
        assert!(rules.minimize(&1));
        assert!(rules.is_minimized(&1));
        assert!(!on_screen(&rules, 1));
        // It's still the desktop's, and on the task bar.
        assert_eq!(rules.desktop(), [1]);
        assert!(rules.belongs_on_screen(&1, no_parents, |window| *window == 1));
        // Not with a layout up, though.
        open_layout(&mut rules, 2, terminal());
        assert!(!rules.belongs_on_screen(&1, no_parents, |window| *window == 1));
        go_to(&mut rules, Desktop);
        rules.unminimize(&1);
        assert!(on_screen(&rules, 1));
    }

    #[test]
    fn only_the_desktops_windows_minimize_and_only_once() {
        let mut rules = Rules::new();
        open(&mut rules, 1, app());
        assert!(rules.minimize(&1));
        assert!(!rules.minimize(&1));
        open_layout(&mut rules, 2, terminal());
        assert!(!rules.minimize(&2));
        open(
            &mut rules,
            3,
            Facts {
                modal: true,
                ..app()
            },
        );
        assert!(!rules.minimize(&3));
        assert!(!rules.minimize(&9));
        assert!(!rules.is_minimized(&2));
    }

    // Always on top.

    #[test]
    fn a_window_is_always_on_top_only_where_it_was_made_to_be() {
        let mut rules = Rules::new();
        let first = open_layout(&mut rules, 1, terminal());
        open(&mut rules, 2, terminal());
        go_to(&mut rules, Desktop);
        let second = open_layout(&mut rules, 3, terminal());
        rules.summon(&2);
        // On top in the layout it's a guest in, and not in the one it lives in.
        assert!(rules.toggle_on_top(&2));
        assert!(rules.is_on_top_in(&2, Workspace::Layout(second)));
        assert!(!rules.is_on_top_in(&2, Workspace::Layout(first)));
        assert!(!rules.is_on_top_in(&2, Desktop));
        // In the other it's made so separately, and each is undone separately.
        go_to(&mut rules, Workspace::Layout(first));
        assert!(rules.toggle_on_top(&2));
        assert!(!rules.toggle_on_top(&2));
        assert!(rules.is_on_top_in(&2, Workspace::Layout(second)));
        // One of the desktop's is on top on the desktop.
        go_to(&mut rules, Desktop);
        open(&mut rules, 4, app());
        assert!(rules.toggle_on_top(&4));
        assert!(rules.is_on_top_in(&4, Desktop));
        assert!(!rules.is_on_top_in(&4, Workspace::Layout(first)));
    }

    #[test]
    fn a_window_shown_whatever_is_up_is_on_top_everywhere_or_nowhere() {
        let mut rules = Rules::new();
        let layout = open_layout(&mut rules, 1, terminal());
        open(
            &mut rules,
            2,
            Facts {
                modal: true,
                ..app()
            },
        );
        assert!(rules.toggle_on_top(&2));
        assert!(rules.is_on_top_in(&2, Desktop));
        assert!(rules.is_on_top_in(&2, Workspace::Layout(layout)));
        go_to(&mut rules, Desktop);
        assert!(!rules.toggle_on_top(&2));
        assert!(!rules.is_on_top_in(&2, Workspace::Layout(layout)));
    }

    #[test]
    fn a_rule_that_puts_a_window_on_top_late_takes_it_out_of_where_it_lived() {
        let mut rules = Rules::new();
        open(&mut rules, 1, app());
        rules.minimize(&1);
        // One of the desktop's has to be taken off it.
        assert!(rules.put_on_top_everywhere(&1));
        assert_eq!(rules.role(&1), Role::Everywhere);
        assert!(!rules.is_minimized(&1));
        assert_eq!(rules.evict(&1), None);
        assert!(rules.desktop().is_empty());
        assert!(on_screen(&rules, 1));
        // So has a layout's only window, and the layout goes with it.
        let layout = open_layout(&mut rules, 2, terminal());
        assert!(rules.put_on_top_everywhere(&2));
        assert_eq!(rules.evict(&2), Some(Desktop));
        assert!(!rules.has(Workspace::Layout(layout)));
        assert!(rules.is_on_top_in(&2, Desktop));
        // A dialog stays a dialog, and is on top all the same. One that's on top already has
        // nowhere to be taken out of.
        open(
            &mut rules,
            3,
            Facts {
                has_parent: true,
                ..app()
            },
        );
        assert!(!rules.put_on_top_everywhere(&3));
        assert_eq!(rules.role(&3), Role::Child);
        assert!(rules.is_on_top_in(&3, Desktop));
        assert!(!rules.put_on_top_everywhere(&1));
    }

    // Going from one to another.

    #[test]
    fn each_keeps_the_order_its_windows_were_stacked_in_when_it_was_last_up() {
        let mut rules = Rules::new();
        open(&mut rules, 1, app());
        open(&mut rules, 2, app());
        let layout = open_layout(&mut rules, 3, terminal());
        open(&mut rules, 4, terminal());
        // Leaving the layout with 4 under 3, the desktop comes back with nothing kept yet.
        let had = rules.switch_to(Desktop, vec![4, 3], NOW);
        assert_eq!(had, [] as [u32; 0]);
        // Leaving the desktop with 2 under 1, the layout comes back as it was left.
        let had = rules.switch_to(Workspace::Layout(layout), vec![2, 1], NOW);
        assert_eq!(had, [4, 3]);
        assert_eq!(rules.desktop_stack(), [2, 1]);
        // A window that closes is out of the orders kept.
        rules.forget(&2);
        rules.forget(&4);
        assert_eq!(rules.desktop_stack(), [1]);
        assert_eq!(rules.switch_to(Desktop, vec![3], NOW), [1]);
        assert_eq!(
            rules.switch_to(Workspace::Layout(layout), vec![1], NOW),
            [3]
        );
    }

    #[test]
    fn super_tab_goes_through_them_most_recently_used_first_and_round_again() {
        use Workspace::Layout;
        let mut rules = Rules::new();
        // With only the desktop there's nothing to go through.
        assert!(!rules.begin_cycle());
        assert!(rules.cycle().is_none());

        let first = open_layout(&mut rules, 1, terminal());
        go_to(&mut rules, Desktop);
        let second = open_layout(&mut rules, 2, terminal());
        go_to(&mut rules, Desktop);
        assert!(rules.begin_cycle());
        // Starting again while it's going does nothing.
        assert!(!rules.begin_cycle());
        let cycle = rules.cycle().unwrap();
        assert_eq!(cycle.order(), [Desktop, Layout(second), Layout(first)]);
        assert_eq!(cycle.index(), 0);
        assert_eq!(cycle.origin(), Desktop);
        assert_eq!(cycle.next(false), (1, Layout(second)));
        assert_eq!(cycle.next(true), (2, Layout(first)));
        rules.cycle_to(2);
        assert_eq!(rules.cycle().unwrap().next(false), (0, Desktop));
        assert_eq!(rules.cycle().unwrap().next(true), (1, Layout(second)));
        // What it's gone through isn't what's in use until it's settled on.
        assert_eq!(rules.recent, [Desktop, Layout(second), Layout(first)]);
        let ended = rules.end_cycle().unwrap();
        assert_eq!(ended.origin(), Desktop);
        assert!(rules.cycle().is_none());
        assert!(rules.end_cycle().is_none());
    }

    #[test]
    fn super_tab_starts_from_whats_up_even_when_that_isnt_what_was_used_last() {
        use Workspace::Layout;
        let mut rules = Rules::new();
        let first = open_layout(&mut rules, 1, terminal());
        go_to(&mut rules, Desktop);
        // The window switcher has the layout up to show a window in, without it counting
        // as used yet.
        rules.switch_to(Layout(first), Vec::new(), NOW);
        assert!(rules.begin_cycle());
        let cycle = rules.cycle().unwrap();
        assert_eq!(cycle.order(), [Desktop, Layout(first)]);
        assert_eq!(cycle.index(), 1);
        assert_eq!(cycle.origin(), Layout(first));
    }

    #[test]
    fn the_task_bars_buttons_can_be_put_in_another_order() {
        let mut rules = Rules::new();
        for window in 1..=4 {
            open(&mut rules, window, app());
        }
        assert!(rules.move_on_desktop(&1, 2));
        assert_eq!(rules.desktop(), [2, 3, 1, 4]);
        assert!(rules.move_on_desktop(&4, 0));
        assert_eq!(rules.desktop(), [4, 2, 3, 1]);
        // Past the end is the end, and where it is already is no move.
        assert!(rules.move_on_desktop(&2, 9));
        assert_eq!(rules.desktop(), [4, 3, 1, 2]);
        assert!(!rules.move_on_desktop(&2, 9));
        assert!(!rules.move_on_desktop(&3, 1));
        // A window that isn't the desktop's has no button to move.
        open_layout(&mut rules, 5, terminal());
        assert!(!rules.move_on_desktop(&5, 0));
    }

    // How a layout's windows are arranged.

    #[test]
    fn terminals_share_a_stack_and_every_other_window_gets_a_column() {
        let mut rules = Rules::new();
        let first = open_layout(&mut rules, 1, terminal());
        go_to(&mut rules, Desktop);
        let layout = open_layout(&mut rules, 2, terminal());
        open(&mut rules, 3, terminal());
        open(&mut rules, 4, asking(Joining::Wherever));
        open(&mut rules, 5, terminal());
        rules.summon(&1);
        assert_ne!(first, layout);
        // 4 isn't a terminal. The primary window has a column whatever it is, and so has a
        // guest.
        let is_terminal = |window: &u32| *window != 4;
        let columns = rules.layout(layout).unwrap().columns(is_terminal);
        assert_eq!(columns.mains, [&2, &4, &1]);
        assert_eq!(columns.subs, [&3, &5]);
    }
}
