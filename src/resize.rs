use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

use smithay::{
    desktop::Window,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::{self, ResizeEdge},
    utils::{IsAlive, Logical, Point, Serial, Size},
    wayland::{
        compositor::with_states,
        shell::xdg::{SurfaceCachedState, ToplevelSurface, XdgToplevelSurfaceData},
    },
};

use crate::{fullscreen, state::State, titlebar};

/// Smallest size for windows that don't ask for one, so a title bar always has room.
const MIN_SIZE: (i32, i32) = (96, 48);
/// How long a window's size stays up after it's been resized, to be read.
const SIZE_LINGERS: Duration = Duration::from_secs(3);

pub fn touches_left(edge: ResizeEdge) -> bool {
    matches!(
        edge,
        ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft
    )
}

pub fn touches_right(edge: ResizeEdge) -> bool {
    matches!(
        edge,
        ResizeEdge::Right | ResizeEdge::TopRight | ResizeEdge::BottomRight
    )
}

pub fn touches_top(edge: ResizeEdge) -> bool {
    matches!(
        edge,
        ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight
    )
}

pub fn touches_bottom(edge: ResizeEdge) -> bool {
    matches!(
        edge,
        ResizeEdge::Bottom | ResizeEdge::BottomLeft | ResizeEdge::BottomRight
    )
}

/// A drag in progress on one of a window's edges or corners.
pub struct Resize {
    edge: ResizeEdge,
    initial_size: Size<i32, Logical>,
    min_size: Size<i32, Logical>,
    max_size: Size<i32, Logical>,
}

impl Resize {
    /// Asks the client for the size that `delta` calls for.
    pub fn update(&self, window: &Window, delta: Point<f64, Logical>) {
        let Some(toplevel) = window.toplevel().filter(|toplevel| toplevel.alive()) else {
            return;
        };
        let size = self.size_for(delta);
        toplevel.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Resizing);
            state.size = Some(size);
        });
        toplevel.send_pending_configure();
    }

    /// As much of `delta` as changes the size: none of it along a side that isn't being
    /// dragged, and none of it past what the size can be.
    pub fn limit(&self, delta: Point<f64, Logical>) -> Point<f64, Logical> {
        let limit = |grow: f64, initial: i32, min: i32, max: i32| {
            grow.clamp(
                f64::from(min - initial),
                f64::from(max.saturating_sub(initial)),
            )
        };
        let (initial, min, max) = (self.initial_size, self.min_size, self.max_size);
        let x = if touches_left(self.edge) {
            -limit(-delta.x, initial.w, min.w, max.w)
        } else if touches_right(self.edge) {
            limit(delta.x, initial.w, min.w, max.w)
        } else {
            0.0
        };
        let y = if touches_top(self.edge) {
            -limit(-delta.y, initial.h, min.h, max.h)
        } else if touches_bottom(self.edge) {
            limit(delta.y, initial.h, min.h, max.h)
        } else {
            0.0
        };
        (x, y).into()
    }

    fn size_for(&self, delta: Point<f64, Logical>) -> Size<i32, Logical> {
        let grow_x = if touches_left(self.edge) {
            -delta.x
        } else if touches_right(self.edge) {
            delta.x
        } else {
            0.0
        };
        let grow_y = if touches_top(self.edge) {
            -delta.y
        } else if touches_bottom(self.edge) {
            delta.y
        } else {
            0.0
        };

        (
            (self.initial_size.w + grow_x.round() as i32).clamp(self.min_size.w, self.max_size.w),
            (self.initial_size.h + grow_y.round() as i32).clamp(self.min_size.h, self.max_size.h),
        )
            .into()
    }
}

/// Keeps the sides opposite a drag still. A window's top left has to move when its top or left
/// side is dragged, but only once the client commits a buffer of the new size, or the far
/// sides would wobble. Commits can land after the drag ends, so this outlives the grab.
struct Anchor {
    edge: ResizeEdge,
    /// The frame's bottom right when the drag started.
    bottom_right: Point<i32, Logical>,
    /// The configure that ended the drag, once there is one.
    final_serial: Option<Serial>,
}

type WindowAnchor = RefCell<Option<Anchor>>;

