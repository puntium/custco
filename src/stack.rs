//! The stacking order of windows, which has two tiers: the windows that are always on top, and
//! under them all the rest. Within its tier a window comes to the top by being focused, as ever.
//!
//! `Space` keeps one stack, and puts whatever it maps or raises at the very top of it. So
//! every change to the stack goes through `map_window` and `raise_window` here, which put the
//! always-on-top windows back above the rest afterwards, and `move_window` moves a window
//! without the stack changing at all. Nothing else should call `Space::map_element` or
//! `Space::raise_element`.
//!
//! Being always on top is a property of the window, kept with it, that can change at any time
//! through `set_always_on_top`. A window rule in the config file can turn it on as the window
//! appears (`crate::rules`).

use std::cell::Cell;

use smithay::{
    desktop::Window,
    utils::{Logical, Point},
};

use crate::state::State;

/// Whether a window is always on top, kept in its user data.
#[derive(Default)]
struct AlwaysOnTop(Cell<bool>);

fn always_on_top_of(window: &Window) -> &AlwaysOnTop {
    window.user_data().insert_if_missing(AlwaysOnTop::default);
    window
        .user_data()
        .get::<AlwaysOnTop>()
        .expect("just inserted")
}

/// Whether `window` stays above the windows that aren't always on top.
pub fn is_always_on_top(window: &Window) -> bool {
    always_on_top_of(window).0.get()
}

impl State {
    /// Sets whether `window` stays above the windows that aren't always on top. It keeps its
    /// place among the other windows of the tier it joins: turned off, it's above every other
    /// window that isn't always on top.
    pub fn set_always_on_top(&mut self, window: &Window, on: bool) {
        if always_on_top_of(window).0.replace(on) == on {
            return;
        }
        self.settle_stack();
        self.queue_redraw();
    }

    /// Puts `window` at `location`, at the top of its tier, the way `Space::map_element` puts
    /// it at the top of everything.
    pub fn map_window(
        &mut self,
        window: &Window,
        location: impl Into<Point<i32, Logical>>,
        activate: bool,
    ) {
        self.space.map_element(window.clone(), location, activate);
        self.settle_stack();
    }

    /// Puts `window` at `location` and leaves it where it is in the stack, which
    /// `Space::map_element` would take it to the top of.
    pub fn move_window(&mut self, window: &Window, location: impl Into<Point<i32, Logical>>) {
        let above: Vec<Window> = self
            .space
            .elements()
            .skip_while(|other| *other != window)
            .skip(1)
            .cloned()
            .collect();
        self.space.map_element(window.clone(), location, false);
        for other in &above {
            self.space.raise_element(other, false);
        }
        self.settle_stack();
    }

    /// Brings `window` to the top of its tier.
    pub fn raise_window(&mut self, window: &Window, activate: bool) {
        self.space.raise_element(window, activate);
        self.settle_stack();
    }

    /// The topmost window that isn't always on top, or failing that the topmost of those that
    /// are.
    pub fn topmost_window(&self) -> Option<Window> {
        let mut windows = self.space.elements().rev();
        windows
            .find(|window| !is_always_on_top(window))
            .or_else(|| self.space.elements().next_back())
            .cloned()
    }

    /// Puts the always-on-top windows back above the rest.
    fn settle_stack(&mut self) {
        for window in to_raise(self.space.elements().cloned(), is_always_on_top) {
            self.space.raise_element(&window, false);
        }
    }
}

/// What to raise, in order, to get every `on_top` window in `stack`, which goes from bottom to
/// top, above all the others without changing the order within either kind. Nothing when
/// they're there already.
fn to_raise<T>(stack: impl Iterator<Item = T>, on_top: impl Fn(&T) -> bool) -> Vec<T> {
    let mut raised = Vec::new();
    let mut settled = true;
    for window in stack {
        if on_top(&window) {
            raised.push(window);
        } else if !raised.is_empty() {
            settled = false;
        }
    }
    if settled {
        raised.clear();
    }
    raised
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `stack` after raising what `to_raise` says to, with capitals for always on top.
    fn settled(stack: &str) -> String {
        let mut stack: Vec<char> = stack.chars().collect();
        for window in to_raise(stack.clone().into_iter(), char::is_ascii_uppercase) {
            stack.retain(|other| *other != window);
            stack.push(window);
        }
        stack.into_iter().collect()
    }

    #[test]
    fn a_settled_stack_needs_nothing_raised() {
        for stack in ["", "abc", "AB", "abAB", "aA"] {
            assert!(
                to_raise(stack.chars(), char::is_ascii_uppercase).is_empty(),
                "{stack}"
            );
        }
    }

    #[test]
    fn always_on_top_windows_go_back_above_one_raised_over_them() {
        // Focusing `a` put it at the very top.
        assert_eq!(settled("bcABa"), "bcaAB");
        // A new window `d` opened.
        assert_eq!(settled("abAd"), "abdA");
    }

    #[test]
    fn both_tiers_keep_their_order() {
        assert_eq!(settled("AbBaC"), "baABC");
        assert_eq!(settled("Aab"), "abA");
    }
}
