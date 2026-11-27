use std::{
    ffi::OsString,
    process::{Command, Stdio},
    sync::{atomic::AtomicBool, Arc, OnceLock},
};

use smithay::{
    backend::{
        egl::EGLDevice,
        renderer::{gles::GlesRenderer, ImportDma},
    },
    desktop::{layer_map_for_output, PopupManager, Space, Window, WindowSurfaceType},
    input::{
        pointer::{CursorIcon, CursorImageStatus, MotionEvent},
        Seat, SeatState,
    },
    output::Output,
    reexports::{
        calloop::{channel, generic::Generic, EventLoop, Interest, LoopSignal, Mode, PostAction},
        wayland_protocols::xdg::shell::server::xdg_toplevel::{self, ResizeEdge},
        wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode as KdeDecorationMode,
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::{wl_output::WlOutput, wl_seat::WlSeat, wl_surface::WlSurface},
            Client, Display, DisplayHandle,
        },
    },
    utils::{ClockSource, Logical, Monotonic, Point, Rectangle, Serial, SERIAL_COUNTER},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        content_type::ContentTypeState,
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufFeedbackBuilder, DmabufGlobal, DmabufState},
        foreign_toplevel_list::ForeignToplevelListState,
        fractional_scale::FractionalScaleManagerState,
        idle_inhibit::IdleInhibitManagerState,
        idle_notify::IdleNotifierState,
        input_method::InputMethodManagerState,
        keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState,
        output::OutputManagerState,
        pointer_constraints::PointerConstraintsState,
        pointer_gestures::PointerGesturesState,
        presentation::PresentationState,
        relative_pointer::RelativePointerManagerState,
        selection::{
            data_device::DataDeviceState, ext_data_control,
            primary_selection::PrimarySelectionState, wlr_data_control,
        },
        shell::{
            kde::decoration::KdeDecorationState,
            wlr_layer::WlrLayerShellState,
            xdg::{
                decoration::XdgDecorationState, dialog::XdgDialogState, PopupSurface, XdgShellState,
            },
        },
        shm::ShmState,
        single_pixel_buffer::SinglePixelBufferState,
        socket::ListeningSocketSource,
        tablet_manager::TabletManagerState,
        text_input::TextInputManagerState,
        viewporter::ViewporterState,
        virtual_keyboard::VirtualKeyboardManagerState,
        xdg_activation::XdgActivationState,
        xdg_foreign::XdgForeignState,
        xdg_system_bell::XdgSystemBellState,
        xdg_toplevel_tag::XdgToplevelTagManager,
    },
};

use crate::{
    attention,
    backend::{Backend, Painters},
    badges,
    bar::{self, BarPainter},
    brightness::{self, Backlight},
    config::{Config, Xkb},
    drag_icon::DragIcon,
    fade::FadeProgram,
    fullscreen, handles,
    input::TitlebarPress,
    layers::Under,
    layouts::Layouts,
    locale1,
    picker::{Picked, Picker},
    screenshot::{Screenshot, ScreenshotPainter, Taken},
    scroll_move::Scroll,
    shell_click::ShellClick,
    super_hover::Zone,
    switcher::{self, Switcher, SwitcherPainter},
    titlebar::{self, ButtonLook, TitleButton, TitlebarPainter, TITLEBAR_HEIGHT},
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
    Button(TitleButton),
    ResizeHandle(ResizeEdge),
    /// The black around a fullscreen window that doesn't fill its output.
    Backdrop,
}

pub struct State {
    pub socket_name: OsString,
    pub display_handle: DisplayHandle,
    pub loop_signal: LoopSignal,
    pub start_time: std::time::Instant,