fn anchor_of(window: &Window) -> &WindowAnchor {
    window.user_data().insert_if_missing(WindowAnchor::default);
    window
        .user_data()
        .get::<WindowAnchor>()
        .expect("just inserted")
}

/// Whether a resize of `window` is still holding its far sides still.
pub fn is_anchored(window: &Window) -> bool {
    anchor_of(window).borrow().is_some()
}

impl State {
    /// Sets up a resize, or returns `None` if the window can't be resized from `edge`.
    pub fn begin_resize(&mut self, window: &Window, edge: ResizeEdge) -> Option<Resize> {
        let toplevel = window.toplevel()?;
        let location = self.space.element_location(window)?;
        if edge == ResizeEdge::None || fullscreen::is_fullscreen(window) {
            return None;
        }

        let initial_size = window.geometry().size;
        let (min_size, mut max_size) = window_size_limits(toplevel);
        self.drop_squeeze(window);

        // The title bar rides on the top side, and has to stay out from under panels. A window
        // that's already further up than that doesn't have to shrink.
        if touches_top(edge) {
            let highest = self.usable_area_of(window).loc.y + titlebar::height(window);
            let room = location.y + initial_size.h - highest;
            max_size.h = max_size.h.min(room.max(initial_size.h).max(min_size.h));
        }

        *anchor_of(window).borrow_mut() = Some(Anchor {
            edge,
            bottom_right: location + Point::from((initial_size.w, initial_size.h)),
            final_serial: None,
        });
        self.active_resize = Some((window.clone(), edge));

        Some(Resize {
            edge,
            initial_size,
            min_size,
            max_size,
        })
    }

    /// The window to show the size of: the one being resized, or the one that just was.
    pub fn window_showing_size(&mut self) -> Option<Window> {
        if let Some((window, _)) = &self.active_resize {
            return Some(window.clone());
        }
        let lingering = self
            .resize_ended
            .take_if(|(window, ended)| ended.elapsed() >= SIZE_LINGERS || !window.alive())
            .is_none();
        self.resize_ended
            .as_ref()
            .filter(|_| lingering)
            .map(|(window, _)| window.clone())
    }

    pub fn finish_resize(&mut self, window: &Window) {
        self.active_resize = None;
        self.resize_ended = Some((window.clone(), Instant::now()));

        let final_serial = window
            .toplevel()
            .filter(|toplevel| toplevel.alive())
            .and_then(|toplevel| {
                toplevel.with_pending_state(|state| {
                    state.states.unset(xdg_toplevel::State::Resizing);
                });
                toplevel.send_pending_configure()
            });

        let mut anchor = anchor_of(window).borrow_mut();
        match (anchor.as_mut(), final_serial) {
            (Some(anchor), Some(serial)) => anchor.final_serial = Some(serial),
            // The window never changed, so no commit is coming.
            _ => *anchor = None,
        }
    }

    /// Stops holding a window's far sides still, for when something else is placing it.
    pub fn drop_resize_anchor(&mut self, window: &Window) {
        *anchor_of(window).borrow_mut() = None;
    }

    /// Call after a window commits, to keep the sides opposite a resize still.
    pub fn apply_resize_anchor(&mut self, window: &Window) {
        let mut anchor = anchor_of(window).borrow_mut();
        let Some(active) = anchor.as_ref() else {
            return;
        };
        let Some(location) = self.space.element_location(window) else {
            return;
        };

        let size = window.geometry().size;
        let mut anchored = location;
        if touches_left(active.edge) {
            anchored.x = active.bottom_right.x - size.w;
        }
        if touches_top(active.edge) {
            anchored.y = active.bottom_right.y - size.h;
        }
        // Mapping a window always raises it.
        if anchored != location {
            self.map_window(window, anchored, false);
        }

        if active
            .final_serial
            .is_some_and(|serial| has_committed(window, serial))
        {
            *anchor = None;
        }
    }
}

pub fn has_committed(window: &Window, serial: Serial) -> bool {
    let Some(toplevel) = window.toplevel() else {
        return true;
    };
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .and_then(|data| data.lock().ok()?.current_serial)
            .is_some_and(|current| current.is_no_older_than(&serial))
    })
}

