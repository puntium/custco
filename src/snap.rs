use std::cell::RefCell;

use smithay::{
    desktop::Window,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{Logical, Point, Rectangle, Serial},
    wayland::shell::xdg::ToplevelSurface,
};

use crate::{fullscreen, state::State, titlebar};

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

    /// The slot's frame, title bar included, in `area`, with `margin` around it and between
    /// it and the slots next to it.
    fn frame(self, area: Rectangle<i32, Logical>, margin: i32) -> Rectangle<i32, Logical> {
        let width = area.size.w - 2 * margin;
        let height = area.size.h - 2 * margin;
        let left_width = (width - margin) / 2;
        let top_height = (height - margin) / 2;

        let (x, w) = match self.side {
            Side::Left => (0, left_width),
            Side::Right => (left_width + margin, width - margin - left_width),
        };
        let (y, h) = match self.span {
            Span::Top => (0, top_height),
            Span::Full => (0, height),
            Span::Bottom => (top_height + margin, height - margin - top_height),
        };

        Rectangle::new(
            (area.loc.x + margin + x, area.loc.y + margin + y).into(),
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

/// A place a window is put in, rather than left wherever it was dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Slot(Slot),
    /// Filling the whole of the screen that panels leave.
    Maximized,
}

/// Where a window goes from `place`, with `None` being its unsnapped place. Up maximizes an
/// unsnapped window, and Down puts it back. A maximized window snaps to a half as an unsnapped
/// one would.
fn next_place(place: Option<Place>, direction: Direction) -> Option<Place> {
    match place {
        Some(Place::Slot(slot)) => next_slot(Some(slot), direction).map(Place::Slot),
        Some(Place::Maximized) => match direction {
            Direction::Up => place,
            Direction::Down => None,
            Direction::Left | Direction::Right => next_slot(None, direction).map(Place::Slot),
        },
        None if direction == Direction::Up => Some(Place::Maximized),
        None => next_slot(None, direction).map(Place::Slot),
    }
}

/// A snapped or maximized window, and where it goes back to.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Snapped {
    place: Place,
    unsnapped: Rectangle<i32, Logical>,
}

type WindowSnap = RefCell<Option<Snapped>>;

/// A window's snap, set aside while it's fullscreen, to go back to afterwards.
pub struct SetAside(Option<Snapped>);

/// Where a window is and how it's snapped.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Kept {
    /// The window's geometry, title bar left out.
    rect: Rectangle<i32, Logical>,
    snapped: Option<Snapped>,
}

impl Kept {
    /// The window's geometry, title bar left out, which for a snapped window is where its
    /// snap has it.
    pub fn rect(&self) -> Rectangle<i32, Logical> {
        self.rect
    }

