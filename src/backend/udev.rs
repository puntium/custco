use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::{
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Fourcc,
        },
        drm::{
            compositor::{FrameFlags, RenderFrameError},
            exporter::gbm::GbmFramebufferExporter,
            output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements},
            DrmDevice, DrmDeviceFd, DrmError, DrmEvent, DrmEventMetadata, DrmEventTime, DrmNode,
        },
        egl::{EGLContext, EGLDisplay},
        input::{InputEvent, Switch, SwitchState, SwitchToggleEvent},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{damage::Error as DamageError, gles::GlesRenderer},
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{all_gpus, primary_gpu, UdevBackend, UdevEvent},
        SwapBuffersError,
    },
    desktop::{
        layer_map_for_output,
        utils::{send_frames_surface_tree, OutputPresentationFeedback},
    },
    input::{keyboard::LedState, pointer::CursorImageStatus},
    output::{Mode, Output, PhysicalProperties, Scale},
    reexports::{
        calloop::{
            timer::{TimeoutAction, Timer},
            EventLoop, LoopHandle, RegistrationToken,
        },
        drm::{
            self,
            control::{connector, crtc, ModeTypeFlags},
        },
        input::{
            event::switch::Switch as LibinputSwitch, ClickMethod, Device as InputDevice,
            DeviceCapability, Libinput,
        },
        rustix::fs::OFlags,
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback,
        wayland_server::{backend::GlobalId, Display},
    },
    utils::{Clock, DeviceFd, Monotonic},
    wayland::{
        drm_syncobj::{supports_syncobj_eventfd, DrmSyncobjState},
        presentation::Refresh,
    },
};
use smithay_drm_extras::drm_scanner::DrmScanner;

use super::{
    connectors::{Monitor, Report},
    pacing::{Pacer, Slot},
    scene_elements,
    settle::Settling,
    take_presentation_feedback, Backend, Element, BACKGROUND,
};
use crate::{
    accel, capture,
    config::{Config, DeviceId},
    frame_log::{self, Draw, Pacing, Plan, Record, Screen, Vblank},
    globals,
    lid::{self, is_built_in},
    power_key, screen_memory,
    state::State,
};

type Allocator = GbmAllocator<DrmDeviceFd>;
type Exporter = GbmFramebufferExporter<DrmDeviceFd>;
/// Each queued frame carries the presentation feedback for what's in it, which gets answered
/// once the frame is on screen.
type Outputs = DrmOutputManager<Allocator, Exporter, OutputPresentationFeedback, DrmDeviceFd>;
type Scanout = DrmOutput<Allocator, Exporter, OutputPresentationFeedback, DrmDeviceFd>;

const COLOR_FORMATS: [Fourcc; 2] = [Fourcc::Argb8888, Fourcc::Abgr8888];

/// Only the cursor gets a plane of its own. Everything else is composited by the renderer.
const FRAME_FLAGS: FrameFlags = FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;

/// How dense a screen has to be for things to be drawn at double size.
const HIDPI_THRESHOLD: f64 = 192.0;

/// For an output that hasn't reported a refresh rate.
const FALLBACK_FRAME: Duration = Duration::from_micros(16_667);

/// A connected screen.
struct Surface {
    output: Output,
    global: GlobalId,
    scanout: Scanout,
    connector: connector::Handle,
    mode: drm::control::Mode,
    /// A frame is on its way to the screen, and the vblank event will say when it's there.
    awaiting_vblank: bool,
    repaint_timer: Option<RegistrationToken>,
    /// When to draw, worked out from when vblanks come and how long drawing takes.
    pacer: Pacer,
}

impl Surface {
    /// What the screen's pacer has learned, for a program watching frames.
    fn pacing(&self) -> Pacing {
        Pacing {
            spare: self.pacer.spare(),
            draw_peak: self.pacer.draw_peak(),
        }
    }
}

pub struct Udev {
    session: LibSeatSession,
    libinput: Libinput,
    keyboards: Vec<InputDevice>,
    /// Everything with pointer acceleration, which includes the touchpads.
    pointers: Vec<InputDevice>,
    handle: LoopHandle<'static, State>,
    node: DrmNode,
    renderer: GlesRenderer,
    outputs: Outputs,
    scanner: DrmScanner,
    surfaces: HashMap<crtc::Handle, Surface>,
    /// What each connector last reported, so the log only says what has changed.
    reported: HashMap<connector::Handle, Report>,
    /// How long each connector has had its screen, so one that's only just been plugged in
    /// can be left to settle.
    settling: Settling<connector::Handle>,
    /// Goes off when the next screen has settled, while any is settling.
    settle_timer: Option<RegistrationToken>,
    /// Whether the machine has a lid, which is when clamshell mode applies.
    has_lid: bool,
    lid_closed: bool,
    lid_inhibitor: lid::Inhibitor,
}

