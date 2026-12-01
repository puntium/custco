//! A window moved against a side of the screen squeezes up against it rather than going off
//! it. The further it's pushed, the thinner it gets, and it grows taller to keep its area.
//! The top and bottom of the screen don't squeeze, but windows stop at them. Windows keep the
//! same margin from every side as snapped ones.

use smithay::{
    desktop::Window,
    utils::{Logical, Point, Rectangle, Serial, Size},
};

use crate::{
    state::State,
    ui::titlebar,
    wm::claim::{self, Claim},
    wm::resize::{has_committed, window_size_limits},
};

/// A move in progress, which can squeeze the window.
pub struct Squeeze {
    /// Where the frame would be if nothing stopped it, and the size it has wherever it fits.
    free_start: Rectangle<i32, Logical>,
    min: Size<i32, Logical>,
    max: Size<i32, Logical>,
}

/// Where a moved window is, and should be. It's the window's claim (`crate::wm::claim`) from the
/// first step of the move until something else places the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moved {
    /// Where the frame would be if nothing stopped it. A later move starts from here, so it
    /// can undo a squeeze.
    free: Rectangle<i32, Logical>,
    /// The frame the window should have, title bar included.
    target: Rectangle<i32, Logical>,
    area: Rectangle<i32, Logical>,
    moving: bool,
    /// Clients take a while to draw at a new size, so the window is laid out against the
    /// target whenever it commits, until it has caught up.
    laying_out: bool,
    last_serial: Option<Serial>,
}

impl Moved {
    /// Whether the window is still being laid out against where the move put it.
    pub fn is_laying_out(&self) -> bool {
        self.laying_out
    }

    /// A window that a move left at `frame`, still being laid out against it or not.
    #[cfg(test)]
    pub fn resting_at(frame: Rectangle<i32, Logical>, laying_out: bool) -> Self {
        Self {
            free: frame,
            target: frame,
            area: frame,
            moving: false,
            laying_out,
            last_serial: None,
        }
    }
}

/// How the last move left `window`, if nothing has placed it since.
fn moved(window: &Window) -> Option<Moved> {
    match claim::of(window) {
        Claim::Moved(moved) => Some(moved),
        _ => None,
    }
}

impl State {
    /// Sets up a move of `window`, which can then squeeze it.
    pub fn begin_squeeze(&mut self, window: &Window) -> Option<Squeeze> {
        let frame = self.window_frame(window)?;
        // A fullscreen window stays put.
        if !claim::change(window, Claim::begin_move) {
            return None;
        }

        // A window still squeezed from the last move picks up where that left off, unless
        // something else has moved or resized it since.
        let free_start = moved(window)
            .filter(|moved| moved.laying_out || moved.target == frame)
            .map_or(frame, |moved| moved.free);

        let (min, max) = window
            .toplevel()
            .map_or_else(|| ((1, 1).into(), frame.size), window_size_limits);
        let titlebar = titlebar::height(window);
        let with_titlebar = |size: Size<i32, Logical>| -> Size<i32, Logical> {
            (size.w, size.h.saturating_add(titlebar)).into()
        };
        Some(Squeeze {
            free_start,
            min: with_titlebar(min),
            max: with_titlebar(max),
        })
    }

    /// Moves `window` by `delta` from where the move started, or as near as it fits in
    /// `area`, squeezing it against the sides it's pushed into. Wherever that leaves it is
    /// its new unsnapped place. Returns how far it actually went, leaving out pushing that
    /// changes nothing, and the frame it's getting. A window that went fullscreen since the
    /// move started stays put, and nothing is returned for it.
    pub fn squeeze_move(
        &mut self,
        window: &Window,
        squeeze: &Squeeze,
        delta: Point<f64, Logical>,
        area: Rectangle<i32, Logical>,
        activate: bool,
    ) -> Option<(Point<f64, Logical>, Rectangle<i32, Logical>)> {
        if matches!(claim::of(window), Claim::Fullscreen(_)) {
            return None;
        }
        self.forget_snap(window);
        let area = inset_for_moves(area, self.config.window_margin);
        let mut free = squeeze.free_start;
        free.loc = (free.loc.to_f64() + delta).to_i32_round();
        let (free, target) = squeezed_frame(free, area, squeeze.min, squeeze.max);

        let mut serial = None;
        if let Some(toplevel) = window.toplevel().filter(|toplevel| toplevel.alive()) {
            let size = (target.size.w, target.size.h - titlebar::height(window)).into();
            toplevel.with_pending_state(|state| state.size = Some(size));
            serial = toplevel.send_pending_configure();
        }

        let last_serial = serial.or(moved(window).and_then(|moved| moved.last_serial));
        let moved = Moved {
            free,
            target,
            area,
            moving: true,
            laying_out: true,
            last_serial,
        };
        claim::change(window, |claim| claim.moved(moved));
        self.lay_out_squeezed(window, activate);

        Some(((free.loc - squeeze.free_start.loc).to_f64(), target))
    }

