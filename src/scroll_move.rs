//! Two-finger scrolling that starts over a title bar, or anywhere on a window with Win held,
//! moves the window, as if it were dragged. With Win held, one that starts in the bands along
//! the window's sides resizes it instead, as dragging there would (`crate::super_hover`).

use std::time::{Duration, Instant};

use smithay::{
    backend::input::{AxisRelativeDirection, AxisSource},
    desktop::Window,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::{
    fullscreen,
    layers::Under,
    resize::Resize,
    squeeze::Squeeze,
    state::{State, WindowPart},
    super_hover::{self, Zone},
    titlebar,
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
    Resize(ScrollResize),
}

struct ScrollResize {
    window: Window,
    resize: Resize,
    /// How far the scroll has taken the side or corner, short of pushing that changes nothing.
    travel: Point<f64, Logical>,
    /// Where the pointer was when the scroll started. It goes along with the side or corner,
    /// so that it's still in the band for the next scroll.
    start: Point<f64, Logical>,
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
    /// By a side or corner, from the band along it, with Win held. This resizes the window.
    Edge(ResizeEdge),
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
            Target::Resize(_) => {
                self.resize_by_scroll(delta, time);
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
            Some(Target::Resize(scroll_resize)) => self.finish_resize(&scroll_resize.window),
            Some(Target::Client) | None => {}
        }
    }

    /// Whether a scroll under way is moving or resizing a window.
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
                Target::Resize(_) | Target::Client => None,
            },
            _ => self
                .holdable_under_pointer()
                .filter(|(_, hold)| !matches!(hold, Hold::Edge(_)))
                .map(|(window, _)| window),
        }
    }

    /// The window under the pointer that a scroll starting now would take hold of, and how:
    /// any window with Win held, by a side or corner if the pointer is in the band along one,
    /// or else one whose title bar is under the pointer. None while a drag has the pointer.
    fn holdable_under_pointer(&self) -> Option<(Window, Hold)> {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if pointer.is_grabbed() {
            return None;
        }
        let Some(Under::Window(window, part)) = self.under(pointer.current_location()) else {
            return None;
        };
        if self.win_held() {
            // The resize targets around a window are off its frame, and move it like the rest.
            let on_window = !matches!(part, WindowPart::ResizeHandle(_) | WindowPart::Backdrop);
            let zone = self
                .zones_area(&window)
                .filter(|_| on_window && !fullscreen::is_fullscreen(&window))
                .map(|frame| super_hover::zone_at(frame, pointer.current_location()));
            let hold = match zone {
                Some(Zone::Resize(edge)) => Hold::Edge(edge),
                _ => Hold::Anywhere,
            };
            return Some((window, hold));
        }
        match part {
            WindowPart::Titlebar | WindowPart::CloseButton => Some((window, Hold::Titlebar)),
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
        if let Hold::Edge(edge) = hold {
            let Some(resize) = self.begin_resize(&window, edge) else {
                return Target::Client;
            };
            self.focus_window(&window, SERIAL_COUNTER.next_serial());
            return Target::Resize(ScrollResize {
                window,
                resize,
                travel: Point::default(),
                start: self.pointer_location(),
            });
        }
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

        self.forget_snap(&window);
        let area = self.usable_area_at(self.pointer_location());
        let (travel, frame) = self.squeeze_move(
            &window,
            &scroll_move.squeeze,
            scroll_move.travel + delta,
            area,
            false,
        );
        scroll_move.travel = travel;

        let grab = scroll_move.grab;
        let bottom = match scroll_move.hold {
            Hold::Titlebar => titlebar::height(&window),
            Hold::Anywhere | Hold::Edge(_) => frame.size.h,
        };
        let pointer = frame.loc.to_f64()
            + Point::from((
                grab.x.clamp(0.0, f64::from(frame.size.w - 1)),
                grab.y.clamp(0.0, f64::from((bottom - 1).max(0))),
            ));
        self.scroll = Some(scroll);
        self.move_pointer(pointer, time);
    }

    /// Takes the side or corner the scroll has hold of `delta` further, as a drag would, and
    /// the pointer along with it.
    fn resize_by_scroll(&mut self, delta: Point<f64, Logical>, time: u32) {
        let Some(Scroll {
            target: Target::Resize(scroll_resize),
            ..
        }) = &self.scroll
        else {
            return;
        };
        let window = scroll_resize.window.clone();
        // The window may have closed since the scroll started, or gone fullscreen, where it
        // stays as it is.
        if self.space.element_location(&window).is_none() || fullscreen::is_fullscreen(&window) {
            return;
        }

        // The pointer stops at the edge of the screen, and the side or corner with it, as in
        // a drag.
        let start = scroll_resize.start;
        let travel = scroll_resize.resize.limit(scroll_resize.travel + delta);
        let current = self.pointer_location();
        let pointer = self
            .constrain_pointer(current, start + travel)
            .unwrap_or(current);
        let travel = scroll_resize.resize.limit(pointer - start);

        // Wherever the resize leaves the window is its new unsnapped place.
        self.forget_snap(&window);
        if let Some(Scroll {
            target: Target::Resize(scroll_resize),
            ..
        }) = &mut self.scroll
        {
            scroll_resize.travel = travel;
            scroll_resize.resize.update(&window, travel);
        }
        self.move_pointer(start + travel, time);
    }
}