    pub backend: Backend,
    /// The commits clients asked to have held back, for frame pacing and explicit sync.
    pub held: crate::held_commits::HeldCommits,
    /// The programs being told what happens to each frame, which is usually none.
    pub frame_log: crate::frame_log::FrameLog,
    pub space: Space<Window>,
    pub popups: PopupManager,
    pub config: Config,
    pub seat: Seat<Self>,
    pub cursor_status: CursorImageStatus,
    pub painters: Painters,
    /// The window switcher, while Alt+Tab has it up.
    pub switcher: Option<Switcher>,
    /// The screenshot being set up, from Print Screen until it's taken or called off.
    pub screenshot: Option<Screenshot>,
    /// Where the threads that make PNGs of screenshots say they're done.
    pub screenshots_taken: channel::Sender<Taken>,
    /// The desktop and the layouts, and what each one shows of the windows.
    pub layouts: Layouts,
    /// The picture of what's being dragged, while a drag and drop that has one is going.
    pub drag_icon: Option<DragIcon>,
    /// The press on a window's button in the task bar that's still down.
    pub bar_press: Option<BarPress>,
    /// The list of windows to summon, while Win+S has it up.
    pub summoning: Picker<Window>,
    /// Where a list of windows to summon sends what was picked from it.
    pub summon_sender: channel::Sender<Picked>,
    /// The window finder, while Win+/ has it up.
    pub finder: Option<crate::finder::Finder>,
    pub active_resize: Option<(Window, ResizeEdge)>,
    /// The window whose resize last ended, and when, for its size to stay up a moment.
    pub resize_ended: Option<(Window, std::time::Instant)>,
    /// The edge a click would start resizing, or that's being resized.
    pub resize_edge_in_reach: Option<ResizeEdge>,
    pub handles_updated: std::time::Instant,
    /// Whether any resize target is still fading or growing towards where it's going.
    pub handles_moving: bool,
    pub idle_inhibitors: Vec<WlSurface>,
    pub pending_popup_grab: Option<(PopupSurface, WlSeat, Serial)>,
    /// The keyboard has gone to another surface, and the pointer hasn't yet been freed from
    /// what the one that had it did to it. See [`State::settle_pointer_constraint`].
    pub pointer_release_owed: bool,
    pub scroll: Option<Scroll>,
    /// The title bar button the left button went down on, and its window, until it comes back
    /// up.
    pub button_pressed: Option<(Window, TitleButton)>,
    /// The last press on a title bar, which a second one soon after makes a double click.
    pub titlebar_press: Option<TitlebarPress>,
    /// The buttons whose presses custco kept from the clients, and whose releases it has to
    /// keep from them too.
    pub swallowed_buttons: Vec<u32>,
    /// The last click on a panel, a notification or the like, which lets an app that it sets
    /// off bring its window to the front.
    pub shell_click: ShellClick,
    /// When Ctrl+Alt+Backspace was last pressed as the root compositor, which asks to press it
    /// again to quit.
    pub quit_requested: Option<std::time::Instant>,
    /// Sets the backlight when the config file gives no brightness command.
    pub backlight: Backlight,
    /// What systemd-localed last said the keymap is. It's followed whenever the config file
    /// leaves the keymap to localed.
    xkb_from_locale1: Option<Xkb>,
    /// The settings of the keymap the keyboard has now.
    keymap: Xkb,
    /// What to show about the config file, and since when.
    pub config_notice: Option<(crate::reload::ConfigNotice, std::time::Instant)>,
    /// Screen captures in progress.
    pub capture: crate::capture::Capture,
    windows_opened: i32,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub shm_state: ShmState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub ext_data_control_state: ext_data_control::DataControlState,
    pub wlr_data_control_state: wlr_data_control::DataControlState,
    pub dmabuf_state: DmabufState,
    pub foreign_toplevel_list_state: ForeignToplevelListState,
    pub toplevel_management: crate::toplevel_management::ToplevelManagement,
    pub kde_decoration_state: KdeDecorationState,
    pub layer_shell_state: WlrLayerShellState,
    pub idle_notifier_state: IdleNotifierState<Self>,
    pub keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    pub activation_state: XdgActivationState,
    pub xdg_foreign_state: XdgForeignState,
    /// The windows being dragged along with drags and drops, as in `crate::toplevel_drag`.
    pub toplevel_drags: crate::toplevel_drag::ToplevelDrags,
    _content_type_state: ContentTypeState,
    _pointer_constraints_state: PointerConstraintsState,
    _relative_pointer_state: RelativePointerManagerState,
    _single_pixel_buffer_state: SinglePixelBufferState,
    _tablet_manager_state: TabletManagerState,
    _xdg_system_bell_state: XdgSystemBellState,
    _xdg_toplevel_tag_state: XdgToplevelTagManager,
    _cursor_shape_state: CursorShapeManagerState,
    _dmabuf_global: DmabufGlobal,
    _fractional_scale_state: FractionalScaleManagerState,
    _idle_inhibit_manager_state: IdleInhibitManagerState,
    _output_manager_state: OutputManagerState,
    _pointer_gestures_state: PointerGesturesState,
    _presentation_state: PresentationState,
    _viewporter_state: ViewporterState,
    _xdg_decoration_state: XdgDecorationState,
    _xdg_dialog_state: XdgDialogState,
    _text_input_state: TextInputManagerState,
    _input_method_state: InputMethodManagerState,
    _virtual_keyboard_state: VirtualKeyboardManagerState,
}

