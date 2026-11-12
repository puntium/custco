//! The stacking order of windows, which has two tiers: the windows that are always on top, and
//! under them all the rest. Within its tier a window comes to the top by being focused, as ever.
//!
//! A window that names another as its parent, as a dialog does, stays above that parent, and
//! in the top tier when its parent is there. Raising a window brings the parents it has up
//! with it, right under it, so that no other app's window is left between a dialog and what
//! it's a dialog of. This is how mutter stacks them.
//!
//! `Space` keeps one stack, and puts whatever it maps or raises at the very top of it. So
//! every change to the stack goes through `map_window` and `raise_window` here, which put the
//! stack right afterwards, and `move_window` moves a window without the stack changing at
//! all. Nothing else should call `Space::map_element` or `Space::raise_element`.
//!
//! Being always on top is a property of the window, kept with it, that can change at any time
//! through `set_always_on_top`. What's kept here is how the window is on screen now. Each
//! layout has its own say on it (`crate::layouts`), which is what the button that toggles it
//! changes (`crate::super_hover`), and a window rule in the config file turns it on in every
//! layout as the window appears (`crate::rules`).

use std::cell::Cell;

use smithay::{
    desktop::Window,
    utils::{Logical, Point},
};

use crate::{dialogs, state::State};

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

/// Sets whether `window` is always on top without putting the stack right, for a caller
/// that's about to.
pub fn set_on_top_quietly(window: &Window, on: bool) {
    always_on_top_of(window).0.set(on);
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

    /// Brings `window` to the top of its tier, and its parent, and that one's parent, up under
    /// it.
    pub fn raise_window(&mut self, window: &Window, activate: bool) {
        let mut lineage = vec![window.clone()];
        while let Some(parent) = self.parent_on_screen(&lineage[lineage.len() - 1]) {
            // A client can't name parents in a ring, but this would never end if one did.
            if lineage.contains(&parent) {
                break;
            }
            lineage.push(parent);
        }
        for ancestor in lineage[1..].iter().rev() {
            self.space.raise_element(ancestor, false);
        }
        self.space.raise_element(window, activate);
        self.settle_stack();
    }

    /// Puts the windows of `stack`, which goes from bottom to top, back in that order, for
    /// after something has raised them that shouldn't have.
    pub fn restore_stack(&mut self, stack: &[Window]) {
        for window in stack {
            self.space.raise_element(window, false);
        }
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

    /// Puts the always-on-top windows back above the rest, and every window back above its
    /// parent. Call when something other than the stack changing may have put it wrong.
    pub fn settle_stack(&mut self) {
        let stack: Vec<Window> = self.space.elements().cloned().collect();
        let parents: Vec<Option<usize>> = stack
            .iter()
            .map(|window| {
                stack
                    .iter()
                    .position(|other| dialogs::is_child_of(window, other))
            })
            .collect();
        let on_top: Vec<bool> = stack.iter().map(is_always_on_top).collect();
        for index in to_raise(&parents, &on_top) {
            self.space.raise_element(&stack[index], false);
        }
    }

    /// `window`'s parent, if it's a window that's on screen and so in the stack.
    fn parent_on_screen(&self, window: &Window) -> Option<Window> {
        self.space
            .elements()
            .find(|other| dialogs::is_child_of(window, other))
            .cloned()
    }
}

/// Which windows of a stack to raise, in order, to put it right. The stack goes from bottom to
/// top, and its windows are known here by their places in it: `parents` has the place of each
/// one's parent, and `on_top` whether each is always on top. Nothing when it's right already.
fn to_raise(parents: &[Option<usize>], on_top: &[bool]) -> Vec<usize> {
    let settled = settled(parents, on_top);
    let unchanged = settled
        .iter()
        .enumerate()
        .take_while(|(place, window)| place == *window)
        .count();
    settled[unchanged..].to_vec()
}

/// A stack put right, changing as little as that takes. Every window that's always on top is
/// above all the others, as is one with such a window for a parent, or for its parent's
/// parent. A window under its parent comes up to just above it, staying under whatever else
/// was above the parent.
fn settled(parents: &[Option<usize>], on_top: &[bool]) -> Vec<usize> {
    let count = parents.len();
    let in_top_tier = |window: usize| {
        // No more parents up than there are windows, should they be named in a ring.
        std::iter::successors(Some(window), |&window| parents[window])
            .take(count)
            .any(|window| on_top[window])
    };
    let (top_tier, rest): (Vec<usize>, Vec<usize>) = (0..count).partition(|&w| in_top_tier(w));

    let mut settled = Vec::with_capacity(count);
    let mut placed = vec![false; count];
    // The windows found under their parents, waiting for them, by parent.
    let mut waiting: Vec<Vec<usize>> = vec![Vec::new(); count];
    for window in rest.iter().chain(&top_tier).copied() {
        match parents[window] {
            Some(parent) if !placed[parent] => waiting[parent].push(window),
            _ => {
                // The window, then the ones that waited for it, each followed by its own.
                let mut next = vec![window];
                while let Some(window) = next.pop() {
                    settled.push(window);
                    placed[window] = true;
                    next.extend(std::mem::take(&mut waiting[window]).into_iter().rev());
                }
            }
        }
    }
    // Only windows whose parents make a ring are still waiting.
    settled.extend((0..count).filter(|&window| !placed[window]));
    settled
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `stack` after raising what `to_raise` says to. Its windows are letters, capitals for
    /// always on top, and each of `children` is a child's letter then its parent's.
    fn after_settling(stack: &str, children: &[&str]) -> String {
        let mut stack: Vec<char> = stack.chars().collect();
        let parents: Vec<Option<usize>> = stack
            .iter()
            .map(|window| {
                let pair = children.iter().find(|pair| pair.starts_with(*window))?;
                stack
                    .iter()
                    .position(|other| pair.ends_with(*other) && other != window)
            })
            .collect();
        let on_top: Vec<bool> = stack.iter().map(char::is_ascii_uppercase).collect();
        let windows = stack.clone();
        for index in to_raise(&parents, &on_top) {
            stack.retain(|other| *other != windows[index]);
            stack.push(windows[index]);
        }
        stack.into_iter().collect()
    }

    #[test]
    fn a_settled_stack_needs_nothing_raised() {
        for stack in ["", "abc", "AB", "abAB", "aA"] {
            let count = stack.len();
            let on_top: Vec<bool> = stack.chars().map(|c| c.is_ascii_uppercase()).collect();
            assert!(to_raise(&vec![None; count], &on_top).is_empty(), "{stack}");
        }
        // `d` is a dialog of `a`, and above it already.
        assert!(to_raise(&[None, None, Some(0)], &[false; 3]).is_empty());
    }

    #[test]
    fn always_on_top_windows_go_back_above_one_raised_over_them() {
        // Focusing `a` put it at the very top.
        assert_eq!(after_settling("bcABa", &[]), "bcaAB");
        // A new window `d` opened.
        assert_eq!(after_settling("abAd", &[]), "abdA");
    }

    #[test]
    fn both_tiers_keep_their_order() {
        assert_eq!(after_settling("AbBaC", &[]), "baABC");
        assert_eq!(after_settling("Aab", &[]), "abA");
    }

    #[test]
    fn a_window_under_its_parent_comes_up_to_just_above_it() {
        // `a` was raised over its dialog `d`.
        assert_eq!(after_settling("dba", &["da"]), "bad");
        // `c` was above `a` already, and stays above the dialog that comes up.
        assert_eq!(after_settling("dabc", &["da"]), "adbc");
    }

    #[test]
    fn a_window_above_its_parent_stays_where_it_is() {
        assert_eq!(after_settling("abd", &["da"]), "abd");
    }

    #[test]
    fn a_dialog_of_a_dialog_follows_it_up() {
        // `e` is a dialog of `d`, which is a dialog of `a`.
        assert_eq!(after_settling("edba", &["da", "ed"]), "bade");
        assert_eq!(after_settling("deba", &["da", "ed"]), "bade");
    }

    #[test]
    fn two_dialogs_of_one_window_keep_their_order() {
        assert_eq!(after_settling("deba", &["da", "ea"]), "bade");
        assert_eq!(after_settling("edba", &["da", "ea"]), "baed");
    }

    #[test]
    fn a_dialog_of_an_always_on_top_window_is_in_its_tier() {
        // `d` is a dialog of `A`, and `b` was focused.
        assert_eq!(after_settling("Adb", &["dA"]), "bAd");
        assert_eq!(after_settling("dAb", &["dA"]), "bAd");
    }

    #[test]
    fn an_always_on_top_dialog_stays_above_the_rest() {
        // `D` is a dialog of `a`.
        assert_eq!(after_settling("Dab", &["Da"]), "abD");
    }

    #[test]
    fn windows_that_name_each_other_as_parents_are_all_kept() {
        let settled = settled(&[Some(1), Some(0), None], &[false; 3]);
        assert_eq!(settled.len(), 3);
        for window in 0..3 {
            assert!(settled.contains(&window));
        }
    }
}
