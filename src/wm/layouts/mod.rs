//! What the screen can be showing, which stands where workspaces do on other desktops: the
//! desktop, or one of the layouts.
//!
//! The desktop is the one place that works the way other desktops do. Its windows float
//! wherever they're put, a new one opens among the rest, and a task bar (`crate::ui::bar`) along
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
//! layout (`crate::protocols::join`). A terminal opened with Win+Enter joins the managed layout that's
//! up, as a sub window of it, and gets a layout of its own when it's asked for one with
//! Win+Shift+Enter or there's no managed layout up for it to join. A window that asked to
//! join goes in the layout of the window its app named, or with none named, the one a
//! terminal would, and with no layout to join it goes on the desktop. A window can also be
//! summoned into other managed layouts, as a guest, to have it side by side with what's
//! there, and it goes on living in its own.
//!
//! Where a layout's windows go isn't the user's to say: `crate::wm::arrange` works it out from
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
//!
//! This is in two halves. `model` has the rules: where a window lives, what belongs on
//! screen with what up, who takes over a layout whose primary window closed. It knows nothing
//! of Smithay, and is told what it needs to know about a window. This file is the half that
//! finds those things out, asks the model, and carries out what it says: it puts windows on
//! and off the screen, fades them, focuses them and keeps them stacked.

mod model;

use std::{
    cell::Cell,
    time::{Duration, Instant},
};

use smithay::{
    desktop::Window,
    output::Output,
    utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER},
};

use self::model::{Admission, Facts, Kind, Model, Role};
pub use self::model::{Joining, LayoutId, Workspace};
use crate::{
    backend::is_activated,
    protocols::handlers::send_pending,
    state::State,
    sys::launch,
    ui::bar::{BarEntry, BarView},
    ui::fade,
    ui::layout_switcher::{self, Card, LayoutSwitcherView},
    ui::titlebar,
    wm::arrange::{arrange, Wanted},
    wm::attention,
    wm::claim::{self, Claim},
    wm::dialogs,
    wm::fullscreen,
    wm::identity,
    wm::squeeze::inset_for_moves,
    wm::transition,
};

/// A layout of custco's windows, on one of its screens.
type Layout = model::Layout<Window, Output>;

/// A layout that shows a window, as the window finder (`crate::ui::finder`) shows it.
pub type Place = model::Place<Window>;

/// How long a window takes to fade in as its layout comes up, or out as it goes.
const FADE: Duration = Duration::from_millis(180);

/// The size a window would like, title bar included, when no window rule gives one.
const APP_SIZE: (i32, i32) = (1400, 900);
/// The same for a managed window, which is a terminal for now, and a sub window more often
/// than not.
const TERMINAL_SIZE: (i32, i32) = (800, 560);

/// A window's opacity on its way from one value to another. A window that comes from nothing
/// zooms into place as it does (`crate::ui::zoom`), and that goes by the same clock.
#[derive(Clone, Copy)]
struct Ramp {
    from: f32,
    to: f32,
    since: Instant,
    /// How far out of place the window was drawn as this began, from 0 for in place to 1 for
    /// where a window that's appearing starts out. It settles into place from there whichever
    /// way its opacity is going.
    adrift: f32,
}

impl Ramp {
    /// How far along it is at `now`, from 0 to 1, eased.
    fn progress(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.since);
        let t = (elapsed.as_secs_f32() / FADE.as_secs_f32()).clamp(0.0, 1.0);
        fade::smoothstep(t)
    }

    fn at(&self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * self.progress(now)
    }

    /// How far out of place the window is drawn at `now`.
    fn adrift_at(&self, now: Instant) -> f32 {
        self.adrift * (1.0 - self.progress(now))
    }

    fn is_done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= FADE
    }
}

/// What putting a window on and off the screen keeps of it, in its user data. How the window
/// stands with the layouts isn't here: that's the model's to know.
#[derive(Default)]
struct Shown {
    /// Where the window was when it last went off screen.
    hidden_at: Cell<Option<Point<i32, Logical>>>,
    /// Fading in or out. A window that never has is fully opaque.
    opacity: Cell<Option<Ramp>>,
    /// Whether it's a new window that has nothing drawn yet. It fades in once it has, and
    /// not before, or the fade would be over by the time there was anything to see.
    awaited: Cell<bool>,
    /// Whether it's the window of a full screen view. The model has that too, as the layout
    /// the window is the primary one of. It's noted here as the view is made and unmade, for
    /// `crate::ui::titlebar`, which has only the window to go by.
    view: Cell<bool>,
}

