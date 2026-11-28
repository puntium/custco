use std::{
    os::fd::OwnedFd,
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf,
        renderer::{utils::on_commit_buffer_handler, ImportDma},
    },
    delegate_compositor, delegate_content_type, delegate_cursor_shape, delegate_data_control,
    delegate_data_device, delegate_dmabuf, delegate_ext_data_control, delegate_fractional_scale,
    delegate_idle_inhibit, delegate_idle_notify, delegate_kde_decoration,
    delegate_keyboard_shortcuts_inhibit, delegate_layer_shell, delegate_output,
    delegate_pointer_gestures, delegate_presentation, delegate_primary_selection, delegate_seat,
    delegate_shm, delegate_single_pixel_buffer, delegate_viewporter, delegate_xdg_activation,
    delegate_xdg_decoration, delegate_xdg_dialog, delegate_xdg_foreign, delegate_xdg_shell,
    delegate_xdg_system_bell, delegate_xdg_toplevel_tag,
    desktop::{
        find_popup_root_surface, get_popup_toplevel_coords, layer_map_for_output, LayerSurface,
        PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy, Window,
        WindowSurfaceType,
    },
    input::{
        keyboard::LedState,
        pointer::{CursorImageStatus, Focus, GrabStartData},
        Seat, SeatHandler, SeatState,
    },
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
            shell::server::xdg_toplevel::{ResizeEdge, XdgToplevel},
        },
        wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration::{
            Mode as KdeMode, OrgKdeKwinServerDecoration,
        },
        wayland_server::{
            backend::ClientId,
            protocol::{
                wl_buffer::WlBuffer, wl_data_source::WlDataSource, wl_output::WlOutput,
                wl_seat::WlSeat, wl_surface::WlSurface,
            },
            Client, Resource, WEnum,
        },
    },
    utils::{Logical, Point, Serial, SERIAL_COUNTER},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            get_parent, is_sync_subsurface, with_states, CompositorClientState, CompositorHandler,
            CompositorState,
        },
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        fractional_scale::FractionalScaleHandler,
        idle_inhibit::IdleInhibitHandler,
        idle_notify::{IdleNotifierHandler, IdleNotifierState},
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState,
            KeyboardShortcutsInhibitor,
        },
        output::OutputHandler,
        selection::{
            data_device::{
                set_data_device_focus, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState,
                ServerDndGrabHandler,
            },
            ext_data_control,
            primary_selection::{
                set_primary_focus, PrimarySelectionHandler, PrimarySelectionState,
            },
            wlr_data_control, SelectionHandler, SelectionTarget,
        },
        shell::{
            kde::decoration::{KdeDecorationHandler, KdeDecorationState},
            wlr_layer::{
                Layer, LayerSurface as WlrLayerSurface, WlrLayerShellHandler, WlrLayerShellState,
            },
            xdg::{
                decoration::XdgDecorationHandler, dialog::XdgDialogHandler, PopupSurface,
                PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            },
        },
        shm::{ShmHandler, ShmState},
        tablet_manager::TabletSeatHandler,
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
        xdg_foreign::{XdgForeignHandler, XdgForeignState},
        xdg_system_bell::XdgSystemBellHandler,
        xdg_toplevel_tag::XdgToplevelTagHandler,
    },
};

