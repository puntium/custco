//! Layouts, which stand where workspaces do on other desktops. A prototype.
//!
//! Every window is in every layout, and in most layouts most windows aren't shown. A window
//! has its own place in each layout it's shown in: where it is, how it's snapped, where it
//! comes in the stack, and whether it's always on top. Switching layouts takes the windows the new one doesn't show off the
//! screen, puts the ones it does show where it has them, and glides the ones both show from
//! one place to the other.
//!
//! A new window is shown in one layout and no other: the one that was up when the command
//! behind it was started, which isn't always the one that's up by the time it opens. The task bar (`crate::taskbar`)
//! is the way to show a window in more layouts. Minimizing a window takes it out of the
//! current one, and so does the task bar.
//!
//! A window that no layout is showing right now is out of the `Space`, so it
//! isn't drawn, can't be clicked and gets no frame callbacks. `Layouts::windows` has
//! every window there is, on screen or off.

use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};

use smithay::{
    desktop::Window,
    utils::{IsAlive, Logical, Point, SERIAL_COUNTER},
};

use crate::{
    backend::is_activated,
    fullscreen, launch,
    snap::Kept,
    state::State,
    taskbar::{BarPart, Entry, TaskbarView},
    transition,
};

/// The most layouts there can be, which is one for each of Super+1 to Super+9.
pub const COUNT: usize = 9;
/// How many layouts there are to start with. The task bar's + adds more.
const AT_START: usize = 4;

/// How long a window takes to fade in as its layout comes up, or out as it goes.
const FADE: Duration = Duration::from_millis(180);

/// How long a command can take to show a window and still have it open in the layout that was
/// up when the command started. Past this the process is taken for something that was running
/// anyway, like a daemon, and its window is taken for something the user has just asked for.
const SLOWEST_LAUNCH: Duration = Duration::from_secs(5 * 60);

/// What a layout has of a window.
#[derive(Clone, Copy, Default)]
struct Spot {
    /// Whether the layout shows the window.
    shown: bool,
    /// Where the window was when the layout last showed it.
    kept: Option<Kept>,
    /// When the window was last used with this layout up.
    used: Option<Instant>,
    /// Whether the window is always on top while this layout is up.
    on_top: bool,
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
    spots: RefCell<[Spot; COUNT]>,
    /// Where the window was when it last went off screen.
    hidden_at: Cell<Option<Point<i32, Logical>>>,
    /// Fading in or out. A window that never has is fully opaque.
    opacity: Cell<Option<Ramp>>,
}

fn in_layouts(window: &Window) -> &InLayouts {
    window.user_data().get_or_insert(InLayouts::default)
}

fn spot(window: &Window, layout: usize) -> Spot {
    in_layouts(window).spots.borrow()[layout]
}