fn shown(window: &Window) -> &Shown {
    window.user_data().get_or_insert(Shown::default)
}

fn opacity(window: &Window, now: Instant) -> f32 {
    shown(window).opacity.get().map_or(1.0, |ramp| ramp.at(now))
}

/// How far out of place `window` is drawn at `now`, from 0 to 1.
fn adrift(window: &Window, now: Instant) -> f32 {
    let ramp = shown(window).opacity.get();
    ramp.map_or(0.0, |ramp| ramp.adrift_at(now))
}

/// Sends `window` fading towards `target`, from however opaque it is now. One that appears
/// from nothing zooms into place as it does. Any other carries on from where it's drawn, so
/// it never jumps.
fn fade_to(window: &Window, target: f32, now: Instant) {
    let from = opacity(window, now);
    let appearing = from <= 0.0 && target > 0.0;
    let adrift = if appearing { 1.0 } else { adrift(window, now) };
    shown(window).opacity.set(Some(Ramp {
        from,
        to: target,
        since: now,
        adrift,
    }));
}

/// Has `window` be see-through until it's sent fading in.
fn hide(window: &Window) {
    shown(window).opacity.set(Some(Ramp {
        from: 0.0,
        to: 0.0,
        since: Instant::now(),
        adrift: 0.0,
    }));
}

/// Has a window that isn't on screen yet fade in when it gets there, like the windows around
/// it.
fn start_hidden(window: &Window, location: Point<i32, Logical>) {
    shown(window).hidden_at.set(Some(location));
    hide(window);
}

/// Whether `window` is the window of a full screen view. It fills the screen under the panels
/// there, so it has no title bar, which would only offer what makes no sense for it.
pub fn is_view_window(window: &Window) -> bool {
    shown(window).view.get()
}

/// Changes where a window that's off screen comes back when it's next shown.
pub fn set_whereabouts(window: &Window, location: Point<i32, Logical>) {
    shown(window).hidden_at.set(Some(location));
}

/// A window that's fading out where it was, having gone off screen.
struct Leaving {
    window: Window,
    location: Point<i32, Logical>,
}

/// How the layout switcher's selection (`crate::ui::layout_switcher`) slides along as Super+Tab
/// goes through the desktop and the layouts: how far along their order it had slid when
/// Super+Tab last moved on, and when that was. It slides on from there to wherever Super+Tab
/// has got to.
struct Slide {
    from: f64,
    at: Instant,
}

impl Slide {
    /// How far along the order the switcher's selection is at `now`, on its way to `index`.
    fn position(&self, index: usize, now: Instant) -> f64 {
        let along = transition::progress(now.saturating_duration_since(self.at));
        self.from + (index as f64 - self.from) * along
    }
}

/// The desktop and the layouts: the rules for them, and what carrying those out keeps track
/// of.
pub struct Layouts {
    /// Where every window lives and what's up.
    model: Model<Window, Output>,
    leaving: Vec<Leaving>,
    /// How the layout switcher's selection is sliding, which counts for something only while
    /// Super+Tab is going through the layouts.
    slide: Slide,
    /// Where the windows were last put, title bars left out, to tell when the arrangement
    /// has changed.
    placed: Vec<(Window, Rectangle<i32, Logical>)>,
}

impl Layouts {
    pub fn new() -> Self {
        Self {
            model: Model::new(),
            leaving: Vec::new(),
            slide: Slide {
                from: 0.0,
                at: Instant::now(),
            },
            placed: Vec::new(),
        }
    }

    /// Every window there is, shown or not, in the order they opened.
    pub fn windows(&self) -> impl Iterator<Item = &Window> {
        self.model.windows()
    }

    /// Has the next terminal to open, if it's soon, get a layout of its own.
    pub fn ask_for_own_layout(&mut self) {
        self.model.ask_for_own_layout(Instant::now());
    }

    /// Whether `window` lives on the desktop, where it floats wherever the user has it.
    pub fn is_desktop_window(&self, window: &Window) -> bool {
        self.model.role(window) == Role::Desktop
    }

    /// Whether `window` is minimized.
    pub fn is_minimized(&self, window: &Window) -> bool {
        self.model.is_minimized(window)
    }
}