impl Udev {
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
    }

    /// The screens, as a program that starts watching frames is told about them.
    pub fn watched_screens(&self) -> Vec<Screen> {
        self.surfaces
            .values()
            .map(|surface| Screen {
                name: surface.output.name(),
                refresh: surface.pacer.refresh(),
                pacing: Some(surface.pacing()),
            })
            .collect()
    }

    pub fn change_vt(&mut self, vt: i32) {
        if let Err(error) = self.session.change_vt(vt) {
            tracing::warn!(%error, vt, "failed to switch virtual terminal");
        }
    }

    pub fn update_leds(&mut self, leds: LedState) {
        for keyboard in &mut self.keyboards {
            keyboard.led_update(leds.into());
        }
    }

    /// Brings the pointer devices there are now into line with `config`.
    pub fn apply_pointer_settings(&mut self, config: &Config) {
        for device in &mut self.pointers {
            configure_pointer(device, config);
        }
        for named in &config.devices {
            if !self
                .pointers
                .iter()
                .any(|device| named.matches(device.name(), Some(device_id(device))))
            {
                tracing::info!(
                    device = named.name,
                    id = named.id.map(|id| id.to_string()),
                    "the config file has settings for a device that isn't here, so they wait \
                     until it is (`custco --list-devices` lists the names)"
                );
            }
        }
    }
}

fn device_id(device: &InputDevice) -> DeviceId {
    DeviceId {
        vendor: device.id_vendor(),
        product: device.id_product(),
    }
}

/// Whether libinput's device is a touchpad, which is what the config's `touchpad` block is for.
fn is_touchpad(device: &InputDevice) -> bool {
    device.config_tap_finger_count() > 0
}

/// The settings from the config file. The rest of what custco sets on a touchpad is fixed, and
/// set once when it's added.
fn configure_pointer(device: &mut InputDevice, config: &Config) {
    let touchpad = is_touchpad(device);
    if device.config_scroll_has_natural_scroll() {
        // Whatever isn't a touchpad goes by the `mouse` block.
        let natural_scroll = if touchpad {
            config.touchpad.natural_scroll
        } else {
            config.mouse.natural_scroll
        };
        let _ = device.config_scroll_set_natural_scroll_enabled(natural_scroll);
    }
    if touchpad {
        // Turning tapping off covers taps with any number of fingers. Tap-and-drag only
        // happens with tapping on, but it's set to match so nothing tap-related is left on.
        let _ = device.config_tap_set_enabled(config.touchpad.tap);
        let _ = device.config_tap_set_drag_enabled(config.touchpad.tap);
    }
    let accel = config.accel_for(device.name(), Some(device_id(device)), touchpad);
    accel::configure(device, &accel);
}