impl State {
    pub fn new(
        event_loop: &mut EventLoop<'static, Self>,
        display: Display<Self>,
        mut backend: Backend,
        config: Config,
    ) -> Self {
        let dh = display.handle();

        let mut seat_state = SeatState::new();
        let mut seat: Seat<Self> = seat_state.new_wl_seat(&dh, "seat0");
        // The config was validated, so its keymap compiles. Until localed has been heard from,
        // a config that leaves the keymap to it gets xkb's default.
        let mut keymap = config.keyboard.xkb.clone();
        let cursor_look = crate::cursor::Look::new(&config.cursor);
        if seat.add_keyboard(keymap.to_xkb_config(), 200, 25).is_err() {
            tracing::warn!(
                ?keymap,
                "the xkb settings don't make a keymap, so ignoring them"
            );
            keymap = Xkb::default();
            seat.add_keyboard(keymap.to_xkb_config(), 200, 25)
                .expect("default keymap should compile");
        }
        // Followed even while the config file sets the keymap, in case a new version of the
        // file leaves it to localed again.
        let (sender, receiver) = channel::channel();
        event_loop
            .handle()
            .insert_source(receiver, |event, _, state: &mut Self| {
                if let channel::Event::Msg(xkb) = event {
                    state.xkb_from_locale1 = Some(xkb);
                    state.refresh_keymap();
                }
            })
            .expect("the event loop takes a channel");
        locale1::watch(sender);
        let (sender, receiver) = channel::channel();
        event_loop
            .handle()
            .insert_source(receiver, |event, _, state: &mut Self| {
                if let channel::Event::Msg(()) = event {
                    state.queue_redraw();
                }
            })
            .expect("the event loop takes a channel");
        badges::watch(sender);
        let (screenshots_taken, receiver) = channel::channel();
        event_loop
            .handle()
            .insert_source(receiver, |event, _, state: &mut Self| {
                if let channel::Event::Msg(taken) = event {
                    state.screenshot_taken(taken);
                }
            })
            .expect("the event loop takes a channel");
        seat.add_pointer();
        let (summon_sender, receiver) = channel::channel();
        event_loop
            .handle()
            .insert_source(receiver, |event, _, state: &mut Self| {
                if let channel::Event::Msg(picked) = event {
                    state.summon_picked(picked);
                }
            })
            .expect("the event loop takes a channel");

        let (dmabuf_state, dmabuf_global) = init_dmabuf(&dh, backend.renderer());
        let fade = FadeProgram::compile(backend.renderer()).expect("the fade shader compiles");
        let blur = crate::blur::BlurPainter::compile(backend.renderer())
            .expect("the blur shaders compile");
        let capture = crate::capture::Capture::new(&dh, backend.renderer());
        crate::toplevel_icon::init(&dh);
        crate::toplevel_management::init(&dh);
        crate::join::init(&dh);
        crate::toplevel_drag::init(&dh);
        crate::blur::init(&dh);
        // What's selected, which a middle click pastes. The clients that can read and set the
        // clipboard from the background can do the same with this.
        let primary_selection_state = PrimarySelectionState::new::<Self>(&dh);

        Self {
            socket_name: init_wayland_listener(display, event_loop),
            display_handle: dh.clone(),
            loop_signal: event_loop.get_signal(),
            start_time: std::time::Instant::now(),
            held: crate::held_commits::HeldCommits::new(&dh, event_loop.handle()),
            frame_log: crate::frame_log::FrameLog::default(),

            backend,
            space: Space::default(),
            popups: PopupManager::default(),
            config,
            seat,
            cursor_status: CursorImageStatus::default_named(),
            painters: Painters {
                titlebar: TitlebarPainter::new(),
                switcher: SwitcherPainter::new(),
                layout_switcher: crate::layout_switcher::LayoutSwitcherPainter::new(),
                finder: crate::finder::FinderPainter::new(),
                bar: BarPainter::new(),
                screenshot: ScreenshotPainter::new(),
                fade,
                blur,
                cursor: crate::cursor::Cursor::new(cursor_look),
            },
            switcher: None,
            screenshot: None,
            screenshots_taken,
            layouts: Layouts::new(),
            drag_icon: None,
            bar_press: None,
            summoning: Picker::default(),
            summon_sender,
            finder: None,
            active_resize: None,
            resize_ended: None,
            resize_edge_in_reach: None,
            handles_updated: std::time::Instant::now(),
            handles_moving: false,
            idle_inhibitors: Vec::new(),
            pending_popup_grab: None,
            pointer_release_owed: false,
            scroll: None,
            button_pressed: None,
            titlebar_press: None,
            swallowed_buttons: Vec::new(),
            shell_click: ShellClick::default(),
            quit_requested: None,
            backlight: Backlight::default(),
            xkb_from_locale1: None,
            keymap,
            config_notice: None,
            capture,
            windows_opened: 0,

            // Version 6 has custco tell each surface what scale to draw at (`send_scale` in
            // `crate::backend`), rather than leave the client to work it out from the screens.
            compositor_state: CompositorState::new_v6::<Self>(&dh),
            // No window menu, which Smithay's default would offer.
            xdg_shell_state: XdgShellState::new_with_capabilities::<Self>(
                &dh,
                [
                    xdg_toplevel::WmCapabilities::Fullscreen,
                    xdg_toplevel::WmCapabilities::Maximize,
                    xdg_toplevel::WmCapabilities::Minimize,
                ],
            ),
            shm_state: ShmState::new::<Self>(&dh, vec![]),
            seat_state,
            data_device_state: DataDeviceState::new::<Self>(&dh),
            // Open to every client.
            ext_data_control_state: ext_data_control::DataControlState::new::<Self, _>(
                &dh,
                Some(&primary_selection_state),
                |_| true,
            ),
            wlr_data_control_state: wlr_data_control::DataControlState::new::<Self, _>(
                &dh,
                Some(&primary_selection_state),
                |_| true,
            ),
            primary_selection_state,
            dmabuf_state,
            foreign_toplevel_list_state: ForeignToplevelListState::new::<Self>(&dh),
            toplevel_management: Default::default(),
            kde_decoration_state: KdeDecorationState::new::<Self>(&dh, KdeDecorationMode::Server),
            layer_shell_state: WlrLayerShellState::new::<Self>(&dh),
            idle_notifier_state: IdleNotifierState::new(&dh, event_loop.handle()),
            keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState::new::<Self>(&dh),
            activation_state: XdgActivationState::new::<Self>(&dh),
            // How a portal's file dialog names the window of another client as its parent.
            xdg_foreign_state: XdgForeignState::new::<Self>(&dh),
            toplevel_drags: Default::default(),
            // What a surface shows: video, a game, a photo. Nothing goes by it yet.
            _content_type_state: ContentTypeState::new::<Self>(&dh),
            // Locking the pointer in place or keeping it inside a window, and the motion that
            // goes on being reported meanwhile, as in `crate::pointer_lock`.
            _pointer_constraints_state: PointerConstraintsState::new::<Self>(&dh),
            _relative_pointer_state: RelativePointerManagerState::new::<Self>(&dh),
            // Buffers of one colour, which save a client making a real one for a plain fill.
            _single_pixel_buffer_state: SinglePixelBufferState::new::<Self>(&dh),
            // Pens and the tablets they draw on, as in `crate::tablet`.
            _tablet_manager_state: TabletManagerState::new::<Self>(&dh),
            _xdg_system_bell_state: XdgSystemBellState::new::<Self>(&dh),
            _xdg_toplevel_tag_state: XdgToplevelTagManager::new::<Self>(&dh),
            // Clients that name the cursor they want, rather than drawing it themselves, all get
            // custco's, from one theme at one size, at each screen's scale.
            _cursor_shape_state: CursorShapeManagerState::new::<Self>(&dh),
            _dmabuf_global: dmabuf_global,
            _idle_inhibit_manager_state: IdleInhibitManagerState::new::<Self>(&dh),
            _output_manager_state: OutputManagerState::new_with_xdg_output::<Self>(&dh),
            _pointer_gestures_state: PointerGesturesState::new::<Self>(&dh),
            // Frames are timed on the monotonic clock, which is what DRM's vblank timestamps
            // use.
            _presentation_state: PresentationState::new::<Self>(&dh, Monotonic::ID as u32),
            // How Chrome is told its scale, which `preferred_buffer_scale` doesn't reach.
            _fractional_scale_state: FractionalScaleManagerState::new::<Self>(&dh),
            _viewporter_state: ViewporterState::new::<Self>(&dh),
            _xdg_decoration_state: XdgDecorationState::new::<Self>(&dh),
            // How a window says it's modal, which is one of the things it's placed by.
            _xdg_dialog_state: XdgDialogState::new::<Self>(&dh),
            // Input methods, as in `crate::ime`. Open to every client, like the clipboard.
            _text_input_state: TextInputManagerState::new::<Self>(&dh),
            _input_method_state: InputMethodManagerState::new::<Self, _>(&dh, |_| true),
            _virtual_keyboard_state: VirtualKeyboardManagerState::new::<Self, _>(&dh, |_| true),
        }
    }