impl State {
    /// Call for a new window, before anything is known about it but the process it belongs
    /// to. `first` is whether it's that client's first window. It isn't shown anywhere until
    /// `admit_window` has seen what it is.
    pub fn track_window(&mut self, window: &Window, pid: Option<i32>, first: bool) {
        // A client that has had a window before is opening this one because of something
        // that happened just now, whenever its command was started.
        let started = first.then(|| pid.and_then(launch::command_started));
        let model = &mut self.layouts.model;
        model.track(window.clone(), started.flatten(), launch::since_boot());
    }

    /// Call when a new window's client first commits, which is when it has said what the
    /// window is and before it's told what size to be. This decides where the window lives,
    /// and shows it if it belongs on screen.
    pub fn admit_window(&mut self, window: &Window) {
        if self.layouts.model.role(window) != Role::New {
            return;
        }
        // It has nothing to show yet, and fades in when it does (`Self::window_appeared`).
        if window.geometry().size.is_empty() {
            shown(window).awaited.set(true);
            hide(window);
        }
        let facts = self.new_window_facts(window);
        let screen = self.output_at(self.pointer_location()).cloned();
        let model = &mut self.layouts.model;
        match model.admit(window, &facts, screen, Instant::now()) {
            Some(Admission::Child | Admission::Everywhere | Admission::Desktop) => {
                self.open_floating(window);
            }
            Some(Admission::Joined(host)) => {
                if self.layouts.model.current() == Workspace::Layout(host) {
                    self.sync_screen(None);
                    self.focus_window(window, SERIAL_COUNTER.next_serial());
                } else {
                    start_hidden(window, Point::default());
                    self.queue_redraw();
                }
            }
            Some(Admission::OwnLayout(id, kind)) => self.bring_up_new_layout(window, id, kind),
            None => {}
        }
    }

    /// What a new window's client and the config file say about it, for the model to decide
    /// where it lives by.
    fn new_window_facts(&self, window: &Window) -> Facts {
        let properties = self.window_properties_of(window);
        Facts {
            has_parent: self.parent_of(window).is_some(),
            modal: dialogs::is_modal(window),
            always_on_top: properties.always_on_top,
            full_screen_view: properties.full_screen_view,
            terminal: properties.managed,
            asked: self.asked_to_join(window),
        }
    }

    /// Brings up the layout that was just made for `window` to be the primary window of.
    fn bring_up_new_layout(&mut self, window: &Window, id: LayoutId, kind: Kind) {
        shown(window).view.set(kind == Kind::View);
        self.show_workspace(Workspace::Layout(id), true);
        self.layouts.model.touch(Workspace::Layout(id));
    }

    /// Call when a window first has something drawn, after the window rules have had their
    /// say on it. One that's on screen fades in from here. A new window of the desktop's that
    /// opened with a layout up brings the desktop up now, as a new window in a layout brings
    /// that layout up.
    pub fn window_appeared(&mut self, window: &Window) {
        if shown(window).awaited.replace(false) && self.is_on_screen(window) {
            self.fade_in(window, Instant::now());
            self.queue_redraw();
        }
        let model = &self.layouts.model;
        let waiting = model.role(window) == Role::Desktop && !model.is_minimized(window);
        if waiting && !self.is_on_screen(window) {
            self.reveal_window(window);
        }
    }

    /// Has `window` be a full screen view, with a layout to itself, as a window rule asks. One
    /// that was the desktop's or in another layout by then, because it took its title late,
    /// gives that up.
    pub fn show_as_view(&mut self, window: &Window) {
        if !self.layouts.model.becomes_view(window) {
            return;
        }
        self.evict(window);
        let screen = self.output_at(self.pointer_location()).cloned();
        let model = &mut self.layouts.model;
        let id = model.open_layout(window, Kind::View, screen);
        self.bring_up_new_layout(window, id, Kind::View);
    }

    /// Shows a new window that no layout puts in its place, if it belongs on screen now.
    fn open_floating(&mut self, window: &Window) {
        let location = self.next_window_location();
        if self.belongs_on_screen(window) {
            self.map_window(window, location, true);
            let model = &self.layouts.model;
            let on_top = model.is_on_top_in(window, model.current());
            self.set_always_on_top(window, on_top);
            self.focus_window(window, SERIAL_COUNTER.next_serial());
        } else {
            start_hidden(window, location);
        }
        self.queue_redraw();
    }

