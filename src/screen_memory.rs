//! The desktop's windows remember where they were on each screen, so that plugging a monitor
//! back in puts them back the way they were on it: the same place, the same size, snapped or
//! maximized as they were.
//!
//! A screen is told apart by which monitor it is, from its EDID, rather than by the connector
//! it's plugged into, which a dock can change from one day to the next. Its size is part of
//! what it's known by too, so a monitor that comes back at another size or scale starts
//! afresh, and a nested custco's one screen has a memory for each size its window is given.
//!
//! Nothing is noted as windows move. Instead the backends call `remember_window_places` just
//! before the screens change, while every window is still where the user had it, and
//! `arrange_outputs` calls `restore_window_places` once they have. Then each window is on one
//! of three screens:
//!
//! - The one it was on, if that's still lit. It stays as it was, and moves with the screen
//!   if the screen has moved.
//! - The one it was last pushed off by that screen going away, if that's back. This is what
//!   returns a window to an external monitor when it's plugged back in beside the laptop's
//!   own screen.
//! - Otherwise, whichever screen it lands on, since the one it was on has gone. This is the
//!   clamshell case, where one screen takes over from another.
//!
//! A window that has been on that screen before goes back to where it was there. One that
//! hasn't is left for `State::rescue_window` and `crate::fit` to bring into view.
//!
//! The memory is the window's, kept in its user data, and goes when it closes. Only the
//! desktop's windows have one: a layout places its own, and dialogs and windows that are
//! shown everywhere are left where they are. Fullscreen windows are left alone too.

use std::cell::{Cell, RefCell};

use smithay::{
    desktop::Window,
    output::Output,
    utils::{Logical, Point, Rectangle, Serial},
};

use crate::{
    fullscreen, layouts,
    resize::{self, has_committed},
    snap::Kept,
    squeeze,
    state::State,
    titlebar,
};

/// How many screens a window remembers its place on. A real monitor is one, but a nested
/// custco's screen is another one at every size its window is dragged through.
const SCREENS_REMEMBERED: usize = 16;

/// Which monitor an output is, the same each time it's plugged in, kept in the output's user
/// data.
struct MonitorIdentity(String);

/// Says which monitor `output` is, for windows to know it by when it comes back. An output
/// that's never told goes by its name.
pub fn name_screen(output: &Output, identity: String) {
    output
        .user_data()
        .insert_if_missing(|| MonitorIdentity(identity));
}

/// A screen as a window remembers it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Screen {
    monitor: String,
    /// Its size as windows see it, so with its scale taken out.
    size: (i32, i32),
}

/// What a window remembers of the screens it has been on. `P` is a place on a screen.
#[derive(Debug)]
struct Memory<P> {
    /// Where it was on each screen, the most recently noted last.
    places: Vec<(Screen, P)>,
    /// The screen it was on when last looked at.
    on: Option<Screen>,
    /// The screen it was on when that last went away from under it, to go back to.
    home: Option<Screen>,
}

impl<P> Default for Memory<P> {
    fn default() -> Self {
        Self {
            places: Vec::new(),
            on: None,
            home: None,
        }
    }
}

impl<P: Clone> Memory<P> {
    /// Notes that the window is at `place` on `screen`.
    fn saw(&mut self, screen: Screen, place: P) {
        // Somebody has moved it to another screen since, which is where it lives now.
        if self.on.as_ref().is_some_and(|on| *on != screen) {
            self.home = None;
        }
        self.places.retain(|(other, _)| *other != screen);
        self.places.push((screen.clone(), place));
        let extra = self.places.len().saturating_sub(SCREENS_REMEMBERED);
        self.places.drain(..extra);
        self.on = Some(screen);
    }