    /// The keymap custco should have: the config file's, or systemd-localed's when the config
    /// file leaves it to localed, as niri does.
    fn wanted_keymap(&self) -> Xkb {
        let configured = &self.config.keyboard.xkb;
        if *configured != Xkb::default() {
            return configured.clone();
        }
        self.xkb_from_locale1.clone().unwrap_or_default()
    }

    /// Switches the keyboard to the keymap it should have, if it doesn't have it already.
    pub fn refresh_keymap(&mut self) {
        let wanted = self.wanted_keymap();
        if wanted == self.keymap {
            return;
        }
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        match keyboard.set_xkb_config(self, wanted.to_xkb_config()) {
            Ok(()) => {
                tracing::info!(xkb = ?wanted, "switched the keymap");
                self.keymap = wanted;
            }
            Err(error) => tracing::warn!(
                ?error,
                xkb = ?wanted,
                "these settings don't make a keymap, so the keymap is unchanged"
            ),
        }
    }

    /// The cursor to show, which says so when a click would start a resize, whatever the
    /// client under the pointer asked for. Over something of custco's own, like a title bar
    /// or the empty desktop, it's the arrow, rather than whatever the last client set. While
    /// a screenshot is being set up it's a crosshair, wherever it is.
    pub fn cursor_image(&self) -> CursorImageStatus {
        if self.is_screenshotting() {
            return CursorImageStatus::Named(CursorIcon::Crosshair);
        }
        if let Some(edge) = self.resize_edge_in_reach {
            return CursorImageStatus::Named(handles::cursor_icon(edge));
        }
        // With Win held, being over one of a window's buttons says so too.
        if let Some((_, Zone::Button(_))) = self.super_hover() {
            return CursorImageStatus::Named(CursorIcon::Pointer);
        }
        let over_client = self
            .seat
            .get_pointer()
            .is_some_and(|pointer| pointer.current_focus().is_some());
        if over_client {
            self.cursor_status.clone()
        } else {
            CursorImageStatus::default_named()
        }
    }

