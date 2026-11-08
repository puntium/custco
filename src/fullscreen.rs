//! Fullscreen, which only ever happens because an app asks for it. A fullscreen window covers
//! its whole output, panels included, with no title bar or resize targets, over a black
//! backdrop for when it doesn't fill the output itself. It goes back to wherever it was,
//! snapped, maximized or neither, when it leaves fullscreen.

use std::cell::RefCell;

use smithay::{
    backend::renderer::element::{
        solid::{SolidColorBuffer, SolidColorRenderElement},
        Kind,
    },
    desktop::Window,
    output::Output,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{Logical, Point, Rectangle, Size, SERIAL_COUNTER},
};

use crate::{snap::SetAside, state::State};

const BACKDROP: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// A fullscreen window's output, and how to put it back afterwards.
struct Fullscreen {
    output: Output,
    /// Where the window was, title bar left out, which it goes back to if it wasn't snapped.
    before: Rectangle<i32, Logical>,
    set_aside: SetAside,
}

type WindowFullscreen = RefCell<Option<Fullscreen>>;

fn fullscreen_of(window: &Window) -> &WindowFullscreen {
    window
        .user_data()
        .insert_if_missing(WindowFullscreen::default);
    window
        .user_data()
        .get::<WindowFullscreen>()
        .expect("just inserted")
}

/// Whether `window` is fullscreen.
pub fn is_fullscreen(window: &Window) -> bool {
    fullscreen_of(window).borrow().is_some()
}

/// The output `window` is fullscreen on, if it is.
pub fn output_of(window: &Window) -> Option<Output> {
    fullscreen_of(window)
        .borrow()
        .as_ref()
        .map(|fullscreen| fullscreen.output.clone())
}

/// Where the windows drawn over panels on `output` start, among `windows` from bottom to top:
/// the topmost window that's fullscreen there, and anything stacked above it.
pub fn cover_start<'a>(
    mut windows: impl DoubleEndedIterator<Item = &'a Window> + ExactSizeIterator,
    output: &Output,
) -> Option<usize> {
    windows.rposition(|window| output_of(window).as_ref() == Some(output))
}

/// Where a window `size` big goes to be centred on an output with `geometry`. One too big to
/// fit is lined up with the output's top-left corner instead.
fn centered(size: Size<i32, Logical>, geometry: Rectangle<i32, Logical>) -> Point<i32, Logical> {
    let offset = |room: i32, length: i32| ((room - length) / 2).max(0);
    geometry.loc
        + Point::from((
            offset(geometry.size.w, size.w),
            offset(geometry.size.h, size.h),
        ))
}

impl State {
    /// Makes `window` fullscreen on `output`, or moves it there if it's fullscreen already.
    /// A window that hasn't been shown yet, asking to start out fullscreen, just starts out so.
    pub fn fullscreen(&mut self, window: &Window, output: Output) {
        let Some(toplevel) = window.toplevel().cloned() else {
            return;
        };
        let Some(geometry) = self.space.output_geometry(&output) else {
            return;
        };
        if self.is_minimized(window) {
            self.unminimize(window);
        }
        let Some(location) = self.space.element_location(window) else {
            return;
        };
        let shown = toplevel.is_initial_configure_sent();
        let from = self.current_rect(window);

        let already = fullscreen_of(window)
            .borrow_mut()
            .as_mut()
            .map(|fullscreen| {
                fullscreen.output = output.clone();
            });
        if already.is_none() {
            let before = Rectangle::new(location, window.geometry().size);
            let set_aside = self.set_snap_aside(window);
            *fullscreen_of(window).borrow_mut() = Some(Fullscreen {
                output,
                before,
                set_aside,
            });
        }
        self.drop_resize_anchor(window);
        self.drop_squeeze(window);

        toplevel.with_pending_state(|state| {
            state.size = Some(geometry.size);
            state.states.set(xdg_toplevel::State::Fullscreen);
            state.states.unset(xdg_toplevel::State::Maximized);
        });
        self.space.map_element(window.clone(), geometry.loc, false);
        self.focus_window(window, SERIAL_COUNTER.next_serial());
        // Before its first configure, a client gets all this in that.
        if shown {
            let serial = toplevel.send_pending_configure();
            if let Some(from) = from {
                self.start_transition(window, from, geometry, serial);
            }
        }
    }

