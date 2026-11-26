//! Blur behind see-through windows and panels. A client says which part of a surface should
//! have what's behind it blurred, and draws that part see-through. A terminal with a
//! translucent background is the usual case, and so is a panel.
//!
//! There are two protocols for asking, and apps vary in which they speak: the standard one,
//! ext-background-effect, which Quickshell and kitty use, and the KDE one it grew out of,
//! which Ghostty uses. Both come to the same thing here, a blur region kept on the surface.
//!
//! Drawing it takes what's behind the surface, which nothing has yet when the scene is being
//! put together: custco hands the renderer a list of things to draw, front to back, and the
//! renderer does the rest. So for each blurred surface, everything below it in the list is
//! drawn once more into a texture, just around the region, and that's blurred and put in the
//! list right under the surface. The blur is a dual Kawase one: the picture is halved a few
//! times and doubled back up, mixing neighbouring pixels at every step, which costs far less
//! than a wide blur done at full size. The last doubling is left to the renderer, as it draws
//! the result over the region.
//!
//! Only a window's or a layer surface's main surface is looked at, not its subsurfaces or
//! popups.

use std::{
    cell::RefCell,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{Element as _, Id, Kind, RenderElement, UnderlyingStorage},
            gles::{
                GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform,
                UniformName, UniformType,
            },
            utils::{
                draw_render_elements, with_renderer_surface_state, CommitCounter, OpaqueRegions,
            },
            Bind, Color32F, Frame, Offscreen, Renderer,
        },
    },
    reexports::wayland_server::{
        backend::ClientId,
        protocol::{wl_region::WlRegion, wl_surface::WlSurface},
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
    },
    utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
    wayland::compositor::{
        get_region_attributes, with_states, Cacheable, RectangleKind, RegionAttributes,
    },
};
use wayland_protocols::ext::background_effect::v1::server::{
    ext_background_effect_manager_v1::{self, ExtBackgroundEffectManagerV1},
    ext_background_effect_surface_v1::{self, ExtBackgroundEffectSurfaceV1},
};
use wayland_protocols_plasma::blur::server::{
    org_kde_kwin_blur::{self, OrgKdeKwinBlur},
    org_kde_kwin_blur_manager::{self, OrgKdeKwinBlurManager},
};

use crate::{
    backend::{Element, BACKGROUND},
    state::State,
};

const DOWN_SHADER: &str = include_str!("blur_down.frag");
const UP_SHADER: &str = include_str!("blur_up.frag");
const HALFPIXEL_UNIFORM: &str = "halfpixel";
const OFFSET_UNIFORM: &str = "offset";

/// How many times the picture is halved. Each one doubles how far the blur reaches.
const STEPS: usize = 3;
/// How far each step's taps reach, in half pixels of what it reads.
const OFFSET: f32 = 1.5;
/// How much more than the region is drawn and blurred, in physical pixels, so that what's
/// just outside it bleeds in at the edges as it should. It's a little more than the blur
/// reaches.
const MARGIN: i32 = 32;
/// How many textures are kept around for the next frame, before they're all let go.
const KEPT_TEXTURES: usize = 32;

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<State, ExtBackgroundEffectManagerV1, ()>(1, ());
    dh.create_global::<State, OrgKdeKwinBlurManager, ()>(1, ());
}

/// What of a surface has what's behind it blurred.
#[derive(Clone, Debug, PartialEq)]
enum Blur {
    /// All of it.
    Whole,
    /// These parts, in the surface's own coordinates.
    Rects(Vec<Rectangle<i32, Logical>>),
}

/// A surface's blur, which changes when the surface commits like the rest of its state.
#[derive(Clone, Default)]
struct BlurState(Option<Blur>);

impl Cacheable for BlurState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        self.clone()
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// The rectangles a region comes to: the ones it adds, less the ones it takes away after.
fn region_rects(region: &RegionAttributes) -> Vec<Rectangle<i32, Logical>> {
    let mut rects: Vec<Rectangle<i32, Logical>> = Vec::new();
    for (kind, rect) in &region.rects {
        match kind {
            RectangleKind::Add => rects.push(*rect),
            RectangleKind::Subtract => {
                rects = rects
                    .into_iter()
                    .flat_map(|kept| kept.subtract_rect(*rect))
                    .collect();
            }
        }
    }
    rects.retain(|rect| !rect.is_empty());
    rects
}

