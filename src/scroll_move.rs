//! Two-finger scrolling that starts over a title bar moves the window, as if it were dragged.

use std::time::{Duration, Instant};

use smithay::{
    backend::input::AxisSource,
    desktop::Window,
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::{
    layers::{with_reachable_titlebar, Under},
    state::{State, WindowPart},
};

/// Scroll events this far apart belong to different scrolls. Touchpads say when the fingers
/// lift, but a nested custco gets touchpad scrolling from the host without that.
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
    pointer_start: Point<f64, Logical>,
    window_start: Point<i32, Logical>,
}

impl Scroll {
    fn is_over(&self, now: Instant) -> bool {
        now.duration_since(self.last_event) > SCROLL_GAP
    }
}

/// Whether scrolling from `source` is a touchpad's, which the host's touchpad scrolling looks
/// like in a nested custco.
pub fn moves_windows(source: AxisSource) -> bool {
    matches!(source, AxisSource::Finger | AxisSource::Continuous)
}

impl State {
    /// Handles a touchpad scroll event, returning whether it moved a window rather than being
    /// for the client under the pointer. `amounts` are horizontal then vertical, and a scroll
    /// ends when both are zero.
    pub fn scroll_move(&mut self, amounts: [f64; 2], time: u32) -> bool {
        let now = Instant::now();
        let ended = amounts == [0.0, 0.0];
        if self
            .scroll
            .as_ref()
            .is_none_or(|scroll| scroll.is_over(now))
        {
            self.scroll = Some(self.start_scroll());
        }
        let Some(scroll) = &mut self.scroll else {
            return false;
        };
        scroll.last_event = now;

        let moved = match scroll.target {
            Target::Move(_) => {
                // Scrolling moves the window the way it moves the content in one.
                let delta = Point::from((-amounts[0], -amounts[1]));
                self.drag_by_scroll(delta, time);
                true
            }
            Target::Client => false,
        };

        if ended {
            self.scroll = None;
        }
        moved
    }

    /// Any other pointer input means the scroll is over.
    pub fn end_scroll(&mut self) {
        self.scroll = None;
    }

    /// The window that scrolling right now would move: the one a scroll under way is moving,
    /// or else the one whose title bar is under the pointer.
    pub fn scroll_movable_window(&self) -> Option<Window> {
        match &self.scroll {
            Some(scroll) if !scroll.is_over(Instant::now()) => match &scroll.target {
                Target::Move(scroll_move) => Some(scroll_move.window.clone()),
                Target::Client => None,
            },
            _ => self.titlebar_under_pointer(),
        }
    }

    /// The window whose title bar is under the pointer, unless a drag has the pointer.
    fn titlebar_under_pointer(&self) -> Option<Window> {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if pointer.is_grabbed() {
            return None;
        }
        match self.under(pointer.current_location()) {
            Some(Under::Window(window, WindowPart::Titlebar)) => Some(window),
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
        let Some(window) = self.titlebar_under_pointer() else {
            return Target::Client;
        };
        let pointer_start = self.pointer_location();
        let Some(window_start) = self.space.element_location(&window) else {
            return Target::Client;
        };

        self.focus_window(&window, SERIAL_COUNTER.next_serial());
        Target::Move(ScrollMove {
            window,
            pointer_start,
            window_start,
        })
    }

    /// Moves the pointer by `delta` and brings the window along, as a drag would.
    fn drag_by_scroll(&mut self, delta: Point<f64, Logical>, time: u32) {
        let Some(Scroll {
            target: Target::Move(scroll_move),
            ..
        }) = &self.scroll
        else {
            return;
        };
        let (window, pointer_start, window_start) = (
            scroll_move.window.clone(),
            scroll_move.pointer_start,
            scroll_move.window_start,
        );

        // The window may have closed since the scroll started.
        if self.space.element_location(&window).is_none() {
            self.scroll = None;
            return;
        }
        let current = self.pointer_location();
        let Some(target) = self.constrain_pointer(current, current + delta) else {
            return;
        };

        self.forget_snap(&window);
        let location = (window_start.to_f64() + (target - pointer_start)).to_i32_round();
        let location = with_reachable_titlebar(location, self.usable_area_at(target));
        self.space.map_element(window, location, false);
        self.move_pointer(target, time);
    }
}
