use std::{
    ffi::OsString,
    process::{Command, Stdio},
    sync::Arc,
};

use smithay::{
    backend::{
        egl::EGLDevice,
        renderer::{gles::GlesRenderer, ImportDma},
        winit::WinitGraphicsBackend,
    },
    desktop::{PopupManager, Space, Window, WindowSurfaceType},
    input::{Seat, SeatState},
    reexports::{
        calloop::{generic::Generic, EventLoop, Interest, LoopSignal, Mode, PostAction},
        wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
        wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode as KdeDecorationMode,
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::{wl_seat::WlSeat, wl_surface::WlSurface},
            Display, DisplayHandle,
        },
    },
    utils::{Logical, Point, Rectangle, Serial},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        dmabuf::{DmabufFeedbackBuilder, DmabufGlobal, DmabufState},
        idle_inhibit::IdleInhibitManagerState,
        idle_notify::IdleNotifierState,
        output::OutputManagerState,
        selection::data_device::DataDeviceState,
        shell::{
            kde::decoration::KdeDecorationState,
            wlr_layer::WlrLayerShellState,
            xdg::{decoration::XdgDecorationState, PopupSurface, XdgShellState},
        },
        shm::ShmState,
        socket::ListeningSocketSource,
    },
};

use crate::{
    handles,
    titlebar::{TitlebarPainter, TITLEBAR_HEIGHT},
};

/// Offset between successive new windows, so they don't stack exactly.
const CASCADE_STEP: i32 = 32;
const CASCADE_LENGTH: i32 = 8;

const HOST_ONLY_VARIABLES: [&str; 4] = [
    "DISPLAY",
    "GHOSTTY_RESOURCES_DIR",
    "LD_LIBRARY_PATH",
    "SHELL",
];

/// A surface and its origin in the space.
pub type SurfaceHit = (WlSurface, Point<f64, Logical>);

/// The part of a window at some point.
pub enum WindowPart {
    Surface(SurfaceHit),
    Titlebar,
    ResizeHandle(ResizeEdge),
}

pub struct State {
    pub socket_name: OsString,
    pub display_handle: DisplayHandle,
    pub loop_signal: LoopSignal,
    pub start_time: std::time::Instant,

    pub graphics: WinitGraphicsBackend<GlesRenderer>,
    pub space: Space<Window>,
    pub popups: PopupManager,
    pub seat: Seat<Self>,
    pub titlebar_painter: TitlebarPainter,
    pub active_resize: Option<(Window, ResizeEdge)>,
    pub handles_updated: std::time::Instant,
    pub idle_inhibitors: Vec<WlSurface>,
    pub pending_popup_grab: Option<(PopupSurface, WlSeat, Serial)>,
    windows_opened: i32,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub shm_state: ShmState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub dmabuf_state: DmabufState,
    pub kde_decoration_state: KdeDecorationState,
    pub layer_shell_state: WlrLayerShellState,
    pub idle_notifier_state: IdleNotifierState<Self>,
    _dmabuf_global: DmabufGlobal,
    _idle_inhibit_manager_state: IdleInhibitManagerState,
    _output_manager_state: OutputManagerState,
    _xdg_decoration_state: XdgDecorationState,
}

impl State {
    pub fn new(
        event_loop: &mut EventLoop<'static, Self>,
        display: Display<Self>,
        mut graphics: WinitGraphicsBackend<GlesRenderer>,
    ) -> Self {
        let dh = display.handle();

        let mut seat_state = SeatState::new();
        let mut seat: Seat<Self> = seat_state.new_wl_seat(&dh, "seat0");
        seat.add_keyboard(Default::default(), 200, 25)
            .expect("default keymap should compile");
        seat.add_pointer();

        let (dmabuf_state, dmabuf_global) = init_dmabuf(&dh, &mut graphics);

        Self {
            socket_name: init_wayland_listener(display, event_loop),
            display_handle: dh.clone(),
            loop_signal: event_loop.get_signal(),
            start_time: std::time::Instant::now(),

            graphics,
            space: Space::default(),
            popups: PopupManager::default(),
            seat,
            titlebar_painter: TitlebarPainter::new(),
            active_resize: None,
            handles_updated: std::time::Instant::now(),
            idle_inhibitors: Vec::new(),
            pending_popup_grab: None,
            windows_opened: 0,

            compositor_state: CompositorState::new::<Self>(&dh),
            xdg_shell_state: XdgShellState::new::<Self>(&dh),
            shm_state: ShmState::new::<Self>(&dh, vec![]),
            seat_state,
            data_device_state: DataDeviceState::new::<Self>(&dh),
            dmabuf_state,
            kde_decoration_state: KdeDecorationState::new::<Self>(&dh, KdeDecorationMode::Server),
            layer_shell_state: WlrLayerShellState::new::<Self>(&dh),
            idle_notifier_state: IdleNotifierState::new(&dh, event_loop.handle()),
            _dmabuf_global: dmabuf_global,
            _idle_inhibit_manager_state: IdleInhibitManagerState::new::<Self>(&dh),
            _output_manager_state: OutputManagerState::new_with_xdg_output::<Self>(&dh),
            _xdg_decoration_state: XdgDecorationState::new::<Self>(&dh),
        }
    }

    /// A window's area on screen, title bar included.
    pub fn window_frame(&self, window: &Window) -> Option<Rectangle<i32, Logical>> {
        let location = self.space.element_location(window)?;
        let size = window.geometry().size;
        Some(Rectangle::new(
            location - Point::from((0, TITLEBAR_HEIGHT)),
            (size.w, size.h + TITLEBAR_HEIGHT).into(),
        ))
    }