fn region_blur(region: &WlRegion) -> Blur {
    Blur::Rects(region_rects(&get_region_attributes(region)))
}

/// Sets the blur `surface` gets when it next commits.
fn set_pending(surface: &WlSurface, blur: Option<Blur>) {
    with_states(surface, |states| {
        states.cached_state.get::<BlurState>().pending().0 = blur;
    });
}

/// The parts of `surface` that have what's behind them blurred, in its own coordinates.
fn blurred_parts(surface: &WlSurface) -> Vec<Rectangle<i32, Logical>> {
    let blur = with_states(surface, |states| {
        states.cached_state.get::<BlurState>().current().0.clone()
    });
    let Some(blur) = blur else {
        return Vec::new();
    };
    let size = with_renderer_surface_state(surface, |state| state.surface_size()).flatten();
    let Some(size) = size else {
        return Vec::new();
    };
    let whole = Rectangle::from_size(size);
    match blur {
        Blur::Whole => vec![whole],
        Blur::Rects(rects) => rects
            .into_iter()
            .filter_map(|rect| rect.intersection(whole))
            .collect(),
    }
}

/// A surface in the scene that wants what's behind it blurred.
pub struct Request {
    /// The last thing drawn for the surface, which the blur goes right under.
    above: Id,
    /// Where to blur, on the output.
    rects: Vec<Rectangle<i32, Physical>>,
    alpha: f32,
}

/// The blur requests of a scene, gathered while it's put together.
#[derive(Default)]
pub struct Requests(RefCell<Vec<Request>>);

impl Requests {
    /// Notes that `surface`, drawn with its top left at `origin` and `alpha` opaque, with
    /// `above` the lowest thing drawn for it, may want blur behind it.
    pub fn note(
        &self,
        surface: &WlSurface,
        above: Option<&Element>,
        origin: Point<i32, Physical>,
        scale: f64,
        alpha: f32,
    ) {
        let Some(above) = above else {
            return;
        };
        let rects: Vec<_> = blurred_parts(surface)
            .into_iter()
            .map(|rect| {
                let rect: Rectangle<i32, Physical> = rect.to_physical_precise_round(scale);
                Rectangle::new(rect.loc + origin, rect.size)
            })
            .collect();
        if !rects.is_empty() {
            self.0.borrow_mut().push(Request {
                above: above.id().clone(),
                rects,
                alpha,
            });
        }
    }
}

/// The shaders that blur, and the textures they work in.
pub struct BlurPainter {
    down: GlesTexProgram,
    up: GlesTexProgram,
    /// What's behind a surface gets drawn here, at the size of the output.
    scene: Option<(Size<i32, Physical>, GlesTexture)>,
    /// Textures no frame is using.
    free: Vec<(Size<i32, Physical>, GlesTexture)>,
    /// Textures the scene put together last holds blurs in.
    lent: Vec<(Size<i32, Physical>, GlesTexture)>,
}

impl BlurPainter {
    pub fn compile(renderer: &mut GlesRenderer) -> Result<Self, GlesError> {
        let uniforms = [
            UniformName::new(HALFPIXEL_UNIFORM, UniformType::_2f),
            UniformName::new(OFFSET_UNIFORM, UniformType::_1f),
        ];
        Ok(Self {
            down: renderer.compile_custom_texture_shader(DOWN_SHADER, &uniforms)?,
            up: renderer.compile_custom_texture_shader(UP_SHADER, &uniforms)?,
            scene: None,
            free: Vec::new(),
            lent: Vec::new(),
        })
    }

    /// A texture of `size` to draw into.
    fn texture(
        &mut self,
        renderer: &mut GlesRenderer,
        size: Size<i32, Physical>,
    ) -> Result<GlesTexture, GlesError> {
        match self.free.iter().position(|(free, _)| *free == size) {
            Some(index) => Ok(self.free.swap_remove(index).1),
            None => renderer.create_buffer(Fourcc::Abgr8888, (size.w, size.h).into()),
        }
    }

