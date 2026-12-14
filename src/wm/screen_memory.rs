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
//! hasn't is sized for the new screen rather than left to blow up with an old snap: it uses
//! its configured `preferred-size` if a window rule gives one, capped so it never grows past
//! the size ratio between the new screen and the previous one; a snapped or maximized window
//! without a `preferred-size` is unsnapped at its existing size on a larger screen; and the
//! rest are left for `State::rescue_window` and `crate::wm::fit` to bring into view.
//!
//! The memory is the window's, kept in its user data, and goes when it closes. Only the
//! desktop's windows have one: a layout places its own, and dialogs and windows that are
//! shown everywhere are left where they are. Fullscreen windows are left alone too.

use std::cell::RefCell;

use smithay::{
    desktop::Window,
    output::Output,
    utils::{Logical, Point, Rectangle, Size},
};

use crate::{
    state::State, ui::titlebar, wm::claim, wm::fit::fitted_frame, wm::fullscreen,
    wm::geometry::overlap_area, wm::snap::Kept,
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

/// Where a window goes after the screens change.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Destination<P> {
    /// A screen it has been on before, with the place it had there.
    Remembered { screen: Screen, place: P },
    /// A screen it has never been on before, with the screen and place it's coming from if any.
    Unseen {
        screen: Screen,
        from: Option<(Screen, P)>,
    },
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

    fn place_on(&self, screen: &Screen) -> Option<P> {
        self.places
            .iter()
            .find(|(other, _)| other == screen)
            .map(|(_, place)| place.clone())
    }

    /// Which of the `lit` screens the window is on now that the screens have changed, and
    /// either where it was when it was last on that one or where it's coming from if it has
    /// never been on that screen before. `lands_on` says which screen a window ends up on
    /// when the one it was on has gone. Nothing when there's no screen for it to be on.
    fn goes_to(
        &mut self,
        lit: &[Screen],
        lands_on: impl FnOnce() -> Option<Screen>,
    ) -> Option<Destination<P>> {
        let is_lit = |screen: &Option<Screen>| screen.as_ref().is_some_and(|s| lit.contains(s));
        let on_is_lit = is_lit(&self.on);
        let screen = if is_lit(&self.home) {
            self.home.take()
        } else if on_is_lit {
            self.on.clone()
        } else {
            lands_on()
        }?;
        let previous = self.on.clone();
        if !on_is_lit && self.on.is_some() {
            self.home = self.on.take();
        }
        self.on = Some(screen.clone());
        match self.place_on(&screen) {
            Some(place) => Some(Destination::Remembered { screen, place }),
            None => {
                let from = previous.and_then(|old| {
                    let old_place = self.place_on(&old)?;
                    Some((old, old_place))
                });
                Some(Destination::Unseen { screen, from })
            }
        }
    }
}

/// Maximum frame size `current` may grow to when moving from `old_screen` to an unseen
/// `new_screen`: never exceeding the ratio of the two screens on either axis, and never
/// shrinking on an axis where the new screen is no bigger.
fn max_grown_size(
    current: Size<i32, Logical>,
    old_screen: (i32, i32),
    new_screen: (i32, i32),
) -> Size<i32, Logical> {
    let cap = |length: i32, old_len: i32, new_len: i32| -> i32 {
        if old_len <= 0 || new_len <= old_len {
            return length;
        }
        let scaled = i64::from(length) * i64::from(new_len) / i64::from(old_len);
        (scaled as i32).max(length)
    };
    (
        cap(current.w, old_screen.0, new_screen.0),
        cap(current.h, old_screen.1, new_screen.1),
    )
        .into()
}

