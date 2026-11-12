//! Where a new window opens. Wayland gives a client no way to ask for a position, so this is
//! all custco's doing, going by what the window says about itself. One that names another
//! window as its parent, as a dialog does, opens in the middle of that window. One that says
//! it's modal and has no parent to go over opens in the middle of the screen the pointer is
//! on. Every other window keeps its place in the cascade.
//!
//! A window's parent and size aren't known when the client first makes it, so this is decided
//! as the window appears, which is when it first has something drawn. It hasn't been seen
//! anywhere before then, so it doesn't jump.

use std::cell::Cell;

use smithay::{
    desktop::Window,
    utils::{Logical, Point, Rectangle, Size},
};

use crate::{dialogs, fullscreen, snap, state::State, titlebar};

/// Whether a window has appeared, and so been placed, kept in its user data.
#[derive(Default)]
struct Placed(Cell<bool>);

impl State {
    /// Call after a window commits, to put it where it belongs if that made it appear.
    pub fn place_new_window(&mut self, window: &Window) {
        // A window that the current layout doesn't show is placed once it's on screen.
        if self.space.element_location(window).is_none() {
            return;
        }
        let placed = window.user_data().get_or_insert(Placed::default);
        let size = window.geometry().size;
        if placed.0.get() || size.is_empty() {
            return;
        }
        placed.0.set(true);

        // A window that opens snapped or fullscreen already has its place.
        if snap::is_snapped(window) || fullscreen::is_fullscreen(window) {
            return;
        }
        // A parent that isn't on screen, one the layout doesn't show say, gives nothing to go over.
        let over_parent = self.parent_of(window).and_then(|parent| {
            let parent_frame = self.window_frame(&parent)?;
            Some((parent_frame, self.usable_area_of(&parent)))
        });
        let (under, area) = match over_parent {
            Some(over_parent) => over_parent,
            None if dialogs::is_modal(window) => {
                let area = self.usable_area_at(self.pointer_location());
                (area, area)
            }
            None => return,
        };
        let titlebar = titlebar::height(window);
        let frame_size = Size::from((size.w, size.h + titlebar));
        let frame = kept_in(area, centered_over(under, frame_size));
        self.map_window(window, frame.loc + Point::from((0, titlebar)), false);
    }
}

/// A frame of `size` in the middle of `under`, hanging over its sides when it's the bigger.
fn centered_over(
    under: Rectangle<i32, Logical>,
    size: Size<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let x = under.loc.x + (under.size.w - size.w) / 2;
    let y = under.loc.y + (under.size.h - size.h) / 2;
    Rectangle::new((x, y).into(), size)
}

/// `frame` moved the least it takes to be inside `area`. One too big for `area` starts at its
/// top left, so that its title bar can be reached.
fn kept_in(
    area: Rectangle<i32, Logical>,
    frame: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let x = frame
        .loc
        .x
        .min(area.loc.x + area.size.w - frame.size.w)
        .max(area.loc.x);
    let y = frame
        .loc
        .y
        .min(area.loc.y + area.size.h - frame.size.h)
        .max(area.loc.y);
    Rectangle::new((x, y).into(), frame.size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn a_frame_goes_in_the_middle_of_its_parent() {
        let parent = rect(100, 40, 1000, 800);
        assert_eq!(
            centered_over(parent, (400, 300).into()),
            rect(400, 290, 400, 300)
        );
    }

    #[test]
    fn a_frame_bigger_than_its_parent_hangs_over_evenly() {
        let parent = rect(500, 400, 200, 100);
        assert_eq!(
            centered_over(parent, (400, 300).into()),
            rect(400, 300, 400, 300)
        );
    }

    #[test]
    fn a_frame_inside_the_area_stays_put() {
        let area = rect(0, 30, 1280, 770);
        assert_eq!(
            kept_in(area, rect(400, 290, 400, 300)),
            rect(400, 290, 400, 300)
        );
    }

    #[test]
    fn a_frame_over_an_edge_comes_back_inside() {
        let area = rect(0, 30, 1280, 770);
        assert_eq!(
            kept_in(area, rect(-50, 10, 400, 300)),
            rect(0, 30, 400, 300)
        );
        assert_eq!(
            kept_in(area, rect(1000, 600, 400, 300)),
            rect(880, 500, 400, 300)
        );
    }

    #[test]
    fn a_frame_too_big_for_the_area_starts_at_its_top_left() {
        let area = rect(0, 30, 1280, 770);
        assert_eq!(
            kept_in(area, rect(100, 100, 1400, 900)),
            rect(0, 30, 1400, 900)
        );
    }
}