    /// Puts the blurs that `requests` ask for into `elements`, a scene for an output of
    /// `output_size`, front to back. The scene put together before this one has to be done
    /// with by now, since the textures its blurs were in are used again.
    pub fn resolve(
        &mut self,
        renderer: &mut GlesRenderer,
        elements: &mut Vec<Element>,
        requests: Requests,
        output_size: Size<i32, Physical>,
        scale: f64,
    ) {
        self.free.append(&mut self.lent);
        if self.free.len() > KEPT_TEXTURES {
            self.free.clear();
        }
        // From the bottom up, so that a blurred surface seen through another is there to be
        // blurred again.
        for request in requests.0.into_inner().into_iter().rev() {
            let Some(index) = elements
                .iter()
                .position(|element| *element.id() == request.above)
            else {
                continue;
            };
            match self.blur_behind(
                renderer,
                &elements[index + 1..],
                &request,
                output_size,
                scale,
            ) {
                Ok(backdrops) => {
                    elements.splice(
                        index + 1..index + 1,
                        backdrops.into_iter().map(Element::from),
                    );
                }
                Err(error) => tracing::error!(?error, "failed to blur behind a surface"),
            }
        }
    }

    /// Draws `below`, blurred, for each of the rectangles `request` asks for.
    fn blur_behind(
        &mut self,
        renderer: &mut GlesRenderer,
        below: &[Element],
        request: &Request,
        output_size: Size<i32, Physical>,
        scale: f64,
    ) -> Result<Vec<Backdrop>, GlesError> {
        let output = Rectangle::from_size(output_size);
        let rects: Vec<_> = request
            .rects
            .iter()
            .filter_map(|rect| rect.intersection(output))
            .collect();
        let Some(bounds) = rects.iter().copied().reduce(|a, b| a.merge(b)) else {
            return Ok(Vec::new());
        };
        let around = Rectangle::new(
            bounds.loc - Point::from((MARGIN, MARGIN)),
            bounds.size + Size::from((2 * MARGIN, 2 * MARGIN)),
        );
        let Some(around) = around.intersection(output) else {
            return Ok(Vec::new());
        };

        // What's behind, as it is.
        let mut scene = match self.scene.take() {
            Some((size, texture)) if size == output_size => texture,
            _ => renderer.create_buffer(Fourcc::Abgr8888, (output_size.w, output_size.h).into())?,
        };
        {
            let mut target = renderer.bind(&mut scene)?;
            let mut frame = renderer.render(&mut target, output_size, Transform::Normal)?;
            frame.clear(Color32F::from(BACKGROUND), &[around])?;
            draw_render_elements::<GlesRenderer, _, _>(&mut frame, scale, below, &[around])?;
            let _ = frame.finish()?;
        }

        // Halved, and halved again.
        let mut size = around.size;
        let mut source: (GlesTexture, Rectangle<f64, Buffer>) = (
            scene.clone(),
            Rectangle::new(
                (f64::from(around.loc.x), f64::from(around.loc.y)).into(),
                (f64::from(around.size.w), f64::from(around.size.h)).into(),
            ),
        );
        let mut source_size = output_size;
        let mut sizes = Vec::new();
        let mut used = Vec::new();
        for _ in 0..STEPS {
            sizes.push(size);
            size = Size::from(((size.w + 1) / 2, (size.h + 1) / 2));
            let mut texture = self.texture(renderer, size)?;
            self.pass(renderer, false, &source, source_size, &mut texture, size)?;
            used.push((source_size, source.0));
            source = (texture, whole(size));
            source_size = size;
        }
        // And doubled back up, but for the last time.
        for size in sizes.into_iter().skip(1).rev() {
            let mut texture = self.texture(renderer, size)?;
            self.pass(renderer, true, &source, source_size, &mut texture, size)?;
            used.push((source_size, source.0));
            source = (texture, whole(size));
            source_size = size;
        }
        // The first one read was the scene's, which is kept apart.
        self.free.extend(used.into_iter().skip(1));
        self.scene = Some((output_size, scene));

        // What's left is `around`, blurred, at a fraction of its size.
        let (blurred, _) = source;
        let shrink = (
            f64::from(source_size.w) / f64::from(around.size.w),
            f64::from(source_size.h) / f64::from(around.size.h),
        );
        self.lent.push((source_size, blurred.clone()));
        Ok(rects
            .into_iter()
            .map(|rect| {
                let offset = rect.loc - around.loc;
                Backdrop {
                    id: Id::new(),
                    texture: blurred.clone(),
                    src: Rectangle::new(
                        (
                            f64::from(offset.x) * shrink.0,
                            f64::from(offset.y) * shrink.1,
                        )
                            .into(),
                        (
                            f64::from(rect.size.w) * shrink.0,
                            f64::from(rect.size.h) * shrink.1,
                        )
                            .into(),
                    ),
                    geometry: rect,
                    alpha: request.alpha,
                }
            })
            .collect())
    }