    /// The same place `offset` away, along with where the window goes back to when it's
    /// unsnapped.
    pub fn moved_by(mut self, offset: Point<i32, Logical>) -> Self {
        self.rect.loc += offset;
        if let Some(snapped) = &mut self.snapped {
            snapped.unsnapped.loc += offset;
        }
        self
    }
}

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
        if fullscreen::is_fullscreen(&window) {
            return;
        }
        // Clients can't be configured until they've had their first configure.
        if !window
            .toplevel()
            .is_some_and(|toplevel| toplevel.is_initial_configure_sent())
        {
            return;
        }

        let place = snap_of(&window).borrow().map(|snapped| snapped.place);
        let next = next_place(place, direction);
        if next == place {
            return;
        }
        let here = Rectangle::new(location, window.geometry().size);
        self.glide(&window, |state| state.move_to_place(&window, here, next));
    }

    /// Maximizes `window`, or puts it back where it was if it already is, gliding it there.
    /// A window that hasn't been shown yet, asking to start out maximized, just starts out so.
    pub fn toggle_maximize(&mut self, window: &Window) {
        let Some(location) = self.space.element_location(window) else {
            return;
        };
        let next = if is_maximized(window) {
            None
        } else {
            Some(Place::Maximized)
        };
        let here = Rectangle::new(location, window.geometry().size);
        // Going back to a size the client never had, because it started out maximized, leaves
        // the size to the client, which doesn't glide.
        self.glide(window, |state| state.move_to_place(window, here, next));
    }

    /// Maximizes `window` or puts it back, whichever `maximized` asks for, and returns whether
    /// that changed anything. Neither fullscreen windows nor ones off the screen have anywhere
    /// to maximize to, so those stay as they are.
    pub fn set_maximized(&mut self, window: &Window, maximized: bool) -> bool {
        let stays = fullscreen::is_fullscreen(window) || !self.is_on_screen(window);
        if stays || is_maximized(window) == maximized {
            return false;
        }
        self.toggle_maximize(window);
        true
    }

    /// Puts `window` in `place`, and returns where it went and the configure asking for its
    /// new size. `here` is where the window is unsnapped, if it isn't snapped now.
    fn move_to_place(
        &mut self,
        window: &Window,
        here: Rectangle<i32, Logical>,
        place: Option<Place>,
    ) -> (Rectangle<i32, Logical>, Option<Serial>) {
        let snapped = *snap_of(window).borrow();
        let area = self.usable_area_of(window);
        let unsnapped = snapped.map_or(here, |snapped| snapped.unsnapped);
        let target = self.target_in(window, place, unsnapped, area);

        *snap_of(window).borrow_mut() = place.map(|place| Snapped { place, unsnapped });
        let maximized = place == Some(Place::Maximized);
        (target, self.place_window(window, target, maximized))
    }

    /// Where `window`'s geometry goes for `place` in `area`, which is what panels leave of a
    /// screen. With no place, that's `unsnapped`, brought within the area.
    fn target_in(
        &self,
        window: &Window,
        place: Option<Place>,
        unsnapped: Rectangle<i32, Logical>,
        area: Rectangle<i32, Logical>,
    ) -> Rectangle<i32, Logical> {
        let titlebar = titlebar::height(window);
        let margin = self.config.window_margin;
        match place {
            Some(Place::Slot(slot)) => surface_area(slot.frame(area, margin), titlebar),
            Some(Place::Maximized) => surface_area(maximized_frame(area, margin), titlebar),
            // The screen may have less room now than when the window was last there.
            None => self.fitted_geometry(window, unsnapped, area),
        }
    }

    /// Where `window` is and how it's snapped. Nothing for a window that's off screen, or
    /// fullscreen, which isn't a place a window is kept in.
    fn kept(&self, window: &Window) -> Option<Kept> {
        if fullscreen::is_fullscreen(window) {
            return None;
        }
        let location = self.space.element_location(window)?;
        Some(self.kept_at(window, location))
    }

    /// How `window` is snapped and how big it is, as a window at `location`, which is where
    /// it is on screen or where it will be when it's back there.
    pub fn kept_at(&self, window: &Window, location: Point<i32, Logical>) -> Kept {
        // The size last asked of the client is where the window is headed, which it may not
        // have drawn at yet.
        let asked = window
            .toplevel()
            .and_then(|toplevel| toplevel.with_pending_state(|state| state.size))
            .filter(|size| !size.is_empty());
        Kept {
            rect: Rectangle::new(location, asked.unwrap_or(window.geometry().size)),
            snapped: *snap_of(window).borrow(),
        }
    }

    /// Puts `window` back the way `kept` has it, snapped or not, on the screen whose room
    /// for windows is `area`: in its snap's place there, or where it was, brought within the
    /// room. A window that's off screen stays off, and comes back there. Returns the
    /// configure asking for its size.
    pub fn put_back(
        &mut self,
        window: &Window,
        kept: Kept,
        area: Rectangle<i32, Logical>,
    ) -> Option<Serial> {
        let place = kept.snapped.map(|snapped| snapped.place);
        let unsnapped = kept.snapped.map_or(kept.rect, |snapped| snapped.unsnapped);
        let target = self.target_in(window, place, unsnapped, area);
        *snap_of(window).borrow_mut() = kept.snapped;
        let maximized = place == Some(Place::Maximized);
        if self.is_on_screen(window) {
            return self.place_window(window, target, maximized);
        }
        crate::layouts::set_whereabouts(window, target.loc);
        ask_for(window.toplevel()?, target, maximized)
    }

    /// Puts `window` at `target`, title bar left out, as a window that isn't snapped, on
    /// screen if it wasn't. Returns where it went and the configure asking for its size, as
    /// `glide` wants them.
    pub fn put_at(
        &mut self,
        window: &Window,
        target: Rectangle<i32, Logical>,
    ) -> (Rectangle<i32, Logical>, Option<Serial>) {
        *snap_of(window).borrow_mut() = None;
        (target, self.place_window(window, target, false))
    }

    /// Whether `window` is at `target`, title bar left out, or on its way to being, and isn't
    /// snapped.
    pub fn is_at(&self, window: &Window, target: Rectangle<i32, Logical>) -> bool {
        self.kept(window).is_some_and(|kept| {
            kept.snapped.is_none() && kept.rect == target && !is_shown_maximized(window)
        })
    }

    /// Puts every snapped and maximized window back in its place, for when the margin
    /// changes. The stacking order stays as it is.
    pub fn refit_snapped_windows(&mut self) {
        let stack: Vec<Window> = self.space.elements().cloned().collect();
        for window in &stack {
            let Some(place) = snap_of(window).borrow().map(|snapped| snapped.place) else {
                continue;
            };
            let Some(location) = self.space.element_location(window) else {
                continue;
            };
            let here = Rectangle::new(location, window.geometry().size);
            self.move_to_place(window, here, Some(place));
        }
        // Placing a window raises it, so this puts the stack back the way it was.
        self.restore_stack(&stack);
    }

    /// Takes `window`'s snap away, without telling the client, for it to go fullscreen.
    pub fn set_snap_aside(&mut self, window: &Window) -> SetAside {
        SetAside(snap_of(window).borrow_mut().take())
    }

    /// Puts `window` back in the place it had before its snap was set aside, which was `here`
    /// if it wasn't snapped, and returns where it went and the configure asking for its size.
    pub fn restore_set_aside(
        &mut self,
        window: &Window,
        set_aside: SetAside,
        here: Rectangle<i32, Logical>,
    ) -> (Rectangle<i32, Logical>, Option<Serial>) {
        let place = set_aside.0.map(|snapped| snapped.place);
        *snap_of(window).borrow_mut() = set_aside.0;
        self.move_to_place(window, here, place)
    }

    /// Makes a snapped or maximized window's current place its unsnapped one.
    pub fn forget_snap(&mut self, window: &Window) {
        let was_maximized = is_maximized(window);
        *snap_of(window).borrow_mut() = None;
        if was_maximized {
            if let Some(toplevel) = window.toplevel().filter(|toplevel| toplevel.alive()) {
                toplevel.with_pending_state(|state| {
                    state.states.unset(xdg_toplevel::State::Maximized);
                });
                toplevel.send_pending_configure();
            }
        }
    }

    fn place_window(
        &mut self,
        window: &Window,
        target: Rectangle<i32, Logical>,
        maximized: bool,
    ) -> Option<Serial> {
        let toplevel = window.toplevel()?;
        self.drop_resize_anchor(window);
        self.drop_squeeze(window);
        self.map_window(window, target.loc, false);
        ask_for(toplevel, target, maximized)
    }
}