    /// Whether `window` is a managed one, which goes in managed layouts: its app ID is the
    /// one that says so, or a window rule does. Everything else is the desktop's, the same
    /// program's other windows included. Only terminals are managed for now, so a managed
    /// window is sized and placed as one.
    fn is_managed(&self, window: &Window) -> bool {
        self.window_properties_of(window).managed
    }

    /// What `window` asks of its layout, title bar included. The size it would like is what a
    /// window rule's `preferred-size` gives it, or else a size for the kind of window it is,
    /// and the least it should be is what a rule's `minimum-width` and `minimum-height` give.
    fn wanted(&self, window: &Window) -> Wanted {
        let properties = self.window_properties_of(window);
        let size = properties
            .preferred_size
            .unwrap_or(if properties.managed {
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
        self.layouts.model.role(window) == Role::Tiled && self.belongs_on_screen(window)
    }

    /// Whether `window` should be on screen with the layout that's up. The window switcher
    /// has a minimized window on screen while it's the one chosen, to look at.
    fn belongs_on_screen(&self, window: &Window) -> bool {
        self.layouts.model.belongs_on_screen(
            window,
            |window| self.parent_of(window),
            |window| self.switcher_has_chosen(window),
        )
    }

    /// The window that `window` goes with: itself, or for a dialog, the window at the top of
    /// its line of parents.
    fn root_of(&self, window: &Window) -> Window {
        let model = &self.layouts.model;
        model.root_of(window, |window| self.parent_of(window))
    }

    /// The layout to look for `window` in: the one that's up if it shows there, as a guest
    /// even, since that's where the user has it in front of them, and otherwise the one it
    /// lives in. A dialog goes by the window it belongs to.
    pub fn layout_showing(&self, window: &Window) -> Option<LayoutId> {
        let model = &self.layouts.model;
        model.layout_showing(window, |window| self.parent_of(window))
    }

    /// Where the windows the current layout puts in place go, each with its frame, in the
    /// order they'd be stacked from the bottom if they overlapped.
    fn arrangement(&self) -> Vec<(Window, Rectangle<i32, Logical>)> {
        let current = self.layouts.model.current_layout();
        current.map_or_else(Vec::new, |layout| self.arrangement_of(layout))
    }

    /// The screen `layout`'s windows go on: the one it was made on while that's there, and
    /// otherwise the one the pointer is on.
    fn output_of<'a>(&'a self, layout: &'a Layout) -> Option<&'a Output> {
        let made_on = layout.screen();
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
        if layout.kind() == Kind::View {
            return vec![(layout.primary().clone(), area)];
        }
        let margin = self.config.window_margin;
        let room = inset_for_moves(area, margin);

        let columns = layout.columns(|window| self.is_managed(window));
        let (mains, subs) = (columns.mains, columns.subs);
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
            let target = titlebar::contents_of(frame, titlebar::height(&window));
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
        let all: Vec<Window> = self.layouts.windows().cloned().collect();
        let current = self.layouts.model.current();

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
        let layout = self.layouts.model.current_layout();
        let is_view = layout.is_some_and(|layout| layout.kind() == Kind::View);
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
                    let hidden_at = shown(&window).hidden_at.get();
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
            let role = self.layouts.model.role(window);
            let floats = matches!(role, Role::Child | Role::Everywhere | Role::Desktop);
            if !floats || self.is_on_screen(window) || !self.belongs_on_screen(window) {
                continue;
            }
            let hidden_at = shown(window).hidden_at.get();
            let location = hidden_at.unwrap_or_else(|| self.next_window_location());
            self.map_window(window, location, false);
            let output = self.output_of_window(window);
            let area = output.map_or_else(Rectangle::default, |output| self.usable_area(output));
            if crate::wm::snap::is_maximized(window) && self.maximize_margin(window, output) == 0 {
                self.set_bounds_to_all_of(window, area);
            } else {
                self.set_bounds(window, area);
            }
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
            let on_top = self.layouts.model.is_on_top_in(window, current);
            crate::wm::stack::set_on_top_quietly(window, on_top);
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
        if self.is_switching() {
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
        if target == self.layouts.model.current() {
            return false;
        }
        let pointer = self.pointer();
        if pointer.is_grabbed() && !force {
            return false;
        }

        let stack: Vec<Window> = self.space.elements().cloned().collect();
        let model = &mut self.layouts.model;
        let had = model.switch_to(target, stack, launch::since_boot());
        self.sync_screen(Some(had));
        // The task bar comes up with the desktop, which leaves less room for the windows
        // that are on screen whatever is up.
        if target == Workspace::Desktop {
            let staying: Vec<Window> = self.space.elements().cloned().collect();
            for window in &staying {
                let role = self.layouts.model.role(window);
                if matches!(role, Role::Child | Role::Everywhere) {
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
        if self.desktop_is_up() {
            self.sync_screen(None);
        }
    }

    /// What's up.
    pub fn workspace_up(&self) -> Workspace {
        self.layouts.model.current()
    }

    /// Whether the desktop is what's up, and so whether its task bar is on screen.
    pub fn desktop_is_up(&self) -> bool {
        self.layouts.model.current() == Workspace::Desktop
    }

    /// Where `window` lives: on the desktop or in a layout. A dialog goes by the window it
    /// belongs to. A window that's shown whatever is up lives nowhere.
    pub fn home_of_window(&self, window: &Window) -> Option<Workspace> {
        let model = &self.layouts.model;
        model.home_of_window(window, |window| self.parent_of(window))
    }

    /// Has the screen show `target` for the window switcher (`crate::ui::switcher`) to show a
    /// window in. Nothing is focused, and it doesn't count as used until
    /// `settle_on_workspace` says so. Returns whether something else came up.
    pub fn preview_workspace(&mut self, target: Workspace) -> bool {
        if !self.layouts.model.has(target) {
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
        let model = &mut self.layouts.model;
        model.touch(model.current());
    }

    /// Brings `workspace` up, as what's in use from now on.
    fn go_to(&mut self, workspace: Workspace) {
        if !self.layouts.model.has(workspace) {
            return;
        }
        self.layouts.model.end_cycle();
        if self.show_workspace(workspace, false) {
            self.layouts.model.touch(workspace);
        }
    }

    /// Super+1 and so on: brings up whatever has that number, counting from 0, if anything
    /// has. The desktop is the first, and the layouts follow in the order they were made.
    pub fn go_to_numbered(&mut self, index: usize) {
        if let Some(workspace) = self.layouts.model.numbered(index) {
            self.go_to(workspace);
        }
    }

    /// Whether Super and that number would bring up something other than what's up. A client
    /// that inhibits custco's shortcuts gets the key when it wouldn't.
    pub fn goes_elsewhere(&self, index: usize) -> bool {
        self.layouts.model.numbered_elsewhere(index).is_some()
    }

    /// Super+Tab: brings up what was up before this, and with Super still held, what was up
    /// before that, and so on round the desktop and the layouts. Shift goes the other way.
    pub fn cycle_layouts(&mut self, backwards: bool) {
        let started = self.layouts.model.begin_cycle();
        let Some(cycle) = self.layouts.model.cycle() else {
            return;
        };
        let now = Instant::now();
        if started {
            self.layouts.slide = Slide {
                from: cycle.index() as f64,
                at: now,
            };
        }
        let slid = self.layouts.slide.position(cycle.index(), now);
        let (index, target) = cycle.next(backwards);
        if self.show_workspace(target, false) {
            self.layouts.model.cycle_to(index);
            self.layouts.slide = Slide {
                from: slid,
                at: now,
            };
        }
        // The switcher is over whatever the pointer was on.
        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    pub fn is_cycling_layouts(&self) -> bool {
        self.layouts.model.cycle().is_some()
    }

    /// Letting go of Super: what Super+Tab got to is what's in use now.
    pub fn finish_layout_cycle(&mut self) {
        if self.layouts.model.end_cycle().is_none() {
            return;
        }
        self.settle_on_workspace();
        // The switcher has gone from over the pointer.
        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    /// Escape while Super+Tab is going through the layouts: goes back to what was up when it
    /// started.
    pub fn cancel_layout_cycle(&mut self) {
        let Some(cycle) = self.layouts.model.end_cycle() else {
            return;
        };
        if self.layouts.model.has(cycle.origin()) {
            self.show_workspace(cycle.origin(), false);
        }
        self.settle_on_workspace();
        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    /// A click on the layout switcher: on the card this far along, what the card is for is
    /// what's in use now, as letting go of Super with it chosen would make it. Anywhere else
    /// on the switcher it does nothing.
    pub fn click_layout_switcher(&mut self, card: Option<usize>) {
        let cycle = self.layouts.model.cycle();
        let Some(target) = cycle.and_then(|cycle| cycle.order().get(card?).copied()) else {
            return;
        };
        self.show_workspace(target, false);
        self.finish_layout_cycle();
    }

    /// The part of the layout switcher at `pos`, if the switcher is up and is there.
    pub fn layout_switcher_under(&self, pos: Point<f64, Logical>) -> Option<layout_switcher::Part> {
        let cycle = self.layouts.model.cycle()?;
        // Every output shows the switcher.
        let geometry = self.output_geometry_at(pos)?;
        let position = self.layouts.slide.position(cycle.index(), Instant::now());
        let pos = pos - geometry.loc.to_f64();
        layout_switcher::part_at(geometry.size, cycle.order().len(), position, pos)
    }

    /// What the layout switcher shows at `now`, while Super+Tab is going through the desktop
    /// and the layouts: each one with where its windows are.
    pub fn layout_switcher_view(&self, now: Instant) -> Option<LayoutSwitcherView> {
        let cycle = self.layouts.model.cycle()?;
        let card = |workspace: &Workspace| {
            let Workspace::Layout(id) = *workspace else {
                return self.desktop_card();
            };
            let layout = self.layouts.model.layout(id)?;
            let screen = self.space.output_geometry(self.output_of(layout)?)?;
            let properties = self.window_properties_of(layout.primary());
            let title = identity::toplevel_names(layout.primary()).0;
            Some(Card {
                workspace: *workspace,
                window: Some(layout.primary().clone()),
                title: properties.title_in_layout_list(&title),
                name: properties.layout_name,
                icon: properties.icon,
                screen,
                windows: self.arrangement_of(layout),
            })
        };
        Some(LayoutSwitcherView {
            cards: cycle.order().iter().filter_map(card).collect(),
            cursor: cycle.index(),
            position: self.layouts.slide.position(cycle.index(), now),
        })
    }

    /// The desktop's card in the layout switcher, with its windows where they are, or were
    /// when it was last up.
    fn desktop_card(&self) -> Option<Card> {
        let screen = self.output_geometry_at(self.pointer_location())?;
        let title = match self.layouts.model.desktop().len() {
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
        let model = &self.layouts.model;
        let stack: Vec<Window> = if self.desktop_is_up() {
            self.space.elements().cloned().collect()
        } else {
            model.desktop_stack().to_vec()
        };
        let frame = |window: &Window| {
            let on_screen = self.space.element_location(window);
            let location = on_screen.or_else(|| shown(window).hidden_at.get())?;
            let frame = titlebar::framed(window, Rectangle::new(location, window.geometry().size));
            Some((window.clone(), frame))
        };
        let windows = stack.iter();
        let windows = windows.filter(|w| model.role(w) == Role::Desktop && !model.is_minimized(w));
        windows.filter_map(frame).collect()
    }

    /// Takes `window` out of the desktop and every layout. A layout it was the primary window
    /// of gets the first of its sub windows as its primary instead, and with none, goes. If
    /// that was the layout that's up, what was up before it comes up.
    fn evict(&mut self, window: &Window) {
        let next = self.layouts.model.evict(window);
        self.show_without(window, next);
    }

    /// Makes the screen what it is now that `window` has been taken out of where it lived.
    /// `next` is what's to come up, when that left nothing of the layout that was up.
    fn show_without(&mut self, window: &Window, next: Option<Workspace>) {
        shown(window).view.set(false);
        match next {
            Some(next) => {
                self.show_workspace(next, true);
                self.layouts.model.touch(next);
            }
            None => self.sync_screen(None),
        }
    }

    /// Call for a window that has closed.
    pub fn forget_in_layouts(&mut self, window: &Window) {
        self.layouts.leaving.retain(|l| l.window != *window);
        let next = self.layouts.model.forget(window);
        self.show_without(window, next);
    }

    /// Has `window` shown whatever is up and always on top, as a window rule asks. One that
    /// was the desktop's or had a layout by then, because it took its title late, gives that
    /// up.
    pub fn show_everywhere_on_top(&mut self, window: &Window) {
        if self.layouts.model.put_on_top_everywhere(window) {
            self.evict(window);
        }
        if self.is_on_screen(window) {
            self.set_always_on_top(window, true);
        }
    }

    /// Makes `window` always on top where it is now, on the desktop or in the layout that's
    /// up, if it isn't there, and not if it is. Everywhere else keeps it as it has it.
    pub fn toggle_always_on_top(&mut self, window: &Window) {
        let on_top = self.layouts.model.toggle_on_top(window);
        self.set_always_on_top(window, on_top);
    }

    pub fn is_on_screen(&self, window: &Window) -> bool {
        self.space.element_location(window).is_some()
    }

    /// Where `window` is, or for one that's off screen, where it was when it went.
    pub fn whereabouts(&self, window: &Window) -> Option<Point<i32, Logical>> {
        let on_screen = self.space.element_location(window);
        on_screen.or_else(|| shown(window).hidden_at.get())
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
        claim::change(window, Claim::drop_drag);
        transition::cancel(window);
        self.space.unmap_elem(window);
        window.set_activated(false);
        send_changes(window);
        shown(window).hidden_at.set(Some(location));
        fade_to(window, 0.0, now);
        let leaving = &mut self.layouts.leaving;
        leaving.retain(|leaving| leaving.window != *window);
        leaving.push(Leaving {
            window: window.clone(),
            location: drawn_at,
        });
    }

    /// Has `window`, which has just come on screen, fade in. A new window that has nothing
    /// drawn yet waits until it has.
    fn fade_in(&mut self, window: &Window, now: Instant) {
        self.layouts
            .leaving
            .retain(|leaving| leaving.window != *window);
        if !shown(window).awaited.get() {
            fade_to(window, 1.0, now);
        }
    }

    /// Brings `window` to the front, wherever it is: straight away if it's on screen, and
    /// otherwise by bringing up the desktop or the layout it lives in, or for a dialog, where
    /// its parent does. A minimized window comes back.
    pub fn reveal_window(&mut self, window: &Window) {
        let root = self.root_of(window);
        // Whether or not the window switcher had it on screen to look at.
        self.layouts.model.unminimize(&root);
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
        if !self.layouts.model.minimize(window) {
            return false;
        }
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

    /// Every window there is to go to, in the order they opened, each with the layouts that
    /// show it, the most recently up first. A window that no layout places has none.
    pub fn findable_windows(&self) -> Vec<(Window, Vec<Place>)> {
        self.known_windows()
            .map(|window| (window.clone(), self.layouts.model.places_of(window)))
            .collect()
    }

    /// Every window that has got as far as being shown somewhere, in the order they opened,
    /// whether it's on screen now or not.
    pub fn known_windows(&self) -> impl Iterator<Item = &Window> {
        let windows = self.layouts.model.admitted();
        windows.filter(|window| window.alive())
    }

    /// Brings `window` to the front in `layout`, bringing that layout up if it isn't. When
    /// the layout no longer shows it, or none is named, it's brought to the front wherever
    /// it is.
    pub fn show_window_in(&mut self, window: &Window, layout: Option<LayoutId>) {
        let layout = layout.and_then(|id| self.layouts.model.layout(id));
        match layout.filter(|layout| layout.shows(window)).map(Layout::id) {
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
        window.alive() && self.layouts.model.can_summon(window)
    }

    /// Has the layout that's up show `window` as well, beside what it has, and focuses it. It
    /// goes on living in its own layout. When it can't be summoned here, it's brought to the
    /// front where it lives instead.
    pub fn summon(&mut self, window: &Window) {
        if !self.can_summon(window) {
            self.reveal_window(window);
            return;
        }
        self.layouts.model.summon(window);
        self.sync_screen(None);
        self.focus_window(window, SERIAL_COUNTER.next_serial());
    }

    /// Sends `window` back from the layout that's up, if it's only a guest there. Returns
    /// whether it was. A window in the layout it lives in stays.
    pub fn dismiss(&mut self, window: &Window) -> bool {
        if !self.layouts.model.dismiss(window) {
            return false;
        }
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
        if self.layouts.model.move_on_desktop(window, index) {
            self.queue_redraw();
        }
    }

    /// A click on a window's button in the task bar: a minimized window comes back, the
    /// window in use is minimized, and any other comes to the front.
    pub fn click_task(&mut self, window: &Window) {
        if self.layouts.is_minimized(window) || !self.is_in_use(window) {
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
            let title = identity::toplevel_names(window).0;
            let mut on_screen = self.space.elements();
            let attention = attention::wanted_by(window)
                || on_screen
                    .any(|other| attention::wanted_by(other) && self.root_of(other) == *window);
            BarEntry {
                title: properties.title_in_layout_list(&title),
                name: properties.layout_name,
                icon: properties.icon,
                window: window.clone(),
                minimized: self.layouts.is_minimized(window),
                in_use: self.is_in_use(window),
                attention,
            }
        };
        Some(BarView {
            entries: self.layouts.model.desktop().iter().map(entry).collect(),
            colors: (&self.config.layout_bar).into(),
        })
    }

    /// The number that brings up where `window` lives, counting from 1: the desktop's, or
    /// its layout's.
    pub fn home_number(&self, window: &Window) -> Option<usize> {
        self.layouts.model.home_number(window)
    }

    /// Call each frame: forgets the windows that have finished fading out.
    pub fn layouts_tick(&mut self, now: Instant) {
        self.layouts.leaving.retain(|leaving| {
            let ramp = shown(&leaving.window).opacity.get();
            let fading = ramp.is_some_and(|ramp| !ramp.is_done(now));
            fading && leaving.window.alive()
        });
    }

    /// Whether any window is still fading in or out.
    pub fn layouts_animating(&self, now: Instant) -> bool {
        !self.layouts.leaving.is_empty()
            || self.space.elements().any(|window| {
                let ramp = shown(window).opacity.get();
                ramp.is_some_and(|ramp| !ramp.is_done(now))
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

    /// How far out of place each window is drawn at `now`, from 0 to 1, leaving out the ones
    /// that are in place, which is all of them but the ones zooming in as they appear. A
    /// window that went off screen before it got there is still on its way as it fades out.
    pub fn window_zooms(&self, now: Instant) -> Vec<(Window, f32)> {
        let leaving = self.layouts.leaving.iter().map(|leaving| &leaving.window);
        self.space
            .elements()
            .chain(leaving)
            .map(|window| (window.clone(), adrift(window, now)))
            .filter(|(_, adrift)| *adrift > 0.0)
            .collect()
    }

    /// The windows fading out after going off screen, each with where it's drawn, how opaque
    /// it is at `now`, and whether it is leaving the desktop workspace (where windows carry drop
    /// shadows).
    pub fn leaving_windows(&self, now: Instant) -> Vec<(Window, Point<i32, Logical>, f32, bool)> {
        self.layouts
            .leaving
            .iter()
            .filter(|leaving| leaving.window.alive())
            .map(|leaving| {
                let opacity = opacity(&leaving.window, now);
                let shadow = self.home_of_window(&leaving.window) == Some(Workspace::Desktop);
                (leaving.window.clone(), leaving.location, opacity, shadow)
            })
            .collect()
    }
}

/// Sends `window`'s client whatever it hasn't been told yet, if there's anything, once it has
/// had its first configure.
fn send_changes(window: &Window) {
    if let Some(toplevel) = window.toplevel() {
        send_pending(toplevel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fade_runs_from_one_opacity_to_the_other() {
        let start = Instant::now();
        let ramp = Ramp {
            from: 0.0,
            to: 1.0,
            since: start,
            adrift: 0.0,
        };
        assert_eq!(ramp.at(start), 0.0);
        assert!((ramp.at(start + FADE / 2) - 0.5).abs() < 1e-5);
        assert_eq!(ramp.at(start + FADE), 1.0);
        assert!(!ramp.is_done(start + FADE / 2));
        assert!(ramp.is_done(start + FADE));
    }

    #[test]
    fn a_window_settles_into_place_as_its_fade_runs() {
        let start = Instant::now();
        let ramp = Ramp {
            from: 0.0,
            to: 1.0,
            since: start,
            adrift: 1.0,
        };
        assert_eq!(ramp.adrift_at(start), 1.0);
        assert!((ramp.adrift_at(start + FADE / 2) - 0.5).abs() < 1e-5);
        assert_eq!(ramp.adrift_at(start + FADE), 0.0);
        // One that's part of the way there settles from where it is, fading out or in.
        let leaving = Ramp {
            from: 0.6,
            to: 0.0,
            since: start,
            adrift: 0.4,
        };
        assert_eq!(leaving.adrift_at(start), 0.4);
        assert_eq!(leaving.adrift_at(start + FADE), 0.0);
    }
}
