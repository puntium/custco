use std::cell::RefCell;

use smithay::{
    desktop::Window,
    utils::{Logical, Rectangle},
};

use crate::{layers::with_reachable_titlebar, state::State, titlebar};

/// The gap around snapped windows, and between them.
const MARGIN: i32 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Span {
    Top,
    Full,
    Bottom,
}

/// A part of the screen that a window can snap to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slot {
    side: Side,
    span: Span,
}

impl Slot {
    const fn new(side: Side, span: Span) -> Self {
        Self { side, span }
    }

    /// The slot's frame, title bar included, in `area`.
    fn frame(self, area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        let width = area.size.w - 2 * MARGIN;
        let height = area.size.h - 2 * MARGIN;
        let left_width = (width - MARGIN) / 2;
        let top_height = (height - MARGIN) / 2;

        let (x, w) = match self.side {
            Side::Left => (0, left_width),
            Side::Right => (left_width + MARGIN, width - MARGIN - left_width),
        };
        let (y, h) = match self.span {
            Span::Top => (0, top_height),
            Span::Full => (0, height),
            Span::Bottom => (top_height + MARGIN, height - MARGIN - top_height),
        };

        Rectangle::new(
            (area.loc.x + MARGIN + x, area.loc.y + MARGIN + y).into(),
            (w, h).into(),
        )
    }
}

/// Where a window goes from `slot`, with `None` being its unsnapped place.
fn next_slot(slot: Option<Slot>, direction: Direction) -> Option<Slot> {
    use Direction::*;

    let Some(slot) = slot else {
        return match direction {
            Left => Some(Slot::new(Side::Left, Span::Full)),
            Right => Some(Slot::new(Side::Right, Span::Full)),
            Up | Down => None,
        };
    };

    let side = |side| Some(Slot::new(side, slot.span));
    let span = |span| Some(Slot::new(slot.side, span));
    match (slot.side, slot.span, direction) {
        // Leaving a half the way it didn't come from undoes the snap.
        (Side::Left, Span::Full, Right) | (Side::Right, Span::Full, Left) => None,
        (Side::Left, _, Right) => side(Side::Right),
        (Side::Right, _, Left) => side(Side::Left),
        (_, Span::Bottom, Up) | (_, Span::Top, Down) => span(Span::Full),
        (_, Span::Full, Up) => span(Span::Top),
        (_, Span::Full, Down) => span(Span::Bottom),
        _ => Some(slot),
    }
}

/// A snapped window, and where it goes back to.
#[derive(Clone, Copy)]
struct Snapped {
    slot: Slot,
    unsnapped: Rectangle<i32, Logical>,
}

type WindowSnap = RefCell<Option<Snapped>>;

fn snap_of(window: &Window) -> &WindowSnap {
    window.user_data().insert_if_missing(WindowSnap::default);
    window
        .user_data()
        .get::<WindowSnap>()
        .expect("just inserted")
}

impl State {
    /// Steps the focused window through the snap slots.
    pub fn snap_focused_window(&mut self, direction: Direction) {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if pointer.is_grabbed() {
            return;
        }
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        let Some(window) = keyboard
            .current_focus()
            .and_then(|surface| self.window_for_surface(&surface))
        else {
            return;
        };
        let Some(location) = self.space.element_location(&window) else {
            return;
        };
        // Clients can't be configured until they've had their first configure.
        if !window
            .toplevel()
            .is_some_and(|toplevel| toplevel.is_initial_configure_sent())
        {
            return;
        }

        let snapped = *snap_of(&window).borrow();
        let slot = snapped.map(|snapped| snapped.slot);
        let next = next_slot(slot, direction);
        if next == slot {
            return;
        }

        let area = self.usable_area_of(&window);
        let unsnapped = snapped.map_or_else(
            || Rectangle::new(location, window.geometry().size),
            |snapped| snapped.unsnapped,
        );
        let titlebar = titlebar::height(&window);
        let target = match next {
            Some(slot) => surface_area(slot.frame(area), titlebar),
            None => Rectangle::new(
                with_reachable_titlebar(unsnapped.loc, area, titlebar),
                unsnapped.size,
            ),
        };

        *snap_of(&window).borrow_mut() = next.map(|slot| Snapped { slot, unsnapped });
        self.place_window(&window, target);
    }

    /// Makes a snapped window's current place its unsnapped one.
    pub fn forget_snap(&mut self, window: &Window) {
        *snap_of(window).borrow_mut() = None;
    }

    fn place_window(&mut self, window: &Window, target: Rectangle<i32, Logical>) {
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        self.drop_resize_anchor(window);
        self.drop_squeeze(window);
        self.space.map_element(window.clone(), target.loc, false);
        toplevel.with_pending_state(|state| state.size = Some(target.size));
        toplevel.send_pending_configure();
    }
}