    /// Call when a move ends, leaving the window to settle into its last place.
    pub fn end_squeeze(&mut self, window: &Window) {
        claim::change(window, |claim| {
            if let Claim::Moved(moved) = claim {
                moved.moving = false;
                moved.laying_out = !settled(window, moved);
            }
        });
    }

    /// Call after a window that's being laid out against where a move put it commits, to
    /// keep it there at its new size.
    pub fn lay_out_moved(&mut self, window: &Window) {
        self.lay_out_squeezed(window, false);

        claim::change(window, |claim| {
            if let Claim::Moved(moved) = claim {
                if !moved.moving && settled(window, moved) {
                    moved.laying_out = false;
                }
            }
        });
    }

    /// Puts the window where its move has it, at whatever size it is right now.
    fn lay_out_squeezed(&mut self, window: &Window, activate: bool) {
        let Some(moved) = moved(window) else {
            return;
        };
        let size = window.geometry().size;
        let titlebar = titlebar::height(window);
        let frame = (size.w, size.h + titlebar).into();
        let location = align(frame, moved.target, moved.area) + Point::from((0, titlebar));
        if activate || self.space.element_location(window) != Some(location) {
            self.map_window(window, location, activate);
        }
    }
}

fn settled(window: &Window, moved: &Moved) -> bool {
    moved
        .last_serial
        .is_none_or(|serial| has_committed(window, serial))
}

/// The part of `area` a moved window keeps to: `margin` in from every side, the same as
/// snapped and maximized windows. Too big a margin for the area leaves at least a pixel.
pub fn inset_for_moves(area: Rectangle<i32, Logical>, margin: i32) -> Rectangle<i32, Logical> {
    let side = margin.min((area.size.w - 1) / 2).max(0);
    let end = margin.min((area.size.h - 1) / 2).max(0);
    Rectangle::new(
        (area.loc.x + side, area.loc.y + end).into(),
        (area.size.w - 2 * side, area.size.h - 2 * end).into(),
    )
}

/// The frame for a window whose frame would be `free` if nothing stopped it. Whatever sticks
/// out past a side of `area` comes off the window's width, and it grows taller to keep its
/// area, without going off the top or bottom.
///
/// Also returns `free` kept to where pushing further changes nothing, so that pulling back
/// starts to undo a squeeze straight away.
fn squeezed_frame(
    free: Rectangle<i32, Logical>,
    area: Rectangle<i32, Logical>,
    min: Size<i32, Logical>,
    max: Size<i32, Logical>,
) -> (Rectangle<i32, Logical>, Rectangle<i32, Logical>) {
    let (w, h) = (free.size.w, free.size.h);
    let area_right = area.loc.x + area.size.w;
    let area_bottom = area.loc.y + area.size.h;

    // Pushing a window that's as thin as it gets does nothing more.
    let min_w = min.w.min(w);
    let x = free
        .loc
        .x
        .min(area_right - min_w)
        .max(area.loc.x - (w - min_w));
    // The window stays between the panels and the bottom of the screen, or keeps its title
    // bar on screen if it's too tall for that.
    let y = free.loc.y.min(area_bottom - h).max(area.loc.y);
    let free = Rectangle::new((x, y).into(), free.size);

    let over = (area.loc.x - x).max(0) + (x + w - area_right).max(0);
    let new_w = (w - over).min(area.size.w).max(min_w);
    let new_x = if x < area.loc.x {
        area.loc.x
    } else if x + w > area_right {
        area_right - new_w
    } else {
        x
    };

    // Growing, from the middle.
    let grown = (f64::from(w) * f64::from(h) / f64::from(new_w)).round() as i32;
    let new_h = grown.min(max.h).min(area.size.h).max(h);
    let new_y = (y - (new_h - h) / 2)
        .min(area_bottom - new_h)
        .max(area.loc.y);

    (
        free,
        Rectangle::new((new_x, new_y).into(), (new_w, new_h).into()),
    )
}