/// Starts custco as the root compositor of the current login session. This takes over the
/// session's screens and input devices.
pub fn start(
    event_loop: &mut EventLoop<'static, State>,
    display: Display<State>,
    config: Config,
) -> Result<State, Box<dyn std::error::Error>> {
    let (mut session, session_events) = LibSeatSession::new()
        .map_err(|error| format!("couldn't take control of the login session: {error}"))?;
    let seat = session.seat();

    let path = primary_gpu(&seat)?
        .or_else(|| all_gpus(&seat).ok()?.into_iter().next())
        .ok_or("no GPU found")?;
    tracing::info!(?path, "using this GPU");
    let node = DrmNode::from_path(&path)?;

    let flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;
    let fd = DrmDeviceFd::new(DeviceFd::from(session.open(&path, flags)?));
    let (drm, drm_events) = DrmDevice::new(fd.clone(), true)?;
    let gbm = GbmDevice::new(fd.clone())?;

    // Safety: the GBM device outlives the display, and nothing else uses EGL with it.
    let egl = unsafe { EGLDisplay::new(gbm.clone())? };
    let context = EGLContext::new(&egl)?;
    let render_formats = context.dmabuf_render_formats().clone();
    // Safety: the context is current on this thread, the only one that ever renders.
    let renderer = unsafe { GlesRenderer::new(context)? };

    let outputs = DrmOutputManager::new(
        drm,
        GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        ),
        GbmFramebufferExporter::new(gbm.clone(), None),
        Some(gbm),
        COLOR_FORMATS,
        render_formats,
    );

    let mut libinput =
        Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput
        .udev_assign_seat(&seat)
        .map_err(|()| format!("libinput couldn't take seat {seat}"))?;
    let input_events = LibinputInputBackend::new(libinput.clone());

    let udev_events = UdevBackend::new(&seat)?;

    let handle = event_loop.handle();
    power_key::ignore();
    let backend = Udev {
        session,
        libinput,
        keyboards: Vec::new(),
        pointers: Vec::new(),
        handle: handle.clone(),
        node,
        renderer,
        outputs,
        scanner: DrmScanner::new(),
        surfaces: HashMap::new(),
        reported: HashMap::new(),
        settling: Settling::default(),
        settle_timer: None,
        has_lid: false,
        lid_closed: lid::is_closed(),
        lid_inhibitor: lid::Inhibitor::default(),
    };
    let mut state = State::new(
        event_loop,
        display,
        Backend::Session(Box::new(backend)),
        config,
    );

    // Explicit sync: a client says when the GPU is done with each buffer, and custco waits for
    // that on the DRM device before showing it.
    if supports_syncobj_eventfd(&fd) {
        state.held.syncobj = Some(DrmSyncobjState::new::<State>(&state.display_handle, fd));
    } else {
        tracing::info!("this GPU can't wait on sync points, so there's no explicit sync");
    }

    handle.insert_source(input_events, |mut event, _, state| {
        state.track_input_device(&mut event);
        state.track_lid(&event);
        state.process_input_event(event);
        state.queue_redraw();
    })?;
    handle.insert_source(session_events, |event, _, state| match event {
        SessionEvent::PauseSession => state.pause_session(),
        SessionEvent::ActivateSession => state.resume_session(),
    })?;
    handle.insert_source(drm_events, |event, metadata, state| match event {
        DrmEvent::VBlank(crtc) => state.on_vblank(crtc, metadata.take()),
        DrmEvent::Error(error) => tracing::error!(%error, "DRM error"),
    })?;
    handle.insert_source(udev_events, |event, _, state| state.on_udev_event(event))?;

    state.scan_connectors();
    state.center_pointer();
    Ok(state)
}

impl State {
    fn udev(&mut self) -> &mut Udev {
        match &mut self.backend {
            Backend::Session(udev) => udev,
            Backend::Nested(_) => unreachable!("only the session backend has a udev side"),
        }
    }

    fn track_input_device(&mut self, event: &mut InputEvent<LibinputInputBackend>) {
        match event {
            InputEvent::DeviceAdded { device } => {
                // Most touchpads default to button areas, where a click low on the pad
                // swallows the drag that follows it.
                if is_touchpad(device) {
                    let _ = device.config_click_set_method(ClickMethod::Clickfinger);
                }
                if device.config_accel_is_available() || is_touchpad(device) {
                    tracing::info!(
                        name = device.name(),
                        touchpad = is_touchpad(device),
                        "pointer device added"
                    );
                    configure_pointer(device, &self.config);
                    self.udev().pointers.push(device.clone());
                }
                if device.has_capability(DeviceCapability::Keyboard) {
                    let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
                    device.led_update(keyboard.led_state().into());
                    self.udev().keyboards.push(device.clone());
                }
                if device.has_capability(DeviceCapability::Switch)
                    && device.switch_has_switch(LibinputSwitch::Lid) == Ok(true)
                    && !self.udev().has_lid
                {
                    tracing::info!(name = device.name(), "found the lid switch");
                    lid::check_logind_settings();
                    self.udev().has_lid = true;
                    self.update_lid_inhibitor();
                }
            }
            InputEvent::DeviceRemoved { device } => {
                let udev = self.udev();
                udev.keyboards.retain(|keyboard| keyboard != device);
                udev.pointers.retain(|pointer| pointer != device);
            }
            _ => {}
        }
    }

    /// Follows the lid opening and closing. The laptop's own screen goes dark while the lid is
    /// closed, as long as another screen is lit.
    fn track_lid(&mut self, event: &InputEvent<LibinputInputBackend>) {
        let InputEvent::SwitchToggle { event } = event else {
            return;
        };
        if SwitchToggleEvent::switch(event) != Some(Switch::Lid) {
            return;
        }
        let closed = SwitchToggleEvent::state(event) == SwitchState::On;
        let udev = self.udev();
        if udev.lid_closed == closed {
            return;
        }
        udev.lid_closed = closed;
        tracing::info!(closed, "the lid moved");
        self.refresh_screens();
    }

    /// Another session is taking over the screens, such as after a VT switch.
    fn pause_session(&mut self) {
        tracing::info!("session paused");
        let udev = self.udev();
        udev.libinput.suspend();
        udev.outputs.pause();

        // Any frame on its way now won't get a vblank. A repaint timer can just run out, since
        // repainting does nothing until the session resumes.
        for surface in udev.surfaces.values_mut() {
            surface.awaiting_vblank = false;
            surface.pacer.lose_track();
        }
    }