    /// Which of the `lit` screens the window is on now that the screens have changed, and
    /// where it was when it was last on that one, if it ever was. `lands_on` says which
    /// screen a window ends up on when the one it was on has gone. Nothing when there's no
    /// screen for it to be on.
    fn goes_to(
        &mut self,
        lit: &[Screen],
        lands_on: impl FnOnce() -> Option<Screen>,
    ) -> Option<(Screen, Option<P>)> {
        let is_lit = |screen: &Option<Screen>| screen.as_ref().is_some_and(|s| lit.contains(s));
        let on_is_lit = is_lit(&self.on);
        let screen = if is_lit(&self.home) {
            self.home.take()
        } else if on_is_lit {
            self.on.clone()
        } else {
            lands_on()
        }?;
        if !on_is_lit && self.on.is_some() {
            self.home = self.on.take();
        }
        self.on = Some(screen.clone());
        let place = self
            .places
            .iter()
            .find(|(other, _)| *other == screen)
            .map(|(_, place)| place.clone());
        Some((screen, place))
    }
}

/// A window's memory, kept in its user data.
#[derive(Default)]
struct Remembered {
    memory: RefCell<Memory<Kept>>,
    /// The configure that asked for the size the window had on the screen it was put back
    /// on, until the client has drawn at it.
    restoring: Cell<Option<Serial>>,
}

fn remembered(window: &Window) -> &Remembered {
    window.user_data().get_or_insert(Remembered::default)
}

/// Whether `window` has been put back where it was on a screen and hasn't drawn at its size
/// there yet. Until it has, the size it's drawn at says nothing about whether it fits.
pub fn is_being_restored(window: &Window) -> bool {
    let restoring = &remembered(window).restoring;
    let waiting = restoring
        .get()
        .is_some_and(|serial| !has_committed(window, serial));
    if !waiting {
        restoring.set(None);
    }
    waiting
}

/// Whether the screens-changing code has a say in where `window` is.
fn is_remembered(window: &Window) -> bool {
    layouts::is_desktop_window(window) && !fullscreen::is_fullscreen(window)
}

fn frame_of(window: &Window, kept: &Kept) -> Rectangle<i32, Logical> {
    let rect = kept.rect();
    let titlebar = titlebar::height(window);
    Rectangle::new(
        rect.loc - Point::from((0, titlebar)),
        (rect.size.w, rect.size.h + titlebar).into(),
    )
}

fn overlap(a: Rectangle<i32, Logical>, b: Rectangle<i32, Logical>) -> i32 {
    a.intersection(b)
        .map_or(0, |shared| shared.size.w * shared.size.h)
}

impl State {
    /// The screens that are lit, each with the output it is and where that is.
    fn lit_screens(&self) -> Vec<(Screen, Output, Rectangle<i32, Logical>)> {
        self.space
            .outputs()
            .filter_map(|output| {
                let geometry = self.space.output_geometry(output)?;
                let monitor = output
                    .user_data()
                    .get::<MonitorIdentity>()
                    .map_or_else(|| output.name(), |identity| identity.0.clone());
                let screen = Screen {
                    monitor,
                    size: (geometry.size.w, geometry.size.h),
                };
                Some((screen, output.clone(), geometry))
            })
            .collect()
    }

    /// Where `window` is and how it's snapped, whether it's on screen or off it for now, as
    /// a minimized window is and every window of the desktop while a layout is up.
    fn kept_anywhere(&self, window: &Window) -> Option<Kept> {
        if window.geometry().size.is_empty() {
            return None;
        }
        let location = self.whereabouts(window)?;
        Some(self.kept_at(window, location))
    }