    /// A window's area on screen, title bar included.
    pub fn window_frame(&self, window: &Window) -> Option<Rectangle<i32, Logical>> {
        let location = self.space.element_location(window)?;
        let size = window.geometry().size;
        let titlebar = titlebar::height(window);
        Some(Rectangle::new(
            location - Point::from((0, titlebar)),
            (size.w, size.h + titlebar).into(),
        ))
    }

    /// Finds the topmost window at `pos`, and which part of it is there, among the windows
    /// drawn over panels at `pos` or those drawn under them. Over panels are a fullscreen window
    /// and anything stacked above it, on its output.
    pub fn window_under(
        &self,
        pos: Point<f64, Logical>,
        over_panels: bool,
    ) -> Option<(Window, WindowPart)> {
        let cover = self
            .output_at(pos)
            .and_then(|output| fullscreen::cover_start(self.space.elements(), output));
        let range = match (cover, over_panels) {
            (Some(start), true) => start..self.space.elements().len(),
            (None, true) => 0..0,
            (cover, false) => 0..cover.unwrap_or(self.space.elements().len()),
        };
        let windows = self.space.elements().enumerate().rev();
        let mut windows = windows.filter(|(index, _)| range.contains(index));
        windows.find_map(|(_, window)| {
            // A window dragged along with a drag and drop lets the drop through to what's
            // behind it.
            if self.is_dragged_along(window) {
                return None;
            }
            let location = self.space.element_location(window)?;
            let surface_origin = location - window.geometry().loc;
            let surface_under = |surface_type| {
                let (surface, surface_loc) =
                    window.surface_under(pos - surface_origin.to_f64(), surface_type)?;
                let surface_loc = (surface_loc + surface_origin).to_f64();
                Some((window.clone(), WindowPart::Surface((surface, surface_loc))))
            };

            // Menus can reach past the window, and take clicks before anything else.
            let popups = WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE;
            if let Some(hit) = surface_under(popups) {
                return Some(hit);
            }

            let toplevel = WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE;

            // A fullscreen window has nothing around it but its backdrop.
            if let Some(output) = fullscreen::output_of(window) {
                if let Some(hit) = surface_under(toplevel) {
                    return Some(hit);
                }
                let geometry = self.space.output_geometry(&output)?;
                return geometry
                    .to_f64()
                    .contains(pos)
                    .then(|| (window.clone(), WindowPart::Backdrop));
            }

            // Clients that draw their own borders, like Chrome, take input a little way past
            // their window, right where the resize targets are. The targets come first there,
            // so a drag anywhere on one does what it shows rather than whatever the client
            // makes of it. They never cover the window itself.
            let frame = self.window_frame(window)?;
            if let Some(edge) = handles::target_at(frame, pos) {
                return Some((window.clone(), WindowPart::ResizeHandle(edge)));
            }

            if let Some(hit) = surface_under(toplevel) {
                return Some(hit);
            }

            let titlebar =
                Rectangle::new(frame.loc, (frame.size.w, titlebar::height(window)).into());
            if titlebar.to_f64().contains(pos) {
                let part = match titlebar::button_at(frame, pos) {
                    Some(button) => WindowPart::Button(button),
                    None => WindowPart::Titlebar,
                };
                return Some((window.clone(), part));
            }

            None
        })
    }

    /// The title bar button the pointer is doing something to, if any, and what.
    pub fn title_button_look(&self) -> Option<(Window, TitleButton, ButtonLook)> {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let under = match self.under(pointer.current_location()) {
            Some(Under::Window(window, WindowPart::Button(button))) => Some((window, button)),
            _ => None,
        };
        match &self.button_pressed {
            // Letting go anywhere else won't do anything, so it only looks pressed while it
            // would.
            Some(pressed) => (under.as_ref() == Some(pressed))
                .then(|| (pressed.0.clone(), pressed.1, ButtonLook::Pressed)),
            None if pointer.is_grabbed() => None,
            None => under.map(|(window, button)| (window, button, ButtonLook::Hovered)),
        }
    }