    fn resume_session(&mut self) {
        tracing::info!("session resumed");
        let udev = self.udev();
        if udev.libinput.resume().is_err() {
            tracing::error!("failed to resume libinput");
        }
        // Whoever had the screens may have left them set up in a way that doesn't fit with
        // ours, and there's no telling, so this starts over from everything turned off.
        if let Err(error) = udev.outputs.activate(true) {
            tracing::error!(%error, "failed to get the DRM device back");
            self.loop_signal.stop();
            return;
        }

        // Screens may have come and gone in the meantime, and the lid may have moved. libinput
        // only reports the lid moving, so it can't say which.
        self.udev().lid_closed = lid::is_closed();
        self.scan_connectors();
        self.queue_session_redraw();
    }

    fn on_udev_event(&mut self, event: UdevEvent) {
        let primary = self.udev().node.dev_id();
        match event {
            UdevEvent::Changed { device_id } if device_id == primary => self.scan_connectors(),
            UdevEvent::Removed { device_id } if device_id == primary => {
                tracing::error!("the GPU went away");
                self.loop_signal.stop();
            }
            _ => {}
        }
    }

    /// Brings the outputs in line with the connectors that have screens plugged in.
    fn scan_connectors(&mut self) {
        let udev = self.udev();
        // Connectors can't be set up from the background, so resuming will catch up on these.
        if !udev.session.is_active() {
            return;
        }

        if let Err(error) = udev.scanner.scan_connectors(udev.outputs.device()) {
            tracing::warn!(%error, "failed to scan connectors");
            return;
        }
        self.log_connector_changes();
        self.refresh_screens();
    }

    /// Says in the log what each connector reports, where that's different from last time. A
    /// connector that has never had a screen isn't worth a line.
    fn log_connector_changes(&mut self) {
        let udev = self.udev();
        let device = udev.outputs.device();
        for (handle, info) in udev.scanner.connectors() {
            let report = Report::read(device, info, connector_name(info));
            let before = udev.reported.get(handle);
            if before == Some(&report) {
                continue;
            }
            if report.connected || before.is_some() {
                report.log();
            }
            udev.reported.insert(*handle, report);
        }
    }

    /// Lights the screens that should be lit, going by the connectors as last scanned and the
    /// lid, and turns the rest off.
    fn refresh_screens(&mut self) {
        if !self.udev().session.is_active() {
            return;
        }
        // The windows are still where they were on the screens as they've been.
        self.remember_window_places();
        self.sync_screens();
        self.follow_preferred_modes();
        self.arrange_outputs();
        self.queue_session_redraw();
    }

    /// Every connected screen is lit, except that the laptop's own screen goes dark while the
    /// lid is closed and another screen is lit. When the other screens can't be lit, it stays
    /// on, so there's always something to see. A screen that has only just been plugged in
    /// isn't lit until it has settled, and counts as not there until then.
    fn sync_screens(&mut self) {
        let udev = self.udev();
        let plugged_in: Vec<connector::Handle> = udev
            .scanner
            .connectors()
            .values()
            .filter(|info| info.state() == connector::State::Connected)
            .map(|info| info.handle())
            .collect();
        let now = Instant::now();
        udev.settling.look(&plugged_in, now);
        let connected: Vec<(connector::Info, crtc::Handle)> = udev
            .scanner
            .crtcs()
            .filter(|(info, _)| info.state() == connector::State::Connected)
            .filter(|(info, _)| udev.settling.is_settled(info.handle(), now))
            .map(|(info, crtc)| (info.clone(), crtc))
            .collect();
        let settling: Vec<String> = udev
            .scanner
            .connectors()
            .values()
            .filter(|info| plugged_in.contains(&info.handle()))
            .filter(|info| !udev.settling.is_settled(info.handle(), now))
            .map(connector_name)
            .collect();
        self.await_settling(now, &settling);
        let udev = self.udev();

        // Screens that were unplugged, or whose connector now drives a different CRTC.
        let gone: Vec<(crtc::Handle, &str)> = udev
            .surfaces
            .iter()
            .filter(|(&crtc, surface)| {
                !connected
                    .iter()
                    .any(|(info, to)| *to == crtc && info.handle() == surface.connector)
            })
            .map(|(&crtc, surface)| {
                let reason = if plugged_in.contains(&surface.connector) {
                    "its connector moved to another CRTC"
                } else {
                    "it was unplugged"
                };
                (crtc, reason)
            })
            .collect();
        for (crtc, reason) in gone {
            self.turn_off_screen(crtc, reason);
        }

        let (built_in, others): (Vec<_>, Vec<_>) = connected
            .iter()
            .partition(|(info, _)| is_built_in(&connector_name(info)));
        for (info, crtc) in others {
            if !self.udev().surfaces.contains_key(crtc) {
                self.turn_on_screen(info, *crtc);
            }
        }

        let udev = self.udev();
        let other_lit = udev
            .surfaces
            .values()
            .any(|surface| !is_built_in(&surface.output.name()));
        let built_in_lit = !(udev.lid_closed && other_lit);
        for (info, crtc) in built_in {
            let lit = self.udev().surfaces.contains_key(crtc);
            if built_in_lit && !lit {
                self.turn_on_screen(info, *crtc);
            } else if !built_in_lit && lit {
                self.turn_off_screen(*crtc, "the lid is closed and another screen is lit");
            }
        }

        self.update_lid_inhibitor();
    }