/// The frame to give a desktop window moving from `old_screen` to a `new_screen` it has never
/// been on before, or `None` to leave its current place and snap for rescuing and fitting.
///
/// `old_frame` is the window's frame in `old_screen`-local coordinates (title bar included),
/// and `new_room` is the room for windows on `new_screen` in global coordinates.
fn unseen_screen_frame(
    old_frame: Rectangle<i32, Logical>,
    was_snapped: bool,
    old_screen: (i32, i32),
    new_screen: (i32, i32),
    new_room: Rectangle<i32, Logical>,
    preferred_size: Option<(i32, i32)>,
    min_frame: Size<i32, Logical>,
) -> Option<Rectangle<i32, Logical>> {
    if old_frame.size.is_empty()
        || new_room.size.is_empty()
        || old_screen.0 <= 0
        || old_screen.1 <= 0
    {
        return None;
    }
    let grew = new_screen.0 > old_screen.0 || new_screen.1 > old_screen.1;
    let max_size = max_grown_size(old_frame.size, old_screen, new_screen);

    let target_size: Size<i32, Logical> = match preferred_size {
        Some((w, h)) => (w.min(max_size.w), h.min(max_size.h)).into(),
        // A snapped or maximized window moving to a larger unseen screen shouldn't be blown up
        // to fill it; unsnap it at its existing size instead. Moving to a smaller or equal
        // screen keeps the snap so it shrinks to fit.
        None if was_snapped && grew => old_frame.size,
        None => return None,
    };

    // Keep the window's centre at the same relative position in `new_room` as it had on
    // `old_screen`, so a maximized window centres itself and a side-snapped one stays on its
    // side.
    let old_center_x = i64::from(old_frame.loc.x) * 2 + i64::from(old_frame.size.w);
    let old_center_y = i64::from(old_frame.loc.y) * 2 + i64::from(old_frame.size.h);
    let new_center_x = i64::from(new_room.loc.x)
        + old_center_x * i64::from(new_room.size.w) / (2 * i64::from(old_screen.0));
    let new_center_y = i64::from(new_room.loc.y)
        + old_center_y * i64::from(new_room.size.h) / (2 * i64::from(old_screen.1));

    let loc = Point::from((
        (new_center_x - i64::from(target_size.w) / 2) as i32,
        (new_center_y - i64::from(target_size.h) / 2) as i32,
    ));
    let frame = Rectangle::new(loc, target_size);
    Some(fitted_frame(frame, new_room, min_frame))
}

/// A window's memory, kept in its user data.
type Remembered = RefCell<Memory<Kept>>;

fn remembered(window: &Window) -> &Remembered {
    window.user_data().get_or_insert(Remembered::default)
}

