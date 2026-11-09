//! Fading windows out and back in. While the window switcher is up, every window but the one
//! under its cursor loses its colour and goes mostly see-through, and each change eases over a
//! moment rather than snapping, so the eye can follow the cursor from window to window.

use std::{
    cell::Cell,
    time::{Duration, Instant},
};

use smithay::{
    backend::renderer::{
        element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
        gles::{
            GlesError, GlesFrame, GlesRenderer, GlesTexProgram, Uniform, UniformName, UniformType,
        },
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    desktop::Window,
    utils::{Buffer, Physical, Point, Rectangle, Scale, Transform},
};

const SHADER: &str = include_str!("fade.frag");
const FADE_UNIFORM: &str = "fade";

/// How long a window takes to fade out, or back in.
pub const DURATION: Duration = Duration::from_millis(180);

/// Commits from this one up mean "faded, as of this frame". They're far above anything a
/// surface's own commit counter reaches, so going back to the surface's commits reads as a
/// change too.
const FADED_COMMITS: usize = usize::MAX / 2;

/// The shader that fades a window's pixels, compiled once per renderer.
#[derive(Clone)]
pub struct FadeProgram(GlesTexProgram);

impl FadeProgram {
    pub fn compile(renderer: &mut GlesRenderer) -> Result<Self, GlesError> {
        let uniforms = [UniformName::new(FADE_UNIFORM, UniformType::_1f)];
        renderer
            .compile_custom_texture_shader(SHADER, &uniforms)
            .map(Self)
    }
}

/// Where a window's fade is going, and where it set out from.
#[derive(Clone, Copy)]
struct Fade {
    from: f32,
    to: f32,
    since: Instant,
}

impl Fade {
    fn at(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.since);
        let t = (elapsed.as_secs_f32() / DURATION.as_secs_f32()).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * smoothstep(t)
    }
}

fn smoothstep(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// A window's fade, kept in its user data.
type FadeCell = Cell<Option<Fade>>;

fn fade_of(window: &Window) -> &FadeCell {
    window.user_data().insert_if_missing(|| FadeCell::new(None));
    window.user_data().get::<FadeCell>().expect("just inserted")
}

/// Sends `window` fading towards `target`, from wherever it is now. A window already heading
/// there carries on as it was.
pub fn set_target(window: &Window, target: f32, now: Instant) {
    let cell = fade_of(window);
    let current = cell.get();
    if current.is_some_and(|fade| fade.to == target) {
        return;
    }
    let from = current.map_or(0.0, |fade| fade.at(now));
    cell.set(Some(Fade {
        from,
        to: target,
        since: now,
    }));
}

/// Whether `window` is still on its way to how faded it's going to be.
pub fn is_fading(window: &Window, now: Instant) -> bool {
    fade_of(window)
        .get()
        .is_some_and(|fade| now.saturating_duration_since(fade.since) < DURATION)
}

/// How faded `window` is at `now`, from 0 (as it is) to 1.
pub fn amount(window: &Window, now: Instant) -> f32 {
    fade_of(window).get().map_or(0.0, |fade| fade.at(now))
}

/// How opaque a window's outline is when the window is faded by `amount`, matching the shader.
pub fn outline_alpha(amount: f32) -> f32 {
    1.0 - OUTLINE_TRANSPARENCY * amount
}

/// The same loss of opacity the shader applies to the window itself.
const OUTLINE_TRANSPARENCY: f32 = 0.65;

/// Something drawn faded by `amount`, by swapping the renderer's texture shader for the fade
/// shader while it draws.
pub struct Faded<E> {
    inner: Box<E>,
    amount: f32,
    program: FadeProgram,
    /// Tells this frame's fading apart from the last one's, for damage tracking.
    frame: usize,
}

impl<E> Faded<E> {
    /// Wraps `inner`, faded by `amount`, in the frame drawn at `now`.
    pub fn new(inner: E, amount: f32, program: &FadeProgram, now: Duration) -> Self {
        Self {
            inner: Box::new(inner),
            amount,
            program: program.clone(),
            frame: now.as_millis() as usize,
        }
    }

    fn is_fading(&self) -> bool {
        self.amount > 0.0
    }
}

impl<E: Element> Element for Faded<E> {
    fn id(&self) -> &Id {
        self.inner.id()
    }

    /// A fading element changes every frame, and a new commit says so.
    fn current_commit(&self) -> CommitCounter {
        if self.is_fading() {
            CommitCounter::from(FADED_COMMITS + self.frame % FADED_COMMITS)
        } else {
            self.inner.current_commit()
        }
    }

    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale)
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        self.inner.src()
    }

    fn transform(&self) -> Transform {
        self.inner.transform()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if self.is_fading() {
            DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
        } else {
            // A commit from while it was fading is past anything the inner element knows, so
            // it reads the whole element as damaged, which it is.
            self.inner.damage_since(scale, commit)
        }
    }

    /// A fading element is see-through, so whatever is behind it has to be drawn too.
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.is_fading() {
            OpaqueRegions::default()
        } else {
            self.inner.opaque_regions(scale)
        }
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl<E: RenderElement<GlesRenderer>> RenderElement<GlesRenderer> for Faded<E> {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        if !self.is_fading() {
            return self.inner.draw(frame, src, dst, damage, opaque_regions);
        }
        frame.override_default_tex_program(
            self.program.0.clone(),
            vec![Uniform::new(FADE_UNIFORM, self.amount)],
        );
        let drawn = self.inner.draw(frame, src, dst, damage, opaque_regions);
        frame.clear_tex_program_override();
        drawn
    }

    /// A faded element can't go straight to a plane, since the shader has to run on it.
    fn underlying_storage(&self, renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        if self.is_fading() {
            None
        } else {
            self.inner.underlying_storage(renderer)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fade_eases_from_where_it_was_to_where_its_going() {
        let start = Instant::now();
        let fade = Fade {
            from: 0.2,
            to: 1.0,
            since: start,
        };
        assert_eq!(fade.at(start), 0.2);
        assert_eq!(fade.at(start + DURATION), 1.0);
        assert_eq!(fade.at(start + DURATION * 3), 1.0);
        let halfway = fade.at(start + DURATION / 2);
        assert!((halfway - 0.6).abs() < 1e-5);
        // Eased: slow to start, then quicker.
        let early = fade.at(start + DURATION / 10);
        assert!(early - 0.2 < 0.8 / 10.0);
    }

    #[test]
    fn faded_commits_never_look_like_a_surfaces_own() {
        let surface_commit = CommitCounter::from(12345);
        let faded = CommitCounter::from(FADED_COMMITS + 7);
        // Going from a faded commit back to the surface's reads as a full change.
        assert_eq!(surface_commit.distance(Some(faded)), None);
    }
}
