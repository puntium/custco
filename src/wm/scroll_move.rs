//! Two-finger scrolling that starts over a title bar, or anywhere on a window with Win held,
//! moves the window, as if it were dragged.

use std::time::{Duration, Instant};

use smithay::{
    backend::input::{AxisRelativeDirection, AxisSource},
    desktop::Window,
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::{
    layers::Under,
    state::{State, WindowPart},
    ui::titlebar,
    wm::squeeze::Squeeze,
};

/// Scroll events this far apart belong to different scrolls. Touchpads say when the fingers
/// lift, but a nested custco only hears that from hosts that pass it on.
const SCROLL_GAP: Duration = Duration::from_millis(200);

/// The scroll under way.
pub struct Scroll {
    last_event: Instant,
    target: Target,
}

/// Who a scroll goes to.
enum Target {
    Client,
    Move(ScrollMove),
}

struct ScrollMove {
    window: Window,
    squeeze: Squeeze,
    /// How far the scroll has moved the window, short of pushing that changes nothing.
    travel: Point<f64, Logical>,
    /// Where the pointer is on the frame. It goes along with the window, kept on the part the
    /// scroll started from, so that the next scroll moves the window again however it was
    /// squeezed.
    grab: Point<f64, Logical>,
    hold: Hold,
}

/// What part of a window a scroll took hold of it by.
#[derive(Clone, Copy)]
enum Hold {
    Titlebar,
    /// Anywhere on the window, with Win held.
    Anywhere,
}

impl Scroll {
    pub fn is_over(&self, now: Instant) -> bool {
        now.duration_since(self.last_event) > SCROLL_GAP
    }
}

/// Whether scrolling from `source` is a touchpad's, which the host's touchpad scrolling looks
/// like in a nested custco.
pub fn moves_windows(source: AxisSource) -> bool {
    matches!(source, AxisSource::Finger | AxisSource::Continuous)
}

/// A scroll amount as the fingers moved, undoing natural scrolling where it turned it around.
fn along_fingers(amount: f64, direction: AxisRelativeDirection) -> f64 {
    match direction {
        AxisRelativeDirection::Identical => amount,
        AxisRelativeDirection::Inverted => -amount,
    }
}

impl State {
    /// Handles a touchpad scroll event, returning whether it moved a window rather than being
    /// for the client under the pointer. `amounts` are horizontal then vertical, and a scroll
    /// ends when both are zero. `directions` say, for each axis, whether the amount goes along
    /// with the fingers or natural scrolling has turned it around.
    pub fn scroll_move(
        &mut self,
        amounts: [f64; 2],
        directions: [AxisRelativeDirection; 2],
        time: u32,
    ) -> bool {
        let now = Instant::now();
        let ended = amounts == [0.0, 0.0];
        if self
            .scroll
            .as_ref()
            .is_none_or(|scroll| scroll.is_over(now))
        {
            self.end_scroll();
            self.scroll = Some(self.start_scroll());
        }
        let Some(scroll) = &mut self.scroll else {
            return false;
        };
        scroll.last_event = now;

        // The window goes along with the fingers, whichever way the content in one would
        // scroll.
        let [x, y] = [0, 1].map(|axis| along_fingers(amounts[axis], directions[axis]));
        let delta = Point::from((x, y));
        let moved = match scroll.target {
            Target::Move(_) => {
                self.drag_by_scroll(delta, time);
                true
            }
            Target::Client => false,
        };

        if ended {
            self.end_scroll();
        }
        moved
    }

    /// Any other pointer input means the scroll is over.
    pub fn end_scroll(&mut self) {
        match self.scroll.take().map(|scroll| scroll.target) {
            Some(Target::Move(scroll_move)) => self.end_squeeze(&scroll_move.window),
            Some(Target::Client) | None => {}
        }
    }

    /// Whether a scroll under way is moving a window.
    pub fn scroll_has_window(&self) -> bool {
        self.scroll.as_ref().is_some_and(|scroll| {
            !scroll.is_over(Instant::now()) && !matches!(scroll.target, Target::Client)
        })
    }

    /// The window that scrolling right now would move: the one a scroll under way is moving,
    /// or else the one under the pointer that a scroll would take hold of.
    pub fn scroll_movable_window(&self) -> Option<Window> {
        match &self.scroll {
            Some(scroll) if !scroll.is_over(Instant::now()) => match &scroll.target {
                Target::Move(scroll_move) => Some(scroll_move.window.clone()),
                Target::Client => None,
            },
            _ => self.holdable_under_pointer().map(|(window, _)| window),
        }
    }

    /// The window under the pointer that a scroll starting now would take hold of, and how:
    /// any window with Win held, or else one whose title bar is under the pointer. None while
    /// a drag has the pointer.
    fn holdable_under_pointer(&self) -> Option<(Window, Hold)> {
        if self.switching_group().is_some() {
            return None;
        }
        let pointer = self.pointer();
        if pointer.is_grabbed() {
            return None;
        }
        let Some(Under::Window(window, part)) = self.under(pointer.current_location()) else {
            return None;
        };
        if self.win_held() {
            return Some((window, Hold::Anywhere));
        }
        match part {
            WindowPart::Titlebar | WindowPart::Button(_) => Some((window, Hold::Titlebar)),
            _ => None,
        }
    }

    fn start_scroll(&mut self) -> Scroll {
        let target = self.scroll_target();
        Scroll {
            last_event: Instant::now(),
            target,
        }
    }

    fn scroll_target(&mut self) -> Target {
        let Some((window, hold)) = self.holdable_under_pointer() else {
            return Target::Client;
        };
        let Some(frame) = self.window_frame(&window) else {
            return Target::Client;
        };
        let Some(squeeze) = self.begin_squeeze(&window) else {
            return Target::Client;
        };
        let grab = self.pointer_location() - frame.loc.to_f64();

        self.focus_window(&window, SERIAL_COUNTER.next_serial());
        Target::Move(ScrollMove {
            window,
            squeeze,
            travel: Point::default(),
            grab,
            hold,
        })
    }

    /// Moves the window by `delta`, as a drag would, and the pointer along with it.
    fn drag_by_scroll(&mut self, delta: Point<f64, Logical>, time: u32) {
        // Squeezing needs the state mutably, so the scroll is set aside meanwhile.
        let Some(mut scroll) = self.scroll.take() else {
            return;
        };
        let Target::Move(scroll_move) = &mut scroll.target else {
            self.scroll = Some(scroll);
            return;
        };
        let window = scroll_move.window.clone();

        // The window may have closed since the scroll started.
        if self.space.element_location(&window).is_none() {
            return;
        }

        let area = self.usable_area_at(self.pointer_location());
        let moved = self.squeeze_move(
            &window,
            &scroll_move.squeeze,
            scroll_move.travel + delta,
            area,
            false,
        );
        // A window that went fullscreen mid-scroll stays put, and the pointer with it.
        let Some((travel, frame)) = moved else {
            self.scroll = Some(scroll);
            return;
        };
        scroll_move.travel = travel;

        let grab = scroll_move.grab;
        let bottom = match scroll_move.hold {
            Hold::Titlebar => titlebar::height(&window),
            Hold::Anywhere => frame.size.h,
        };
        let pointer = frame.loc.to_f64()
            + Point::from((
                grab.x.clamp(0.0, f64::from(frame.size.w - 1)),
                grab.y.clamp(0.0, f64::from((bottom - 1).max(0))),
            ));
        self.scroll = Some(scroll);
        self.move_pointer(pointer, time);
    }
}
