//! wlr-foreign-toplevel-management, which panels, docks and Quickshell's `ToplevelManager` use
//! to follow the open windows: which there are, what each is called, which screen it's on,
//! and whether it's focused, maximized or fullscreen. They can ask for a window to be brought
//! to the front, closed, maximized or minimized through it too.
//!
//! Nothing else in custco tells this module when a window changes. Once each turn of the
//! event loop, `refresh_toplevel_management` works out what's true of every window now and
//! sends whatever differs from what was last sent.

use smithay::{
    desktop::Window,
    output::{Output, WeakOutput},
    reexports::wayland_server::{
        backend::ClientId, protocol::wl_output::WlOutput, Client, DataInit, Dispatch,
        DisplayHandle, GlobalDispatch, New, Resource,
    },
};
use wayland_protocols_wlr::foreign_toplevel::v1::server::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};

use crate::{backend::is_activated, state::State, wm::fullscreen, wm::identity, wm::snap};

const VERSION: u32 = 3;

/// What clients are told about a window.
#[derive(Clone, Default, PartialEq)]
struct Facts {
    title: String,
    app_id: String,
    activated: bool,
    maximized: bool,
    minimized: bool,
    fullscreen: bool,
    /// The screen it's on. A window that isn't on screen with what's up is on none.
    output: Option<WeakOutput>,
    parent: Option<Window>,
}

impl Facts {
    /// The `state` event's argument: the states that hold, each a native-endian `u32`.
    fn states(&self) -> Vec<u8> {
        use zwlr_foreign_toplevel_handle_v1::State;
        [
            (self.maximized, State::Maximized),
            (self.minimized, State::Minimized),
            (self.activated, State::Activated),
            (self.fullscreen, State::Fullscreen),
        ]
        .into_iter()
        .filter(|(holds, _)| *holds)
        .flat_map(|(_, state)| (state as u32).to_ne_bytes())
        .collect()
    }
}

/// One client's handle for a window, and the `wl_output`s it has been told the window is on.
struct Handle {
    resource: ZwlrForeignToplevelHandleV1,
    entered: Vec<WlOutput>,
}

/// A window, what was last sent about it, and every client's handle for it.
struct Listed {
    window: Window,
    sent: Facts,
    handles: Vec<Handle>,
}

/// The windows as clients of the protocol know them.
#[derive(Default)]
pub struct ToplevelManagement {
    managers: Vec<ZwlrForeignToplevelManagerV1>,
    listed: Vec<Listed>,
}

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<State, ZwlrForeignToplevelManagerV1, ()>(VERSION, ());
}

/// The handle `manager`'s client has among `handles`.
fn handle_for<'a>(
    handles: &'a [Handle],
    manager: &ZwlrForeignToplevelManagerV1,
) -> Option<&'a ZwlrForeignToplevelHandleV1> {
    handles
        .iter()
        .map(|handle| &handle.resource)
        .find(|resource| resource.data::<ZwlrForeignToplevelManagerV1>() == Some(manager))
}

/// Tells a handle's client the window has left the screens it was on, and is on `output` now.
fn send_output(handle: &mut Handle, output: Option<&Output>) {
    for wl_output in handle.entered.drain(..) {
        if wl_output.is_alive() {
            handle.resource.output_leave(&wl_output);
        }
    }
    let Some((output, client)) = output.zip(handle.resource.client()) else {
        return;
    };
    for wl_output in output.client_outputs(&client) {
        handle.resource.output_enter(&wl_output);
        handle.entered.push(wl_output);
    }
}

/// Gives `manager`'s client a handle for a window, and tells it everything in `facts` but the
/// parent, whose own handle may not have been made yet.
fn announce(
    dh: &DisplayHandle,
    manager: &ZwlrForeignToplevelManagerV1,
    facts: &Facts,
) -> Option<Handle> {
    let client = manager.client()?;
    let resource = client
        .create_resource::<ZwlrForeignToplevelHandleV1, _, State>(
            dh,
            manager.version(),
            manager.clone(),
        )
        .ok()?;
    manager.toplevel(&resource);
    resource.title(facts.title.clone());
    resource.app_id(facts.app_id.clone());
    resource.state(facts.states());
    let mut handle = Handle {
        resource,
        entered: Vec::new(),
    };
    let output = facts.output.as_ref().and_then(WeakOutput::upgrade);
    send_output(&mut handle, output.as_ref());
    handle.resource.done();
    Some(handle)
}

