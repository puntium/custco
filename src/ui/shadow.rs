//! Soft drop shadows behind windows on the desktop workspace.
//!
//! Each shadow is drawn by a GLES pixel shader using the exact analytical 2D Gaussian blur of a
//! rectangle (an elevation key shadow over a tighter contact shadow). Foreground windows cast a
//! deeper, wider, more pronounced shadow than background windows.

use std::cell::RefCell;

use smithay::{
    backend::renderer::{
        element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
        gles::{
            GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, Uniform, UniformName, UniformType,
        },
        utils::{CommitCounter, OpaqueRegions},
    },
    desktop::Window,
    utils::{Buffer, Logical, Physical, Rectangle, Scale, Size, Transform},
};

use crate::{ui::paint::OUTLINE, wm::geometry::grown};

const SHADER: &str = include_str!("shadow.frag");
const CASTER_UNIFORM: &str = "caster";
const CUTOUT_UNIFORM: &str = "cutout";
const KEY_UNIFORM: &str = "key";
const AMBIENT_UNIFORM: &str = "ambient";

/// How many standard deviations past the shifted caster edge the shadow quad reaches.
/// At 3 sigma the Gaussian tail is below 0.14%, well under 1/255.
const SIGMA_REACH: f32 = 3.0;

/// Visual parameters of a window's two-layer drop shadow, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ShadowSpec {
    key_sigma: f32,
    key_offset_y: f32,
    key_opacity: f32,
    ambient_sigma: f32,
    ambient_offset_y: f32,
    ambient_opacity: f32,
}

impl ShadowSpec {
    /// Foreground (focused) window: wider, deeper, clearly elevated.
    const FOREGROUND: Self = Self {
        key_sigma: 24.0,
        key_offset_y: 12.0,
        key_opacity: 0.52,
        ambient_sigma: 6.0,
        ambient_offset_y: 3.0,
        ambient_opacity: 0.26,
    };

    /// Background (unfocused) window: softer and closer to the surface.
    const BACKGROUND: Self = Self {
        key_sigma: 10.0,
        key_offset_y: 4.0,
        key_opacity: 0.28,
        ambient_sigma: 3.0,
        ambient_offset_y: 1.0,
        ambient_opacity: 0.16,
    };

    fn for_focus(foreground: bool) -> Self {
        if foreground {
            Self::FOREGROUND
        } else {
            Self::BACKGROUND
        }
    }

    /// How far past the caster rectangle the shadow reaches on the sides, top, and bottom.
    fn reach(self) -> (i32, i32, i32) {
        let side = (SIGMA_REACH * self.key_sigma)
            .max(SIGMA_REACH * self.ambient_sigma)
            .ceil() as i32;
        let top = (SIGMA_REACH * self.key_sigma - self.key_offset_y)
            .max(SIGMA_REACH * self.ambient_sigma - self.ambient_offset_y)
            .max(0.0)
            .ceil() as i32;
        let bottom = (SIGMA_REACH * self.key_sigma + self.key_offset_y)
            .max(SIGMA_REACH * self.ambient_sigma + self.ambient_offset_y)
            .max(0.0)
            .ceil() as i32;
        (side, top, bottom)
    }

    fn key_uniform(self) -> [f32; 3] {
        [self.key_sigma, self.key_offset_y, self.key_opacity]
    }

    fn ambient_uniform(self) -> [f32; 3] {
        [
            self.ambient_sigma,
            self.ambient_offset_y,
            self.ambient_opacity,
        ]
    }
}

/// The shader that draws window drop shadows, compiled once per renderer.
#[derive(Clone)]
pub struct ShadowProgram(GlesPixelProgram);

impl ShadowProgram {
    pub fn compile(renderer: &mut GlesRenderer) -> Result<Self, GlesError> {
        let uniforms = [
            UniformName::new(CASTER_UNIFORM, UniformType::_4f),
            UniformName::new(CUTOUT_UNIFORM, UniformType::_4f),
            UniformName::new(KEY_UNIFORM, UniformType::_3f),
            UniformName::new(AMBIENT_UNIFORM, UniformType::_3f),
        ];
        renderer
            .compile_custom_pixel_shader(SHADER, &uniforms)
            .map(Self)
    }
}