    /// Call just before the screens change, to note where each of the desktop's windows is on
    /// its screen.
    pub fn remember_window_places(&mut self) {
        let screens = self.lit_screens();
        for window in self.layouts.windows() {
            if !is_remembered(window) {
                continue;
            }
            // A window in the middle of a drag isn't anywhere it's meant to stay.
            if resize::is_anchored(window) || squeeze::is_laying_out(window) {
                continue;
            }
            let Some(kept) = self.kept_anywhere(window) else {
                continue;
            };
            let frame = frame_of(window, &kept);
            let showing = screens
                .iter()
                .map(|(screen, _, geometry)| (screen, geometry, overlap(frame, *geometry)))
                .filter(|(.., shown)| *shown > 0)
                .max_by_key(|(.., shown)| *shown);
            let Some((screen, geometry, _)) = showing else {
                continue;
            };
            let origin = geometry.loc;
            let place = kept.moved_by((-origin.x, -origin.y).into());
            let mut memory = remembered(window).memory.borrow_mut();
            memory.saw(screen.clone(), place);
        }
    }

    /// Call once the screens have changed, to put each of the desktop's windows back where it
    /// was on the screen it's on now.
    pub fn restore_window_places(&mut self) {
        let screens = self.lit_screens();
        if screens.is_empty() {
            return;
        }
        let lit: Vec<Screen> = screens.iter().map(|(screen, ..)| screen.clone()).collect();
        // A window that's off every screen is brought back on the one the pointer is on.
        let pointer = self.pointer_location();
        let under_pointer = screens
            .iter()
            .find(|(.., geometry)| geometry.to_f64().contains(pointer))
            .or(screens.first())
            .map(|(screen, ..)| screen.clone());

        let stack: Vec<Window> = self.space.elements().cloned().collect();
        let windows: Vec<Window> = self.layouts.windows().to_vec();
        let mut restored = 0;
        for window in windows.iter().filter(|window| is_remembered(window)) {
            let Some(here) = self.kept_anywhere(window) else {
                continue;
            };
            let frame = frame_of(window, &here);
            let lands_on = || {
                screens
                    .iter()
                    .map(|(screen, _, geometry)| (screen, overlap(frame, *geometry)))
                    .filter(|(_, shown)| *shown > 0)
                    .max_by_key(|(_, shown)| *shown)
                    .map(|(screen, _)| screen.clone())
                    .or(under_pointer.clone())
            };
            let went = remembered(window)
                .memory
                .borrow_mut()
                .goes_to(&lit, lands_on);
            let Some((screen, Some(place))) = went else {
                continue;
            };
            let Some((_, output, geometry)) = screens.iter().find(|(other, ..)| *other == screen)
            else {
                continue;
            };
            let kept = place.moved_by(geometry.loc);
            if kept == here {
                continue;
            }
            let area = self.desktop_area(output);
            // A client is told how much room it has along with the size it's asked for, and
            // some won't be made bigger than the room they last heard of.
            self.set_bounds(window, area);
            let serial = self.put_back(window, kept, area);
            remembered(window).restoring.set(serial);
            restored += 1;
        }
        if restored > 0 {
            tracing::info!(
                restored,
                "put windows back where they were on these screens"
            );
            // Placing a window raises it, so this puts the stack back the way it was.
            self.restore_stack(&stack);
            self.queue_redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(monitor: &str) -> Screen {
        Screen {
            monitor: monitor.to_owned(),
            size: (3008, 1692),
        }
    }

    fn laptop() -> Screen {
        Screen {
            monitor: "laptop".to_owned(),
            size: (1728, 1117),
        }
    }

    /// What `goes_to` says with `lit` lit, for a window that would land on the first of them.
    fn change(
        memory: &mut Memory<&'static str>,
        lit: &[Screen],
    ) -> Option<(Screen, Option<&'static str>)> {
        memory.goes_to(lit, || lit.first().cloned())
    }

    #[test]
    fn a_window_goes_back_to_where_it_was_on_each_monitor_in_clamshell_mode() {
        let (home, office) = (screen("xdr"), screen("studio"));
        let mut memory = Memory::default();
        memory.saw(home.clone(), "on the right at home");
        assert_eq!(change(&mut memory, &[laptop()]), Some((laptop(), None)));
        memory.saw(laptop(), "squashed onto the laptop");

        // The office's monitor is new to it, so it's left for fitting to deal with.
        assert_eq!(
            change(&mut memory, std::slice::from_ref(&office)),
            Some((office.clone(), None))
        );
        memory.saw(office.clone(), "on the left at the office");
        assert_eq!(
            change(&mut memory, &[laptop()]),
            Some((laptop(), Some("squashed onto the laptop")))
        );

        memory.saw(laptop(), "squashed onto the laptop");
        assert_eq!(
            change(&mut memory, std::slice::from_ref(&home)),
            Some((home.clone(), Some("on the right at home")))
        );
        memory.saw(home, "on the right at home");
        change(&mut memory, &[laptop()]);
        assert_eq!(
            change(&mut memory, std::slice::from_ref(&office)),
            Some((office, Some("on the left at the office")))
        );
    }

    #[test]
    fn a_window_stays_on_its_screen_when_another_comes_or_goes() {
        let mut memory = Memory::default();
        memory.saw(laptop(), "here");
        assert_eq!(
            change(&mut memory, &[screen("xdr"), laptop()]),
            Some((laptop(), Some("here")))
        );
        assert_eq!(
            change(&mut memory, &[laptop()]),
            Some((laptop(), Some("here")))
        );
    }

    #[test]
    fn a_window_returns_to_a_monitor_thats_plugged_back_in_beside_the_laptop() {
        let xdr = screen("xdr");
        let mut memory = Memory::default();
        memory.saw(xdr.clone(), "big");
        assert_eq!(change(&mut memory, &[laptop()]), Some((laptop(), None)));
        memory.saw(laptop(), "small");
        assert_eq!(
            change(&mut memory, &[laptop(), xdr.clone()]),
            Some((xdr.clone(), Some("big")))
        );
        // Once back it's settled there, and isn't waiting to go anywhere else.
        memory.saw(xdr.clone(), "big");
        assert_eq!(
            change(&mut memory, &[laptop(), xdr.clone()]),
            Some((xdr, Some("big")))
        );
    }

    #[test]
    fn a_window_moved_to_another_screen_by_hand_stays_there() {
        let (xdr, other) = (screen("xdr"), screen("other"));
        let mut memory = Memory::default();
        memory.saw(xdr.clone(), "big");
        change(&mut memory, &[laptop(), other.clone()]);
        memory.saw(laptop(), "small");
        memory.saw(other.clone(), "dragged over");
        assert_eq!(
            change(&mut memory, &[laptop(), other.clone(), xdr]),
            Some((other, Some("dragged over")))
        );
    }

    #[test]
    fn a_monitor_at_another_size_is_another_screen() {
        let mut smaller = screen("xdr");
        smaller.size = (2560, 1440);
        let mut memory = Memory::default();
        memory.saw(screen("xdr"), "big");
        assert_eq!(
            change(&mut memory, std::slice::from_ref(&smaller)),
            Some((smaller.clone(), None))
        );
        memory.saw(smaller, "shrunk");
        assert_eq!(
            change(&mut memory, &[screen("xdr")]),
            Some((screen("xdr"), Some("big")))
        );
    }

    #[test]
    fn with_no_screens_a_window_waits_for_one() {
        let xdr = screen("xdr");
        let mut memory = Memory::default();
        memory.saw(xdr.clone(), "big");
        assert_eq!(change(&mut memory, &[]), None);
        assert_eq!(
            change(&mut memory, std::slice::from_ref(&xdr)),
            Some((xdr, Some("big")))
        );
    }

    #[test]
    fn only_so_many_screens_are_remembered_and_the_oldest_go_first() {
        let mut memory = Memory::default();
        for width in 0..=SCREENS_REMEMBERED as i32 {
            let mut one = screen("nested");
            one.size.0 = 1000 + width;
            memory.saw(one, "there");
        }
        assert_eq!(memory.places.len(), SCREENS_REMEMBERED);
        assert_eq!(memory.places[0].0.size.0, 1001);
    }
}
