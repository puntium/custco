//! Windows that are dragged along with a drag and drop, through xdg-toplevel-drag. It's how a
//! tab pulled out of a Chrome window becomes a window that follows the pointer, rather than a
//! small picture of the tab that turns into a window where it's dropped, and how the tab can
//! be dropped into another window's tab strip on the way.
//!
//! A client makes a drag object for the data source it's about to drag, and attaches a window
//! to it, before the drag starts or during it. From then until the drop the window goes
//! wherever the pointer goes, on top of the others, and it stays where it is when the drag
//! ends. What's under the pointer during the drag is worked out as if the window weren't
//! there, so that what's behind it can take the drop.

use smithay::{
    desktop::Window,
    reexports::wayland_server::{
        protocol::wl_data_source::WlDataSource, Client, DataInit, Dispatch, DisplayHandle,
        GlobalDispatch, New, Resource,
    },
    utils::{Logical, Point, SERIAL_COUNTER},
};
use wayland_protocols::xdg::{
    shell::server::xdg_toplevel::XdgToplevel,
    toplevel_drag::v1::server::{
        xdg_toplevel_drag_manager_v1::{self, XdgToplevelDragManagerV1},
        xdg_toplevel_drag_v1::{self, XdgToplevelDragV1},
    },
};

use crate::state::State;

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<State, XdgToplevelDragManagerV1, ()>(1, ());
}

/// The drag objects clients have made, and the drag and drop that's going on.
#[derive(Default)]
pub struct ToplevelDrags {
    drags: Vec<Drag>,
    /// What's being dragged in the drag and drop in progress, if it's a client's own.
    source: Option<WlDataSource>,
}

struct Drag {
    resource: XdgToplevelDragV1,
    source: WlDataSource,
    /// The window to take along, and where the pointer is from its top left.
    attached: Option<(XdgToplevel, Point<i32, Logical>)>,
}

impl State {
    /// Call when a client starts a drag and drop, with what it's dragging.
    pub fn toplevel_drag_started(&mut self, source: Option<WlDataSource>) {
        self.toplevel_drags.source = source;
        if let Some((window, _)) = self.dragged_window() {
            self.raise_window(&window, true);
        }
        self.follow_toplevel_drag(self.pointer_location());
    }

    /// Call when the drag and drop ends. The window stays where the drag left it.
    pub fn toplevel_drag_ended(&mut self) {
        let dragged = self.dragged_window();
        self.toplevel_drags.source = None;
        if let Some((window, _)) = dragged {
            // It's a window like any other again, and the one in use.
            self.focus_window(&window, SERIAL_COUNTER.next_serial());
            self.refresh_pointer_focus();
        }
    }

    /// The window going along with the drag and drop in progress, and where the pointer is
    /// from its top left.
    fn dragged_window(&self) -> Option<(Window, Point<i32, Logical>)> {
        let source = self.toplevel_drags.source.as_ref()?;
        let drag = self
            .toplevel_drags
            .drags
            .iter()
            .find(|drag| drag.source == *source)?;
        let (toplevel, offset) = drag.attached.as_ref()?;
        let toplevel = self.xdg_shell_state.get_toplevel(toplevel)?;
        let window = self.window_for_surface(toplevel.wl_surface())?;
        Some((window, *offset))
    }

    /// Whether `window` is going along with a drag and drop, which leaves it out of what's
    /// under the pointer.
    pub fn is_dragged_along(&self, window: &Window) -> bool {
        self.toplevel_drags.source.is_some()
            && self
                .dragged_window()
                .is_some_and(|(dragged, _)| dragged == *window)
    }

    /// Puts the window that's going along with a drag and drop where it belongs with the
    /// pointer at `pointer`. Call when the pointer moves, and when the window may have just
    /// been attached or shown.
    pub fn follow_toplevel_drag(&mut self, pointer: Point<f64, Logical>) {
        if self.toplevel_drags.source.is_none() {
            return;
        }
        let Some((window, offset)) = self.dragged_window() else {
            return;
        };
        // A window that hasn't drawn anything yet isn't anywhere.
        let Some(current) = self.space.element_location(&window) else {
            return;
        };
        let location = pointer.to_i32_round::<i32>() - offset;
        if location != current {
            self.forget_snap(&window);
            self.move_window(&window, location);
            self.queue_redraw();
        }
    }
}

impl GlobalDispatch<XdgToplevelDragManagerV1, ()> for State {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelDragManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<XdgToplevelDragManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &XdgToplevelDragManagerV1,
        request: xdg_toplevel_drag_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_drag_manager_v1::Request::GetXdgToplevelDrag { id, data_source } => {
                let drags = &mut state.toplevel_drags.drags;
                if drags.iter().any(|drag| drag.source == data_source) {
                    manager.post_error(
                        xdg_toplevel_drag_manager_v1::Error::InvalidSource,
                        "the data source already has a toplevel drag",
                    );
                    return;
                }
                let resource = data_init.init(id, ());
                drags.push(Drag {
                    resource,
                    source: data_source,
                    attached: None,
                });
            }
            xdg_toplevel_drag_manager_v1::Request::Destroy => {}
            _ => unreachable!("the toplevel drag manager has no other requests"),
        }
    }
}

impl Dispatch<XdgToplevelDragV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgToplevelDragV1,
        request: xdg_toplevel_drag_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_drag_v1::Request::Attach {
                toplevel,
                x_offset,
                y_offset,
            } => {
                let drags = &mut state.toplevel_drags.drags;
                if let Some(drag) = drags.iter_mut().find(|drag| drag.resource == *resource) {
                    drag.attached = Some((toplevel, (x_offset, y_offset).into()));
                }
                if let Some((window, _)) = state.dragged_window() {
                    state.raise_window(&window, true);
                }
                state.follow_toplevel_drag(state.pointer_location());
            }
            xdg_toplevel_drag_v1::Request::Destroy => {}
            _ => unreachable!("a toplevel drag has no other requests"),
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: smithay::reexports::wayland_server::backend::ClientId,
        resource: &XdgToplevelDragV1,
        _data: &(),
    ) {
        state
            .toplevel_drags
            .drags
            .retain(|drag| drag.resource != *resource);
    }
}