use crate::{
    attention, fullscreen, layers,
    state::{ClientState, State},
    titlebar,
};

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("every client is inserted with ClientState")
            .compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        layers::allow_commits_after_layer_destroyed(surface);
        self.watch_for_held_commits(surface);
        // The scale of the screen the pointer is on, which is where a new window opens, so
        // that the client can draw at it from its first frame. It's put right after each
        // frame, for a surface that turns out to be somewhere else.
        if let Some(output) = self.output_at(self.pointer_location()) {
            let scale = output.current_scale().fractional_scale();
            with_states(surface, |states| {
                crate::backend::send_scale(surface, states, scale)
            });
        }
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);

        if !is_sync_subsurface(surface) {
            if let Some(window) = self.window_for_surface(&root_surface(surface)) {
                window.on_commit();
                self.place_new_window(&window);
                self.apply_window_rules(&window);
                self.apply_fit(&window);
                self.apply_resize_anchor(&window);
                self.apply_squeeze(&window);
                self.apply_fullscreen(&window);
                // A window made to go along with a drag and drop joins it as it appears.
                self.follow_toplevel_drag(self.pointer_location());
            }
        }

        if let Some(window) = self.window_for_surface(surface) {
            let toplevel = window.toplevel().filter(|t| !t.is_initial_configure_sent());
            if let Some(toplevel) = toplevel {
                // By now the client has said what the window is, which decides the layout it
                // goes in and with that the size it's asked to be.
                self.admit_window(&window);
                // For a window whose size is left to its client, this says what fits on the
                // screen it's opening on.
                let location = self.space.element_location(&window);
                let location = location.map_or_else(|| self.pointer_location(), |l| l.to_f64());
                self.set_bounds(&window, self.usable_area_at(location));
                toplevel.send_configure();
            }
        }

        self.on_layer_commit(surface);
        self.on_drag_icon_commit(surface);

        self.popups.commit(surface);
        match self.popups.find_popup(surface) {
            Some(PopupKind::Xdg(popup)) => {
                if !popup.is_initial_configure_sent() {
                    popup
                        .send_configure()
                        .expect("the initial configure is always allowed");
                }
            }
            // Its size may have changed, and with that where it fits.
            Some(PopupKind::InputMethod(popup)) => self.place_ime_popup(&popup),
            None => {}
        }
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl DmabufHandler for State {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        if self.backend.renderer().import_dmabuf(&dmabuf, None).is_ok() {
            let _ = notifier.successful::<Self>();
        } else {
            notifier.failed();
        }
    }
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    // The host draws the cursor while nested, so clients' cursors only get used in a session.
    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
    }

    fn led_state_changed(&mut self, _seat: &Seat<Self>, leds: LedState) {
        self.backend.update_leds(leds);
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let dh = &self.display_handle;
        let client = focused.and_then(|surface| dh.get_client(surface.id()).ok());
        set_data_device_focus(dh, seat, client.clone());
        set_primary_focus(dh, seat, client);
        // A pointer that was locked or kept in for the window that had the keyboard is free.
        // Not from here though: Smithay calls this with the keyboard locked, and with the
        // pointer locked too when a click or a move ends a popup's grab, so asking either of
        // them anything here would wait for ever. The event loop frees it once this returns.
        self.pointer_release_owed = true;
    }
}

// A pen's cursor is the pointer's, as in `crate::tablet`, so the cursor a client sets for a
// tool in particular isn't used.
impl TabletSeatHandler for State {}

impl SelectionHandler for State {
    /// What the clipboard holds when custco itself put it there, which is a screenshot, as a
    /// PNG.
    type SelectionUserData = Arc<[u8]>;

    fn send_selection(
        &mut self,
        _ty: SelectionTarget,
        _mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        contents: &Self::SelectionUserData,
    ) {
        crate::screenshot::send_clipboard(fd, contents.clone());
    }
}

impl DataDeviceHandler for State {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

// The primary selection is what's selected right now, which a middle click pastes, apart from
// the clipboard.
impl PrimarySelectionHandler for State {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

// Data control lets a client read and set the clipboard without having a focused window, which
// is how clipboard managers and password managers (1Password, `wl-copy`) work. There are two
// protocols for it, the standard one and the wlroots one it grew out of, and apps vary in which
// they speak.
impl ext_data_control::DataControlHandler for State {
    fn data_control_state(&self) -> &ext_data_control::DataControlState {
        &self.ext_data_control_state
    }
}

impl wlr_data_control::DataControlHandler for State {
    fn data_control_state(&self) -> &wlr_data_control::DataControlState {
        &self.wlr_data_control_state
    }
}

impl ClientDndGrabHandler for State {
    fn started(
        &mut self,
        source: Option<WlDataSource>,
        icon: Option<WlSurface>,
        _seat: Seat<Self>,
    ) {
        self.show_drag_icon(icon);
        self.toplevel_drag_started(source);
    }