    /// Draws `from`, a part of a texture of `from_size`, over all of `to`, through one of the
    /// two shaders.
    fn pass(
        &self,
        renderer: &mut GlesRenderer,
        up: bool,
        from: &(GlesTexture, Rectangle<f64, Buffer>),
        from_size: Size<i32, Physical>,
        to: &mut GlesTexture,
        to_size: Size<i32, Physical>,
    ) -> Result<(), GlesError> {
        let program = if up { &self.up } else { &self.down };
        let halfpixel = (0.5 / from_size.w as f32, 0.5 / from_size.h as f32);
        let uniforms = [
            Uniform::new(HALFPIXEL_UNIFORM, halfpixel),
            Uniform::new(OFFSET_UNIFORM, OFFSET),
        ];
        let all = Rectangle::from_size(to_size);
        let mut target = renderer.bind(to)?;
        let mut frame = renderer.render(&mut target, to_size, Transform::Normal)?;
        frame.render_texture_from_to(
            &from.0,
            from.1,
            all,
            &[all],
            &[],
            Transform::Normal,
            1.0,
            Some(program),
            &uniforms,
        )?;
        let _ = frame.finish()?;
        Ok(())
    }
}

fn whole(size: Size<i32, Physical>) -> Rectangle<f64, Buffer> {
    Rectangle::from_size((f64::from(size.w), f64::from(size.h)).into())
}

/// What's behind part of a surface, blurred, drawn right under it.
pub struct Backdrop {
    /// New every frame, since what's behind may have changed in any of them.
    id: Id,
    texture: GlesTexture,
    src: Rectangle<f64, Buffer>,
    geometry: Rectangle<i32, Physical>,
    alpha: f32,
}

impl smithay::backend::renderer::element::Element for Backdrop {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        CommitCounter::default()
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        self.src
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.geometry
    }

    /// What's under a blur can't be seen but through the blur, which has it already.
    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.alpha >= 1.0 {
            OpaqueRegions::from_slice(&[Rectangle::from_size(self.geometry.size)])
        } else {
            OpaqueRegions::default()
        }
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for Backdrop {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        frame.render_texture_from_to(
            &self.texture,
            src,
            dst,
            damage,
            opaque_regions,
            Transform::Normal,
            self.alpha,
            None,
            &[],
        )
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// Whether a surface has a background effect object, of which it can have one.
#[derive(Default)]
struct HasEffect(AtomicBool);

fn has_effect(surface: &WlSurface, has: bool) -> bool {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(HasEffect::default);
        let had = states.data_map.get::<HasEffect>().expect("just put there");
        had.0.swap(has, Ordering::Relaxed)
    })
}

impl GlobalDispatch<ExtBackgroundEffectManagerV1, ()> for State {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtBackgroundEffectManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        manager.capabilities(ext_background_effect_manager_v1::Capability::Blur);
    }
}

impl Dispatch<ExtBackgroundEffectManagerV1, ()> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        manager: &ExtBackgroundEffectManagerV1,
        request: ext_background_effect_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_background_effect_manager_v1::Request::GetBackgroundEffect { id, surface } => {
                if has_effect(&surface, true) {
                    manager.post_error(
                        ext_background_effect_manager_v1::Error::BackgroundEffectExists,
                        "the surface already has a background effect object",
                    );
                    return;
                }
                data_init.init(id, surface.downgrade());
            }
            ext_background_effect_manager_v1::Request::Destroy => {}
            _ => unreachable!("the background effect manager has no other requests"),
        }
    }
}