    /// Does what the title bar button that was pressed is for, if the mouse button was let go
    /// over it.
    pub fn release_title_button(&mut self) {
        let Some(pressed) = self.button_pressed.take() else {
            return;
        };
        let under = match self.under(self.pointer_location()) {
            Some(Under::Window(window, WindowPart::Button(button))) => Some((window, button)),
            _ => None,
        };
        if under.as_ref() != Some(&pressed) {
            return;
        }
        match pressed {
            (window, TitleButton::Close) => self.close_or_dismiss(&window),
            (window, TitleButton::Minimize) => self.minimize_or_dismiss(&window),
        }
    }

    /// Brings `window` to the front and gives it the keyboard. When a modal dialog is in its
    /// way, the dialog gets both instead, over the window.
    pub fn focus_window(&mut self, window: &Window, serial: Serial) {
        let dialog = self.modal_dialog_of(window);
        // Whatever either was asking for attention for, the user is looking now.
        attention::clear(window);
        let window = dialog.as_ref().unwrap_or(window);
        attention::clear(window);
        self.raise_window(window, true);
        switcher::note_focused(window);
        let surface = window.toplevel().map(|t| t.wl_surface().clone());
        self.set_keyboard_focus(surface, serial);
    }

    /// Brings `window` to the front and focuses it, by bringing up the desktop or the layout
    /// it lives in if it isn't on screen.
    pub fn show_window(&mut self, window: &Window) {
        self.reveal_window(window);
    }

    /// Focuses `surface`, which isn't part of a window, or nothing at all.
    pub fn focus_outside_windows(&mut self, surface: Option<WlSurface>, serial: Serial) {
        for window in self.space.elements() {
            window.set_activated(false);
        }
        self.set_keyboard_focus(surface, serial);
    }