    fn dropped(&mut self, _target: Option<WlSurface>, _validated: bool, _seat: Seat<Self>) {
        self.hide_drag_icon();
        self.toplevel_drag_ended();
    }
}
impl ServerDndGrabHandler for State {}

impl OutputHandler for State {
    fn output_bound(&mut self, output: smithay::output::Output, wl_output: WlOutput) {
        self.toplevel_management.output_bound(&output, &wl_output);
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let client = surface.wl_surface().client();
        let pid = client.as_ref().and_then(|client| self.pid_of(client));
        let first = client
            .as_ref()
            .and_then(|client| client.get_data::<ClientState>())
            .is_some_and(|data| !data.has_had_a_window.swap(true, Ordering::Relaxed));
        let window = Window::new_wayland_window(surface);
        titlebar::remember_process(&window, pid);
        self.track_window(&window, pid, first);
        self.list_window(&window);
    }

    /// A window stays above its parent, so one that names a new parent may have to come up.
    fn parent_changed(&mut self, _surface: ToplevelSurface) {
        self.settle_stack();
        self.queue_redraw();
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        if let Some(window) = self.window_for_surface(surface.wl_surface()) {
            self.relist_window(&window);
            // A window rule may give the window another size to be under its new title.
            self.arrange_layout();
        }
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        // Logged so there's a way to find out what to put in `scroll-factor app-id="..."`.
        if let Some(window) = self.window_for_surface(surface.wl_surface()) {
            self.relist_window(&window);
            let (title, app_id) = titlebar::toplevel_names(&window);
            tracing::info!(
                app_id = app_id.as_deref().unwrap_or(""),
                process = titlebar::process_name_of(&window),
                title,
                "a window set its app ID"
            );
            self.arrange_layout();
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let Some(window) = self.window_for_surface(surface.wl_surface()) else {
            return;
        };
        self.unlist_window(&window);
        self.space.unmap_elem(&window);
        self.forget_in_layouts(&window);
        self.focus_topmost_window(SERIAL_COUNTER.next_serial());
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        if let Err(error) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            tracing::warn!(%error, "failed to track a popup");
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    /// Lets clients that draw their own title bars start a drag too.
    fn move_request(&mut self, surface: ToplevelSurface, seat: WlSeat, serial: Serial) {
        let Some(seat) = Seat::<Self>::from_resource(&seat) else {
            return;
        };
        let wl_surface = surface.wl_surface();
        let Some(start_data) = click_grab_start_data(&seat, wl_surface, serial) else {
            return;
        };
        if let Some(window) = self.window_for_surface(wl_surface) {
            self.start_move(window, start_data, serial);
        }
    }

    /// Lets clients that draw their own title bars maximize, as a double click on custco's does.
    fn maximize_request(&mut self, surface: ToplevelSurface) {
        let Some(window) = self.window_for_surface(surface.wl_surface()) else {
            return;
        };
        // The protocol wants a configure in answer, even when nothing changes.
        if !self.set_maximized(&window, true) && surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        let Some(window) = self.window_for_surface(surface.wl_surface()) else {
            return;
        };
        if !self.set_maximized(&window, false) && surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    /// Fullscreen only ever happens at a client's asking. It goes on the output the client
    /// names, or else the one the window is mostly on.
    fn fullscreen_request(&mut self, surface: ToplevelSurface, output: Option<WlOutput>) {
        let Some(window) = self.window_for_surface(surface.wl_surface()) else {
            return;
        };
        let output = output
            .as_ref()
            .and_then(|output| self.lit_output(output))
            .or_else(|| self.output_of_window(&window).cloned())
            .or_else(|| self.output_at(self.pointer_location()).cloned());
        match output {
            Some(output) => self.fullscreen(&window, output),
            None if surface.is_initial_configure_sent() => {
                surface.send_configure();
            }
            None => {}
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        let Some(window) = self.window_for_surface(surface.wl_surface()) else {
            return;
        };
        if fullscreen::is_fullscreen(&window) {
            self.unfullscreen(&window);
        } else if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    /// Minimizing does what the minimize button in custco's own title bars does: a window on
    /// the desktop is minimized, and one that was summoned into the current layout goes back
    /// to its own. A window in the layout it lives in stays.
    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(window) = self.window_for_surface(surface.wl_surface()) {
            self.minimize_or_dismiss(&window);
        }
    }

    /// Lets clients that draw their own borders start a resize too.
    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: WlSeat,
        serial: Serial,
        edges: ResizeEdge,
    ) {
        let Some(seat) = Seat::<Self>::from_resource(&seat) else {
            return;
        };
        let wl_surface = surface.wl_surface();
        let Some(start_data) = click_grab_start_data(&seat, wl_surface, serial) else {
            return;
        };
        if let Some(window) = self.window_for_surface(wl_surface) {
            self.start_resize(window, edges, start_data, serial);
        }
    }

    fn grab(&mut self, surface: PopupSurface, wl_seat: WlSeat, serial: Serial) {
        // Quickshell asks for the grab before it gives the popup to its layer surface, which is
        // the first this popup hears of a parent. The grab has to wait for that.
        if surface.get_parent_surface().is_none() {
            self.pending_popup_grab = Some((surface, wl_seat, serial));
            return;
        }

        let Some(seat) = Seat::<Self>::from_resource(&wl_seat) else {
            return;
        };
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        let Ok(mut grab) = self.popups.grab_popup(root, kind, &seat, serial) else {
            return;
        };

        if let Some(keyboard) = seat.get_keyboard() {
            let previous = grab.previous_serial().unwrap_or(serial);
            if self.keyboard_grabbed_besides_ime()
                && !keyboard.has_grab(serial)
                && !keyboard.has_grab(previous)
            {
                let _ = grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            let previous = grab.previous_serial().unwrap_or_else(|| grab.serial());
            if pointer.is_grabbed() && !pointer.has_grab(serial) && !pointer.has_grab(previous) {
                let _ = grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
    }
}

/// Smithay keeps whether a window is modal, and it's read when it matters: as the window
/// appears, to place it, and as its parent is focused. So there's nothing to do when it
/// changes.
impl XdgDialogHandler for State {}

/// Windows get custco's title bar unless the client asks to draw its own. Clients that never
/// ask about decorations at all draw their own too, as the protocol has it.
impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        set_decoration_mode(&toplevel, DecorationMode::ServerSide);
        self.arrange_layout();
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        set_decoration_mode(&toplevel, mode);
        self.arrange_layout();
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        set_decoration_mode(&toplevel, DecorationMode::ServerSide);
        self.arrange_layout();
    }
}

fn set_decoration_mode(toplevel: &ToplevelSurface, mode: DecorationMode) {
    toplevel.with_pending_state(|state| {
        state.decoration_mode = Some(mode);
    });
    send_pending(toplevel);
}

/// Tells `toplevel`'s client whatever it hasn't been told yet, and gives the configure's
/// serial if there was anything to tell. Before its first configure a client gets it all in
/// that one, so nothing is sent.
pub(crate) fn send_pending(toplevel: &ToplevelSurface) -> Option<Serial> {
    toplevel
        .is_initial_configure_sent()
        .then(|| toplevel.send_pending_configure())
        .flatten()
}

/// Ghostty asks for decorations through this older KDE protocol, which starts out with the
/// server drawing them.
impl KdeDecorationHandler for State {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.kde_decoration_state
    }

    fn new_decoration(&mut self, surface: &WlSurface, _decoration: &OrgKdeKwinServerDecoration) {
        titlebar::set_kde_server_side(surface, true);
        self.arrange_layout();
    }

    fn request_mode(
        &mut self,
        surface: &WlSurface,
        decoration: &OrgKdeKwinServerDecoration,
        mode: WEnum<KdeMode>,
    ) {
        if let WEnum::Value(mode) = mode {
            titlebar::set_kde_server_side(surface, mode == KdeMode::Server);
            decoration.mode(mode);
            self.arrange_layout();
        }
    }

    fn release(&mut self, _decoration: &OrgKdeKwinServerDecoration, surface: &WlSurface) {
        titlebar::set_kde_server_side(surface, false);
        self.arrange_layout();
    }
}

impl WlrLayerShellHandler for State {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        output: Option<WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        let output = output
            .as_ref()
            .and_then(|output| self.lit_output(output))
            .or_else(|| self.output_at(self.pointer_location()).cloned());
        let Some(output) = output else {
            surface.send_close();
            return;
        };

        let layer = LayerSurface::new(surface, namespace);
        let mapped = layer_map_for_output(&output).map_layer(&layer);
        if let Err(error) = mapped {
            tracing::warn!(%error, "failed to map a layer surface");
        }
    }

    /// Popups on layer surfaces have no parent until now, so `new_popup` couldn't place them.
    fn new_popup(&mut self, _parent: WlrLayerSurface, popup: PopupSurface) {
        self.unconstrain_popup(&popup);

        let pending = self.pending_popup_grab.take();
        if let Some((_, seat, serial)) = pending.filter(|(surface, ..)| *surface == popup) {
            XdgShellHandler::grab(self, popup, seat, serial);
        }
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        for output in self.space.outputs() {
            let mut map = layer_map_for_output(output);
            let layer = map
                .layers()
                .find(|layer| *layer.layer_surface() == surface)
                .cloned();
            if let Some(layer) = layer {
                map.unmap_layer(&layer);
            }
        }
    }
}

/// Lets a client name a window of another client's as the parent of one of its own, which is
/// how the file dialog a portal shows for an app is tied to that app's window. From there on
/// it's a dialog like any other: it opens over its parent and stays above it.
impl XdgForeignHandler for State {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.xdg_foreign_state
    }
}

/// The bell, which a terminal rings when a program in it prints the bell character. custco
/// makes no sound of its own. A window that rings it while the keyboard is elsewhere is marked
/// as asking for attention, which the task bar shows.
impl XdgSystemBellHandler for State {
    fn ring(&mut self, surface: Option<WlSurface>) {
        let Some(surface) = surface else {
            return;
        };
        let Some(window) = self.window_for_surface(&root_surface(&surface)) else {
            return;
        };
        if self.ask_for_attention(&window) {
            tracing::info!(
                app_id = titlebar::toplevel_names(&window).1.as_deref().unwrap_or(""),
                "a window is asking for attention, by ringing the bell"
            );
        }
    }
}

/// A tag is a name a client gives a window that stays the same from one run to the next, when
/// the title doesn't, and a description says what the window is for. They're logged, so the
/// log says which apps give them and what they are. Nothing else goes by them yet.
impl XdgToplevelTagHandler for State {
    fn set_tag(&mut self, toplevel: XdgToplevel, tag: String) {
        self.log_toplevel_tag(&toplevel, "tag", &tag);
    }