    /// Comes back to the screens once the next one that's settling has settled.
    fn await_settling(&mut self, now: Instant, settling: &[String]) {
        let udev = self.udev();
        if let Some(timer) = udev.settle_timer.take() {
            udev.handle.remove(timer);
        }
        let Some(wait) = udev.settling.next_due(now) else {
            return;
        };
        tracing::info!(
            ?wait,
            ?settling,
            "waiting for a newly plugged-in screen to settle"
        );
        let timer = udev
            .handle
            .insert_source(Timer::from_duration(wait), |_, _, state| {
                state.udev().settle_timer = None;
                state.refresh_screens();
                TimeoutAction::Drop
            });
        match timer {
            Ok(timer) => udev.settle_timer = Some(timer),
            Err(error) => tracing::error!(%error, "failed to wait for a screen to settle"),
        }
    }

    /// Holds logind's lid switch inhibitor while a screen besides the laptop's own is lit. See
    /// the `lid` module for why.
    fn update_lid_inhibitor(&mut self) {
        let udev = self.udev();
        let docked = udev.has_lid
            && udev
                .surfaces
                .values()
                .any(|surface| !is_built_in(&surface.output.name()));
        udev.lid_inhibitor.want(docked);
    }

    fn turn_on_screen(&mut self, connector: &connector::Info, crtc: crtc::Handle) {
        let name = connector_name(connector);
        let Some(drm_mode) = preferred_mode(connector) else {
            tracing::warn!(name, "connector has no modes");
            return;
        };

        let (width, height) = connector.size().unwrap_or((0, 0));
        let output = Output::new(
            name.clone(),
            PhysicalProperties {
                size: (width as i32, height as i32).into(),
                subpixel: connector.subpixel().into(),
                make: "Unknown".into(),
                model: "Unknown".into(),
            },
        );
        // Windows know a screen by its monitor, which can be on another connector next time.
        let monitor = self
            .udev()
            .reported
            .get(&connector.handle())
            .and_then(|report| report.monitor.as_ref())
            .map(Monitor::identity);
        let monitor = monitor.unwrap_or_else(|| name.clone());
        screen_memory::name_screen(&output, monitor.clone());
        let mode = Mode::from(drm_mode);
        let scale = configured_scale().unwrap_or_else(|| guess_scale(mode.size.w, width));
        output.set_preferred(mode);
        output.change_current_state(Some(mode), None, Some(Scale::Integer(scale)), None);

        let udev = self.udev();
        let scanout = udev.outputs.initialize_output::<_, Element>(
            crtc,
            drm_mode,
            &[connector.handle()],
            &output,
            None,
            &mut udev.renderer,
            &DrmOutputRenderElements::default(),
        );
        let scanout = match scanout {
            Ok(scanout) => scanout,
            Err(error) => {
                tracing::warn!(name, %error, "failed to set up a screen");
                return;
            }
        };

        tracing::info!(name, monitor, size = ?mode.size, scale, "screen turned on");
        let global = output.create_global::<State>(&self.display_handle);
        self.space.map_output(&output, (0, 0));
        self.udev().surfaces.insert(
            crtc,
            Surface {
                output,
                global,
                scanout,
                connector: connector.handle(),
                mode: drm_mode,
                awaiting_vblank: false,
                repaint_timer: None,
                pacer: Pacer::new(refresh_duration(mode)),
            },
        );
        self.schedule_repaint(crtc);
    }