/// Location-independent geometry of a window's shadow, for damage tracking across frames and
/// outputs. Moving a window changes `area.loc` without changing `Appearance`, so Smithay's
/// damage tracker treats it as a moved element with no spurious invalidation across outputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Appearance {
    frame_size: Size<i32, Logical>,
    decorated: bool,
    foreground: bool,
    alpha_bits: u32,
}

/// Per-window stable element identity and commit counter, kept in the window's user data.
struct Tracked {
    id: Id,
    commit: CommitCounter,
    appearance: Option<Appearance>,
}

impl Default for Tracked {
    fn default() -> Self {
        Self {
            id: Id::new(),
            commit: CommitCounter::default(),
            appearance: None,
        }
    }
}

impl Tracked {
    fn update(&mut self, appearance: Appearance) -> (Id, CommitCounter) {
        if self.appearance != Some(appearance) {
            self.appearance = Some(appearance);
            self.commit.increment();
        }
        (self.id.clone(), self.commit)
    }
}

type TrackedCell = RefCell<Tracked>;

/// Computed logical rectangles of a drop shadow, all in the same coordinate space as `frame`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    /// Bounding box of the shadow render element.
    area: Rectangle<i32, Logical>,
    /// Caster rectangle relative to `area.loc`: `[left, top, right, bottom]`.
    caster: [i32; 4],
    /// Interior cutout rectangle relative to `area.loc`: `[left, top, right, bottom]`, or all
    /// zeroes when nothing is cut out.
    cutout: [i32; 4],
}

fn layout(frame: Rectangle<i32, Logical>, decorated: bool, spec: ShadowSpec) -> Layout {
    // Server-side decorated windows carry a 2px opaque black outline outside `frame`. Cast the
    // shadow from the outer edge of that outline and cut out `frame` strictly inside it: zero
    // subpixel seam at fractional scales, and no darkening behind translucent terminals or blur.
    // Client-side decorated windows may have rounded corners, so their interior isn't cut out.
    let caster_rect = if decorated {
        grown(frame, OUTLINE)
    } else {
        frame
    };
    let (side, top, bottom) = spec.reach();
    let area = Rectangle::new(
        (caster_rect.loc.x - side, caster_rect.loc.y - top).into(),
        (
            caster_rect.size.w + 2 * side,
            caster_rect.size.h + top + bottom,
        )
            .into(),
    );
    let relative = |rect: Rectangle<i32, Logical>| {
        let left = rect.loc.x - area.loc.x;
        let top = rect.loc.y - area.loc.y;
        [left, top, left + rect.size.w, top + rect.size.h]
    };
    let cutout = if decorated {
        relative(frame)
    } else {
        [0, 0, 0, 0]
    };
    Layout {
        area,
        caster: relative(caster_rect),
        cutout,
    }
}

/// Builds a drop shadow element behind `window`'s `frame` (output-relative logical coordinates).
/// Returns `None` when the shadow would be invisible.
pub fn element(
    window: &Window,
    frame: Rectangle<i32, Logical>,
    decorated: bool,
    foreground: bool,
    alpha: f32,
    program: &ShadowProgram,
) -> Option<ShadowElement> {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 || frame.size.w <= 0 || frame.size.h <= 0 {
        return None;
    }

    let spec = ShadowSpec::for_focus(foreground);
    let layout = layout(frame, decorated, spec);
    let appearance = Appearance {
        frame_size: frame.size,
        decorated,
        foreground,
        alpha_bits: alpha.to_bits(),
    };
    let (id, commit) = window
        .user_data()
        .get_or_insert(TrackedCell::default)
        .borrow_mut()
        .update(appearance);

    let uniforms = [
        Uniform::new(CASTER_UNIFORM, layout.caster.map(|v| v as f32)),
        Uniform::new(CUTOUT_UNIFORM, layout.cutout.map(|v| v as f32)),
        Uniform::new(KEY_UNIFORM, spec.key_uniform()),
        Uniform::new(AMBIENT_UNIFORM, spec.ambient_uniform()),
    ];

    Some(ShadowElement {
        program: program.clone(),
        id,
        commit,
        area: layout.area,
        alpha,
        uniforms,
    })
}

