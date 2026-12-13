//! Zooming a window into place. A window that fades in starts out a little smaller than it
//! is and a little above where it belongs, and settles there as it becomes opaque. Everything
//! the window is drawn with, shadow and title bar included, is wrapped in a [`Zoomed`], so it
//! shrinks and moves as one thing.

use smithay::{
    backend::renderer::{
        element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
        gles::{GlesError, GlesFrame, GlesRenderer},
        utils::{CommitCounter, DamageSet, OpaqueRegions},
    },
    utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Transform},
};

/// How big a window is as it starts to appear, next to its real size.
const START_SCALE: f64 = 0.92;
/// How far above its place a window is as it starts to appear.
const START_RISE: f64 = 28.0;

/// Where a window is drawn while it's out of place: shrunk about a point, and moved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom {
    /// The point the window shrinks towards, which is the middle of it.
    about: Point<f64, Physical>,
    scale: f64,
    offset: Point<f64, Physical>,
}

impl Zoom {
    /// The zoom of a window whose frame is `frame`, on an output of scale `scale`, that's
    /// `adrift` of the way out of place: 1 as it starts to appear, 0 once it's there. A window
    /// that's in place has none.
    pub fn of(frame: Rectangle<i32, Logical>, scale: f64, adrift: f32) -> Option<Self> {
        if adrift <= 0.0 {
            return None;
        }
        let adrift = f64::from(adrift.min(1.0));
        let frame = frame.to_f64().to_physical(scale);
        Some(Self {
            about: frame.loc + Point::from((frame.size.w / 2.0, frame.size.h / 2.0)),
            scale: 1.0 - (1.0 - START_SCALE) * adrift,
            offset: Point::from((0.0, -START_RISE * scale * adrift)),
        })
    }

    /// Where `rect` is drawn. Each edge is moved by itself and then rounded, so two things
    /// that meet along an edge still meet there.
    pub fn place(&self, rect: Rectangle<i32, Physical>) -> Rectangle<i32, Physical> {
        let edge = |at: i32, about: f64, offset: f64| {
            (about + (f64::from(at) - about) * self.scale + offset).round() as i32
        };
        let left = edge(rect.loc.x, self.about.x, self.offset.x);
        let top = edge(rect.loc.y, self.about.y, self.offset.y);
        let right = edge(rect.loc.x + rect.size.w, self.about.x, self.offset.x);
        let bottom = edge(rect.loc.y + rect.size.h, self.about.y, self.offset.y);
        Rectangle::new((left, top).into(), (right - left, bottom - top).into())
    }
}

/// Something drawn where a [`Zoom`] puts it.
pub struct Zoomed<E> {
    inner: Box<E>,
    zoom: Zoom,
}

impl<E> Zoomed<E> {
    pub fn new(inner: E, zoom: Zoom) -> Self {
        Self {
            inner: Box::new(inner),
            zoom,
        }
    }
}

impl<E: Element> Element for Zoomed<E> {
    fn id(&self) -> &Id {
        self.inner.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }

    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.geometry(scale).loc
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        self.inner.src()
    }

    fn transform(&self) -> Transform {
        self.inner.transform()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.zoom.place(self.inner.geometry(scale))
    }

    /// The damage is to the element as it is, and covers a little less of it shrunk. It's
    /// rounded outwards, to be sure of all of it.
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        let shrink = self.zoom.scale;
        self.inner
            .damage_since(scale, commit)
            .into_iter()
            .map(|rect| rect.to_f64().upscale(shrink).to_i32_up())
            .collect()
    }

    /// A window that's zooming in is on its way to opaque, and not there yet.
    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl<E: RenderElement<GlesRenderer>> RenderElement<GlesRenderer> for Zoomed<E> {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        self.inner.draw(frame, src, dst, damage, opaque_regions)
    }

    /// It's drawn at another size than its buffer's, which a plane isn't asked to do.
    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Rectangle<i32, Logical> {
        Rectangle::new((100, 200).into(), (800, 600).into())
    }

    fn physical(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Physical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn a_window_in_place_has_no_zoom() {
        assert_eq!(Zoom::of(frame(), 1.0, 0.0), None);
    }

    #[test]
    fn a_window_starts_smaller_and_above_its_place() {
        let zoom = Zoom::of(frame(), 1.0, 1.0).unwrap();
        let drawn = zoom.place(physical(100, 200, 800, 600));
        let shrunk = |length: f64| (length * START_SCALE).round() as i32;
        assert_eq!(drawn.size, (shrunk(800.0), shrunk(600.0)).into());
        // Still in the middle from side to side.
        assert_eq!(drawn.loc.x + drawn.size.w / 2, 500);
        // Its middle is above where it will be.
        assert_eq!(drawn.loc.y + drawn.size.h / 2, 500 - START_RISE as i32);
    }

    #[test]
    fn a_window_gets_nearer_its_place_as_it_settles() {
        let whole = physical(100, 200, 800, 600);
        let early = Zoom::of(frame(), 1.0, 0.8).unwrap().place(whole);
        let late = Zoom::of(frame(), 1.0, 0.1).unwrap().place(whole);
        assert!(early.size.w < late.size.w && late.size.w < whole.size.w);
        assert!(early.loc.y + early.size.h < late.loc.y + late.size.h);
    }

    #[test]
    fn the_rise_is_in_the_outputs_pixels() {
        let zoom = Zoom::of(frame(), 2.0, 1.0).unwrap();
        let drawn = zoom.place(physical(200, 400, 1600, 1200));
        assert_eq!(drawn.loc.y + drawn.size.h / 2, 1000 - 2 * START_RISE as i32);
    }

    #[test]
    fn parts_that_meet_still_meet() {
        // A title bar over a window's contents, at a zoom that lands between pixels.
        let zoom = Zoom::of(frame(), 1.0, 0.37).unwrap();
        let bar = zoom.place(physical(100, 200, 800, 31));
        let contents = zoom.place(physical(100, 231, 800, 569));
        assert_eq!(bar.loc.y + bar.size.h, contents.loc.y);
        assert_eq!(bar.loc.x, contents.loc.x);
        assert_eq!(bar.size.w, contents.size.w);
    }
}
