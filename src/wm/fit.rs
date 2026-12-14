//! Windows are kept to the room there is for them on their screen: what panels leave of it,
//! less the margin that snapped and moved windows keep. A window too wide or too tall for
//! that is asked to shrink to it, and one that reaches past it is brought back inside.
//!
//! A window is fitted as it appears, which is the first its size is known, so a new window
//! never opens hanging off the bottom of the screen. It's fitted again whenever its client
//! changes its size unasked, and whenever the room changes, as when a screen is unplugged.
//! A window that has been on the screen it ends up on is put back where it was there first
//! (`crate::wm::screen_memory`), and fitting is for the rest.
//! Clients are also told how much room there is before they first draw, so the ones that
//! listen open at a size that fits to begin with.
//!
//! Fullscreen windows cover their screen, and snapped and maximized ones have places worked
//! out from the same room, as do the windows a layout puts in place (`crate::wm::layouts`), so
//! none of those are touched here. Nor is a window in the middle of a drag, which is the
//! user's to place. `crate::wm::claim` has which of these a window is.

use std::cell::Cell;

use smithay::{
    desktop::Window,
    utils::{Logical, Point, Rectangle, Size},
};

use crate::{
    protocols::handlers::send_pending,
    state::State,
    ui::titlebar,
    wm::claim::{self, Claim},
    wm::resize::window_size_limits,
    wm::squeeze::inset_for_moves,
};

/// The size a window had when it last committed, kept in its user data, to tell when its
/// client changes it.
#[derive(Default)]
struct SeenSize(Cell<Size<i32, Logical>>);

/// How a commit changed a window's size.
pub enum SizeChange {
    /// It has something drawn for the first time.
    Appeared,
    /// Its client has drawn it at another size.
    Resized,
}

/// Call after a window commits, each time, to note the size it has now. Returns how that
/// differs from the size it had at its last commit, if it does.
pub fn size_change(window: &Window) -> Option<SizeChange> {
    let size = window.geometry().size;
    let seen = window.user_data().get_or_insert(SeenSize::default);
    let before = seen.0.replace(size);
    if size.is_empty() || size == before {
        None
    } else if before.is_empty() {
        Some(SizeChange::Appeared)
    } else {
        Some(SizeChange::Resized)
    }
}

impl State {
    /// Fits `window` after a commit that changed its size as `change` has it, for a window
    /// that nothing else is keeping in place.
    pub fn fit_resized(&mut self, window: &Window, change: SizeChange) {
        match change {
            SizeChange::Appeared => {
                // A window so big that most of it is on the next screen along still belongs
                // on the screen it was opened on.
                let Some(location) = self.space.element_location(window) else {
                    return;
                };
                let area = self.usable_area_at(location.to_f64());
                self.fit_window_in(window, area);
            }
            SizeChange::Resized => self.fit_window(window),
        }
    }

    /// Brings `window` within the room on its screen, asking its client for a smaller size
    /// if it's too big for that.
    pub fn fit_window(&mut self, window: &Window) {
        let area = self.usable_area_of(window);
        self.fit_window_in(window, area);
    }

    /// Call when the room for windows has changed, to fit every window to what there is now.
    pub fn refit_windows(&mut self) {
        let windows: Vec<Window> = self.space.elements().cloned().collect();
        // What clients are told fits goes out with the configure asking for a new size, for
        // the windows that get one.
        for window in &windows {
            let area = self.usable_area_of(window);
            self.set_bounds(window, area);
        }
        self.refit_snapped_windows();
        for window in &windows {
            self.fit_window(window);
            if let Some(toplevel) = window.toplevel() {
                send_pending(toplevel);
            }
        }
    }

    /// Sets how big `window`'s client is told a window can be to fit in `area`, which goes
    /// out with the window's next configure. A client that's left to pick its own size, as
    /// every new window's is, can keep within it.
    pub fn set_bounds(&self, window: &Window, area: Rectangle<i32, Logical>) {
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        let Some(room) = self.room_in(area) else {
            return;
        };
        let height = (room.size.h - titlebar::height(window)).max(1);
        toplevel.with_pending_state(|state| state.bounds = Some((room.size.w, height).into()));
    }

    /// Sets how big `window`'s client is told a window can be to all of `area`, with no
    /// margin kept, for a window that fills it.
    pub fn set_bounds_to_all_of(&self, window: &Window, area: Rectangle<i32, Logical>) {
        let Some(toplevel) = window.toplevel().filter(|_| !area.size.is_empty()) else {
            return;
        };
        let height = (area.size.h - titlebar::height(window)).max(1);
        toplevel.with_pending_state(|state| state.bounds = Some((area.size.w, height).into()));
    }

    /// Where a window that would be at `rect`, title bar left out, goes to fit in `area`. An
    /// empty size, which leaves the size to the client, stays empty.
    pub fn fitted_geometry(
        &self,
        window: &Window,
        rect: Rectangle<i32, Logical>,
        area: Rectangle<i32, Logical>,
    ) -> Rectangle<i32, Logical> {
        let Some(room) = self.room_in(area) else {
            return rect;
        };
        let titlebar = titlebar::height(window);
        let frame = titlebar::framed(window, rect);
        let fitted = fitted_frame(frame, room, self.smallest_frame(window));
        let size = if rect.size.is_empty() {
            rect.size
        } else {
            (fitted.size.w, fitted.size.h - titlebar).into()
        };
        Rectangle::new(fitted.loc + Point::from((0, titlebar)), size)
    }

