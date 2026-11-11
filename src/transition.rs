//! Windows glide from one place to another when custco moves and resizes them in one go, as
//! maximizing does, rather than jumping there. Whatever the window last drew is stretched over
//! the place it's passing through. Clients take a moment to draw at a new size, and when the
//! new contents arrive, a snapshot of the old ones, taken as the window set out, fades out over
//! them rather than the window switching from one to the other in a single frame.

use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                surface::WaylandSurfaceRenderElement,
                texture::{TextureBuffer, TextureRenderElement},
                AsRenderElements, Kind,
            },
            gles::{GlesError, GlesRenderer, GlesTexture},
            utils::draw_render_elements,
            Bind, Color32F, Frame, Offscreen, Renderer,
        },
    },
    desktop::Window,
    utils::{Buffer, Logical, Physical, Point, Rectangle, Serial, Size, Transform},
};

use crate::{resize::has_committed, state::State};

pub(crate) const DURATION: Duration = Duration::from_millis(250);
/// How long past the end to keep stretching the window over its new place, for a client that's
/// slow to draw at its new size.
const PATIENCE: Duration = Duration::from_secs(1);
/// The shortest the old contents take to fade out, for new contents that arrive near or after
/// the end of the glide.
const SHORTEST_FADE: Duration = Duration::from_millis(100);

/// A window on its way between two places, measured by its geometry, title bar left out.
struct Transition {
    from: Rectangle<f64, Logical>,
    to: Rectangle<i32, Logical>,
    start: Instant,
    /// The configure asking for the new size, which the window shows the old size until it
    /// commits.
    serial: Option<Serial>,
    /// What the window looked like as it set out.
    snapshot: Option<Snapshot>,
    /// When the window was first seen drawn at its new size.
    arrived: Option<Instant>,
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

    /// When the old contents have finished fading out, if the new ones have arrived. With no
    /// snapshot to fade, that's as soon as they arrive.
    fn fade_end(&self) -> Option<Instant> {
        let arrived = self.arrived?;
        Some(fade_end(self.start, arrived, self.snapshot.is_some()))
    }

    /// How opaque the snapshot of the old contents is at `now`, drawn over the new ones. Until
    /// the new contents arrive, the window still shows the old ones itself, so the snapshot
    /// isn't drawn.
    fn snapshot_alpha(&self, now: Instant) -> Option<f32> {
        self.snapshot.as_ref()?;
        let (arrived, end) = self.arrived.zip(self.fade_end())?;
        let alpha = fading_alpha(arrived, end, now);
        (alpha > 0.0).then_some(alpha)
    }

    fn caught_up(&self, window: &Window) -> bool {
        self.serial
            .is_none_or(|serial| has_committed(window, serial))
    }

    fn is_over(&self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.start);
        let faded = self.fade_end().is_some_and(|end| now >= end);
        elapsed >= DURATION && (faded || elapsed >= DURATION + PATIENCE)
    }
}

/// A window's contents drawn into a texture.
struct Snapshot {
    buffer: TextureBuffer<GlesTexture>,
    /// The texture's size, in pixels.
    size: Size<i32, Buffer>,
}

