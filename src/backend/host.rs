//! A nested custco's own connection to the host compositor, for what winit doesn't pass on:
//! asking the host to send its keyboard shortcuts to custco instead of acting on them, and
//! hearing which way the host's scrolling goes.
//!
//! Winit speaks neither, so this opens a second wayland-client connection on winit's own
//! display, with its own event queue, and names winit's surface where a request needs one.

use std::mem::ManuallyDrop;

use smithay::{
    backend::input::AxisRelativeDirection,
    reexports::winit::{
        raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle},
        window::Window,
    },
};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    delegate_noop,
    globals::{registry_queue_init, GlobalList, GlobalListContents},
    protocol::{
        wl_pointer::{self, WlPointer},
        wl_registry::WlRegistry,
        wl_seat::{self, WlSeat},
        wl_surface::WlSurface,
    },
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
};

/// The first `wl_seat` version whose pointers say which way scrolling goes.
const SCROLL_DIRECTION_SEAT_VERSION: u32 = 9;

/// The connection to the host.
///
/// It's never dropped. Its objects live on winit's display, and when custco exits, winit's
/// side is torn down before this, so destroying them then would touch a freed display. The
/// connection lasts as long as custco does anyway, so the operating system cleans it up.
pub struct Host {
    queue: ManuallyDrop<EventQueue<Listener>>,
    listener: ManuallyDrop<Listener>,
}

/// What the host has said.
struct Listener {
    _inhibitor: Option<ZwpKeyboardShortcutsInhibitorV1>,
    /// The host's pointer, listened to only for which way its scrolling goes. There's one
    /// only from `wl_seat` version 9, when the host can say.
    pointer: Option<WlPointer>,
    /// Which way the host's last scroll went relative to the fingers, horizontal then vertical.
    /// `None` until the host has said.
    scroll_direction: Option<[AxisRelativeDirection; 2]>,
}

impl Host {
    /// Connects on behalf of `window`. Returns `None` if the host isn't a Wayland compositor.
    pub fn new(window: &Window) -> Option<Self> {
        match Self::try_new(window) {
            Ok(host) => Some(host),
            Err(reason) => {
                tracing::info!("not connecting to the host: {reason}");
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

        // SAFETY: winit owns the display and keeps it connected while custco runs. Teardown at
        // exit is the exception, which is why a `Host` is never dropped.
        let backend = unsafe { Backend::from_foreign_display(display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        let (globals, mut queue) =
            registry_queue_init::<Listener>(&connection).map_err(|error| error.to_string())?;
        let handle = queue.handle();

        let seat: WlSeat = globals
            .bind(&handle, 1..=SCROLL_DIRECTION_SEAT_VERSION, ())
            .map_err(|_| "the host has no seat")?;
        if seat.version() < SCROLL_DIRECTION_SEAT_VERSION {
            tracing::info!(
                "the host's seat is version {}, too old to say which way scrolling goes",
                seat.version()
            );
        }

        // SAFETY: the pointer is winit's live wl_surface, which outlives this request.
        let surface_id =
            unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.as_ptr().cast()) }
                .map_err(|_| "winit's surface isn't a wl_surface")?;
        let surface =
            WlSurface::from_id(&connection, surface_id).map_err(|error| error.to_string())?;
        let inhibitor = inhibit_shortcuts(&globals, &handle, &surface, &seat);

        let mut listener = Listener {
            _inhibitor: inhibitor,
            pointer: None,
            scroll_direction: None,
        };
        queue
            .roundtrip(&mut listener)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            queue: ManuallyDrop::new(queue),
            listener: ManuallyDrop::new(listener),
        })
    }

    /// Handles what the host has sent. Winit reads it off the socket along with its own events,
    /// so call this whenever winit has something.
    pub fn dispatch(&mut self) {
        if let Err(error) = self.queue.dispatch_pending(&mut self.listener) {
            tracing::warn!(%error, "lost the connection to the host");
        }
    }

    /// Which way the host's scrolling goes relative to the fingers, horizontal then vertical,
    /// as of its latest scroll. `None` while the host hasn't said, which it never does before
    /// `wl_seat` version 9.
    pub fn scroll_direction(&self) -> Option<[AxisRelativeDirection; 2]> {
        self.listener.scroll_direction
    }
}

/// Asks the host to inhibit its shortcuts while `surface` has keyboard focus, if it can.
fn inhibit_shortcuts(
    globals: &GlobalList,
    handle: &QueueHandle<Listener>,
    surface: &WlSurface,
    seat: &WlSeat,
) -> Option<ZwpKeyboardShortcutsInhibitorV1> {
    let manager: ZwpKeyboardShortcutsInhibitManagerV1 = match globals.bind(handle, 1..=1, ()) {
        Ok(manager) => manager,
        Err(_) => {
            tracing::info!(
                "not inhibiting the host's keyboard shortcuts: the host doesn't support the protocol"
            );
            return None;
        }
    };
    tracing::info!("asking the host to inhibit its keyboard shortcuts");
    Some(manager.inhibit_shortcuts(surface, seat, handle, ()))
}

impl Dispatch<WlSeat, ()> for Listener {
    fn event(
        listener: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        else {
            return;
        };
        let has_pointer = capabilities.contains(wl_seat::Capability::Pointer);
        if has_pointer && seat.version() >= SCROLL_DIRECTION_SEAT_VERSION {
            if listener.pointer.is_none() {
                listener.pointer = Some(seat.get_pointer(handle, ()));
            }
        } else if let Some(pointer) = listener.pointer.take() {
            pointer.release();
            listener.scroll_direction = None;
        }
    }
}

impl Dispatch<WlPointer, ()> for Listener {
    fn event(
        listener: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wl_pointer::Event::AxisRelativeDirection {
            axis: WEnum::Value(axis),
            direction: WEnum::Value(direction),
        } = event
        else {
            return;
        };
        let index = match axis {
            wl_pointer::Axis::HorizontalScroll => 0,
            wl_pointer::Axis::VerticalScroll => 1,
            _ => return,
        };
        let direction = match direction {
            wl_pointer::AxisRelativeDirection::Inverted => AxisRelativeDirection::Inverted,
            _ => AxisRelativeDirection::Identical,
        };
        let directions = listener
            .scroll_direction
            .get_or_insert([AxisRelativeDirection::Identical; 2]);
        if directions[index] != direction {
            let axis = ["horizontal", "vertical"][index];
            let way = match direction {
                AxisRelativeDirection::Identical => "along with",
                AxisRelativeDirection::Inverted => "against",
            };
            tracing::info!("the host's {axis} scrolling goes {way} the fingers");
        }
        directions[index] = direction;
    }
}

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for Listener {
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

impl Dispatch<WlRegistry, GlobalListContents> for Listener {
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

delegate_noop!(Listener: ZwpKeyboardShortcutsInhibitManagerV1);