    fn set_description(&mut self, toplevel: XdgToplevel, description: String) {
        self.log_toplevel_tag(&toplevel, "description", &description);
    }
}

impl IdleNotifierHandler for State {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle_notifier_state
    }
}

impl IdleInhibitHandler for State {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitors.push(surface);
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        // A surface can have several inhibitors, so only one of its entries goes.
        if let Some(index) = self.idle_inhibitors.iter().position(|s| *s == surface) {
            self.idle_inhibitors.swap_remove(index);
        }
    }
}

impl KeyboardShortcutsInhibitHandler for State {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.keyboard_shortcuts_inhibit_state
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        // Win+Escape always stays with custco, so a client can't trap the keyboard.
        inhibitor.activate();
    }
}

/// Marks an activation token that isn't good for bringing a window to the front.
struct Rejected;

/// How long a client has to use an activation token after it's given one.
const ACTIVATION_TOKEN_LIFETIME: Duration = Duration::from_secs(10);

/// Lets a client bring a window to the front, its own or another client's it has passed its
/// token to, as when a link clicked in one app opens in a browser that's already running.
impl XdgActivationHandler for State {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.activation_state
    }

    /// A token only works when it's made with a serial from input that's no older than the
    /// keyboard's last move to a new surface. The client the user is typing in has one of
    /// those, and so does one they've just clicked, like a panel or a notification, but a
    /// client in the background doesn't, so it can't pull its own window to the front.
    ///
    /// The exception is a client in the background that asks just after the shell was
    /// clicked. Clicking an app's notification is the usual case: the click went to the
    /// notification daemon, which could pass a token of its own on to the app, but not every
    /// daemon does and not every app uses it, so the app asks with the last serial it has, or
    /// with none if it has had no input yet. One click on the shell lets one such token
    /// through, whatever is wrong with it.
    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        // Tokens that were never used would pile up otherwise.
        self.activation_state
            .retain_tokens(|_, data| data.timestamp.elapsed() < ACTIVATION_TOKEN_LIFETIME);

        let app_id = self.token_requester(&data);
        let app_id = app_id.as_deref().unwrap_or("unknown");
        let Some(problem) = self.token_problem(&data) else {
            tracing::debug!(app_id, "accepted an activation token");
            return true;
        };
        if self.shell_click.take_grant(Instant::now()) {
            tracing::info!(
                app_id,
                "accepted an activation token because the shell was just clicked, though \
                 {problem}"
            );
            return true;
        }
        tracing::info!(
            app_id,
            // The app the token says it's for, which a launcher sets to what it's starting.
            token_app_id = data.app_id.as_deref().unwrap_or(""),
            "rejected an activation token, because {problem}"
        );
        // Smithay drops an activation whose token it doesn't know without a word, so a
        // rejected token is kept, marked, to hear which window it's used on. That window
        // isn't brought to the front, but is marked as asking for attention.
        data.user_data.insert_if_missing_threadsafe(|| Rejected);
        true
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        // A token is good for one activation.
        self.activation_state.remove_token(&token);
        if token_data.timestamp.elapsed() >= ACTIVATION_TOKEN_LIFETIME {
            tracing::info!(
                app_id = self
                    .token_requester(&token_data)
                    .as_deref()
                    .unwrap_or("unknown"),
                "ignored an activation request, because its token is too old"
            );
            return;
        }
        // A surface that isn't a window yet needs nothing, since new windows open focused.
        let Some(window) = self.window_for_surface(&surface) else {
            return;
        };
        if token_data.user_data.get::<Rejected>().is_some() {
            if self.ask_for_attention(&window) {
                tracing::info!(
                    app_id = titlebar::toplevel_names(&window).1.as_deref().unwrap_or(""),
                    "a window is asking for attention, with an activation token that was rejected"
                );
            }
            return;
        }
        tracing::debug!(
            app_id = titlebar::toplevel_names(&window).1.as_deref().unwrap_or(""),
            "bringing a window to the front for an activation request"
        );
        self.reveal_window(&window);
        // The window may have come up under the pointer.
        let time = self.start_time.elapsed().as_millis() as u32;
        self.move_pointer(self.pointer_location(), time);
    }
}

