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
            VrrSupport,
        },
        egl::{EGLContext, EGLDisplay},
        input::{InputEvent, Switch, SwitchState, SwitchToggleEvent},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{damage::Error as DamageError, gles::GlesRenderer},
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{all_gpus, primary_gpu, UdevBackend, UdevEvent},
        SwapBuffersError,
    },
    desktop::{layer_map_for_output, utils::OutputPresentationFeedback},
    input::keyboard::LedState,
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
    utils::{DeviceFd, Monotonic},
    wayland::{
        drm_syncobj::{supports_syncobj_eventfd, DrmSyncobjState},
        presentation::Refresh,
    },
};
use smithay_drm_extras::drm_scanner::DrmScanner;

use super::{
    connectors::{Monitor, Report},
    monotonic_now,
    pacing::{Pacer, Slot},
    settle::Settling,
    Backend, Element, FrameTarget, RenderedFrame, BACKGROUND,
};
use crate::{
    backend::frame_log::{Pacing, Plan, Record, Screen, Vblank},
    config::{Config, DeviceId, Vrr},
    protocols::globals,
    state::State,
    sys::accel,
    sys::lid::{self, is_built_in},
    sys::power_key,
    wm::{fullscreen, layouts, screen_memory},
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

/// Why a draw is being set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Wake {
    /// Something on the screen may have changed.
    Asked,
    /// The draw before found nothing new, and something there is due to change by itself.
    Tick,
}

/// A connected screen.
struct Surface {
    output: Output,
    global: GlobalId,
    scanout: Scanout,
    connector: connector::Handle,
    mode: drm::control::Mode,
    /// A frame is on its way to the screen, and the vblank event will say when it's there.
    awaiting_vblank: bool,
    /// The next draw, when one is set up, and why it was.
    repaint_timer: Option<(RegistrationToken, Wake)>,
    /// When to draw, worked out from when vblanks come and how long drawing takes.
    pacer: Pacer,
    /// Whether the screen can run at a variable refresh rate, as found when it was lit.
    vrr_support: VrrSupport,
    /// Whether frames go to the screen with VRR on.
    vrr: bool,
    /// Whether the kernel turned down switching VRR on, or off, when last asked. It isn't
    /// asked the same thing again until something changes that could change its answer.
    vrr_refused: Option<bool>,
}

impl Surface {
    /// What the screen's pacer has learned, for a program watching frames.
    fn pacing(&self) -> Pacing {
        Pacing {
            spare: self.pacer.spare(),
            draw_peak: self.pacer.draw_peak(),
            vrr: self.vrr,
        }
    }

    /// Switches VRR on or off for the screen, if `wanted` isn't how it is already and the
    /// screen can do it. Returns whether anything changed. The kernel takes the change along
    /// with the next frame, so one has to follow.
    ///
    /// A screen that has to blank for a moment to switch only does that for `vrr "on"`, which
    /// switches it once. For `vrr "on-demand"` it would blank each time a window went
    /// fullscreen, so there it stays off.
    fn set_vrr(&mut self, wanted: bool, setting: Vrr) -> bool {
        let on = wanted
            && match self.vrr_support {
                VrrSupport::Supported => true,
                VrrSupport::RequiresModeset => setting == Vrr::On,
                VrrSupport::NotSupported => false,
            };
        if on == self.vrr || self.vrr_refused == Some(on) {
            return false;
        }

        let name = self.output.name();
        let setting = setting.name();
        let switched = self
            .scanout
            .with_compositor(|compositor| compositor.use_vrr(on));
        if let Err(error) = switched {
            // The screen carries on as it was, and so does everything that goes by that.
            self.vrr_refused = Some(on);
            if on {
                tracing::warn!(
                    name, setting, %error,
                    "the kernel turned down VRR for a screen, which stays at a fixed refresh rate"
                );
            } else {
                tracing::warn!(
                    name, setting, %error,
                    "the kernel turned down switching VRR off for a screen, which stays on it"
                );
            }
            return false;
        }

        self.vrr = on;
        self.vrr_refused = None;
        self.pacer.set_vrr(on);
        // A frame with nothing new in it isn't sent to the screen, and the kernel only hears
        // of the change with a frame. Forgetting what's in the buffers makes the next draw a
        // whole one, so that it goes out whatever is on screen.
        self.scanout
            .with_compositor(|compositor| compositor.reset_buffer_ages());
        if on {
            tracing::info!(name, setting, "VRR turned on for a screen");
        } else {
            tracing::info!(name, setting, "VRR turned off for a screen");
        }
        true
    }