/// Where a frame of `size` goes for `target`, while the client hasn't caught up with the
/// target's size. It keeps to the same sides of `area` as the target, or else its middle.
fn align(
    size: Size<i32, Logical>,
    target: Rectangle<i32, Logical>,
    area: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let area_right = area.loc.x + area.size.w;
    let at_left = target.loc.x <= area.loc.x;
    let at_right = target.loc.x + target.size.w >= area_right;
    let x = match (at_left, at_right) {
        (true, false) => area.loc.x,
        (false, true) => area_right - size.w,
        _ => target.loc.x + (target.size.w - size.w) / 2,
    };
    let x = x.min(area_right - size.w).max(area.loc.x);

    let bottom = (area.loc.y + area.size.h).max(target.loc.y + target.size.h);
    let y = (target.loc.y + (target.size.h - size.h) / 2)
        .min(bottom - size.h)
        .max(area.loc.y);
    (x, y).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1000x700 screen with a 40 pixel panel along the top.
    fn area() -> Rectangle<i32, Logical> {
        Rectangle::new((0, 40).into(), (1000, 660).into())
    }

    fn push(x: i32, y: i32) -> ((i32, i32), (i32, i32, i32, i32)) {
        let free = Rectangle::new((x, y).into(), (400, 200).into());
        let (free, frame) =
            squeezed_frame(free, area(), (96, 48).into(), (i32::MAX, i32::MAX).into());
        (
            (free.loc.x, free.loc.y),
            (frame.loc.x, frame.loc.y, frame.size.w, frame.size.h),
        )
    }

    fn squeeze(x: i32, y: i32) -> (i32, i32, i32, i32) {
        push(x, y).1
    }

    #[test]
    fn windows_that_fit_stay_as_they_are() {
        assert_eq!(squeeze(100, 100), (100, 100, 400, 200));
        assert_eq!(squeeze(600, 500), (600, 500, 400, 200));
    }

    #[test]
    fn pushing_into_a_side_squeezes_and_keeps_the_area() {
        // 100 pixels past the right side.
        assert_eq!(squeeze(700, 200), (700, 167, 300, 267));
        // 200 pixels past the left side.
        assert_eq!(squeeze(-200, 200), (0, 100, 200, 400));
    }

    #[test]
    fn the_top_and_bottom_dont_squeeze() {
        // The title bar stops at the panel.
        assert_eq!(push(300, -60), ((300, 40), (300, 40, 400, 200)));
        // The bottom edge stops at the bottom of the screen.
        assert_eq!(push(300, 600), ((300, 500), (300, 500, 400, 200)));
    }

    #[test]
    fn growth_stays_on_screen() {
        // Near the bottom, the extra height goes up.
        assert_eq!(squeeze(-200, 480), (0, 300, 200, 400));
        // Near the top, it goes down.
        assert_eq!(squeeze(-200, 60), (0, 40, 200, 400));
    }

    #[test]
    fn a_bottom_corner_squeezes_upwards() {
        assert_eq!(squeeze(-200, 600), (0, 300, 200, 400));
        assert_eq!(squeeze(700, 600), (700, 433, 300, 267));
    }

    #[test]
    fn windows_too_tall_for_the_screen_keep_their_title_bar_on_it() {
        let free = Rectangle::new((100, 300).into(), (400, 900).into());
        let (_, frame) = squeezed_frame(free, area(), (96, 48).into(), (i32::MAX, i32::MAX).into());
        assert_eq!(frame.loc, (100, 40).into());
    }

    #[test]
    fn squeezing_stops_at_the_minimum() {
        assert_eq!(
            push(2000, 200),
            ((1000 - 96, 200), (1000 - 96, 40, 96, 660))
        );
        assert_eq!(push(-2000, 200).0, (96 - 400, 200));
    }

    #[test]
    fn growth_stops_at_the_client_maximum() {
        let free = Rectangle::new((-200, 200).into(), (400, 200).into());
        let (_, frame) = squeezed_frame(free, area(), (96, 48).into(), (1000, 300).into());
        assert_eq!(frame.size, (200, 300).into());
    }

    #[test]
    fn moves_keep_the_margin_from_every_side() {
        let inset = inset_for_moves(area(), 10);
        assert_eq!(inset, Rectangle::new((10, 50).into(), (980, 640).into()));
        let squeeze = |x, y| {
            let free = Rectangle::new((x, y).into(), (400, 200).into());
            let frame = squeezed_frame(free, inset, (96, 48).into(), (i32::MAX, i32::MAX).into()).1;
            (frame.loc.x, frame.loc.y, frame.size.w, frame.size.h)
        };
        // Squeezing starts 10 pixels in from either side.
        assert_eq!(squeeze(690, 200), (690, 167, 300, 267));
        assert_eq!(squeeze(-190, 200), (10, 100, 200, 400));
        // The bottom edge stops 10 pixels up, and the title bar 10 pixels below the panel.
        assert_eq!(squeeze(300, 600), (300, 490, 400, 200));
        assert_eq!(squeeze(300, -60), (300, 50, 400, 200));
        // Growth from a squeeze stops at the margins too.
        assert_eq!(squeeze(-190, 60), (10, 50, 200, 400));
    }

    #[test]
    fn too_big_a_margin_leaves_some_room() {
        let inset = inset_for_moves(area(), 5000);
        assert_eq!(inset.size, (2, 2).into());
        assert_eq!(inset_for_moves(area(), 0), area());
    }

    #[test]
    fn lagging_sizes_keep_to_the_squeezed_side() {
        let target = Rectangle::new((700, 167).into(), (300, 267).into());
        assert_eq!(align((400, 200).into(), target, area()), (600, 200).into());
        let target = Rectangle::new((0, 100).into(), (200, 400).into());
        assert_eq!(align((400, 200).into(), target, area()), (0, 200).into());
    }
}