    /// Switches each screen whose preferred mode has changed over to the new one. Monitors hardly
    /// ever do this, but virtual ones do it whenever the window showing them changes size.
    fn follow_preferred_modes(&mut self) {
        let udev = self.udev();
        let changed: Vec<_> = udev
            .surfaces
            .iter()
            .filter_map(|(&crtc, surface)| {
                let connector = udev.scanner.connectors().get(&surface.connector)?;
                let preferred = preferred_mode(connector)?;
                (preferred != surface.mode).then_some((crtc, preferred))
            })
            .collect();

        for (crtc, drm_mode) in changed {
            self.change_mode(crtc, drm_mode);
        }
    }

    fn change_mode(&mut self, crtc: crtc::Handle, drm_mode: drm::control::Mode) {
        let Udev {
            surfaces, renderer, ..
        } = self.udev();
        let Some(surface) = surfaces.get_mut(&crtc) else {
            return;
        };

        let name = surface.output.name();
        let result = surface.scanout.use_mode::<_, Element>(
            drm_mode,
            renderer,
            &DrmOutputRenderElements::default(),
        );
        if let Err(error) = result {
            tracing::warn!(name, %error, "failed to change a screen's mode");
            return;
        }

        // Clients only get to see the mode in use, and not the ones it has had before.
        let old = Mode::from(surface.mode);
        let mode = Mode::from(drm_mode);
        surface
            .output
            .change_current_state(Some(mode), None, None, None);
        surface.output.set_preferred(mode);
        surface.output.delete_mode(old);
        surface.mode = drm_mode;
        surface.pacer.set_refresh(refresh_duration(mode));
        tracing::info!(name, size = ?mode.size, "screen changed mode");
    }

    /// Dropping the screen's DRM output turns its CRTC off, which is what tells logind that a
    /// screen is no longer lit.
    fn turn_off_screen(&mut self, crtc: crtc::Handle, reason: &str) {
        let udev = self.udev();
        let Some(surface) = udev.surfaces.remove(&crtc) else {
            return;
        };
        if let Some(timer) = surface.repaint_timer {
            udev.handle.remove(timer);
        }

        tracing::info!(name = surface.output.name(), reason, "screen turned off");
        for layer in layer_map_for_output(&surface.output).layers() {
            layer.layer_surface().send_close();
        }
        self.space.unmap_output(&surface.output);

        // A screen can go dark moments after it lit up: a dock's screens come and go while they
        // settle, and the lid can close on a screen that has only just turned on. Apps that
        // are still asking to attach to it must find it there.
        let handle = self.udev().handle.clone();
        globals::retire(
            &self.display_handle,
            &handle,
            surface.global,
            globals::LINGER,
        );
    }

    fn on_vblank(&mut self, crtc: crtc::Handle, metadata: Option<DrmEventMetadata>) {
        let seen = self.frame_log.is_on().then(frame_log::now);
        let Some(surface) = self.udev().surfaces.get_mut(&crtc) else {
            return;
        };
        surface.awaiting_vblank = false;
        match surface.scanout.frame_submitted() {
            Ok(Some(mut feedback)) => {
                present(&mut feedback, &surface.output, metadata);
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "failed to finish a frame"),
        }
        let (time, sequence) = match metadata {
            Some(DrmEventMetadata {
                time: DrmEventTime::Monotonic(time),
                sequence,
            }) => (time, sequence),
            _ => (monotonic_now(), 0),
        };
        let landing = surface.pacer.presented(time);
        let spare = surface.pacer.spare();
        if let Some(seen) = seen {
            let screen = surface.output.name();
            self.frame_log.record(|| {
                Record::Vblank(Vblank {
                    screen,
                    time,
                    seen,
                    sequence,
                    landing,
                    spare,
                })
            });
        }

        // Whatever changed for that frame may well still be changing, so the next vblank gets
        // a frame too. Things stop once a frame comes out with nothing new in it.
        self.schedule_repaint(crtc);
    }

    pub(super) fn queue_session_redraw(&mut self) {
        let crtcs: Vec<_> = self.udev().surfaces.keys().copied().collect();
        for crtc in crtcs {
            self.schedule_repaint(crtc);
        }
    }

    /// Sets up the next draw for `crtc`, at the time its pacer says, unless one is already set
    /// up or a frame is still on its way, whose vblank will set one up.
    fn schedule_repaint(&mut self, crtc: crtc::Handle) {
        let udev = self.udev();
        let handle = udev.handle.clone();
        let Some(surface) = udev.surfaces.get_mut(&crtc) else {
            return;
        };
        if surface.repaint_timer.is_some() || surface.awaiting_vblank {
            return;
        }

        let now = monotonic_now();
        let slot = surface.pacer.slot(now);
        let delay = slot.start.saturating_sub(now);
        let timer = handle.insert_source(Timer::from_duration(delay), move |_, _, state| {
            if let Some(surface) = state.udev().surfaces.get_mut(&crtc) {
                surface.repaint_timer = None;
            }
            state.repaint(crtc, slot);
            TimeoutAction::Drop
        });
        match timer {
            Ok(timer) => surface.repaint_timer = Some(timer),
            Err(error) => tracing::error!(%error, "failed to schedule a repaint"),
        }
    }