    fn fit_window_in(&mut self, window: &Window, area: Rectangle<i32, Logical>) {
        // A fullscreen window covers its screen, and a snapped one has a place worked out
        // from the same room.
        if claim::of(window).has_place() {
            return;
        }
        // A layout has already found room for the windows it places.
        if self.is_placed_by_layout(window) {
            return;
        }
        // The size a window is drawn at says nothing until it has caught up with the size it
        // had on this screen. It's fitted when it draws at that.
        if claim::is_being_restored(window) {
            return;
        }
        // A window that hasn't drawn yet is fitted when it appears.
        if window.geometry().size.is_empty() {
            return;
        }
        let Some(frame) = self.window_frame(window) else {
            return;
        };
        let Some(room) = self.room_in(area) else {
            return;
        };
        let fitted = fitted_frame(frame, room, self.smallest_frame(window));
        if fitted == frame {
            return;
        }

        claim::change(window, Claim::drop_drag);
        let titlebar = titlebar::height(window);
        self.move_window(window, fitted.loc + Point::from((0, titlebar)));
        if fitted.size != frame.size {
            if let Some(toplevel) = window.toplevel().filter(|toplevel| toplevel.alive()) {
                let size = (fitted.size.w, fitted.size.h - titlebar).into();
                toplevel.with_pending_state(|state| state.size = Some(size));
                send_pending(toplevel);
            }
        }
        self.queue_redraw();
    }

    /// The part of `area`, which is what panels leave of a screen, that windows keep to.
    /// `None` when there's no screen to have any room on.
    pub(crate) fn room_in(&self, area: Rectangle<i32, Logical>) -> Option<Rectangle<i32, Logical>> {
        (!area.size.is_empty()).then(|| inset_for_moves(area, self.config.window_margin))
    }

    /// The smallest frame `window` can have, title bar included.
    pub(crate) fn smallest_frame(&self, window: &Window) -> Size<i32, Logical> {
        let titlebar = titlebar::height(window);
        let (min, _) = window
            .toplevel()
            .map_or_else(|| ((1, 1).into(), (1, 1).into()), window_size_limits);
        (min.w, min.h.saturating_add(titlebar)).into()
    }
}

/// `frame` brought within `room`: shrunk to the room's size where it's bigger, though not
/// below `min`, and then moved the least it takes to be wholly inside. A frame that `min`
/// keeps too big for the room starts at the room's top left, where its title bar can be
/// reached. Nothing here ever makes a frame bigger.
pub(crate) fn fitted_frame(
    frame: Rectangle<i32, Logical>,
    room: Rectangle<i32, Logical>,
    min: Size<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let fit = |start: i32, length: i32, room_start: i32, room_length: i32, min: i32| {
        let fitted = length.min(room_length.max(min.min(length)));
        let start = start.min(room_start + room_length - fitted).max(room_start);
        (start, fitted)
    };
    let (x, w) = fit(frame.loc.x, frame.size.w, room.loc.x, room.size.w, min.w);
    let (y, h) = fit(frame.loc.y, frame.size.h, room.loc.y, room.size.h, min.h);
    Rectangle::new((x, y).into(), (w, h).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1000x700 screen with a 40 pixel panel along the top, and a 10 pixel margin.
    fn room() -> Rectangle<i32, Logical> {
        Rectangle::new((10, 50).into(), (980, 640).into())
    }

    fn fit(x: i32, y: i32, w: i32, h: i32) -> (i32, i32, i32, i32) {
        let frame = Rectangle::new((x, y).into(), (w, h).into());
        let fitted = fitted_frame(frame, room(), (96, 76).into());
        (fitted.loc.x, fitted.loc.y, fitted.size.w, fitted.size.h)
    }

    #[test]
    fn windows_inside_the_room_stay_as_they_are() {
        assert_eq!(fit(100, 100, 400, 200), (100, 100, 400, 200));
        // Right up against every side.
        assert_eq!(fit(10, 50, 980, 640), (10, 50, 980, 640));
    }

    #[test]
    fn a_window_too_wide_shrinks_to_the_width_there_is() {
        assert_eq!(fit(64, 92, 1600, 300), (10, 92, 980, 300));
    }

    #[test]
    fn a_window_too_tall_shrinks_to_the_height_there_is() {
        assert_eq!(fit(64, 92, 400, 900), (64, 50, 400, 640));
    }

    #[test]
    fn a_window_too_big_both_ways_fills_the_room() {
        assert_eq!(fit(64, 92, 3000, 2000), (10, 50, 980, 640));
    }

    #[test]
    fn a_window_off_the_bottom_moves_up() {
        assert_eq!(fit(288, 316, 800, 600), (190, 90, 800, 600));
        assert_eq!(fit(100, 600, 400, 200), (100, 490, 400, 200));
    }

    #[test]
    fn a_window_past_any_other_side_moves_back_in() {
        assert_eq!(fit(800, 100, 400, 200), (590, 100, 400, 200));
        assert_eq!(fit(-50, 100, 400, 200), (10, 100, 400, 200));
        assert_eq!(fit(100, 0, 400, 200), (100, 50, 400, 200));
    }

    #[test]
    fn a_window_that_cant_shrink_enough_starts_at_the_top_left() {
        let frame = Rectangle::new((300, 300).into(), (1200, 900).into());
        let fitted = fitted_frame(frame, room(), (1100, 800).into());
        assert_eq!(fitted, Rectangle::new((10, 50).into(), (1100, 800).into()));
    }

    #[test]
    fn fitting_never_grows_a_window() {
        // Smaller than the minimum it claims.
        let frame = Rectangle::new((100, 100).into(), (50, 40).into());
        let fitted = fitted_frame(frame, room(), (96, 76).into());
        assert_eq!(fitted, frame);
    }
}