    /// Finds the topmost window at `pos`, and which part of it is there.
    pub fn window_under(&self, pos: Point<f64, Logical>) -> Option<(Window, WindowPart)> {
        self.space.elements().rev().find_map(|window| {
            let location = self.space.element_location(window)?;
            let surface_origin = location - window.geometry().loc;

            if let Some((surface, surface_loc)) =
                window.surface_under(pos - surface_origin.to_f64(), WindowSurfaceType::ALL)
            {
                let surface_loc = (surface_loc + surface_origin).to_f64();
                let hit = WindowPart::Surface((surface, surface_loc));
                return Some((window.clone(), hit));
            }

            let frame = self.window_frame(window)?;
            let titlebar = Rectangle::new(frame.loc, (frame.size.w, TITLEBAR_HEIGHT).into());
            if titlebar.to_f64().contains(pos) {
                return Some((window.clone(), WindowPart::Titlebar));
            }

            let edge = handles::target_at(frame, pos)?;
            Some((window.clone(), WindowPart::ResizeHandle(edge)))
        })
    }

    pub fn focus_window(&mut self, window: &Window, serial: Serial) {
        self.space.raise_element(window, true);
        let surface = window.toplevel().map(|t| t.wl_surface().clone());
        self.set_keyboard_focus(surface, serial);
    }

    /// Focuses `surface`, which isn't part of a window, or nothing at all.
    pub fn focus_outside_windows(&mut self, surface: Option<WlSurface>, serial: Serial) {
        for window in self.space.elements() {
            window.set_activated(false);
        }
        self.set_keyboard_focus(surface, serial);
    }

    pub fn focus_topmost_window(&mut self, serial: Serial) {
        let topmost = self.space.elements().next_back().cloned();
        match topmost {
            Some(window) => self.focus_window(&window, serial),
            None => self.focus_outside_windows(None, serial),
        }
    }

    fn set_keyboard_focus(&mut self, surface: Option<WlSurface>, serial: Serial) {
        let surface = self.exclusive_layer_surface().or(surface);
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        keyboard.set_focus(self, surface, serial);
        self.send_pending_configures();
    }

    fn send_pending_configures(&self) {
        for toplevel in self.space.elements().filter_map(Window::toplevel) {
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        }
    }

    /// Where to put the next new window, leaving room for its title bar.
    pub fn next_window_location(&mut self) -> Point<i32, Logical> {
        let step = CASCADE_STEP * (self.windows_opened % CASCADE_LENGTH);
        self.windows_opened += 1;
        let offset = Point::from((CASCADE_STEP + step, CASCADE_STEP + TITLEBAR_HEIGHT + step));
        self.usable_area().loc + offset
    }

    pub fn spawn_terminal(&self) {
        // A plain `ghostty` can hand off to a running single-instance daemon, which opens the
        // window in the host session instead of here.
        let mut command = Command::new("ghostty");
        command
            .arg("--gtk-single-instance=false")
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("GDK_BACKEND", "wayland");

        // These describe the session custco was started from, not the new terminal. The dev
        // shell's SHELL in particular is a bash without readline.
        for variable in HOST_ONLY_VARIABLES {
            command.env_remove(variable);
        }

        let child = command.stdin(Stdio::null()).spawn();

        match child {
            Ok(mut child) => {
                std::thread::spawn(move || child.wait());
            }
            Err(error) => tracing::error!(%error, "failed to start ghostty"),
        }
    }
}

fn init_dmabuf(
    dh: &DisplayHandle,
    graphics: &mut WinitGraphicsBackend<GlesRenderer>,
) -> (DmabufState, DmabufGlobal) {
    let formats = graphics.renderer().dmabuf_formats();
    let render_node = EGLDevice::device_for_display(graphics.renderer().egl_context().display())
        .and_then(|device| device.try_get_render_node());

    let mut state = DmabufState::new();
    // Mesa's EGL needs dmabuf v4 feedback (or wl_drm) to run in clients, so v3 is only a fallback.
    let feedback = match render_node {
        Ok(Some(node)) => DmabufFeedbackBuilder::new(node.dev_id(), formats.clone())
            .build()
            .ok(),
        Ok(None) | Err(_) => None,
    };
    let global = match feedback {
        Some(feedback) => state.create_global_with_default_feedback::<State>(dh, &feedback),
        None => {
            tracing::warn!("no render node found, GPU-rendered clients may not work");
            state.create_global::<State>(dh, formats)
        }
    };
    (state, global)
}

fn init_wayland_listener(display: Display<State>, event_loop: &mut EventLoop<State>) -> OsString {
    let socket = ListeningSocketSource::new_auto().expect("failed to create the wayland socket");
    let socket_name = socket.socket_name().to_os_string();
    let handle = event_loop.handle();

    handle
        .insert_source(socket, |stream, _, state| {
            if let Err(error) = state
                .display_handle
                .insert_client(stream, Arc::new(ClientState::default()))
            {
                tracing::warn!(%error, "failed to add a client");
            }
        })
        .expect("failed to add the socket to the event loop");

    handle
        .insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            |_, display, state| {
                // Safety: the display is never dropped while this source is alive.
                unsafe { display.get_mut().dispatch_clients(state).unwrap() };
                Ok(PostAction::Continue)
            },
        )
        .expect("failed to add the display to the event loop");

    socket_name
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