    fn repaint(&mut self, crtc: crtc::Handle, slot: Slot) {
        let udev = self.udev();
        if !udev.session.is_active() {
            return;
        }
        let Some(surface) = udev.surfaces.get(&crtc) else {
            return;
        };
        if surface.awaiting_vblank {
            return;
        }
        let output = surface.output.clone();

        let started = monotonic_now();
        self.release_commits_timed_for(&output, slot.vblank);
        self.before_frame();
        let queued = self.draw(crtc, &output);
        let took = monotonic_now().saturating_sub(started);
        self.after_frame(&output);
        if let CursorImageStatus::Surface(surface) = &self.cursor_status {
            send_frames_surface_tree(
                surface,
                &output,
                self.start_time.elapsed(),
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }

        let (queued, failed) = match queued {
            Ok(queued) => (queued, false),
            Err(error) => {
                self.recover_from(error);
                (false, true)
            }
        };
        if let Some(surface) = self.udev().surfaces.get_mut(&crtc) {
            surface.awaiting_vblank = queued;
            surface.pacer.drew(slot, started, took, queued);
            let pacing = surface.pacing();
            self.frame_log.record(|| {
                Record::Draw(Draw {
                    screen: output.name(),
                    started,
                    took,
                    queued,
                    plan: Some(Plan {
                        start: slot.start,
                        vblank: slot.vblank,
                        pacing,
                    }),
                })
            });
        }
        // The commits this frame let through go into the next one, which has to be drawn even
        // if this one had nothing new in it, as does one for a commit whose time is coming.
        let released = self.apply_released_commits();
        let more = failed || released || self.held.due_soon(Some(&output));
        // With no frame on its way, no vblank is coming to set up the next draw. Until
        // something asks for one, nothing needs drawing, unless something is moving by itself
        // or this draw went wrong and has to be tried again.
        if !queued && (more || self.animating(&output)) {
            self.schedule_repaint(crtc);
        }
    }

    /// Renders and queues a frame, and returns whether there was anything new to show.
    fn draw(&mut self, crtc: crtc::Handle, output: &Output) -> Result<bool, SwapBuffersError> {
        let scale = output.current_scale().fractional_scale();
        let time = self.start_time.elapsed();
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let pointer_location = pointer.current_location();
        let geometry = self.space.output_geometry(output);
        let cursor_image = self.cursor_image();
        // Only captures that show the cursor on a window need to know.
        let pointed_window = self
            .capture
            .has_work(&self.space, output)
            .then(|| self.window_contents_under(pointer_location))
            .flatten();
        let marks = self.marks();

        let Backend::Session(udev) = &mut self.backend else {
            unreachable!("only the session backend draws this way");
        };
        let Udev {
            renderer, surfaces, ..
        } = udev.as_mut();
        let Some(surface) = surfaces.get_mut(&crtc) else {
            return Ok(false);
        };

        // The capture border goes over everything, and the scene comes last, so that captures
        // can take it on its own.
        let mut elements = self
            .capture
            .border_elements(&self.space, output, scale, Instant::now());
        if let Some(geometry) =
            geometry.filter(|geometry| geometry.to_f64().contains(pointer_location))
        {
            elements.extend(self.painters.cursor.elements(
                renderer,
                &cursor_image,
                pointer_location - geometry.loc.to_f64(),
                scale,
                time,
            ));
        }
        let scene_start = elements.len();
        elements.extend(scene_elements(
            renderer,
            &self.space,
            output,
            &mut self.painters,
            &marks,
            scale,
        ));

        let frame = surface
            .scanout
            .render_frame(renderer, &elements, BACKGROUND, FRAME_FLAGS)
            .map_err(|error| match error {
                RenderFrameError::PrepareFrame(error) => error.into(),
                RenderFrameError::RenderFrame(DamageError::Rendering(error)) => error.into(),
                RenderFrameError::RenderFrame(error) => {
                    SwapBuffersError::TemporaryFailure(error.to_string().into())
                }
            })?;
        let has_damage = !frame.is_empty;

        // Surfaces whose changes didn't make it into a frame keep their feedback for the next.
        let feedback =
            has_damage.then(|| take_presentation_feedback(&self.space, output, &frame.states));
        // After the feedback is taken, which is what settles the screen each surface goes by.
        self.held.frame_drawn(output, &frame.states);
        if let Some(feedback) = feedback {
            surface.scanout.queue_frame(feedback)?;
        }

        if self.capture.has_work(&self.space, output) {
            let mut pointer = capture::Pointer {
                cursor: &mut self.painters.cursor,
                status: &cursor_image,
                location: pointer_location,
                window: pointed_window,
                time,
            };
            self.capture.serve(
                renderer,
                &self.space,
                output,
                &elements[scene_start..],
                &mut pointer,
            );
        }
        Ok(has_damage)
    }

    fn recover_from(&mut self, error: SwapBuffersError) {
        match error {
            SwapBuffersError::AlreadySwapped => {}
            SwapBuffersError::TemporaryFailure(error) => {
                tracing::warn!(%error, "failed to show a frame");
            }
            SwapBuffersError::ContextLost(error) => {
                if matches!(error.downcast_ref(), Some(DrmError::TestFailed(_))) {
                    tracing::warn!(%error, "the screens rejected a frame, resetting them");
                    if let Err(error) = self.udev().outputs.device_mut().reset_state() {
                        tracing::error!(%error, "failed to reset the DRM device");
                        self.loop_signal.stop();
                    }
                } else {
                    tracing::error!(%error, "lost the GPU");
                    self.loop_signal.stop();
                }
            }
        }
    }
}

/// Tells the clients whose surfaces were in a frame that it's now on screen. DRM's timestamp is
/// when the flip happened, from the hardware, so it's what clients should time their next frames
/// from. Without one, now is the best there is.
fn present(
    feedback: &mut OutputPresentationFeedback,
    output: &Output,
    metadata: Option<DrmEventMetadata>,
) {
    let (time, sequence, mut flags) = match metadata {
        Some(DrmEventMetadata {
            time: DrmEventTime::Monotonic(time),
            sequence,
        }) => (
            time,
            sequence as u64,
            wp_presentation_feedback::Kind::HwClock | wp_presentation_feedback::Kind::HwCompletion,
        ),
        _ => (monotonic_now(), 0, wp_presentation_feedback::Kind::empty()),
    };
    // Flips always wait for vblank.
    flags |= wp_presentation_feedback::Kind::Vsync;
    feedback.presented::<_, Monotonic>(
        time,
        Refresh::fixed(frame_duration(output)),
        sequence,
        flags,
    );
}

/// The name clients know a screen by, like `eDP-1`.
fn connector_name(connector: &connector::Info) -> String {
    format!(
        "{}-{}",
        connector.interface().as_str(),
        connector.interface_id()
    )
}

/// The mode a screen asks to be driven at, or failing that the first it offers.
fn preferred_mode(connector: &connector::Info) -> Option<drm::control::Mode> {
    let modes = connector.modes();
    modes
        .iter()
        .find(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED))
        .or(modes.first())
        .copied()
}

