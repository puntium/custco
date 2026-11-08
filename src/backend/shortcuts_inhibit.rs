//! Asks the host compositor to send its keyboard shortcuts to a nested custco instead of acting
//! on them, through the keyboard shortcuts inhibit protocol.
//!
//! Winit doesn't speak the protocol, so this opens a second wayland-client connection on winit's
//! own display, with its own event queue, and names winit's surface in the request.

use smithay::reexports::winit::{
    raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle},
    window::Window,
};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    delegate_noop,
    globals::{registry_queue_init, GlobalListContents},
    protocol::{wl_registry::WlRegistry, wl_seat::WlSeat, wl_surface::WlSurface},
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
};

/// A request to the host to inhibit its shortcuts while custco's window has keyboard focus.
pub struct ShortcutsInhibit {
    queue: EventQueue<Inhibitor>,
    inhibitor: Inhibitor,
}

struct Inhibitor {
    _proxy: ZwpKeyboardShortcutsInhibitorV1,
}

impl ShortcutsInhibit {
    /// Asks the host on behalf of `window`. Returns `None` if the host isn't a Wayland compositor
    /// or doesn't support the protocol.
    pub fn new(window: &Window) -> Option<Self> {
        match Self::try_new(window) {
            Ok(inhibit) => Some(inhibit),
            Err(reason) => {
                tracing::info!("not inhibiting the host's keyboard shortcuts: {reason}");
                None
            }
        }
    }

    fn try_new(window: &Window) -> Result<Self, String> {
        let display = match window.display_handle().map(|handle| handle.as_raw()) {
            Ok(RawDisplayHandle::Wayland(handle)) => handle.display,
            _ => return Err("the host isn't a Wayland compositor".into()),
        };
        let surface = match window.window_handle().map(|handle| handle.as_raw()) {
            Ok(RawWindowHandle::Wayland(handle)) => handle.surface,
            _ => return Err("the window has no Wayland surface".into()),
        };

        // SAFETY: winit owns the display and keeps it connected for as long as the window
        // exists, and custco's window lives until custco exits.
        let backend = unsafe { Backend::from_foreign_display(display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        let (globals, mut queue) =
            registry_queue_init::<Inhibitor>(&connection).map_err(|error| error.to_string())?;
        let handle = queue.handle();

        let manager: ZwpKeyboardShortcutsInhibitManagerV1 = globals
            .bind(&handle, 1..=1, ())
            .map_err(|_| "the host doesn't support the protocol")?;
        let seat: WlSeat = globals
            .bind(&handle, 1..=1, ())
            .map_err(|_| "the host has no seat")?;
        // SAFETY: the pointer is winit's live wl_surface, which outlives this request.
        let surface_id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.as_ptr().cast()) }
                .map_err(|_| "winit's surface isn't a wl_surface")?;
        let surface =
            WlSurface::from_id(&connection, surface_id).map_err(|error| error.to_string())?;

        tracing::info!("asking the host to inhibit its keyboard shortcuts");
        let mut inhibitor = Inhibitor {
            _proxy: manager.inhibit_shortcuts(&surface, &seat, &handle, ()),
        };
        queue
            .roundtrip(&mut inhibitor)
            .map_err(|error| error.to_string())?;
        Ok(Self { queue, inhibitor })
    }

    /// Handles the host's replies. Winit reads them off the socket along with its own events, so
    /// call this whenever winit has something.
    pub fn dispatch(&mut self) {
        if let Err(error) = self.queue.dispatch_pending(&mut self.inhibitor) {
            tracing::warn!(%error, "lost the keyboard shortcuts inhibitor");
        }
    }
}

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for Inhibitor {
    fn event(
        _: &mut Self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => {
                tracing::info!("the host's keyboard shortcuts are inhibited");
            }
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => {
                tracing::info!("the host's keyboard shortcuts are back");
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Inhibitor {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(Inhibitor: ZwpKeyboardShortcutsInhibitManagerV1);
delegate_noop!(Inhibitor: ignore WlSeat);