/// The part of `frame` below a title bar `titlebar` high, which is what a client sizes.
fn surface_area(frame: Rectangle<i32, Logical>, titlebar: i32) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (frame.loc.x, frame.loc.y + titlebar).into(),
        (frame.size.w.max(1), (frame.size.h - titlebar).max(1)).into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::titlebar::TITLEBAR_HEIGHT;
    use Direction::*;

    const LEFT: Option<Slot> = Some(Slot::new(Side::Left, Span::Full));
    const RIGHT: Option<Slot> = Some(Slot::new(Side::Right, Span::Full));
    const TOP_LEFT: Option<Slot> = Some(Slot::new(Side::Left, Span::Top));
    const BOTTOM_LEFT: Option<Slot> = Some(Slot::new(Side::Left, Span::Bottom));
    const TOP_RIGHT: Option<Slot> = Some(Slot::new(Side::Right, Span::Top));
    const BOTTOM_RIGHT: Option<Slot> = Some(Slot::new(Side::Right, Span::Bottom));

    fn walk(start: Option<Slot>, keys: &[Direction]) -> Vec<Option<Slot>> {
        keys.iter()
            .scan(start, |slot, &key| {
                *slot = next_slot(*slot, key);
                Some(*slot)
            })
            .collect()
    }

    /// A 1000x700 screen with a 40 pixel panel along the top.
    fn area() -> Rectangle<i32, Logical> {
        Rectangle::new((0, 40).into(), (1000, 660).into())
    }

    #[test]
    fn unsnapped_windows_snap_to_a_half() {
        assert_eq!(next_slot(None, Left), LEFT);
        assert_eq!(next_slot(None, Right), RIGHT);
    }

    #[test]
    fn up_and_down_leave_unsnapped_windows_alone() {
        assert_eq!(next_slot(None, Up), None);
        assert_eq!(next_slot(None, Down), None);
    }

    #[test]
    fn up_and_down_step_through_a_side() {
        assert_eq!(
            walk(LEFT, &[Up, Down, Down, Up]),
            [TOP_LEFT, LEFT, BOTTOM_LEFT, LEFT]
        );
        assert_eq!(
            walk(RIGHT, &[Up, Down, Down, Up]),
            [TOP_RIGHT, RIGHT, BOTTOM_RIGHT, RIGHT]
        );
    }

    #[test]
    fn steps_stop_at_the_ends_of_a_side() {
        assert_eq!(next_slot(TOP_LEFT, Up), TOP_LEFT);
        assert_eq!(next_slot(BOTTOM_LEFT, Down), BOTTOM_LEFT);
        assert_eq!(next_slot(LEFT, Left), LEFT);
        assert_eq!(next_slot(RIGHT, Right), RIGHT);
    }

    #[test]
    fn crossing_goes_through_the_unsnapped_place() {
        assert_eq!(walk(LEFT, &[Right, Right]), [None, RIGHT]);
        assert_eq!(walk(RIGHT, &[Left, Left]), [None, LEFT]);
    }

    #[test]
    fn quarters_cross_straight_to_the_other_side() {
        assert_eq!(next_slot(TOP_LEFT, Right), TOP_RIGHT);
        assert_eq!(next_slot(BOTTOM_RIGHT, Left), BOTTOM_LEFT);
    }

    #[test]
    fn halves_keep_the_margin_all_round() {
        let left = LEFT.unwrap().frame(area());
        let right = RIGHT.unwrap().frame(area());
        assert_eq!(left, Rectangle::new((10, 50).into(), (485, 640).into()));
        assert_eq!(right, Rectangle::new((505, 50).into(), (485, 640).into()));
    }

    #[test]
    fn quarters_keep_the_margin_between_them() {
        let top = TOP_LEFT.unwrap().frame(area());
        let bottom = BOTTOM_LEFT.unwrap().frame(area());
        assert_eq!(top, Rectangle::new((10, 50).into(), (485, 315).into()));
        assert_eq!(bottom, Rectangle::new((10, 375).into(), (485, 315).into()));
    }

    #[test]
    fn odd_sizes_lose_no_pixels() {
        let area = Rectangle::new((0, 0).into(), (1001, 701).into());
        let left = LEFT.unwrap().frame(area);
        let right = RIGHT.unwrap().frame(area);
        assert_eq!(right.loc.x, left.loc.x + left.size.w + MARGIN);
        assert_eq!(right.loc.x + right.size.w, 1001 - MARGIN);

        let top = TOP_RIGHT.unwrap().frame(area);
        let bottom = BOTTOM_RIGHT.unwrap().frame(area);
        assert_eq!(bottom.loc.y, top.loc.y + top.size.h + MARGIN);
        assert_eq!(bottom.loc.y + bottom.size.h, 701 - MARGIN);
    }

    #[test]
    fn the_title_bar_comes_out_of_the_frame() {
        let frame = Rectangle::new((10, 50).into(), (485, 640).into());
        let surface = surface_area(frame, TITLEBAR_HEIGHT);
        assert_eq!(surface.loc, (10, 50 + TITLEBAR_HEIGHT).into());
        assert_eq!(surface.size, (485, 640 - TITLEBAR_HEIGHT).into());
    }
}