impl State {
    /// Marks `window` as asking for attention, which the bar shows, until it's next focused.
    /// A window that has the keyboard already has the user's attention. Returns whether the
    /// window is newly marked.
    fn ask_for_attention(&mut self, window: &Window) -> bool {
        let keyboard = self.keyboard();
        let focused = keyboard.current_focus();
        let surface = window.toplevel().map(|toplevel| toplevel.wl_surface());
        if focused.is_some() && focused.as_ref() == surface {
            return false;
        }
        let asked = attention::ask(window);
        if asked {
            self.queue_redraw();
        }
        asked
    }

    /// Logs the tag or the description a window was given.
    fn log_toplevel_tag(&self, toplevel: &XdgToplevel, what: &str, value: &str) {
        let window = self
            .xdg_shell_state
            .get_toplevel(toplevel)
            .and_then(|toplevel| self.window_for_surface(toplevel.wl_surface()));
        let Some(window) = window else {
            return;
        };
        tracing::info!(
            app_id = titlebar::toplevel_names(&window).1.as_deref().unwrap_or(""),
            process = titlebar::process_name_of(&window),
            "a window set its {what} to {value:?}"
        );
    }

    /// The window whose toplevel `surface` is, whether it's on screen or not
    /// shown by the current layout.
    pub fn window_for_surface(&self, surface: &WlSurface) -> Option<Window> {
        self.layouts
            .windows()
            .iter()
            .find(|window| window.toplevel().is_some_and(|t| t.wl_surface() == surface))
            .cloned()
    }