/// The scale that `CUSTCO_SCALE` asks for, which applies to every screen.
fn configured_scale() -> Option<i32> {
    std::env::var("CUSTCO_SCALE")
        .ok()?
        .parse()
        .ok()
        .filter(|&scale| scale >= 1)
}

/// Works out a scale from how many pixels a screen packs in. Projectors and the like report no
/// size, or a meaningless one, and those get drawn as they come.
fn guess_scale(width_pixels: i32, width_mm: u32) -> i32 {
    if width_mm == 0 {
        return 1;
    }
    let dpi = width_pixels as f64 * 25.4 / width_mm as f64;
    if dpi >= HIDPI_THRESHOLD {
        2
    } else {
        1
    }
}

fn frame_duration(output: &Output) -> Duration {
    output
        .current_mode()
        .map_or(FALLBACK_FRAME, refresh_duration)
}

/// How long each frame lasts in `mode`.
fn refresh_duration(mode: Mode) -> Duration {
    if mode.refresh > 0 {
        Duration::from_secs_f64(1_000.0 / mode.refresh as f64)
    } else {
        FALLBACK_FRAME
    }
}

fn monotonic_now() -> Duration {
    Clock::<Monotonic>::new().now().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dense_laptop_panels_get_doubled() {
        assert_eq!(guess_scale(2880, 290), 2);
    }

    #[test]
    fn ordinary_screens_stay_as_they_are() {
        assert_eq!(guess_scale(1920, 530), 1);
        assert_eq!(guess_scale(3840, 600), 1);
    }

    #[test]
    fn screens_that_report_no_size_stay_as_they_are() {
        assert_eq!(guess_scale(3840, 0), 1);
    }
}