/// Asks a window's client for the size of `target`, maximized or not, and returns the
/// configure that asks.
fn ask_for(
    toplevel: &ToplevelSurface,
    target: Rectangle<i32, Logical>,
    maximized: bool,
) -> Option<Serial> {
    toplevel.with_pending_state(|state| {
        state.size = Some(target.size);
        if maximized {
            state.states.set(xdg_toplevel::State::Maximized);
        } else {
            state.states.unset(xdg_toplevel::State::Maximized);
        }
    });
    // Before its first configure, a client gets all this in that.
    if toplevel.is_initial_configure_sent() {
        toplevel.send_pending_configure()
    } else {
        None
    }
}

/// Whether `window` is snapped anywhere, maximized included.
pub fn is_snapped(window: &Window) -> bool {
    snap_of(window).borrow().is_some()
}

/// Whether `window`'s client has been told it's maximized.
fn is_shown_maximized(window: &Window) -> bool {
    window.toplevel().is_some_and(|toplevel| {
        toplevel.with_pending_state(|state| state.states.contains(xdg_toplevel::State::Maximized))
    })
}

/// Whether `window` is maximized.
pub fn is_maximized(window: &Window) -> bool {
    snap_of(window)
        .borrow()
        .is_some_and(|snapped| snapped.place == Place::Maximized)
}