fn with_spot<T>(window: &Window, layout: usize, change: impl FnOnce(&mut Spot) -> T) -> T {
    change(&mut in_layouts(window).spots.borrow_mut()[layout])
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

/// The layout that shows `window` in which it was most recently used, if any layout shows it.
/// Between layouts it was never used in, the lowest numbered.
fn home_layout(window: &Window) -> Option<usize> {
    let spots = in_layouts(window).spots.borrow();
    (0..COUNT)
        .rev()
        .filter(|&layout| spots[layout].shown)
        .max_by_key(|&layout| spots[layout].used)
}

/// A window that's fading out where it was, having gone off screen.
struct Leaving {
    window: Window,
    location: Point<i32, Logical>,
}

/// Super+Tab going through the layouts, while Super is held.
struct Cycle {
    /// The layouts as they were ordered when it started, most recently used first.
    order: Vec<usize>,
    index: usize,
}

pub struct Layouts {
    /// How many layouts there are so far.
    count: usize,
    /// The layout that's up.
    current: usize,
    /// The layouts that have been up, most recently first.
    recent: Vec<usize>,
    /// Every window, in the order they opened.
    windows: Vec<Window>,
    /// Each layout's windows from bottom to top, as they were when it was last up.
    stacks: [Vec<Window>; COUNT],
    leaving: Vec<Leaving>,
    cycle: Option<Cycle>,
    /// Each layout that has been up and when it came up, as a time since boot, oldest first.
    history: Vec<(Duration, usize)>,
}

impl Layouts {
    pub fn new() -> Self {
        Self {
            count: AT_START,
            current: 0,
            recent: vec![0],
            windows: Vec::new(),
            stacks: Default::default(),
            leaving: Vec::new(),
            cycle: None,
            history: vec![(Duration::ZERO, 0)],
        }
    }

    /// Every window there is, shown or not, in the order they opened.
    pub fn windows(&self) -> &[Window] {
        &self.windows
    }

    fn touch(&mut self, layout: usize) {
        self.recent.retain(|other| *other != layout);
        self.recent.insert(0, layout);
    }

    /// The layout that was up at `when`, a time since boot.
    fn up_at(&self, when: Duration) -> usize {
        let later = self.history.partition_point(|(since, _)| *since <= when);
        self.history[later.saturating_sub(1)].1
    }

    fn shows_any(&self, layout: usize) -> bool {
        self.windows.iter().any(|window| spot(window, layout).shown)
    }
}

impl State {
    /// The layout a new window should open in. `pid` is the process of the client it belongs
    /// to, and `first` is whether it's that client's first window.
    ///
    /// That's the layout that was up when the command behind the window was started, so that
    /// a program that's slow to start opens where it was asked for, wherever the user has
    /// gone since. A client that has had a window before is opening this one because of
    /// something that happened just now, and so is a process that has been running a long
    /// while, and those open in the layout that's up.
    pub fn layout_for_new_window(&self, pid: Option<i32>, first: bool) -> usize {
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

    /// Call for a new window, which `layout` shows and the others don't. It opens at
    /// `location`, focused, if that's the layout that's up. Otherwise it stays off screen
    /// until that layout comes up, and is left out of the focus until then.
    pub fn open_in_layout(
        &mut self,
        window: &Window,
        layout: usize,
        location: Point<i32, Logical>,
    ) {
        self.layouts.windows.push(window.clone());
        with_spot(window, layout, |spot| spot.shown = true);
        if layout == self.layouts.current {
            self.map_window(window, location, true);
            self.focus_window(window, SERIAL_COUNTER.next_serial());
        } else {
            let hidden = in_layouts(window);
            hidden.hidden_at.set(Some(location));
            // So that it fades in when its layout comes up, like the windows around it.
            hidden.opacity.set(Some(Ramp {
                from: 0.0,
                to: 0.0,
                since: Instant::now(),
            }));
            self.queue_redraw();
        }
    }

    /// Where `window` will be when it's next on screen, for one that's off it.
    pub fn hidden_location(&self, window: &Window) -> Option<Point<i32, Logical>> {
        in_layouts(window).hidden_at.get()
    }

    /// Call for a window that has closed.
    pub fn forget_in_layouts(&mut self, window: &Window) {
        let layouts = &mut self.layouts;
        layouts.windows.retain(|other| other != window);
        layouts.leaving.retain(|leaving| leaving.window != *window);
        for stack in &mut layouts.stacks {
            stack.retain(|other| other != window);
        }
    }

    /// Makes `window` always on top in the current layout if it isn't there, and not if it
    /// is. The other layouts keep it as they have it.
    pub fn toggle_always_on_top(&mut self, window: &Window) {
        let on_top = with_spot(window, self.layouts.current, |spot| {
            spot.on_top = !spot.on_top;
            spot.on_top
        });
        self.set_always_on_top(window, on_top);
    }

    /// Makes `window` always on top in every layout, as a window rule does.
    pub fn set_always_on_top_everywhere(&mut self, window: &Window) {
        for spot in in_layouts(window).spots.borrow_mut().iter_mut() {
            spot.on_top = true;
        }
        self.set_always_on_top(window, true);
    }

    /// Call when `window` is focused, which is what using it in the current layout means.
    /// Layouts that Super+Tab is only passing through don't count.
    pub fn note_used_in_layout(&self, window: &Window) {
        if self.layouts.cycle.is_none() {
            with_spot(window, self.layouts.current, |spot| {
                spot.used = Some(Instant::now());
            });
        }
    }

    pub fn is_on_screen(&self, window: &Window) -> bool {
        self.space.element_location(window).is_some()
    }

    /// Super+1 and so on: brings `layout` up, if there is such a layout yet.
    pub fn go_to_layout(&mut self, layout: usize) {
        if layout >= self.layouts.count {
            return;
        }
        self.layouts.cycle = None;
        if self.switch_layout(layout) {
            self.layouts.touch(layout);
        }
    }

    /// The task bar's +: makes a new layout, which shows nothing yet, and brings it up.
    pub fn add_layout(&mut self) {
        if self.layouts.count < COUNT {
            self.layouts.count += 1;
            self.go_to_layout(self.layouts.count - 1);
            self.queue_redraw();
        }
    }

    /// Super+Tab: brings up the layout that was up before this one, and with Super still held,
    /// the one before that, and so on round. Shift goes the other way. Layouts that show
    /// nothing are passed over.
    pub fn cycle_layouts(&mut self, backwards: bool) {
        if self.layouts.cycle.is_none() {
            let current = self.layouts.current;
            let order: Vec<usize> = self
                .layouts
                .recent
                .iter()
                .copied()
                .filter(|&layout| layout == current || self.layouts.shows_any(layout))
                .collect();
            if order.len() < 2 {
                return;
            }
            let index = order.iter().position(|&layout| layout == current);
            self.layouts.cycle = Some(Cycle {
                order,
                index: index.unwrap_or(0),
            });
        }
        let Some(cycle) = &self.layouts.cycle else {
            return;
        };
        let len = cycle.order.len() as isize;
        let step = if backwards { -1 } else { 1 };
        let index = (cycle.index as isize + step).rem_euclid(len) as usize;
        let target = cycle.order[index];
        if self.switch_layout(target) {
            if let Some(cycle) = &mut self.layouts.cycle {
                cycle.index = index;
            }
        }
    }

    pub fn is_cycling_layouts(&self) -> bool {
        self.layouts.cycle.is_some()
    }

    /// Letting go of Super: the layout that Super+Tab got to is the one in use now.
    pub fn finish_layout_cycle(&mut self) {
        if self.layouts.cycle.take().is_none() {
            return;
        }
        self.layouts.touch(self.layouts.current);
        if let Some(window) = self.topmost_window() {
            self.note_used_in_layout(&window);
        }
    }

    /// Takes the current layout down and brings `target` up. Returns whether it did, which it
    /// doesn't in the middle of a drag.
    fn switch_layout(&mut self, target: usize) -> bool {
        if target >= COUNT || target == self.layouts.current {
            return false;
        }
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if pointer.is_grabbed() {
            return false;
        }
        self.cancel_switch();
        let now = Instant::now();

        // What the layout on its way out has of the windows on screen.
        let from = self.layouts.current;
        let stack: Vec<Window> = self.space.elements().cloned().collect();
        for window in &stack {
            self.keep_spot(window, from);
        }
        self.layouts.stacks[from] = stack.clone();
        self.layouts.current = target;
        self.layouts.history.push((launch::since_boot(), target));

        for window in &stack {
            if !spot(window, target).shown {
                self.take_off_screen(window, now);
            }
        }
        let arriving: Vec<Window> = self
            .layouts
            .windows
            .iter()
            .filter(|window| spot(window, target).shown)
            .cloned()
            .collect();
        for window in &arriving {
            self.put_in_spot(window, target, now);
        }

        // Placing a window raises it, so the stack is put right last: the way this layout had
        // it, with anything it hasn't had on screen before on top.
        let had = &self.layouts.stacks[target];
        let mut order: Vec<Window> = had
            .iter()
            .filter(|window| arriving.contains(window))
            .cloned()
            .collect();
        let new: Vec<Window> = arriving
            .iter()
            .filter(|window| !order.contains(window))
            .cloned()
            .collect();
        order.extend(new);
        self.restore_stack(&order);

        self.focus_topmost_window(SERIAL_COUNTER.next_serial());
        self.refresh_pointer_focus();
        self.queue_redraw();
        true
    }

    /// Has `layout` keep where `window` is now, if it's on screen.
    fn keep_spot(&self, window: &Window, layout: usize) {
        if let Some(kept) = self.kept(window) {
            with_spot(window, layout, |spot| spot.kept = Some(kept));
        }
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

    /// Puts `window` where `layout` has it, always on top if that's how the layout has it:
    /// gliding there if it's on screen already, and fading in there if it isn't.
    fn put_in_spot(&mut self, window: &Window, layout: usize, now: Instant) {
        self.set_always_on_top(window, spot(window, layout).on_top);
        let on_screen = self.is_on_screen(window);
        let hidden_at = in_layouts(window).hidden_at.get();

        // A fullscreen window is fullscreen whatever the layout, on the screen it was on.
        if fullscreen::is_fullscreen(window) {
            if !on_screen {
                self.map_window(window, hidden_at.unwrap_or_default(), false);
                self.refit_fullscreen(window);
                self.fade_in(window, now);
            }
            return;
        }

        match (on_screen, spot(window, layout).kept) {
            (true, Some(kept)) => {
                if self.kept(window) != Some(kept) {
                    self.glide(window, |state| state.put_back(window, kept));
                }
            }
            (true, None) => {}
            (false, Some(kept)) => {
                self.put_back(window, kept);
                self.fade_in(window, now);
            }
            (false, None) => {
                let location = hidden_at.unwrap_or_else(|| self.next_window_location());
                self.map_window(window, location, false);
                self.fit_window(window);
                self.fade_in(window, now);
            }
        }
    }

    fn fade_in(&mut self, window: &Window, now: Instant) {
        self.layouts
            .leaving
            .retain(|leaving| leaving.window != *window);
        fade_to(window, 1.0, now);
    }

    /// Brings `window` to the front, wherever it is: straight away if it's on screen, and
    /// otherwise by bringing up the layout it was most recently used in. A window that no layout shows joins the current one.
    pub fn reveal_window(&mut self, window: &Window) {
        if self.is_on_screen(window) {
            self.focus_window(window, SERIAL_COUNTER.next_serial());
        } else if let Some(layout) = home_layout(window) {
            self.go_to_layout(layout);
            if self.is_on_screen(window) {
                self.focus_window(window, SERIAL_COUNTER.next_serial());
            }
        } else {
            self.add_to_current_layout(window);
        }
    }

    /// Has the current layout show `window`, which comes up focused. It goes where this layout
    /// last had it, or failing that where it is in the layout it was most recently used in.
    pub fn add_to_current_layout(&mut self, window: &Window) {
        let current = self.layouts.current;
        if !self.is_on_screen(window) {
            let elsewhere = {
                let spots = in_layouts(window).spots.borrow();
                let mut others: Vec<&Spot> = spots.iter().filter(|s| s.kept.is_some()).collect();
                others.sort_by_key(|spot| spot.used);
                others.last().and_then(|spot| spot.kept)
            };
            with_spot(window, current, |spot| {
                spot.shown = true;
                spot.kept = spot.kept.or(elsewhere);
            });
            self.put_in_spot(window, current, Instant::now());
        }
        self.focus_window(window, SERIAL_COUNTER.next_serial());
        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    /// Has the current layout stop showing `window`, keeping where it was in case it's shown
    /// here again.
    pub fn remove_from_current_layout(&mut self, window: &Window) {
        if !self.is_on_screen(window) {
            return;
        }
        let current = self.layouts.current;
        self.keep_spot(window, current);
        with_spot(window, current, |spot| spot.shown = false);

        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        let focused = keyboard.current_focus().is_some_and(|surface| {
            window
                .toplevel()
                .is_some_and(|toplevel| *toplevel.wl_surface() == surface)
        });
        self.take_off_screen(window, Instant::now());
        if focused {
            self.focus_topmost_window(SERIAL_COUNTER.next_serial());
        }
        self.refresh_pointer_focus();
        self.queue_redraw();
    }

    /// A click on the task bar. On a window's entry it brings the window to the front, by
    /// bringing up another layout if this one doesn't show it. With Super held it changes what
    /// this layout shows instead: a window it shows is taken out of it, and one it doesn't is
    /// put in it.
    pub fn click_taskbar(&mut self, part: BarPart, with_super: bool) {
        match part {
            BarPart::Layout(layout) => self.go_to_layout(layout),
            BarPart::NewLayout => self.add_layout(),
            BarPart::Entry(index) => {
                let Some(entry) = self.taskbar_view().entries.into_iter().nth(index) else {
                    return;
                };
                match (entry.here, with_super) {
                    (true, false) | (false, false) => self.reveal_window(&entry.window),
                    (true, true) => self.remove_from_current_layout(&entry.window),
                    (false, true) => self.add_to_current_layout(&entry.window),
                }
            }
            BarPart::Bar => {}
        }
    }

    /// What the task bar shows: the windows on screen first, then all the others, each lot in
    /// the order they opened.
    pub fn taskbar_view(&self) -> TaskbarView {
        let entry = |window: &Window, here: bool| Entry {
            window: window.clone(),
            here,
            focused: here && is_activated(window),
            home: home_layout(window),
        };
        let windows = &self.layouts.windows;
        let here = windows.iter().filter(|window| self.is_on_screen(window));
        let others = windows.iter().filter(|window| !self.is_on_screen(window));
        let layouts = 0..self.layouts.count;
        let occupied = layouts.map(|layout| self.layouts.shows_any(layout));
        TaskbarView {
            entries: here
                .map(|window| entry(window, true))
                .chain(others.map(|window| entry(window, false)))
                .collect(),
            current: self.layouts.current,
            occupied: occupied.collect(),
            can_add: self.layouts.count < COUNT,
        }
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
        assert_eq!(layouts.recent, [2, 4, 0]);
    }

    #[test]
    fn the_layout_up_at_a_time_is_the_last_one_to_come_up_before_it() {
        let mut layouts = Layouts::new();
        layouts.history.push((Duration::from_secs(100), 2));
        layouts.history.push((Duration::from_secs(200), 1));
        assert_eq!(layouts.up_at(Duration::from_secs(50)), 0);
        assert_eq!(layouts.up_at(Duration::from_secs(100)), 2);
        assert_eq!(layouts.up_at(Duration::from_secs(150)), 2);
        assert_eq!(layouts.up_at(Duration::from_secs(250)), 1);
    }
}