impl ToplevelManagement {
    /// The window that `handle` stands for, if it's still open.
    fn window_for(&self, handle: &ZwlrForeignToplevelHandleV1) -> Option<Window> {
        self.listed
            .iter()
            .find(|listed| listed.handles.iter().any(|own| own.resource == *handle))
            .map(|listed| listed.window.clone())
    }

    /// Tells `manager`'s client who the parent of the window at `index` is, if its handle is
    /// new enough to say.
    fn send_parent(&self, index: usize, manager: &ZwlrForeignToplevelManagerV1) {
        let listed = &self.listed[index];
        let Some(handle) = handle_for(&listed.handles, manager) else {
            return;
        };
        if handle.version() < zwlr_foreign_toplevel_handle_v1::EVT_PARENT_SINCE {
            return;
        }
        let parent = listed.sent.parent.as_ref().and_then(|parent| {
            let parent = self.listed.iter().find(|other| other.window == *parent)?;
            handle_for(&parent.handles, manager)
        });
        handle.parent(parent);
    }

    /// Brings what clients know up to date with `windows`, every window there is with what's
    /// true of it now.
    fn refresh(&mut self, dh: &DisplayHandle, windows: Vec<(Window, Facts)>) {
        self.listed.retain(|listed| {
            let open = windows.iter().any(|(window, _)| *window == listed.window);
            if !open {
                for handle in &listed.handles {
                    handle.resource.closed();
                }
            }
            open
        });

        for (window, mut now) in windows {
            let index = self.listed.iter().position(|l| l.window == window);
            let index = index.unwrap_or_else(|| {
                // The parent is left for below, where a new window is told apart from an old
                // one by not having had it sent.
                let parent = now.parent.take();
                let handles = self.managers.iter();
                let handles = handles.filter_map(|manager| announce(dh, manager, &now));
                self.listed.push(Listed {
                    window,
                    sent: now.clone(),
                    handles: handles.collect(),
                });
                now.parent = parent;
                self.listed.len() - 1
            });

            let listed = &mut self.listed[index];
            if listed.sent == now {
                continue;
            }
            let before = std::mem::replace(&mut listed.sent, now.clone());
            for handle in &mut listed.handles {
                if before.title != now.title {
                    handle.resource.title(now.title.clone());
                }
                if before.app_id != now.app_id {
                    handle.resource.app_id(now.app_id.clone());
                }
                if before.states() != now.states() {
                    handle.resource.state(now.states());
                }
                if before.output != now.output {
                    let output = now.output.as_ref().and_then(WeakOutput::upgrade);
                    send_output(handle, output.as_ref());
                }
            }
            if before.parent != now.parent {
                for manager in &self.managers {
                    self.send_parent(index, manager);
                }
            }
            for handle in &self.listed[index].handles {
                handle.resource.done();
            }
        }
    }

    /// Tells a client that has just attached to `output` about the windows that are on it.
    /// A client that asks for the windows before the screens would otherwise never hear.
    pub fn output_bound(&mut self, output: &Output, wl_output: &WlOutput) {
        let on_output = Some(output.downgrade());
        for listed in &mut self.listed {
            if listed.sent.output != on_output {
                continue;
            }
            for handle in &mut listed.handles {
                if handle.resource.client() == wl_output.client() {
                    handle.resource.output_enter(wl_output);
                    handle.resource.done();
                    handle.entered.push(wl_output.clone());
                }
            }
        }
    }
}

impl State {
    /// Sends the protocol's clients whatever has changed about the windows since the last
    /// call. It costs next to nothing when nothing has, or when there are no clients.
    pub fn refresh_toplevel_management(&mut self) {
        let list = &mut self.toplevel_management;
        if list.managers.is_empty() && list.listed.iter().all(|l| l.handles.is_empty()) {
            // With nobody to tell, nothing is kept. A client that turns up later is told
            // about every window from scratch.
            list.listed.clear();
            return;
        }
        let windows = self.known_windows().cloned().collect::<Vec<_>>();
        let windows = windows
            .into_iter()
            .map(|window| {
                let facts = self.facts_of(&window);
                (window, facts)
            })
            .collect();
        self.toplevel_management
            .refresh(&self.display_handle, windows);
    }