impl Dispatch<ExtBackgroundEffectSurfaceV1, Weak<WlSurface>> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        effect: &ExtBackgroundEffectSurfaceV1,
        request: ext_background_effect_surface_v1::Request,
        surface: &Weak<WlSurface>,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_background_effect_surface_v1::Request::SetBlurRegion { region } => {
                let Ok(surface) = surface.upgrade() else {
                    effect.post_error(
                        ext_background_effect_surface_v1::Error::SurfaceDestroyed,
                        "the surface is gone",
                    );
                    return;
                };
                set_pending(&surface, region.as_ref().map(region_blur));
            }
            // The blur goes with the object, when the surface next commits.
            ext_background_effect_surface_v1::Request::Destroy => {
                if let Ok(surface) = surface.upgrade() {
                    set_pending(&surface, None);
                    has_effect(&surface, false);
                }
            }
            _ => unreachable!("a background effect has no other requests"),
        }
        state.queue_redraw();
    }
}

/// A KDE blur object: the surface it's for, and the region it was last given, which only
/// counts once the object is committed. No region at all means the whole surface.
pub struct KdeBlur {
    surface: Weak<WlSurface>,
    region: Mutex<Option<Vec<Rectangle<i32, Logical>>>>,
}

impl GlobalDispatch<OrgKdeKwinBlurManager, ()> for State {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<OrgKdeKwinBlurManager>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<OrgKdeKwinBlurManager, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _manager: &OrgKdeKwinBlurManager,
        request: org_kde_kwin_blur_manager::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            org_kde_kwin_blur_manager::Request::Create { id, surface } => {
                data_init.init(
                    id,
                    KdeBlur {
                        surface: surface.downgrade(),
                        region: Mutex::new(None),
                    },
                );
            }
            org_kde_kwin_blur_manager::Request::Unset { surface } => {
                set_pending(&surface, None);
                state.queue_redraw();
            }
            _ => unreachable!("the blur manager has no other requests"),
        }
    }
}

impl Dispatch<OrgKdeKwinBlur, KdeBlur> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _blur: &OrgKdeKwinBlur,
        request: org_kde_kwin_blur::Request,
        data: &KdeBlur,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            org_kde_kwin_blur::Request::SetRegion { region } => {
                let rects = region.map(|region| region_rects(&get_region_attributes(&region)));
                *data.region.lock().unwrap() = rects;
            }
            org_kde_kwin_blur::Request::Commit => {
                if let Ok(surface) = data.surface.upgrade() {
                    let blur = match data.region.lock().unwrap().clone() {
                        Some(rects) => Blur::Rects(rects),
                        None => Blur::Whole,
                    };
                    set_pending(&surface, Some(blur));
                }
            }
            // The blur stays until the client takes it off through the manager.
            org_kde_kwin_blur::Request::Release => {}
            _ => unreachable!("a blur has no other requests"),
        }
    }

    fn destroyed(_state: &mut Self, _client: ClientId, _blur: &OrgKdeKwinBlur, _data: &KdeBlur) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn a_region_is_what_it_adds_less_what_it_takes_away() {
        let region = RegionAttributes {
            rects: vec![
                (RectangleKind::Add, rect(0, 0, 100, 100)),
                (RectangleKind::Subtract, rect(0, 0, 100, 40)),
            ],
        };
        assert_eq!(region_rects(&region), vec![rect(0, 40, 100, 60)]);
    }

    #[test]
    fn what_a_region_takes_away_first_doesnt_count() {
        let region = RegionAttributes {
            rects: vec![
                (RectangleKind::Subtract, rect(0, 0, 100, 40)),
                (RectangleKind::Add, rect(0, 0, 100, 100)),
            ],
        };
        assert_eq!(region_rects(&region), vec![rect(0, 0, 100, 100)]);
    }

    #[test]
    fn an_empty_region_blurs_nothing() {
        assert!(region_rects(&RegionAttributes::default()).is_empty());
    }
}