/// A soft drop shadow drawn behind a window via [`ShadowProgram`].
pub struct ShadowElement {
    program: ShadowProgram,
    id: Id,
    commit: CommitCounter,
    area: Rectangle<i32, Logical>,
    alpha: f32,
    uniforms: [Uniform<'static>; 4],
}

impl Element for ShadowElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size(self.area.size.to_f64().to_buffer(1.0, Transform::Normal))
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area.to_physical_precise_round(scale)
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for ShadowElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        frame.render_pixel_shader_to(
            &self.program.0,
            src,
            dst,
            self.area.size.to_buffer(1, Transform::Normal),
            Some(damage),
            self.alpha,
            &self.uniforms,
        )
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_frame() -> Rectangle<i32, Logical> {
        Rectangle::new((200, 150).into(), (800, 600).into())
    }

    #[test]
    fn foreground_shadow_is_more_pronounced_than_background() {
        let fg = ShadowSpec::FOREGROUND;
        let bg = ShadowSpec::BACKGROUND;
        assert!(fg.key_sigma > bg.key_sigma);
        assert!(fg.key_offset_y > bg.key_offset_y);
        assert!(fg.key_opacity > bg.key_opacity);
        assert!(fg.ambient_opacity > bg.ambient_opacity);

        let fg_layout = layout(sample_frame(), true, fg);
        let bg_layout = layout(sample_frame(), true, bg);
        assert!(fg_layout.area.size.w > bg_layout.area.size.w);
        assert!(fg_layout.area.size.h > bg_layout.area.size.h);
    }

    #[test]
    fn shadow_bounds_cover_three_sigma_on_every_side() {
        for spec in [ShadowSpec::BACKGROUND, ShadowSpec::FOREGROUND] {
            let (side, top, bottom) = spec.reach();
            assert!(side as f32 >= SIGMA_REACH * spec.key_sigma);
            assert!(top as f32 >= SIGMA_REACH * spec.key_sigma - spec.key_offset_y);
            assert!(bottom as f32 >= SIGMA_REACH * spec.key_sigma + spec.key_offset_y);
            // Shifted downwards, so the shadow extends further below than above.
            assert!(bottom > top);
        }
    }

    #[test]
    fn decorated_windows_cast_from_outline_and_cut_out_frame() {
        let frame = sample_frame();
        let l = layout(frame, true, ShadowSpec::FOREGROUND);
        let caster_w = l.caster[2] - l.caster[0];
        let caster_h = l.caster[3] - l.caster[1];
        assert_eq!(caster_w, frame.size.w + 2 * OUTLINE);
        assert_eq!(caster_h, frame.size.h + 2 * OUTLINE);
        // Cutout sits OUTLINE inside the caster on all four sides.
        assert_eq!(l.cutout[0] - l.caster[0], OUTLINE);
        assert_eq!(l.cutout[1] - l.caster[1], OUTLINE);
        assert_eq!(l.caster[2] - l.cutout[2], OUTLINE);
        assert_eq!(l.caster[3] - l.cutout[3], OUTLINE);
    }

    #[test]
    fn client_decorated_windows_cast_from_frame_without_cutout() {
        let frame = sample_frame();
        let l = layout(frame, false, ShadowSpec::BACKGROUND);
        assert_eq!(l.caster[2] - l.caster[0], frame.size.w);
        assert_eq!(l.caster[3] - l.caster[1], frame.size.h);
        assert_eq!(l.cutout, [0, 0, 0, 0]);
    }

    #[test]
    fn tracked_commits_only_change_when_appearance_changes() {
        let mut tracked = Tracked::default();
        let base = Appearance {
            frame_size: (800, 600).into(),
            decorated: true,
            foreground: false,
            alpha_bits: 1.0f32.to_bits(),
        };
        let (id1, c1) = tracked.update(base);
        let (id2, c2) = tracked.update(base);
        assert_eq!(id1, id2);
        assert_eq!(c1, c2);

        let focused = Appearance {
            foreground: true,
            ..base
        };
        let (id3, c3) = tracked.update(focused);
        assert_eq!(id1, id3);
        assert_ne!(c1, c3);
    }
}