    fn facts_of(&self, window: &Window) -> Facts {
        let (title, app_id) = identity::toplevel_names(window);
        let on_screen = self.is_on_screen(window);
        let output = fullscreen::output_of(window)
            .or_else(|| self.output_of_window(window).cloned())
            .filter(|_| on_screen);
        Facts {
            title,
            app_id: app_id.unwrap_or_default(),
            activated: is_activated(window),
            maximized: snap::is_maximized(window),
            minimized: self.layouts.is_minimized(window),
            fullscreen: fullscreen::is_fullscreen(window),
            output: output.map(|output| output.downgrade()),
            parent: self.parent_of(window),
        }
    }
}

impl GlobalDispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let list = &mut state.toplevel_management;
        for listed in &mut list.listed {
            listed.handles.extend(announce(dh, &manager, &listed.sent));
        }
        for index in 0..list.listed.len() {
            if list.listed[index].sent.parent.is_some() {
                list.send_parent(index, &manager);
                if let Some(handle) = handle_for(&list.listed[index].handles, &manager) {
                    handle.done();
                }
            }
        }
        list.managers.push(manager);
        // The first client finds no windows listed, and this lists them for it before it
        // has finished its first round trip, which is all some wait for.
        state.refresh_toplevel_management();
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            // Its handles go on being kept up to date, until the client destroys them.
            manager.finished();
            state
                .toplevel_management
                .managers
                .retain(|other| other != manager);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        manager: &ZwlrForeignToplevelManagerV1,
        _data: &(),
    ) {
        state
            .toplevel_management
            .managers
            .retain(|other| other != manager);
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ZwlrForeignToplevelManagerV1> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        handle: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        _manager: &ZwlrForeignToplevelManagerV1,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Request;

        let Some(window) = state.toplevel_management.window_for(handle) else {
            return;
        };
        match request {
            // As a click on the window's icon in the Alt+Tab strip does: its layout comes up
            // if the window isn't on screen, and it's raised and focused.
            Request::Activate { .. } => state.reveal_window(&window),
            Request::Close => state.close_or_dismiss(&window),
            Request::SetMaximized => {
                state.set_maximized(&window, true);
            }
            Request::UnsetMaximized => {
                state.set_maximized(&window, false);
            }
            // As the window's own minimize request is taken.
            Request::SetMinimized => state.minimize_or_dismiss(&window),
            Request::UnsetMinimized => {
                if state.layouts.is_minimized(&window) {
                    state.reveal_window(&window);
                }
            }
            // Fullscreen is the window's own app's to ask for, and a panel has no minimizing
            // animation to aim at a rectangle.
            Request::SetFullscreen { .. }
            | Request::UnsetFullscreen
            | Request::SetRectangle { .. }
            | Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        handle: &ZwlrForeignToplevelHandleV1,
        _manager: &ZwlrForeignToplevelManagerV1,
    ) {
        for listed in &mut state.toplevel_management.listed {
            listed.handles.retain(|own| own.resource != *handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn states(facts: &Facts) -> Vec<u32> {
        let bytes = facts.states();
        let (words, rest) = bytes.as_chunks::<4>();
        assert!(rest.is_empty());
        words.iter().map(|word| u32::from_ne_bytes(*word)).collect()
    }

    #[test]
    fn a_window_with_nothing_special_about_it_has_no_states() {
        assert!(states(&Facts::default()).is_empty());
    }

    #[test]
    fn states_go_out_as_the_protocols_numbers() {
        let facts = Facts {
            activated: true,
            maximized: true,
            minimized: true,
            fullscreen: true,
            ..Facts::default()
        };
        assert_eq!(states(&facts), [0, 1, 2, 3]);
        let focused = Facts {
            activated: true,
            ..Facts::default()
        };
        assert_eq!(states(&focused), [2]);
    }
}