    /// Takes `window` out of fullscreen, back to where it was before, gliding it there.
    pub fn unfullscreen(&mut self, window: &Window) {
        let Some(fullscreen) = fullscreen_of(window).borrow_mut().take() else {
            return;
        };
        let Some(toplevel) = window.toplevel().cloned() else {
            return;
        };
        let shown = toplevel.is_initial_configure_sent();
        let from = self.current_rect(window);
        toplevel.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Fullscreen);
        });
        let (target, serial) =
            self.restore_set_aside(window, fullscreen.set_aside, fullscreen.before);
        // Going back to a size the client never had, because it started out fullscreen, leaves
        // the size to the client, which there's no knowing ahead.
        if let Some(from) = from.filter(|_| shown && !target.size.is_empty()) {
            self.start_transition(window, from, target, serial);
        }
    }

    /// Call after a window commits, to keep a fullscreen window centred on its output at
    /// whatever size it drew.
    pub fn apply_fullscreen(&mut self, window: &Window) {
        let Some(output) = output_of(window) else {
            return;
        };
        let Some(geometry) = self.space.output_geometry(&output) else {
            return;
        };
        let Some(location) = self.space.element_location(window) else {
            return;
        };
        let centered = centered(window.geometry().size, geometry);
        // Mapping a window always raises it.
        if centered != location {
            self.space.map_element(window.clone(), centered, false);
        }
    }

    /// Call when outputs change, to fit fullscreen windows to their output's new size, and to
    /// take out of fullscreen the ones whose output has gone.
    pub fn refit_fullscreen_windows(&mut self) {
        let windows: Vec<Window> = self
            .space
            .elements()
            .filter(|window| is_fullscreen(window))
            .cloned()
            .collect();
        for window in windows {
            self.refit_fullscreen(&window);
        }
    }

    /// Fits `window`, if it's fullscreen, to its output's size as it is now, or takes it out
    /// of fullscreen if that output has gone.
    pub fn refit_fullscreen(&mut self, window: &Window) {
        let Some(output) = output_of(window) else {
            return;
        };
        let Some(geometry) = self.space.output_geometry(&output) else {
            self.unfullscreen(window);
            return;
        };
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        let resized = toplevel.with_pending_state(|state| {
            let resized = state.size != Some(geometry.size);
            state.size = Some(geometry.size);
            resized
        });
        if resized && toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
        self.apply_fullscreen(window);
    }
}

/// The black behind a fullscreen window on `output`, covering the output, which is `size`
/// big, `alpha` opaque. `None` for any other window.
pub fn backdrop_element(
    window: &Window,
    output: &Output,
    size: Size<i32, Logical>,
    scale: f64,
    alpha: f32,
) -> Option<SolidColorRenderElement> {
    if output_of(window).as_ref() != Some(output) {
        return None;
    }
    type Backdrop = RefCell<SolidColorBuffer>;
    window.user_data().insert_if_missing(|| -> Backdrop {
        RefCell::new(SolidColorBuffer::new((0, 0), BACKDROP))
    });
    let mut buffer = window
        .user_data()
        .get::<Backdrop>()
        .expect("just inserted")
        .borrow_mut();
    buffer.resize(size);
    // Elements are placed relative to the output.
    Some(SolidColorRenderElement::from_buffer(
        &buffer,
        Point::<i32, Logical>::default().to_physical_precise_round(scale),
        scale,
        alpha,
        Kind::Unspecified,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen() -> Rectangle<i32, Logical> {
        Rectangle::new((1280, 0).into(), (1920, 1080).into())
    }

    #[test]
    fn a_window_that_fills_the_output_sits_at_its_corner() {
        assert_eq!(centered((1920, 1080).into(), screen()), (1280, 0).into());
    }

    #[test]
    fn a_smaller_window_is_centred() {
        assert_eq!(centered((1440, 1080).into(), screen()), (1520, 0).into());
    }

    #[test]
    fn a_window_too_big_for_the_output_starts_at_its_corner() {
        assert_eq!(centered((2000, 1200).into(), screen()), (1280, 0).into());
    }
}