    /// Focuses the topmost window, for when the focused one has gone. A window that's always
    /// on top is only picked when there's no other kind, since one of those being topmost
    /// says nothing about what was last in use.
    pub fn focus_topmost_window(&mut self, serial: Serial) {
        match self.topmost_window() {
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
        self.usable_area_at(self.pointer_location()).loc + offset
    }

    pub fn pointer_location(&self) -> Point<f64, Logical> {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        pointer.current_location()
    }

    /// The screen a client means by its `wl_output`, if that screen is lit. A screen that has
    /// gone dark can still be attached to and named for a little while (see `globals`), and
    /// nothing can be shown on it or captured from it.
    pub fn lit_output(&self, output: &WlOutput) -> Option<Output> {
        Output::from_resource(output).filter(|output| self.space.output_geometry(output).is_some())
    }

    /// The output showing `pos`, or failing that the first one.
    pub fn output_at(&self, pos: Point<f64, Logical>) -> Option<&Output> {
        let shows_pos = |output: &&Output| {
            self.space
                .output_geometry(output)
                .is_some_and(|geometry| geometry.to_f64().contains(pos))
        };
        self.space
            .outputs()
            .find(shows_pos)
            .or_else(|| self.space.outputs().next())
    }

    /// The output showing the most of a window, or failing that the first one. Part of a window
    /// can hang off the far edge of every output, so no single point of it will do for this.
    pub fn output_of_window(&self, window: &Window) -> Option<&Output> {
        let frame = self.window_frame(window)?;
        self.space
            .outputs()
            .filter_map(|output| Some((output, self.space.output_geometry(output)?)))
            .max_by_key(|(_, geometry)| overlap_area(frame, *geometry))
            .map(|(output, _)| output)
    }

    /// Lays the outputs out side by side, puts the windows that have been on these screens
    /// before back where they were, then rescues whatever is left off screen and fits the
    /// windows to the room there is now. Call whenever an output comes, goes or changes size,
    /// with `remember_window_places` called before the change.
    pub fn arrange_outputs(&mut self) {
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        let mut x = 0;
        for output in outputs {
            let Some(geometry) = self.space.output_geometry(&output) else {
                continue;
            };
            output.change_current_state(None, None, None, Some((x, 0).into()));
            self.space.map_output(&output, (x, 0));
            layer_map_for_output(&output).arrange();
            x += geometry.size.w;
        }

        // With no outputs at all there's nowhere to rescue anything to, until one comes back.
        if self.space.outputs().next().is_some() {
            self.rescue_pointer();
            self.refit_fullscreen_windows();
            self.restore_window_places();
            self.rescue_windows();
            self.refit_windows();
            self.arrange_layout();
        }
    }

    /// Brings windows left behind by an output that's gone back to where they can be reached.
    fn rescue_windows(&mut self) {
        let stranded: Vec<Window> = self.space.elements().cloned().collect();
        for window in stranded {
            self.rescue_window(&window);
        }
    }

    /// Brings `window` back to where it can be reached, if it's off every output.
    pub fn rescue_window(&mut self, window: &Window) {
        if self.is_on_an_output(window) {
            return;
        }
        self.forget_snap(window);
        let location = self.next_window_location();
        self.map_window(window, location, false);
    }

    fn is_on_an_output(&self, window: &Window) -> bool {
        let Some(frame) = self.window_frame(window) else {
            return true;
        };
        self.space.outputs().any(|output| {
            self.space
                .output_geometry(output)
                .is_some_and(|geometry| geometry.overlaps(frame))
        })
    }

    fn rescue_pointer(&mut self) {
        let location = self.pointer_location();
        let is_shown = self.space.outputs().any(|output| {
            self.space
                .output_geometry(output)
                .is_some_and(|geometry| geometry.to_f64().contains(location))
        });
        if !is_shown {
            self.center_pointer();
        }
    }

    /// Puts the pointer in the middle of the first output.
    pub fn center_pointer(&mut self) {
        let center = self
            .space
            .outputs()
            .next()
            .and_then(|output| self.space.output_geometry(output))
            .map(|geometry| {
                let geometry = geometry.to_f64();
                geometry.loc + geometry.size.downscale(2.0).to_point()
            });
        if let Some(center) = center {
            self.move_pointer(center, self.start_time.elapsed().as_millis() as u32);
        }
    }

    /// Moves the pointer to `location`, telling whatever is there.
    pub fn move_pointer(&mut self, location: Point<f64, Logical>, time: u32) {
        self.follow_toplevel_drag(location);
        let under = self.under(location).and_then(Under::into_surface);
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(self);
    }

    /// Tells whatever is under the pointer now that it is, for when things have changed under
    /// a pointer that hasn't moved. A drag keeps the pointer to itself until it's over.
    pub fn refresh_pointer_focus(&mut self) {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if !pointer.is_grabbed() {
            let time = self.start_time.elapsed().as_millis() as u32;
            self.move_pointer(pointer.current_location(), time);
        }
    }

    /// Win+Enter: opens a terminal where the user is. On the desktop that's the config
    /// file's desktop terminal, whose window is the desktop's like any other. Anywhere else
    /// it's the config file's terminal, the kind that goes in managed layouts.
    pub fn spawn_terminal(&self) {
        if self.desktop_is_up() {
            self.spawn_argv(&self.config.desktop_terminal);
        } else {
            self.spawn_argv(&self.config.terminal);
        }
    }

    /// Opens the config file's launcher.
    pub fn spawn_launcher(&self) {
        self.spawn_argv(&self.config.launcher);
    }

    /// Moves the brightness of the screen the pointer is on by `change` percent.
    pub fn change_brightness(&mut self, change: i32) {
        let output = self
            .output_at(self.pointer_location())
            .map(|output| output.name());
        if let Some(template) = &self.config.brightness_command {
            let argv = brightness::fill_in(template, output.as_deref().unwrap_or(""), change);
            self.spawn_argv(&argv);
        } else if self.backend.is_session() {
            if let Some(output) = output {
                self.backlight.change(Some(&output), change);
            }
        } else {
            // Nested, the output is a window on the host's screens, not a screen of its own.
            self.backlight.change(None, change);
        }
    }

    /// Runs a program and its arguments, as the config file lists them, as one of custco's
    /// clients.
    pub fn spawn_argv(&self, argv: &[String]) {
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        self.spawn(command);
    }

    /// Win+Shift+Enter: opens the config file's terminal with a managed layout of its own,
    /// rather than as a sub window of the layout that's up.
    pub fn spawn_terminal_layout(&mut self) {
        self.layouts.ask_for_own_layout();
        self.spawn_argv(&self.config.terminal);
    }

    /// A press on the button of the window this far along the task bar.
    pub fn press_bar_entry(&mut self, index: usize) {
        let entries = self.bar_view().map(|view| view.entries);
        let entry = entries.and_then(|entries| entries.into_iter().nth(index));
        self.bar_press = entry.map(|entry| BarPress {
            window: entry.window,
            start_x: self.pointer_location().x,
            dragging: false,
        });
    }

    /// Call when the pointer moves. With the button down on a window's button in the task
    /// bar, going far enough along the bar drags the button to where the pointer is in the
    /// order.
    pub fn bar_pointer_moved(&mut self, location: Point<f64, Logical>) {
        let Some(press) = &mut self.bar_press else {
            return;
        };
        if !press.dragging && (location.x - press.start_x).abs() < bar::DRAG_FROM {
            return;
        }
        press.dragging = true;
        let window = press.window.clone();
        let geometry = self
            .output_at(location)
            .and_then(|output| self.space.output_geometry(output));
        let (Some(geometry), Some(view)) = (geometry, self.bar_view()) else {
            return;
        };
        let x = location.x - f64::from(geometry.loc.x);
        let index = view.index_at(geometry.size, x);
        self.move_task(&window, index);
    }

    /// Call when the button comes back up after a press on the task bar. A press that didn't
    /// drag the button anywhere was a click on it.
    pub fn release_bar_press(&mut self) {
        if let Some(press) = self.bar_press.take().filter(|press| !press.dragging) {
            self.click_task(&press.window);
        }
    }

    /// Sets `command` up to run as one of custco's clients.
    pub fn as_client(&self, command: &mut Command) {
        command.env("WAYLAND_DISPLAY", &self.socket_name);

        // These describe the session custco was started from, not custco's own. The dev shell's
        // SHELL in particular is a bash without readline.
        for variable in HOST_ONLY_VARIABLES {
            command.env_remove(variable);
        }
        // As the root compositor, custco's cursor settings are the session's, for programs
        // that draw their own cursors rather than asking custco for one by name.
        if self.backend.is_session() {
            command.envs(self.painters.cursor.look().environment());
        }
    }

    /// Runs `command` as one of custco's clients.
    pub fn spawn(&self, mut command: Command) {
        self.as_client(&mut command);
        match command.stdin(Stdio::null()).spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || child.wait());
            }
            Err(error) => {
                let program = command.get_program().to_string_lossy();
                tracing::error!(%error, %program, "failed to start a program");
            }
        }
    }

    /// Gives D-Bus and systemd's user services custco's cursor settings, as the environment
    /// for the programs they start.
    pub fn export_cursor_environment(&self) {
        let mut command = Command::new("dbus-update-activation-environment");
        command.arg("--systemd").args(
            self.painters
                .cursor
                .look()
                .environment()
                .into_iter()
                .map(|(name, value)| format!("{name}={value}")),
        );
        self.spawn(command);
    }
}