/// A maximized window's frame, title bar included, in `area`, with `margin` all round, as
/// snapped windows have.
fn maximized_frame(area: Rectangle<i32, Logical>, margin: i32) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (area.loc.x + margin, area.loc.y + margin).into(),
        (area.size.w - 2 * margin, area.size.h - 2 * margin).into(),
    )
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

    const MARGIN: i32 = 10;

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
    fn up_maximizes_unsnapped_windows_and_down_puts_them_back() {
        assert_eq!(next_place(None, Up), Some(Place::Maximized));
        assert_eq!(next_place(Some(Place::Maximized), Down), None);
        assert_eq!(next_place(None, Down), None);
    }

    #[test]
    fn up_still_steps_through_a_side() {
        let left = LEFT.map(Place::Slot);
        assert_eq!(next_place(left, Up), TOP_LEFT.map(Place::Slot));
    }

    #[test]
    fn maximized_windows_snap_like_unsnapped_ones() {
        let maximized = Some(Place::Maximized);
        assert_eq!(next_place(maximized, Left), LEFT.map(Place::Slot));
        assert_eq!(next_place(maximized, Right), RIGHT.map(Place::Slot));
        assert_eq!(next_place(maximized, Up), maximized);
        assert_eq!(next_place(maximized, Down), None);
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
        let left = LEFT.unwrap().frame(area(), MARGIN);
        let right = RIGHT.unwrap().frame(area(), MARGIN);
        assert_eq!(left, Rectangle::new((10, 50).into(), (485, 640).into()));
        assert_eq!(right, Rectangle::new((505, 50).into(), (485, 640).into()));
    }

    #[test]
    fn maximized_windows_keep_the_margin_all_round() {
        let maximized = maximized_frame(area(), MARGIN);
        assert_eq!(
            maximized,
            Rectangle::new((10, 50).into(), (980, 640).into())
        );
        // Lined up with the outer edges of the halves.
        let left = LEFT.unwrap().frame(area(), MARGIN);
        let right = RIGHT.unwrap().frame(area(), MARGIN);
        assert_eq!(maximized.loc, left.loc);
        assert_eq!(
            maximized.loc.x + maximized.size.w,
            right.loc.x + right.size.w
        );
    }

    #[test]
    fn quarters_keep_the_margin_between_them() {
        let top = TOP_LEFT.unwrap().frame(area(), MARGIN);
        let bottom = BOTTOM_LEFT.unwrap().frame(area(), MARGIN);
        assert_eq!(top, Rectangle::new((10, 50).into(), (485, 315).into()));
        assert_eq!(bottom, Rectangle::new((10, 375).into(), (485, 315).into()));
    }

    #[test]
    fn odd_sizes_lose_no_pixels() {
        let area = Rectangle::new((0, 0).into(), (1001, 701).into());
        let left = LEFT.unwrap().frame(area, MARGIN);
        let right = RIGHT.unwrap().frame(area, MARGIN);
        assert_eq!(right.loc.x, left.loc.x + left.size.w + MARGIN);
        assert_eq!(right.loc.x + right.size.w, 1001 - MARGIN);

        let top = TOP_RIGHT.unwrap().frame(area, MARGIN);
        let bottom = BOTTOM_RIGHT.unwrap().frame(area, MARGIN);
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