impl State {
    /// Whether the screens-changing code has a say in where `window` is.
    fn is_remembered(&self, window: &Window) -> bool {
        self.layouts.is_desktop_window(window) && !fullscreen::is_fullscreen(window)
    }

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
            if !self.is_remembered(window) {
                continue;
            }
            // A window in the middle of a drag isn't anywhere it's meant to stay.
            if claim::of(window).is_in_flight() {
                continue;
            }
            let Some(kept) = self.kept_anywhere(window) else {
                continue;
            };
            let frame = titlebar::framed(window, kept.rect());
            let showing = screens
                .iter()
                .map(|(screen, _, geometry)| (screen, geometry, overlap_area(frame, *geometry)))
                .filter(|(.., shown)| *shown > 0)
                .max_by_key(|(.., shown)| *shown);
            let Some((screen, geometry, _)) = showing else {
                continue;
            };
            let origin = geometry.loc;
            let place = kept.moved_by((-origin.x, -origin.y).into());
            let mut memory = remembered(window).borrow_mut();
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
        let windows = self.layouts.windows();
        let windows = windows.filter(|window| self.is_remembered(window));
        let windows: Vec<Window> = windows.cloned().collect();
        let mut restored = 0;
        for window in &windows {
            let Some(here) = self.kept_anywhere(window) else {
                continue;
            };
            let frame = titlebar::framed(window, here.rect());
            let lands_on = || {
                screens
                    .iter()
                    .map(|(screen, _, geometry)| (screen, overlap_area(frame, *geometry)))
                    .filter(|(_, shown)| *shown > 0)
                    .max_by_key(|(_, shown)| *shown)
                    .map(|(screen, _)| screen.clone())
                    .or(under_pointer.clone())
            };
            let went = remembered(window).borrow_mut().goes_to(&lit, lands_on);
            let Some(destination) = went else {
                continue;
            };
            let screen = match &destination {
                Destination::Remembered { screen, .. } | Destination::Unseen { screen, .. } => {
                    screen
                }
            };
            let Some((_, output, geometry)) = screens.iter().find(|(other, ..)| other == screen)
            else {
                continue;
            };
            let area = self.desktop_area(output);
            let kept = match destination {
                Destination::Remembered { place, .. } => place.moved_by(geometry.loc),
                Destination::Unseen { screen, from } => {
                    let Some((old_screen, old_place)) = from else {
                        continue;
                    };
                    let Some(room) = self.room_in(area) else {
                        continue;
                    };
                    let old_frame = titlebar::framed(window, old_place.rect());
                    let preferred = self.window_properties_of(window).preferred_size;
                    let min = self.smallest_frame(window);
                    let Some(target_frame) = unseen_screen_frame(
                        old_frame,
                        old_place.is_snapped(),
                        old_screen.size,
                        screen.size,
                        room,
                        preferred,
                        min,
                    ) else {
                        continue;
                    };
                    Kept::free(titlebar::contents_of(
                        target_frame,
                        titlebar::height(window),
                    ))
                }
            };
            if kept == here {
                continue;
            }
            let serial = self.put_back(window, kept, output, area);
            // Until the client has drawn at that size, the size it's drawn at says nothing
            // about whether it fits.
            claim::await_restore(window, serial);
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
    ) -> Option<Destination<&'static str>> {
        memory.goes_to(lit, || lit.first().cloned())
    }

    fn remembered_at(screen: Screen, place: &'static str) -> Option<Destination<&'static str>> {
        Some(Destination::Remembered { screen, place })
    }

    fn unseen_from(
        screen: Screen,
        old_screen: Screen,
        old_place: &'static str,
    ) -> Option<Destination<&'static str>> {
        Some(Destination::Unseen {
            screen,
            from: Some((old_screen, old_place)),
        })
    }

    #[test]
    fn a_window_goes_back_to_where_it_was_on_each_monitor_in_clamshell_mode() {
        let (home, office) = (screen("xdr"), screen("studio"));
        let mut memory = Memory::default();
        memory.saw(home.clone(), "on the right at home");
        assert_eq!(
            change(&mut memory, &[laptop()]),
            unseen_from(laptop(), home.clone(), "on the right at home")
        );
        memory.saw(laptop(), "squashed onto the laptop");

        // The office's monitor is new to it, so it gets sized from the laptop it just came from.
        assert_eq!(
            change(&mut memory, std::slice::from_ref(&office)),
            unseen_from(office.clone(), laptop(), "squashed onto the laptop")
        );
        memory.saw(office.clone(), "on the left at the office");
        assert_eq!(
            change(&mut memory, &[laptop()]),
            remembered_at(laptop(), "squashed onto the laptop")
        );

        memory.saw(laptop(), "squashed onto the laptop");
        assert_eq!(
            change(&mut memory, std::slice::from_ref(&home)),
            remembered_at(home.clone(), "on the right at home")
        );
        memory.saw(home, "on the right at home");
        change(&mut memory, &[laptop()]);
        assert_eq!(
            change(&mut memory, std::slice::from_ref(&office)),
            remembered_at(office, "on the left at the office")
        );
    }

    #[test]
    fn a_window_stays_on_its_screen_when_another_comes_or_goes() {
        let mut memory = Memory::default();
        memory.saw(laptop(), "here");
        assert_eq!(
            change(&mut memory, &[screen("xdr"), laptop()]),
            remembered_at(laptop(), "here")
        );
        assert_eq!(
            change(&mut memory, &[laptop()]),
            remembered_at(laptop(), "here")
        );
    }

    #[test]
    fn a_window_returns_to_a_monitor_thats_plugged_back_in_beside_the_laptop() {
        let xdr = screen("xdr");
        let mut memory = Memory::default();
        memory.saw(xdr.clone(), "big");
        assert_eq!(
            change(&mut memory, &[laptop()]),
            unseen_from(laptop(), xdr.clone(), "big")
        );
        memory.saw(laptop(), "small");
        assert_eq!(
            change(&mut memory, &[laptop(), xdr.clone()]),
            remembered_at(xdr.clone(), "big")
        );
        // Once back it's settled there, and isn't waiting to go anywhere else.
        memory.saw(xdr.clone(), "big");
        assert_eq!(
            change(&mut memory, &[laptop(), xdr.clone()]),
            remembered_at(xdr, "big")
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
            remembered_at(other, "dragged over")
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
            unseen_from(smaller.clone(), screen("xdr"), "big")
        );
        memory.saw(smaller, "shrunk");
        assert_eq!(
            change(&mut memory, &[screen("xdr")]),
            remembered_at(screen("xdr"), "big")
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
            remembered_at(xdr, "big")
        );
    }

    #[test]
    fn with_no_screens_in_between_an_unseen_screen_still_knows_the_old_screen() {
        let xdr = screen("xdr");
        let mut memory = Memory::default();
        memory.saw(laptop(), "on laptop");
        assert_eq!(change(&mut memory, &[]), None);
        assert_eq!(
            change(&mut memory, std::slice::from_ref(&xdr)),
            unseen_from(xdr, laptop(), "on laptop")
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

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn xdr_room() -> Rectangle<i32, Logical> {
        rect(10, 40, 2988, 1570)
    }

    #[test]
    fn maximized_window_with_preferred_size_uses_it_on_unseen_xdr() {
        // Maximized on a 1728x1117 laptop, moving to an unseen 3008x1692 XDR.
        let frame = unseen_screen_frame(
            rect(0, 30, 1728, 1050),
            true,
            (1728, 1117),
            (3008, 1692),
            xdr_room(),
            Some((1700, 1300)),
            (100, 100).into(),
        )
        .expect("should size for unseen screen");
        assert_eq!(frame.size, (1700, 1300).into());
        // Centered on the XDR room.
        assert!((frame.loc.x - 654).abs() <= 2);
        assert!((frame.loc.y - 167).abs() <= 20);
    }

    #[test]
    fn unseen_screen_never_grows_a_window_past_the_screen_ratio() {
        // New screen is exactly 2x the laptop screen in both dimensions.
        let frame = unseen_screen_frame(
            rect(100, 100, 600, 400),
            false,
            (1500, 1000),
            (3000, 2000),
            rect(10, 40, 2980, 1900),
            Some((1700, 1300)),
            (100, 100).into(),
        )
        .expect("should size for unseen screen");
        // Never more than 2x the existing 600x400 window.
        assert_eq!(frame.size, (1200, 800).into());
    }

    #[test]
    fn ratio_cap_applies_per_axis_and_never_grows_on_a_smaller_axis() {
        // Landscape laptop -> portrait external (narrower, taller).
        let cap = max_grown_size((1000, 800).into(), (1728, 1117), (1440, 2560));
        assert_eq!(cap.w, 1000);
        assert_eq!(cap.h, 800 * 2560 / 1117);

        let frame = unseen_screen_frame(
            rect(100, 100, 1000, 800),
            false,
            (1728, 1117),
            (1440, 2560),
            rect(10, 40, 1420, 2460),
            Some((1400, 1400)),
            (100, 100).into(),
        )
        .expect("should size for unseen screen");
        // Width cannot grow on a narrower screen; height can grow to preferred 1400.
        assert_eq!(frame.size, (1000, 1400).into());
    }

    #[test]
    fn maximized_window_without_preferred_size_unsnaps_at_existing_size_on_larger_screen() {
        let frame = unseen_screen_frame(
            rect(0, 30, 1440, 890),
            true,
            (1440, 960),
            (3008, 1692),
            xdr_room(),
            None,
            (100, 100).into(),
        )
        .expect("should unsnap on larger unseen screen");
        // Keeps its existing size instead of blowing up to 2988x1570.
        assert_eq!(frame.size, (1440, 890).into());
    }

    #[test]
    fn side_snapped_windows_keep_their_side_when_unsnapped_on_larger_screen() {
        let left = unseen_screen_frame(
            rect(10, 40, 705, 870),
            true,
            (1440, 960),
            (3008, 1692),
            xdr_room(),
            None,
            (100, 100).into(),
        )
        .expect("should unsnap left half");
        let right = unseen_screen_frame(
            rect(725, 40, 705, 870),
            true,
            (1440, 960),
            (3008, 1692),
            xdr_room(),
            None,
            (100, 100).into(),
        )
        .expect("should unsnap right half");
        assert_eq!(left.size, (705, 870).into());
        assert_eq!(right.size, (705, 870).into());
        assert!(left.loc.x + left.size.w < right.loc.x);
    }

    #[test]
    fn maximized_window_without_preferred_size_stays_snapped_on_smaller_screen() {
        let frame = unseen_screen_frame(
            rect(10, 40, 2988, 1570),
            true,
            (3008, 1692),
            (1728, 1117),
            rect(10, 40, 1708, 1040),
            None,
            (100, 100).into(),
        );
        assert_eq!(frame, None);
    }

    #[test]
    fn free_window_without_preferred_size_is_left_alone_on_unseen_screen() {
        let frame = unseen_screen_frame(
            rect(100, 100, 800, 560),
            false,
            (1728, 1117),
            (3008, 1692),
            xdr_room(),
            None,
            (100, 100).into(),
        );
        assert_eq!(frame, None);
    }

    #[test]
    fn preferred_size_bigger_than_new_room_is_fitted_inside_it() {
        let frame = unseen_screen_frame(
            rect(0, 30, 1728, 1050),
            true,
            (1728, 1117),
            (3008, 1692),
            xdr_room(),
            Some((4000, 2000)),
            (100, 100).into(),
        )
        .expect("should size for unseen screen");
        // Ratio cap is (3008, 1590), then fitted to room (2988, 1570).
        assert_eq!(frame, xdr_room());
    }

    #[test]
    fn free_window_with_preferred_size_does_not_grow_when_moving_to_smaller_screen() {
        let frame = unseen_screen_frame(
            rect(100, 100, 1000, 700),
            false,
            (3008, 1692),
            (1728, 1117),
            rect(10, 40, 1708, 1040),
            Some((1700, 1300)),
            (100, 100).into(),
        )
        .expect("should size for unseen screen");
        // Screen shrunk, so ratio cap keeps it at most 1000x700.
        assert_eq!(frame.size, (1000, 700).into());
    }
}