/// The smallest and largest sizes a window's client will take, with custco's own minimum.
pub fn window_size_limits(toplevel: &ToplevelSurface) -> (Size<i32, Logical>, Size<i32, Logical>) {
    let (client_min, client_max) = with_states(toplevel.wl_surface(), |states| {
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        let current = cached.current();
        (current.min_size, current.max_size)
    });
    size_limits(client_min, client_max)
}

/// A client's limits with its zeroes, which mean "no limit", filled in.
fn size_limits(
    client_min: Size<i32, Logical>,
    client_max: Size<i32, Logical>,
) -> (Size<i32, Logical>, Size<i32, Logical>) {
    let min_w = client_min.w.max(MIN_SIZE.0);
    let min_h = client_min.h.max(MIN_SIZE.1);
    let max = |limit: i32, min: i32| {
        if limit > 0 {
            limit.max(min)
        } else {
            i32::MAX
        }
    };
    (
        (min_w, min_h).into(),
        (max(client_max.w, min_w), max(client_max.h, min_h)).into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resize(edge: ResizeEdge) -> Resize {
        let (min_size, max_size) = size_limits((0, 0).into(), (0, 0).into());
        Resize {
            edge,
            initial_size: (400, 300).into(),
            min_size,
            max_size,
        }
    }

    fn size(edge: ResizeEdge, dx: f64, dy: f64) -> (i32, i32) {
        let size = resize(edge).size_for((dx, dy).into());
        (size.w, size.h)
    }

    #[test]
    fn dragged_sides_follow_the_pointer() {
        assert_eq!(size(ResizeEdge::Right, 30.0, 0.0), (430, 300));
        assert_eq!(size(ResizeEdge::Left, 30.0, 0.0), (370, 300));
        assert_eq!(size(ResizeEdge::Bottom, 0.0, 30.0), (400, 330));
        assert_eq!(size(ResizeEdge::Top, 0.0, 30.0), (400, 270));
        assert_eq!(size(ResizeEdge::TopLeft, -10.0, -20.0), (410, 320));
        assert_eq!(size(ResizeEdge::BottomRight, 10.0, 20.0), (410, 320));
    }

    #[test]
    fn a_side_ignores_motion_along_it() {
        assert_eq!(size(ResizeEdge::Right, 30.0, 500.0), (430, 300));
        assert_eq!(size(ResizeEdge::Top, 500.0, 30.0), (400, 270));
    }

    #[test]
    fn travel_is_limited_to_what_changes_the_size() {
        let limit = |edge, dx, dy| {
            let limited = resize(edge).limit((dx, dy).into());
            (limited.x, limited.y)
        };
        assert_eq!(limit(ResizeEdge::Right, 30.5, 500.0), (30.5, 0.0));
        assert_eq!(limit(ResizeEdge::TopLeft, -10.0, -20.0), (-10.0, -20.0));
        // 400 wide can lose 304 before it's at the minimum of 96.
        assert_eq!(limit(ResizeEdge::Right, -1000.0, 0.0), (-304.0, 0.0));
        assert_eq!(limit(ResizeEdge::Left, 1000.0, 0.0), (304.0, 0.0));
        assert_eq!(limit(ResizeEdge::Top, 0.0, 1000.0), (0.0, 252.0));
    }

    #[test]
    fn size_stops_at_the_minimum() {
        assert_eq!(size(ResizeEdge::Right, -1000.0, 0.0), (MIN_SIZE.0, 300));
        assert_eq!(size(ResizeEdge::Top, 0.0, 1000.0), (400, MIN_SIZE.1));
    }

    #[test]
    fn client_limits_apply() {
        let (min_size, max_size) = size_limits((200, 100).into(), (500, 0).into());
        let resize = Resize {
            edge: ResizeEdge::BottomRight,
            initial_size: (400, 300).into(),
            min_size,
            max_size,
        };
        assert_eq!(
            resize.size_for((-1000.0, -1000.0).into()),
            (200, 100).into()
        );
        assert_eq!(resize.size_for((1000.0, 1000.0).into()), (500, 1300).into());
    }

    #[test]
    fn a_maximum_below_the_minimum_gives_way() {
        let (min_size, max_size) = size_limits((0, 0).into(), (10, 10).into());
        assert_eq!(min_size, max_size);
    }
}
