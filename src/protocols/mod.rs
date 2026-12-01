//! What Smithay keeps for each of the Wayland protocols it speaks for custco. Making one of
//! these is what puts its protocol on offer to clients, and `crate::protocols::handlers` is
//! where custco says what to do about what clients ask through them. The protocols custco
//! speaks for itself keep what they need in files of their own, like `crate::capture` and
//! `crate::protocols::toplevel_management`.

pub mod globals;
pub mod handlers;
pub mod held_commits;
mod ime;
pub mod join;
pub mod pointer_lock;
mod tablet;
pub mod toplevel_drag;
pub mod toplevel_icon;
pub mod toplevel_management;
pub mod toplevels;

use smithay::{
    backend::{
        egl::EGLDevice,
        renderer::{gles::GlesRenderer, ImportDma},
    },
    input::SeatState,
    reexports::{
        calloop::LoopHandle, wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode as KdeDecorationMode,
        wayland_server::DisplayHandle,
    },
    utils::{ClockSource, Monotonic},
    wayland::{
        compositor::CompositorState,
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
            xdg::{decoration::XdgDecorationState, dialog::XdgDialogState, XdgShellState},
        },
        shm::ShmState,
        single_pixel_buffer::SinglePixelBufferState,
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

use crate::state::State;

/// Smithay's state for each protocol. The ones whose names start with an underscore are
/// never asked anything, and are only kept so that their protocols stay on offer.
pub struct Protocols {
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub shm_state: ShmState,
    pub seat_state: SeatState<State>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    pub ext_data_control_state: ext_data_control::DataControlState,
    pub wlr_data_control_state: wlr_data_control::DataControlState,
    pub dmabuf_state: DmabufState,
    pub foreign_toplevel_list_state: ForeignToplevelListState,
    pub kde_decoration_state: KdeDecorationState,
    pub layer_shell_state: WlrLayerShellState,
    pub idle_notifier_state: IdleNotifierState<State>,
    pub keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    pub activation_state: XdgActivationState,
    pub xdg_foreign_state: XdgForeignState,
    _content_type_state: ContentTypeState,
    _pointer_constraints_state: PointerConstraintsState,
    _relative_pointer_state: RelativePointerManagerState,
    _single_pixel_buffer_state: SinglePixelBufferState,
    _tablet_manager_state: TabletManagerState,
    _xdg_system_bell_state: XdgSystemBellState,
    _xdg_toplevel_tag_state: XdgToplevelTagManager,
    _cursor_shape_state: CursorShapeManagerState,
    _dmabuf_global: DmabufGlobal,
    _idle_inhibit_manager_state: IdleInhibitManagerState,
    _output_manager_state: OutputManagerState,
    _pointer_gestures_state: PointerGesturesState,
    _presentation_state: PresentationState,
    _fractional_scale_state: FractionalScaleManagerState,
    _viewporter_state: ViewporterState,
    _xdg_decoration_state: XdgDecorationState,
    _xdg_dialog_state: XdgDialogState,
    _text_input_state: TextInputManagerState,
    _input_method_state: InputMethodManagerState,
    _virtual_keyboard_state: VirtualKeyboardManagerState,
}

impl Protocols {
    /// Puts the protocols on offer to the clients of `dh`, in the order they're made in here.
    ///
    /// Three of them were made already, and are only taken in: `seat_state`, which the seat
    /// was made from, `dmabuf`, from [`init_dmabuf`], and `primary_selection_state`. Clients
    /// are told of the protocols in the order they went on offer, and `State::new` keeps that
    /// order as it has always been, with those three among custco's own protocols, ahead of
    /// the ones made here.
    pub fn new(
        dh: &DisplayHandle,
        event_loop: LoopHandle<'static, State>,
        seat_state: SeatState<State>,
        (dmabuf_state, dmabuf_global): (DmabufState, DmabufGlobal),
        primary_selection_state: PrimarySelectionState,
    ) -> Self {
        Self {
            // Version 6 has custco tell each surface what scale to draw at (`send_scale` in
            // `crate::backend`), rather than leave the client to work it out from the screens.
            compositor_state: CompositorState::new_v6::<State>(dh),
            // No window menu, which Smithay's default would offer.
            xdg_shell_state: XdgShellState::new_with_capabilities::<State>(
                dh,
                [
                    xdg_toplevel::WmCapabilities::Fullscreen,
                    xdg_toplevel::WmCapabilities::Maximize,
                    xdg_toplevel::WmCapabilities::Minimize,
                ],
            ),
            shm_state: ShmState::new::<State>(dh, vec![]),
            seat_state,
            data_device_state: DataDeviceState::new::<State>(dh),
            // Open to every client.
            ext_data_control_state: ext_data_control::DataControlState::new::<State, _>(
                dh,
                Some(&primary_selection_state),
                |_| true,
            ),
            wlr_data_control_state: wlr_data_control::DataControlState::new::<State, _>(
                dh,
                Some(&primary_selection_state),
                |_| true,
            ),
            primary_selection_state,
            dmabuf_state,
            foreign_toplevel_list_state: ForeignToplevelListState::new::<State>(dh),
            kde_decoration_state: KdeDecorationState::new::<State>(dh, KdeDecorationMode::Server),
            layer_shell_state: WlrLayerShellState::new::<State>(dh),
            idle_notifier_state: IdleNotifierState::new(dh, event_loop),
            keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState::new::<State>(dh),
            activation_state: XdgActivationState::new::<State>(dh),
            // How a portal's file dialog names the window of another client as its parent.
            xdg_foreign_state: XdgForeignState::new::<State>(dh),
            // What a surface shows: video, a game, a photo. Nothing goes by it yet.
            _content_type_state: ContentTypeState::new::<State>(dh),
            // Locking the pointer in place or keeping it inside a window, and the motion that
            // goes on being reported meanwhile, as in `crate::protocols::pointer_lock`.
            _pointer_constraints_state: PointerConstraintsState::new::<State>(dh),
            _relative_pointer_state: RelativePointerManagerState::new::<State>(dh),
            // Buffers of one colour, which save a client making a real one for a plain fill.
            _single_pixel_buffer_state: SinglePixelBufferState::new::<State>(dh),
            // Pens and the tablets they draw on, as in `crate::protocols::tablet`.
            _tablet_manager_state: TabletManagerState::new::<State>(dh),
            _xdg_system_bell_state: XdgSystemBellState::new::<State>(dh),
            _xdg_toplevel_tag_state: XdgToplevelTagManager::new::<State>(dh),
            // Clients that name the cursor they want, rather than drawing it themselves, all get
            // custco's, from one theme at one size, at each screen's scale.
            _cursor_shape_state: CursorShapeManagerState::new::<State>(dh),
            _dmabuf_global: dmabuf_global,
            _idle_inhibit_manager_state: IdleInhibitManagerState::new::<State>(dh),
            _output_manager_state: OutputManagerState::new_with_xdg_output::<State>(dh),
            _pointer_gestures_state: PointerGesturesState::new::<State>(dh),
            // Frames are timed on the monotonic clock, which is what DRM's vblank timestamps
            // use.
            _presentation_state: PresentationState::new::<State>(dh, Monotonic::ID as u32),
            // How Chrome is told its scale, which `preferred_buffer_scale` doesn't reach.
            _fractional_scale_state: FractionalScaleManagerState::new::<State>(dh),
            _viewporter_state: ViewporterState::new::<State>(dh),
            _xdg_decoration_state: XdgDecorationState::new::<State>(dh),
            // How a window says it's modal, which is one of the things it's placed by.
            _xdg_dialog_state: XdgDialogState::new::<State>(dh),
            // Input methods, as in `crate::protocols::ime`. Open to every client, like the clipboard.
            _text_input_state: TextInputManagerState::new::<State>(dh),
            _input_method_state: InputMethodManagerState::new::<State, _>(dh, |_| true),
            _virtual_keyboard_state: VirtualKeyboardManagerState::new::<State, _>(dh, |_| true),
        }
    }
}

/// Puts linux-dmabuf on offer, with the buffers of the graphics card's that `renderer` can
/// show. What comes back is for [`Protocols::new`].
pub fn init_dmabuf(dh: &DisplayHandle, renderer: &mut GlesRenderer) -> (DmabufState, DmabufGlobal) {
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
