//! Windows that ask to join a layout rather than get one of their own, through
//! `custco_layouts_v1`. That's a protocol of custco's own, in
//! `protocols/custco-layouts-v1.xml`, for apps written to work with custco, as weblet is.
//!
//! An app asks for a window before the window has opened, and can name another of its windows
//! as the one it goes with. What it asked is kept on the window's surface until the window
//! opens, which is when `crate::layouts` decides where it goes. A request from the same
//! client always arrives before that client's first commit of the window, so there's no
//! guessing at which window was meant, the way there is for a tab pulled out of Chrome
//! (`crate::tear_off`).

use std::sync::Mutex;

use smithay::{
    desktop::Window,
    reexports::wayland_server::{
        protocol::wl_surface::WlSurface, Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch,
        New, Resource, Weak,
    },
    wayland::compositor::with_states,
};

use self::protocol::custco_layouts_v1::{self, CustcoLayoutsV1};
use crate::{layouts::LayoutId, state::State};

#[allow(
    clippy::all,
    dead_code,
    non_camel_case_types,
    non_upper_case_globals,
    unused
)]
mod protocol {
    use smithay::reexports::wayland_server::{self, protocol::*};

    pub mod __interfaces {
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/custco-layouts-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("protocols/custco-layouts-v1.xml");
}

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<State, CustcoLayoutsV1, ()>(1, ());
}

/// What a surface asked for the window it's about to become.
struct Ask {
    /// The window it named as the one whose layout to join, if it named one.
    sibling: Option<Weak<WlSurface>>,
}

impl GlobalDispatch<CustcoLayoutsV1, ()> for State {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<CustcoLayoutsV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<CustcoLayoutsV1, ()> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _layouts: &CustcoLayoutsV1,
        request: custco_layouts_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            custco_layouts_v1::Request::Join { surface, sibling } => {
                let ask = Ask {
                    sibling: sibling.as_ref().map(Resource::downgrade),
                };
                with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(Mutex::<Option<Ask>>::default);
                    let kept = states.data_map.get::<Mutex<Option<Ask>>>();
                    *kept.expect("just inserted").lock().unwrap() = Some(ask);
                });
            }
            custco_layouts_v1::Request::Destroy => {}
        }
    }
}

/// How a new window asked to join a layout.
pub enum Joining {
    /// The layout a window it named is in.
    Beside(LayoutId),
    /// Whichever layout suits, since it named no window, or one that has no layout.
    Wherever,
}

impl State {
    /// What `window` asked about joining a layout before it opened, if it asked.
    pub fn asked_to_join(&self, window: &Window) -> Option<Joining> {
        let surface = window.toplevel()?.wl_surface();
        let ask = with_states(surface, |states| {
            let kept = states.data_map.get::<Mutex<Option<Ask>>>()?;
            kept.lock().unwrap().take()
        })?;
        let sibling = ask.sibling.and_then(|sibling| sibling.upgrade().ok());
        let sibling = sibling.and_then(|sibling| self.window_for_surface(&sibling));
        let beside = sibling.and_then(|sibling| self.layout_showing(&sibling));
        tracing::info!(
            layout = ?beside,
            "a window asked to join a layout as it opened"
        );
        Some(beside.map_or(Joining::Wherever, Joining::Beside))
    }
}