    /// The app ID of the window that `surface` belongs to. A surface that isn't part of a
    /// window, like a popup menu, counts as the app of its client's first window.
    pub fn app_id_for_surface(&self, surface: &WlSurface) -> Option<String> {
        match self.window_for_surface(&root_surface(surface)) {
            Some(window) => titlebar::toplevel_names(&window).1,
            None => self.app_id_of_client(&surface.client()?.id()),
        }
    }

    /// The app ID of a client's first window.
    fn app_id_of_client(&self, client: &ClientId) -> Option<String> {
        let window = self.space.elements().find(|window| {
            window
                .toplevel()
                .and_then(|toplevel| toplevel.wl_surface().client())
                .is_some_and(|owner| owner.id() == *client)
        })?;
        titlebar::toplevel_names(window).1
    }

    /// The app ID of the client that asked for an activation token, going by its windows.
    fn token_requester(&self, data: &XdgActivationTokenData) -> Option<String> {
        let from_surface = data
            .surface
            .as_ref()
            .and_then(|surface| self.app_id_for_surface(surface));
        from_surface.or_else(|| self.app_id_of_client(data.client_id.as_ref()?))
    }

    /// What stops a token from working on its own merits, if anything, worded to finish a
    /// sentence in the log.
    fn token_problem(&self, data: &XdgActivationTokenData) -> Option<&'static str> {
        let Some((serial, seat)) = &data.serial else {
            return Some("it has no input serial");
        };
        if Seat::<Self>::from_resource(seat).is_none() {
            return Some("its serial is for a seat that isn't custco's");
        }
        let keyboard = self.keyboard();
        // With nothing focused, there's no focus to steal.
        let fresh = keyboard
            .last_enter()
            .is_none_or(|enter| serial.is_no_older_than(&enter));
        (!fresh).then_some("its serial is older than the keyboard's last focus change")
    }

    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let kind = PopupKind::Xdg(popup.clone());
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        let Some(root_location) = self.popup_root_location(&root) else {
            return;
        };
        let Some(output_geometry) = self
            .output_at(root_location.to_f64())
            .and_then(|output| self.space.output_geometry(output))
        else {
            return;
        };

        // The positioner works relative to the popup's parent.
        let mut target = output_geometry;
        target.loc -= get_popup_toplevel_coords(&kind);
        target.loc -= root_location;

        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }

    /// Where the window or layer surface at the root of a popup tree is.
    pub fn popup_root_location(&self, root: &WlSurface) -> Option<Point<i32, Logical>> {
        if let Some(window) = self.window_for_surface(root) {
            return Some(self.space.element_geometry(&window)?.loc);
        }

        self.space.outputs().find_map(|output| {
            let map = layer_map_for_output(output);
            let layer = map.layer_for_surface(root, WindowSurfaceType::TOPLEVEL)?;
            Some(self.space.output_geometry(output)?.loc + map.layer_geometry(layer)?.loc)
        })
    }
}