/// How far along a transition is after `elapsed`, easing out so it settles gently.
pub(crate) fn progress(elapsed: Duration) -> f64 {
    let t = (elapsed.as_secs_f64() / DURATION.as_secs_f64()).clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// When a transition that set out at `start`, with new contents arriving at `arrived`, is done
/// fading out the old ones. The fade lasts the rest of the glide, and never less than
/// `SHORTEST_FADE`. With no snapshot to fade, it's done as soon as the new contents arrive.
fn fade_end(start: Instant, arrived: Instant, snapshot: bool) -> Instant {
    let fade = if snapshot {
        SHORTEST_FADE
    } else {
        Duration::ZERO
    };
    (start + DURATION).max(arrived + fade)
}

/// How opaque the old contents are at `now`, fading out from `arrived` until `end`.
fn fading_alpha(arrived: Instant, end: Instant, now: Instant) -> f32 {
    let length = end.saturating_duration_since(arrived).as_secs_f32();
    if length <= 0.0 {
        return 0.0;
    }
    let t = now.saturating_duration_since(arrived).as_secs_f32() / length;
    1.0 - smoothstep(t.clamp(0.0, 1.0))
}

fn smoothstep(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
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

/// Whether `window` is in a transition, which lasts until it's been seen over before drawing.
pub fn is_running(window: &Window) -> bool {
    transition_of(window).borrow().is_some()
}

/// Ends `window`'s transition, if it's in one, leaving it drawn where it is.
pub fn cancel(window: &Window) {
    *transition_of(window).borrow_mut() = None;
}

/// Where `window`'s geometry is drawn right now, if it's on its way somewhere.
pub fn shown_rect(window: &Window, now: Instant) -> Option<Rectangle<f64, Logical>> {
    transition_of(window)
        .borrow()
        .as_ref()
        .map(|transition| transition.rect_at(now))
}

/// The snapshot of `window`'s old contents, fading out over its new ones, drawn at `corner`
/// over `size`, if there's one to draw at `now`.
pub fn snapshot_element(
    window: &Window,
    corner: Point<i32, Physical>,
    size: Size<i32, Logical>,
    now: Instant,
) -> Option<TextureRenderElement<GlesTexture>> {
    let transition = transition_of(window).borrow();
    let transition = transition.as_ref()?;
    let alpha = transition.snapshot_alpha(now)?;
    let snapshot = transition.snapshot.as_ref()?;
    // The whole snapshot, stretched over `size`. Left to itself, the element would take as
    // much of the texture as `size` covers, repeating it past its edges.
    let whole = snapshot.size;
    let src = Rectangle::from_size((f64::from(whole.w), f64::from(whole.h)).into());
    Some(TextureRenderElement::from_texture_buffer(
        corner.to_f64(),
        &snapshot.buffer,
        Some(alpha),
        Some(src),
        Some(size),
        Kind::Unspecified,
    ))
}

/// Draws `window`'s contents as they are now, popups included, into a texture its geometry's
/// size at `scale`.
fn snapshot(
    renderer: &mut GlesRenderer,
    window: &Window,
    scale: f64,
) -> Result<Snapshot, GlesError> {
    let geometry = window.geometry();
    let size = geometry
        .size
        .to_f64()
        .to_physical(scale)
        .to_i32_ceil::<i32>();
    let origin = Point::<i32, Logical>::default() - geometry.loc;
    let elements = AsRenderElements::<GlesRenderer>::render_elements::<
        WaylandSurfaceRenderElement<GlesRenderer>,
    >(
        window,
        renderer,
        origin.to_physical_precise_round(scale),
        scale.into(),
        1.0,
    );

    let mut texture: GlesTexture =
        renderer.create_buffer(Fourcc::Abgr8888, (size.w, size.h).into())?;
    let drawn = {
        let mut target = renderer.bind(&mut texture)?;
        let mut frame = renderer.render(&mut target, size, Transform::Normal)?;
        let whole = [Rectangle::from_size(size)];
        frame.clear(Color32F::TRANSPARENT, &whole)?;
        draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, &elements, &whole)?;
        frame.finish()?
    };
    renderer.wait(&drawn)?;
    Ok(Snapshot {
        buffer: TextureBuffer::from_texture(renderer, texture, 1, Transform::Normal, None),
        size: (size.w, size.h).into(),
    })
}

impl State {
    /// Where `window`'s geometry is drawn right now.
    pub fn current_rect(&self, window: &Window) -> Option<Rectangle<f64, Logical>> {
        shown_rect(window, Instant::now()).or_else(|| {
            let location = self.space.element_location(window)?;
            Some(Rectangle::new(location, window.geometry().size).to_f64())
        })
    }

    /// Moves `window` with `place`, and glides it there from where it's drawn now. `place`
    /// puts the window where it's going, and returns where that is, title bar left out, and
    /// the configure asking for its new size.
    ///
    /// A window that hasn't been shown yet just starts out where it's put. So does one put at
    /// an empty size, which leaves the size to the client, with no knowing ahead what it'll be.
    pub fn glide(
        &mut self,
        window: &Window,
        place: impl FnOnce(&mut Self) -> (Rectangle<i32, Logical>, Option<Serial>),
    ) {
        let shown = window
            .toplevel()
            .is_some_and(|toplevel| toplevel.is_initial_configure_sent());
        let from = self.current_rect(window);
        let (to, serial) = place(self);
        let Some(from) = from.filter(|_| shown && !to.size.is_empty()) else {
            return;
        };
        // The client can't have drawn at its new size yet, since it only gets to once its
        // events are dispatched, so the window still has its old contents. There's nothing to
        // fade between if it keeps its size.
        let resized = serial.is_some() && window.geometry().size != to.size;
        let snapshot = if resized {
            self.snapshot_for_glide(window)
        } else {
            None
        };
        *transition_of(window).borrow_mut() = Some(Transition {
            from,
            to,
            start: Instant::now(),
            serial,
            snapshot,
            arrived: None,
        });
    }

    /// A snapshot of `window`'s contents to fade out once it draws at its new size, at the
    /// largest scale of the outputs it's on.
    fn snapshot_for_glide(&mut self, window: &Window) -> Option<Snapshot> {
        let geometry = window.geometry();
        if geometry.size.w <= 0 || geometry.size.h <= 0 {
            return None;
        }
        let scale = self
            .space
            .outputs_for_element(window)
            .iter()
            .map(|output| output.current_scale().fractional_scale())
            .fold(1.0, f64::max);
        snapshot(self.backend.renderer(), window, scale)
            .inspect_err(|error| tracing::warn!(?error, "failed to snapshot a window"))
            .ok()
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
            if moved || active.is_over(now) {
                *transition = None;
                continue;
            }
            if active.arrived.is_none() && active.caught_up(window) {
                transition.as_mut().expect("checked above").arrived = Some(now);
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
    fn the_old_contents_fade_out_over_the_rest_of_the_glide() {
        let start = Instant::now();
        let arrived = start + Duration::from_millis(30);
        let end = fade_end(start, arrived, true);
        assert_eq!(end, start + DURATION);
        assert_eq!(fading_alpha(arrived, end, arrived), 1.0);
        assert_eq!(fading_alpha(arrived, end, start), 1.0);
        assert_eq!(fading_alpha(arrived, end, end), 0.0);
        let halfway = arrived + (end - arrived) / 2;
        assert!((fading_alpha(arrived, end, halfway) - 0.5).abs() < 1e-3);
    }

    #[test]
    fn late_contents_still_fade_rather_than_pop() {
        let start = Instant::now();
        let arrived = start + DURATION - Duration::from_millis(10);
        assert_eq!(fade_end(start, arrived, true), arrived + SHORTEST_FADE);
        let late = start + DURATION * 2;
        assert_eq!(fade_end(start, late, true), late + SHORTEST_FADE);
    }

    #[test]
    fn without_a_snapshot_the_glide_ends_when_the_contents_arrive() {
        let start = Instant::now();
        let late = start + DURATION * 2;
        assert_eq!(fade_end(start, late, false), late);
        assert_eq!(fade_end(start, start, false), start + DURATION);
    }

    #[test]
    fn the_rect_moves_and_grows_together() {
        let start = Instant::now();
        let transition = Transition {
            from: Rectangle::new((100.0, 100.0).into(), (400.0, 300.0).into()),
            to: Rectangle::new((0, 40).into(), (1000, 660).into()),
            start,
            serial: None,
            snapshot: None,
            arrived: None,
        };
        assert_eq!(transition.rect_at(start), transition.from);
        assert_eq!(transition.rect_at(start + DURATION), transition.to.to_f64());
    }
}
