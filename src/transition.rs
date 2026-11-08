//! Windows glide from one place to another when custco moves and resizes them in one go, as
//! maximizing does, rather than jumping there. Clients take a moment to draw at a new size, so
//! whatever the window last drew is stretched over the place it's passing through, until it
//! catches up.

use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

use smithay::{
    desktop::Window,
    utils::{Logical, Rectangle, Serial},
};

use crate::{resize::has_committed, state::State};

const DURATION: Duration = Duration::from_millis(250);
/// How long past the end to keep stretching the window over its new place, for a client that's
/// slow to draw at its new size.
const PATIENCE: Duration = Duration::from_secs(1);

/// A window on its way between two places, measured by its geometry, title bar left out.
struct Transition {
    from: Rectangle<f64, Logical>,
    to: Rectangle<i32, Logical>,
    start: Instant,
    /// The configure asking for the new size, which the window shows the old size until it
    /// commits.
    serial: Option<Serial>,
}

impl Transition {
    fn rect_at(&self, now: Instant) -> Rectangle<f64, Logical> {
        let t = progress(now.saturating_duration_since(self.start));
        let to = self.to.to_f64();
        let lerp = |a: f64, b: f64| a + (b - a) * t;
        Rectangle::new(
            (
                lerp(self.from.loc.x, to.loc.x),
                lerp(self.from.loc.y, to.loc.y),
            )
                .into(),
            (
                lerp(self.from.size.w, to.size.w),
                lerp(self.from.size.h, to.size.h),
            )
                .into(),
        )
    }

    fn is_over(&self, window: &Window, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.start);
        let caught_up = self
            .serial
            .is_none_or(|serial| has_committed(window, serial));
        elapsed >= DURATION && (caught_up || elapsed >= DURATION + PATIENCE)
    }
}

/// How far along a transition is after `elapsed`, easing out so it settles gently.
fn progress(elapsed: Duration) -> f64 {
    let t = (elapsed.as_secs_f64() / DURATION.as_secs_f64()).clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

type WindowTransition = RefCell<Option<Transition>>;

fn transition_of(window: &Window) -> &WindowTransition {
    window
        .user_data()
        .insert_if_missing(WindowTransition::default);
    window
        .user_data()
        .get::<WindowTransition>()
        .expect("just inserted")
}

/// Where `window`'s geometry is drawn right now, if it's on its way somewhere.
pub fn shown_rect(window: &Window, now: Instant) -> Option<Rectangle<f64, Logical>> {
    transition_of(window)
        .borrow()
        .as_ref()
        .map(|transition| transition.rect_at(now))
}

impl State {
    /// Where `window`'s geometry is drawn right now.
    pub fn current_rect(&self, window: &Window) -> Option<Rectangle<f64, Logical>> {
        shown_rect(window, Instant::now()).or_else(|| {
            let location = self.space.element_location(window)?;
            Some(Rectangle::new(location, window.geometry().size).to_f64())
        })
    }

    /// Glides `window` from `from` to `to`, where it has already been put. `serial` is the
    /// configure asking for its new size.
    pub fn start_transition(
        &mut self,
        window: &Window,
        from: Rectangle<f64, Logical>,
        to: Rectangle<i32, Logical>,
        serial: Option<Serial>,
    ) {
        *transition_of(window).borrow_mut() = Some(Transition {
            from,
            to,
            start: Instant::now(),
            serial,
        });
    }

    /// Call before drawing, to let windows that have arrived be drawn as they are.
    pub fn refresh_transitions(&mut self) {
        let now = Instant::now();
        for window in self.space.elements() {
            let mut transition = transition_of(window).borrow_mut();
            let Some(active) = transition.as_ref() else {
                continue;
            };
            // Something else moving the window takes it out of the transition.
            let moved = self.space.element_location(window) != Some(active.to.loc);
            if moved || active.is_over(window, now) {
                *transition = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transitions_run_from_start_to_end() {
        assert_eq!(progress(Duration::ZERO), 0.0);
        assert_eq!(progress(DURATION), 1.0);
        assert_eq!(progress(DURATION * 2), 1.0);
    }

    #[test]
    fn transitions_slow_down_towards_the_end() {
        let first_half = progress(DURATION / 2);
        assert!(first_half > 0.5);
        assert!(first_half < 1.0);
    }

    #[test]
    fn the_rect_moves_and_grows_together() {
        let start = Instant::now();
        let transition = Transition {
            from: Rectangle::new((100.0, 100.0).into(), (400.0, 300.0).into()),
            to: Rectangle::new((0, 40).into(), (1000, 660).into()),
            start,
            serial: None,
        };
        assert_eq!(transition.rect_at(start), transition.from);
        assert_eq!(transition.rect_at(start + DURATION), transition.to.to_f64());
    }
}