fn click_grab_start_data(
    seat: &Seat<State>,
    surface: &WlSurface,
    serial: Serial,
) -> Option<GrabStartData<State>> {
    let pointer = seat.get_pointer()?;
    if !pointer.has_grab(serial) {
        return None;
    }
    let start_data = pointer.grab_start_data()?;
    let (focus, _) = start_data.focus.as_ref()?;
    focus
        .id()
        .same_client_as(&surface.id())
        .then_some(start_data)
}

delegate_compositor!(State);
delegate_content_type!(State);
delegate_cursor_shape!(State);
delegate_data_control!(State);
delegate_data_device!(State);
delegate_dmabuf!(State);
delegate_ext_data_control!(State);

// A surface is given its scale when it's made and after every frame (`send_scale` in
// `crate::backend`), so there's nothing more to tell one that starts listening for it.
impl FractionalScaleHandler for State {}
delegate_fractional_scale!(State);

delegate_idle_inhibit!(State);
delegate_idle_notify!(State);
delegate_kde_decoration!(State);
delegate_keyboard_shortcuts_inhibit!(State);
delegate_layer_shell!(State);
delegate_output!(State);
delegate_pointer_gestures!(State);
delegate_presentation!(State);
delegate_primary_selection!(State);
delegate_seat!(State);
delegate_shm!(State);
delegate_single_pixel_buffer!(State);
delegate_viewporter!(State);
delegate_xdg_activation!(State);
delegate_xdg_decoration!(State);
delegate_xdg_dialog!(State);
delegate_xdg_foreign!(State);
delegate_xdg_shell!(State);
delegate_xdg_system_bell!(State);
delegate_xdg_toplevel_tag!(State);

/// The surface at the top of the tree `surface` is in, which is itself unless it's a
/// subsurface.
pub(crate) fn root_surface(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    root
}
