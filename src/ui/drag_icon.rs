//! The picture a client gives for what's being dragged in a drag and drop, which goes along
//! with the pointer until the drop. Chrome gives one of the tab while a tab is being pulled out
//! of a window, and file managers give one of the files.
//!
//! The picture is a surface of the client's, and where it sits against the pointer is the
//! client's to say: each time it draws the surface it can shift it, and the shifts add up.
//! That's how Chrome puts the middle of the tab's picture under the pointer.

use smithay::{
    backend::renderer::{
        element::{surface::render_elements_from_surface_tree, Kind},
        gles::GlesRenderer,
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{IsAlive, Logical, Point},
    wayland::compositor::{with_states, SurfaceAttributes},
};

use crate::{backend::Element, state::State};

pub struct DragIcon {
    surface: WlSurface,
    /// Where the surface's top left is from the pointer.
    offset: Point<i32, Logical>,
}

impl State {
    /// Call when a client starts a drag and drop, with the picture it gave for it, if any.
    pub fn show_drag_icon(&mut self, surface: Option<WlSurface>) {
        self.drag_icon = surface.map(|surface| DragIcon {
            surface,
            offset: Point::default(),
        });
        self.queue_redraw();
    }

    /// Call when the drag and drop ends.
    pub fn hide_drag_icon(&mut self) {
        if self.drag_icon.take().is_some() {
            self.queue_redraw();
        }
    }

    /// Call when a surface commits, in case it's the picture being dragged.
    pub fn on_drag_icon_commit(&mut self, surface: &WlSurface) {
        let Some(icon) = self
            .drag_icon
            .as_mut()
            .filter(|icon| icon.surface == *surface)
        else {
            return;
        };
        let shift = with_states(surface, |states| {
            let mut cached = states.cached_state.get::<SurfaceAttributes>();
            cached.current().buffer_delta.take()
        });
        icon.offset += shift.unwrap_or_default();
        self.queue_redraw();
    }

    /// Forgets the picture being dragged if its client has done away with it.
    pub fn drop_dead_drag_icon(&mut self) {
        if self
            .drag_icon
            .as_ref()
            .is_some_and(|icon| !icon.surface.alive())
        {
            self.drag_icon = None;
        }
    }

    /// The surface of the picture being dragged, if there is one.
    pub fn drag_icon_surface(&self) -> Option<&WlSurface> {
        self.drag_icon.as_ref().map(|icon| &icon.surface)
    }

    /// The picture being dragged, with where its top left goes.
    pub fn drag_icon_view(&self) -> Option<(WlSurface, Point<f64, Logical>)> {
        let icon = self.drag_icon.as_ref()?;
        let location = self.pointer_location() + icon.offset.to_f64();
        Some((icon.surface.clone(), location))
    }
}

/// Elements for the picture being dragged, with its top left at `location` on an output.
pub fn elements(
    renderer: &mut GlesRenderer,
    surface: &WlSurface,
    location: Point<f64, Logical>,
    scale: f64,
) -> Vec<Element> {
    let position = location.to_physical(scale).to_i32_round();
    render_elements_from_surface_tree(renderer, surface, position, scale, 1.0, Kind::Unspecified)
}
