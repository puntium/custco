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

use crate::protocols::handlers::send_pending;
use crate::{
    state::State,
    wm::claim::{self, Claim},
    wm::snap::Snapped,
};

const BACKDROP: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// A fullscreen window's output, and how to put it back afterwards. It's the window's claim
/// (`crate::wm::claim`) for as long as it's fullscreen.
#[derive(Clone, Debug, PartialEq)]
pub struct Fullscreen {
    pub output: Output,
    /// Where the window was, title bar left out, which it goes back to if it wasn't snapped.
    pub before: Rectangle<i32, Logical>,
    /// The window's snap, set aside for it to go back to afterwards.
    pub set_aside: Option<Snapped>,
}

/// Whether `window` is fullscreen.
pub fn is_fullscreen(window: &Window) -> bool {
    matches!(claim::of(window), Claim::Fullscreen(_))
}

/// The output `window` is fullscreen on, if it is.
pub fn output_of(window: &Window) -> Option<Output> {
    claim::of(window).fullscreen_output().cloned()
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
        let Some(before) = self.space.element_geometry(window) else {
            return;
        };
        self.glide(window, |state| {
            // Its snap is set aside without telling the client, which hears it's fullscreen.
            claim::change(window, |claim| claim.enter_fullscreen(output, before));

            toplevel.with_pending_state(|pending| {
                pending.size = Some(geometry.size);
                pending.states.set(xdg_toplevel::State::Fullscreen);
                pending.states.unset(xdg_toplevel::State::Maximized);
            });
            state.map_window(window, geometry.loc, false);
            state.focus_window(window, SERIAL_COUNTER.next_serial());
            (geometry, send_pending(&toplevel))
        });
    }

    /// Takes `window` out of fullscreen, back to where it was before, gliding it there.
    pub fn unfullscreen(&mut self, window: &Window) {
        let Some(fullscreen) = claim::change(window, Claim::leave_fullscreen) else {
            return;
        };
        let Some(toplevel) = window.toplevel().cloned() else {
            return;
        };
        // Going back to a size the client never had, because it started out fullscreen, leaves
        // the size to the client, which doesn't glide.
        self.glide(window, |state| {
            toplevel.with_pending_state(|pending| {
                pending.states.unset(xdg_toplevel::State::Fullscreen);
            });
            state.restore_set_aside(window, fullscreen.set_aside, fullscreen.before)
        });
    }

    /// Call after a window that's fullscreen on `output` commits, to keep it centred there
    /// at whatever size it drew.
    pub fn center_fullscreen(&mut self, window: &Window, output: &Output) {
        let Some(geometry) = self.space.output_geometry(output) else {
            return;
        };
        let Some(location) = self.space.element_location(window) else {
            return;
        };
        let centered = centered(window.geometry().size, geometry);
        // Mapping a window always raises it.
        if centered != location {
            self.map_window(window, centered, false);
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
        if resized {
            send_pending(toplevel);
        }
        self.center_fullscreen(window, &output);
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
    let mut buffer = window
        .user_data()
        .get_or_insert(|| -> Backdrop { RefCell::new(SolidColorBuffer::new((0, 0), BACKDROP)) })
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