    /// Says in the log when the config file's VRR setting does nothing for the screen.
    fn log_unmet_vrr(&self, setting: Vrr) {
        let name = self.output.name();
        match (setting, self.vrr_support) {
            (Vrr::Off, _) | (_, VrrSupport::Supported) | (Vrr::On, VrrSupport::RequiresModeset) => {
            }
            (_, VrrSupport::NotSupported) => tracing::info!(
                name,
                setting = setting.name(),
                "the config file asks for VRR, which this screen can't do"
            ),
            (Vrr::OnDemand, VrrSupport::RequiresModeset) => tracing::info!(
                name,
                "this screen blanks for a moment to switch VRR, so `vrr \"on-demand\"` leaves \
                 it off. `vrr \"on\"` switches it on once and leaves it on"
            ),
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
                    let keyboard = self.keyboard();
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
        // The config file may have changed its mind about VRR in the meantime.
        self.apply_vrr_to_screens();
        self.udev().queue_redraw();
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
        self.udev().queue_redraw();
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

        let vrr_support = vrr_support(&scanout, connector.handle(), &name);
        tracing::info!(
            name,
            monitor,
            size = ?mode.size,
            scale,
            vrr = vrr_support_word(vrr_support),
            "screen turned on"
        );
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
                vrr_support,
                vrr: false,
                vrr_refused: None,
            },
        );
        self.apply_vrr(crtc);
        self.udev().schedule_repaint(crtc, Wake::Asked);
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
        // The new mode keeps VRR as it was. What the kernel turned down in the old mode it
        // may take in this one.
        surface.vrr_refused = None;
        self.apply_vrr(crtc);
    }

    /// Brings whether `crtc`'s screen runs at a variable refresh rate into line with the
    /// config file, saying so in the log when the setting does nothing for the screen, and
    /// sees that a frame follows to carry a change. For when a screen is lit, changes mode or
    /// the setting changes. `vrr "on-demand"` is also kept up with before each draw.
    fn apply_vrr(&mut self, crtc: crtc::Handle) {
        let setting = self.config.vrr;
        if let Some(surface) = self.udev().surfaces.get(&crtc) {
            surface.log_unmet_vrr(setting);
        }
        if self.sync_vrr(crtc) {
            self.udev().schedule_repaint(crtc, Wake::Asked);
        }
    }

    /// Switches VRR on or off for `crtc`'s screen where the config file, and for
    /// `vrr "on-demand"` what's on the screen, say it should be the other way. Returns
    /// whether it switched.
    fn sync_vrr(&mut self, crtc: crtc::Handle) -> bool {
        let setting = self.config.vrr;
        let udev = self.udev();
        // The kernel takes nothing from a session in the background. Resuming catches up.
        if !udev.session.is_active() {
            return false;
        }
        let Some(surface) = udev.surfaces.get(&crtc) else {
            return false;
        };
        let output = surface.output.clone();
        let occupied = setting == Vrr::OnDemand && self.shows_full_screen_window(&output);
        self.udev()
            .surfaces
            .get_mut(&crtc)
            .is_some_and(|surface| surface.set_vrr(setting.wants(occupied), setting))
    }

    /// Whether a fullscreen window or a full screen view is on `output` now, which is when
    /// `vrr "on-demand"` has VRR on there. One in a layout that isn't up doesn't count.
    fn shows_full_screen_window(&self, output: &Output) -> bool {
        self.space.elements().any(|window| {
            fullscreen::output_of(window).as_ref() == Some(output)
                || (layouts::is_view_window(window)
                    && self.output_of_window(window) == Some(output))
        })
    }

    /// Brings every screen's VRR into line with the config file, for when the setting changes.
    pub(super) fn apply_vrr_to_screens(&mut self) {
        let crtcs: Vec<_> = self.udev().surfaces.keys().copied().collect();
        for crtc in crtcs {
            // A new setting is worth asking the kernel again for.
            if let Some(surface) = self.udev().surfaces.get_mut(&crtc) {
                surface.vrr_refused = None;
            }
            self.apply_vrr(crtc);
        }
    }

    /// Dropping the screen's DRM output turns its CRTC off, which is what tells logind that a
    /// screen is no longer lit.
    fn turn_off_screen(&mut self, crtc: crtc::Handle, reason: &str) {
        let udev = self.udev();
        let Some(surface) = udev.surfaces.remove(&crtc) else {
            return;
        };
        if let Some((timer, _)) = surface.repaint_timer {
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
        let seen = self.frame_log.is_on().then(monotonic_now);
        let Some(surface) = self.udev().surfaces.get_mut(&crtc) else {
            return;
        };
        surface.awaiting_vblank = false;
        match surface.scanout.frame_submitted() {
            Ok(Some(mut feedback)) => {
                present(&mut feedback, &surface.output, metadata, surface.vrr);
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
        self.udev().schedule_repaint(crtc, Wake::Asked);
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
        // Whatever puts a fullscreen window or a full screen view on a screen, or takes it
        // off, changes what's drawn there, so looking before each draw catches them all. A
        // switch makes this draw a whole one, which is the frame that carries it.
        if self.config.vrr == Vrr::OnDemand {
            self.sync_vrr(crtc);
        }
        self.render_output_frame(&output, FrameTarget::Session { crtc, slot });
    }
}

impl Udev {
    pub(super) fn queue_redraw(&mut self) {
        let crtcs: Vec<_> = self.surfaces.keys().copied().collect();
        for crtc in crtcs {
            self.schedule_repaint(crtc, Wake::Asked);
        }
    }

    /// Sets up the next draw for `crtc`, at the time its pacer says, unless one is already set
    /// up or a frame is still on its way, whose vblank will set one up.
    ///
    /// With VRR on, a draw that was only set up for time passing makes way for one that's
    /// asked for, which can be a good deal sooner: the screen takes a frame as soon as there
    /// is one. Without VRR the two would be for the same vblank.
    pub(super) fn schedule_repaint(&mut self, crtc: crtc::Handle, wake: Wake) {
        let Some(surface) = self.surfaces.get_mut(&crtc) else {
            return;
        };
        if surface.awaiting_vblank {
            return;
        }
        if let Some((timer, set_up_for)) = surface.repaint_timer {
            let sooner = surface.pacer.vrr() && set_up_for == Wake::Tick && wake == Wake::Asked;
            if !sooner {
                return;
            }
            self.handle.remove(timer);
            surface.repaint_timer = None;
        }

        let now = monotonic_now();
        let slot = match wake {
            Wake::Asked => surface.pacer.slot(now),
            Wake::Tick => surface.pacer.tick(now),
        };
        let delay = slot.start.saturating_sub(now);
        let timer = self
            .handle
            .insert_source(Timer::from_duration(delay), move |_, _, state| {
                if let Some(surface) = state.udev().surfaces.get_mut(&crtc) {
                    surface.repaint_timer = None;
                }
                state.repaint(crtc, slot);
                TimeoutAction::Drop
            });
        match timer {
            Ok(timer) => surface.repaint_timer = Some((timer, wake)),
            Err(error) => tracing::error!(%error, "failed to schedule a repaint"),
        }
    }

    /// Renders `elements` onto `crtc`'s DRM output with damage tracking.
    pub(super) fn render_frame(
        &mut self,
        crtc: crtc::Handle,
        elements: &[Element],
    ) -> Result<Option<RenderedFrame>, SwapBuffersError> {
        let Some(surface) = self.surfaces.get_mut(&crtc) else {
            return Ok(None);
        };
        let frame = surface
            .scanout
            .render_frame(&mut self.renderer, elements, BACKGROUND, FRAME_FLAGS)
            .map_err(|error| match error {
                RenderFrameError::PrepareFrame(error) => error.into(),
                RenderFrameError::RenderFrame(DamageError::Rendering(error)) => error.into(),
                RenderFrameError::RenderFrame(error) => {
                    SwapBuffersError::TemporaryFailure(error.to_string().into())
                }
            })?;
        Ok(Some(RenderedFrame {
            states: frame.states,
            has_damage: !frame.is_empty,
        }))
    }

    /// Submits the rendered frame for `crtc` to DRM scanout.
    pub(super) fn submit_frame(
        &mut self,
        crtc: crtc::Handle,
        feedback: OutputPresentationFeedback,
    ) -> Result<(), SwapBuffersError> {
        let Some(surface) = self.surfaces.get_mut(&crtc) else {
            return Ok(());
        };
        surface.scanout.queue_frame(feedback)?;
        Ok(())
    }

    /// Whether the draw of `crtc`'s screen that started at `started` lets the clients on it
    /// draw their next frame, `queued` being whether it put a frame on its way. With VRR on
    /// not every draw does, and when one doesn't, another has to follow that will.
    pub(super) fn lets_clients_draw(
        &mut self,
        crtc: crtc::Handle,
        started: Duration,
        queued: bool,
    ) -> bool {
        self.surfaces
            .get_mut(&crtc)
            .is_none_or(|surface| surface.pacer.lets_clients_draw(started, queued))
    }

    /// Updates pacing and vblank state after a draw on `crtc`, returning the frame-log plan
    /// if the surface is still present.
    pub(super) fn finish_frame(
        &mut self,
        crtc: crtc::Handle,
        slot: Slot,
        started: Duration,
        took: Duration,
        queued: bool,
    ) -> Option<Option<Plan>> {
        let surface = self.surfaces.get_mut(&crtc)?;
        surface.awaiting_vblank = queued;
        surface.pacer.drew(slot, started, took, queued);
        let pacing = surface.pacing();
        Some(Some(Plan {
            start: slot.start,
            vblank: slot.vblank,
            pacing,
        }))
    }

    /// Recovers from a DRM render/submit error. Returns `true` when the compositor must stop.
    pub(super) fn recover_from(&mut self, error: SwapBuffersError) -> bool {
        match error {
            SwapBuffersError::AlreadySwapped => false,
            SwapBuffersError::TemporaryFailure(error) => {
                tracing::warn!(%error, "failed to show a frame");
                false
            }
            SwapBuffersError::ContextLost(error) => {
                if matches!(error.downcast_ref(), Some(DrmError::TestFailed(_))) {
                    tracing::warn!(%error, "the screens rejected a frame, resetting them");
                    if let Err(error) = self.outputs.device_mut().reset_state() {
                        tracing::error!(%error, "failed to reset the DRM device");
                        return true;
                    }
                    false
                } else {
                    tracing::error!(%error, "lost the GPU");
                    true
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
    vrr: bool,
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
        presented_refresh(frame_duration(output), vrr),
        sequence,
        flags,
    );
}

/// What clients are told about how often a screen refreshes, `frame` being how long a frame
/// lasts in its mode. With VRR on that's only the least a frame lasts, and saying so keeps
/// clients from counting on the next frame coming exactly that long after this one.
fn presented_refresh(frame: Duration, vrr: bool) -> Refresh {
    if vrr {
        Refresh::variable(frame)
    } else {
        Refresh::fixed(frame)
    }
}

/// What `scanout`'s screen can do about VRR, going by its connector and its CRTC. Not being
/// able to find out counts as not being able to do it.
fn vrr_support(scanout: &Scanout, connector: connector::Handle, name: &str) -> VrrSupport {
    scanout
        .with_compositor(|compositor| compositor.vrr_supported(connector))
        .unwrap_or_else(|error| {
            tracing::warn!(name, %error, "couldn't find out whether a screen can do VRR");
            VrrSupport::NotSupported
        })
}

/// How the log puts what a screen can do about VRR.
fn vrr_support_word(support: VrrSupport) -> &'static str {
    match support {
        VrrSupport::Supported => "supported",
        VrrSupport::RequiresModeset => "supported, with a modeset to switch it",
        VrrSupport::NotSupported => "not supported",
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clients_hear_of_a_variable_refresh_only_with_vrr_on() {
        let frame = Duration::from_nanos(8_333_333);
        assert_eq!(presented_refresh(frame, false), Refresh::Fixed(frame));
        // The least a frame lasts, which is the fastest the screen refreshes.
        assert_eq!(presented_refresh(frame, true), Refresh::Variable(frame));
    }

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