/// A press on a window's button in the task bar, until the mouse button comes back up.
pub struct BarPress {
    window: Window,
    /// Where the pointer was along the screens when the button went down.
    start_x: f64,
    /// Whether the pointer has gone far enough to be dragging the button along the bar.
    dragging: bool,
}

fn overlap_area(a: Rectangle<i32, Logical>, b: Rectangle<i32, Logical>) -> i32 {
    a.intersection(b)
        .map_or(0, |overlap| overlap.size.w * overlap.size.h)
}

fn init_dmabuf(dh: &DisplayHandle, renderer: &mut GlesRenderer) -> (DmabufState, DmabufGlobal) {
    let formats = renderer.dmabuf_formats();
    let render_node = EGLDevice::device_for_display(renderer.egl_context().display())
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
            let client = state
                .display_handle
                .insert_client(stream, Arc::new(ClientState::default()));
            match client {
                Ok(client) => remember_client_process(&client, &state.display_handle),
                Err(error) => tracing::warn!(%error, "failed to add a client"),
            }
        })
        .expect("failed to add the socket to the event loop");

    handle
        .insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            |_, display, state| {
                // Safety: the display is never dropped while this source is alive.
                unsafe { display.get_mut().dispatch_clients(state).unwrap() };
                // Whatever a client asked for may show on screen.
                state.queue_redraw();
                Ok(PostAction::Continue)
            },
        )
        .expect("failed to add the display to the event loop");

    socket_name
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    /// Whether the client has opened a window yet, open still or not.
    pub has_had_a_window: AtomicBool,
    /// The process that connected, looked up then, since it may be gone by the time it's wanted.
    process: OnceLock<ClientProcess>,
}

struct ClientProcess {
    pid: i32,
    name: String,
}

/// Looks up and keeps which process `client` is, for the log to name it when it disconnects.
fn remember_client_process(client: &Client, display: &DisplayHandle) {
    let (Ok(credentials), Some(data)) = (
        client.get_credentials(display),
        client.get_data::<ClientState>(),
    ) else {
        return;
    };
    let _ = data.process.set(ClientProcess {
        pid: credentials.pid,
        name: titlebar::process_name_of_pid(credentials.pid),
    });
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}

    /// Says in the log which client went and why. A client that custco cuts off for breaking
    /// the protocol only finds out that its connection broke, so this is the one place the
    /// reason is written down.
    fn disconnected(&self, _client_id: ClientId, reason: DisconnectReason) {
        let process = self.process.get();
        let pid = process.map(|process| process.pid);
        let name = process.map(|process| process.name.as_str()).unwrap_or("");
        match reason {
            DisconnectReason::ConnectionClosed => {
                tracing::info!(process = name, pid, "a client disconnected");
            }
            DisconnectReason::ProtocolError(error) => tracing::warn!(
                process = name,
                pid,
                interface = error.object_interface,
                object = error.object_id,
                code = error.code,
                error = error.message,
                "disconnected a client for a protocol error"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn a_window_hanging_off_a_screen_still_overlaps_it() {
        let first = rect(0, 0, 1280, 800);
        let second = rect(1280, 0, 1024, 768);
        // Its center is past the far edge of the second screen.
        let window = rect(2024, 281, 800, 628);

        assert_eq!(overlap_area(window, first), 0);
        assert_eq!(overlap_area(window, second), 280 * 487);
    }
}
