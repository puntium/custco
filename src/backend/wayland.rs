//! custco as a window inside the Wayland compositor it was run from.
//!
//! This talks to the host directly with wayland-client: an `xdg_toplevel` to draw into through
//! EGL, and the host's seat for input. Going straight to Wayland, rather than through a
//! cross-platform windowing library, means everything the host says reaches custco, in the order
//! it said it: which way its scrolling goes, when the fingers lift, its touchpad gestures, and
//! its scale.

mod input;

use std::{
    ffi::c_void,
    sync::Arc,
    time::{Duration, Instant},
};

use calloop_wayland_source::WaylandSource;
use smithay::{
    backend::{
        egl::{
            context::{GlAttributes, PixelFormatRequirements},
            display::EGLDisplayHandle,
            ffi,
            native::{EGLNativeDisplay, EGLNativeSurface, EGLPlatform},
            wrap_egl_call_ptr, EGLContext, EGLDisplay, EGLError, EGLSurface,
        },
        renderer::{damage::OutputDamageTracker, gles::GlesRenderer, Bind},
    },
    desktop::{layer_map_for_output, utils::OutputPresentationFeedback},
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        calloop::{
            timer::{TimeoutAction, Timer},
            EventLoop, LoopHandle, RegistrationToken,
        },
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback,
        wayland_server::Display,
    },
    utils::{Clock, Logical, Monotonic, Physical, Size, Transform},
    wayland::presentation::Refresh,
};
use wayland_client::{
    delegate_noop,
    globals::{registry_queue_init, GlobalList, GlobalListContents},
    protocol::{
        wl_callback::{self, WlCallback},
        wl_compositor::WlCompositor,
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
        wl_surface::{self, WlSurface},
    },
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
};
use wayland_egl::WlEglSurface;
use wayland_protocols::{
    wp::{
        fractional_scale::v1::client::{
            wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
            wp_fractional_scale_v1::{self, WpFractionalScaleV1},
        },
        keyboard_shortcuts_inhibit::zv1::client::{
            zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
            zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
        },
        viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
    },
    xdg::{
        decoration::zv1::client::{
            zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
            zxdg_toplevel_decoration_v1::{self, ZxdgToplevelDecorationV1},
        },
        shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        },
    },
};

use super::{monotonic_now, scene_elements, take_presentation_feedback, Backend, BACKGROUND};
use crate::{
    capture,
    config::Config,
    frame_log::{Draw, Record, Screen},
    state::State,
};

const REFRESH_MILLIHERTZ: i32 = 60_000;
/// How long a frame lasts at that rate.
const FRAME: Duration = Duration::from_micros(16_667);
/// The window's size until the host says otherwise.
const DEFAULT_SIZE: (i32, i32) = (1280, 800);
/// The first `wl_compositor` version whose surfaces say what scale to draw at.
const PREFERRED_SCALE_VERSION: u32 = 6;

/// custco's window in the host, and what it draws with.
pub struct Nested {
    renderer: GlesRenderer,
    egl_surface: EGLSurface,
    /// The size `egl_surface` was last given, in pixels.
    egl_size: Option<Size<i32, Physical>>,
    _egl_display: EGLDisplay,
    damage_tracker: OutputDamageTracker,
    output: Output,

    surface: WlSurface,
    _xdg_surface: XdgSurface,
    _toplevel: XdgToplevel,
    _decoration: Option<ZxdgToplevelDecorationV1>,
    _inhibitor: Option<ZwpKeyboardShortcutsInhibitorV1>,
    /// Set when the host scales fractionally, which the window then does through a viewport.
    fractional: Option<(WpFractionalScaleV1, WpViewport)>,

    /// The window's size, in the host's logical pixels.
    size: Size<i32, Logical>,
    /// The host's latest word on the window's size, waiting for its configure to finish.
    pending_size: Option<Size<i32, Logical>>,
    scale: Scaling,
    /// Whether the host has configured the window yet. Nothing is drawn before.
    configured: bool,
    /// Whether a frame has gone to the host that it hasn't said it's done with.
    frame_pending: bool,
    /// The presentation feedback for that frame, answered when the host says it's done.
    presentation: Option<OutputPresentationFeedback>,
    /// The next draw, while one is set up.
    redraw_timer: Option<RegistrationToken>,
    /// The earliest the next draw can start, on the monotonic clock. A draw that sent the host
    /// nothing has no frame of the host's to wait for, so the one after it waits out a frame
    /// of custco's own instead, rather than follow straight on.
    next_draw: Duration,
    handle: LoopHandle<'static, State>,

    seat: input::Seat,
    qh: QueueHandle<State>,
    connection: Connection,
}

/// What the host has said about the scale to draw at.
#[derive(Default)]
struct Scaling {
    /// From `wp_fractional_scale_v1`, which overrules the others.
    fractional: Option<f64>,
    /// From `wl_surface.preferred_buffer_scale`, which overrules guessing from the outputs.
    preferred: Option<i32>,
    /// The host's outputs.
    outputs: Vec<HostOutput>,
    /// The outputs the window is on.
    entered: Vec<WlOutput>,
}

impl Scaling {
    fn get(&self) -> f64 {
        if let Some(scale) = self.fractional {
            return scale;
        }
        if let Some(scale) = self.preferred {
            return scale.into();
        }
        let on = |output: &WlOutput| self.entered.contains(output);
        let scale = self
            .outputs
            .iter()
            .filter(|output| on(&output.output))
            .map(|output| output.scale)
            .max();
        scale.unwrap_or(1).into()
    }

    /// The scale to give `wl_surface.set_buffer_scale` and cursors, which has to be whole.
    fn integer(&self) -> i32 {
        self.get().ceil() as i32
    }
}

/// One of the host's outputs.
struct HostOutput {
    /// The output's global name in the host's registry.
    name: u32,
    output: WlOutput,
    scale: i32,
}

impl HostOutput {
    fn bind(registry: &WlRegistry, qh: &QueueHandle<State>, name: u32, version: u32) -> Self {
        // Version 2 is the first to say the output's scale.
        let output = registry.bind(name, version.min(2), qh, ());
        Self {
            name,
            output,
            scale: 1,
        }
    }
}

impl Nested {
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
    }

    /// The size to draw at, in pixels.
    fn physical_size(&self) -> Size<i32, Physical> {
        self.size
            .to_f64()
            .to_physical(self.scale.get())
            .to_i32_round()
    }

    /// Tells custco's output about the window's size and scale.
    fn update_output(&self) {
        let mode = Mode {
            size: self.physical_size(),
            refresh: REFRESH_MILLIHERTZ,
        };
        self.output.change_current_state(
            Some(mode),
            None,
            Some(Scale::Fractional(self.scale.get())),
            None,
        );
        self.output.set_preferred(mode);
        layer_map_for_output(&self.output).arrange();
    }

    /// The window, as a program that starts watching frames is told about it.
    pub fn watched_screens(&self) -> Vec<Screen> {
        vec![Screen {
            name: self.output.name(),
            refresh: FRAME,
            pacing: None,
        }]
    }
}

/// The nested backend, out of `state`.
fn nested(state: &mut State) -> &mut Nested {
    match &mut state.backend {
        Backend::Nested(nested) => nested,
        Backend::Session(_) => unreachable!("only the nested backend talks to a host"),
    }
}

/// Starts custco as a window inside the compositor it was run from.
pub fn start(
    event_loop: &mut EventLoop<'static, State>,
    display: Display<State>,
    config: Config,
) -> Result<State, Box<dyn std::error::Error>> {
    let connection = Connection::connect_to_env()
        .map_err(|error| format!("couldn't connect to the host compositor: {error}"))?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let qh = queue.handle();

    let compositor: WlCompositor = globals.bind(&qh, 1..=PREFERRED_SCALE_VERSION, ())?;
    let wm_base: XdgWmBase = globals.bind(&qh, 1..=6, ())?;
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title("custco".into());
    toplevel.set_app_id("custco".into());

    let decoration = match globals.bind::<ZxdgDecorationManagerV1, _, _>(&qh, 1..=1, ()) {
        Ok(manager) => {
            let decoration = manager.get_toplevel_decoration(&toplevel, &qh, ());
            decoration.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
            Some(decoration)
        }
        Err(_) => None,
    };
    let fractional = fractional_scale(&globals, &qh, &surface);

    // The scale comes from the outputs the window is on, when the host has no better way to say.
    let outputs = globals.contents().with_list(|list| {
        list.iter()
            .filter(|global| global.interface == WlOutput::interface().name)
            .map(|global| HostOutput::bind(globals.registry(), &qh, global.name, global.version))
            .collect()
    });

    let seat: Option<WlSeat> = globals.bind(&qh, 1..=input::SEAT_VERSION, ()).ok();
    if seat.is_none() {
        tracing::warn!("the host has no seat, so there's no input");
    }
    let inhibitor = seat
        .as_ref()
        .and_then(|seat| inhibit_shortcuts(&globals, &qh, &surface, seat));
    let seat = input::Seat::new(&globals, &qh, &compositor, seat);
    surface.commit();

    let size = Size::from(DEFAULT_SIZE);
    let (egl_display, egl_surface, renderer) = egl(&connection, &surface, size.to_physical(1))?;

    let output = Output::new(
        "nested".to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "custco".into(),
            model: "nested".into(),
        },
    );
    let mode = Mode {
        size: size.to_physical(1),
        refresh: REFRESH_MILLIHERTZ,
    };
    // EGL window surfaces are upside down relative to the output.
    output.change_current_state(
        Some(mode),
        Some(Transform::Flipped180),
        Some(Scale::Fractional(1.0)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);

    let nested = Nested {
        renderer,
        egl_surface,
        egl_size: None,
        _egl_display: egl_display,
        damage_tracker: OutputDamageTracker::from_output(&output),
        output: output.clone(),
        surface,
        _xdg_surface: xdg_surface,
        _toplevel: toplevel,
        _decoration: decoration,
        _inhibitor: inhibitor,
        fractional,
        size,
        pending_size: None,
        scale: Scaling {
            outputs,
            ..Default::default()
        },
        configured: false,
        frame_pending: false,
        presentation: None,
        redraw_timer: None,
        next_draw: Duration::ZERO,
        handle: event_loop.handle(),
        seat,
        qh,
        connection: connection.clone(),
    };

    let mut state = State::new(
        event_loop,
        display,
        Backend::Nested(Box::new(nested)),
        config,
    );
    output.create_global::<State>(&state.display_handle);
    state.space.map_output(&output, (0, 0));

    // Wait for the first configure, which sets up the first draw.
    queue.roundtrip(&mut state)?;
    WaylandSource::new(connection, queue)
        .insert(event_loop.handle())
        .map_err(|error| error.error)?;

    Ok(state)
}

/// Sets up EGL and the GLES renderer on `surface`.
fn egl(
    connection: &Connection,
    surface: &WlSurface,
    size: Size<i32, Physical>,
) -> Result<(EGLDisplay, EGLSurface, GlesRenderer), Box<dyn std::error::Error>> {
    let host_display = HostDisplay(connection.backend().display_ptr().cast());
    // SAFETY: the connection, and the wl_display under it, outlive the EGL display. `Nested`
    // holds a clone of the connection, dropped after the display.
    let display = unsafe { EGLDisplay::new(host_display)? };
    let attributes = GlAttributes {
        version: (3, 0),
        profile: None,
        debug: cfg!(debug_assertions),
        // Frames are paced by the host's frame callbacks, not by blocking in the swap.
        vsync: false,
    };
    let context =
        EGLContext::new_with_config(&display, attributes, PixelFormatRequirements::_10_bit())
            .or_else(|_| {
                EGLContext::new_with_config(&display, attributes, PixelFormatRequirements::_8_bit())
            })?;

    let window = WlEglSurface::new(surface.id(), size.w, size.h)?;
    let pixel_format = context
        .pixel_format()
        .ok_or("the EGL context has no pixel format")?;
    // SAFETY: the config is the context's own, and the window is a live wl_egl_window.
    let egl_surface = unsafe {
        EGLSurface::new(
            &display,
            pixel_format,
            context.config_id(),
            HostWindow(window),
        )?
    };
    let _ = context.unbind();
    // SAFETY: the context isn't current on any other thread.
    let renderer = unsafe { GlesRenderer::new(context)? };
    Ok((display, egl_surface, renderer))
}

/// The host's `wl_display`, for EGL to draw through.
struct HostDisplay(*mut c_void);

// SAFETY: libwayland-client's display is thread-safe, and EGL only passes the pointer on.
unsafe impl Send for HostDisplay {}

impl EGLNativeDisplay for HostDisplay {
    fn supported_platforms(&self) -> Vec<EGLPlatform<'_>> {
        let none = vec![ffi::egl::NONE as ffi::EGLint];
        vec![
            EGLPlatform::new(
                ffi::egl::PLATFORM_WAYLAND_KHR,
                "PLATFORM_WAYLAND_KHR",
                self.0,
                none.clone(),
                &["EGL_KHR_platform_wayland"],
            ),
            EGLPlatform::new(
                ffi::egl::PLATFORM_WAYLAND_EXT,
                "PLATFORM_WAYLAND_EXT",
                self.0,
                none,
                &["EGL_EXT_platform_wayland"],
            ),
        ]
    }
}

/// The window, as EGL draws into it.
struct HostWindow(WlEglSurface);

const WINDOW_SURFACE_ATTRIBUTES: [ffi::EGLint; 3] = [
    ffi::egl::RENDER_BUFFER as ffi::EGLint,
    ffi::egl::BACK_BUFFER as ffi::EGLint,
    ffi::egl::NONE as ffi::EGLint,
];

// SAFETY: the window is a live wl_egl_window for as long as this exists.
unsafe impl EGLNativeSurface for HostWindow {
    unsafe fn create(
        &self,
        display: &Arc<EGLDisplayHandle>,
        config_id: ffi::egl::types::EGLConfig,
    ) -> Result<*const c_void, EGLError> {
        wrap_egl_call_ptr(|| unsafe {
            ffi::egl::CreatePlatformWindowSurfaceEXT(
                display.handle,
                config_id,
                self.0.ptr() as *mut _,
                WINDOW_SURFACE_ATTRIBUTES.as_ptr(),
            )
        })
    }

    fn resize(&self, width: i32, height: i32, dx: i32, dy: i32) -> bool {
        self.0.resize(width, height, dx, dy);
        true
    }

    fn identifier(&self) -> Option<String> {
        Some("custco/nested".into())
    }
}

/// Asks the host to say what fractional scale to draw at, if it can, along with the viewport
/// that scales the window's pixels down to its size.
fn fractional_scale(
    globals: &GlobalList,
    qh: &QueueHandle<State>,
    surface: &WlSurface,
) -> Option<(WpFractionalScaleV1, WpViewport)> {
    let manager: WpFractionalScaleManagerV1 = globals.bind(qh, 1..=1, ()).ok()?;
    let viewporter: WpViewporter = globals.bind(qh, 1..=1, ()).ok()?;
    Some((
        manager.get_fractional_scale(surface, qh, ()),
        viewporter.get_viewport(surface, qh, ()),
    ))
}

/// Asks the host to inhibit its shortcuts while `surface` has keyboard focus, if it can, so
/// that they go to custco instead.
fn inhibit_shortcuts(
    globals: &GlobalList,
    qh: &QueueHandle<State>,
    surface: &WlSurface,
    seat: &WlSeat,
) -> Option<ZwpKeyboardShortcutsInhibitorV1> {
    let Ok(manager) = globals.bind::<ZwpKeyboardShortcutsInhibitManagerV1, _, _>(qh, 1..=1, ())
    else {
        tracing::info!(
            "not inhibiting the host's keyboard shortcuts: the host doesn't support the protocol"
        );
        return None;
    };
    tracing::info!("asking the host to inhibit its keyboard shortcuts");
    Some(manager.inhibit_shortcuts(surface, seat, qh, ()))
}

/// Sets up the next draw, unless one is already set up or a frame is still with the host,
/// which sets one up when it says it's done with it. This is what `schedule_repaint` is to the
/// root compositor, with the host's frame callbacks standing where the vblanks do.
pub(super) fn schedule_redraw(state: &mut State) {
    let nested = nested(state);
    if !nested.configured || nested.redraw_timer.is_some() || nested.frame_pending {
        return;
    }
    let delay = nested.next_draw.saturating_sub(monotonic_now());
    let timer = nested
        .handle
        .insert_source(Timer::from_duration(delay), |_, _, state| {
            self::nested(state).redraw_timer = None;
            redraw(state);
            TimeoutAction::Drop
        });
    match timer {
        Ok(timer) => nested.redraw_timer = Some(timer),
        Err(error) => tracing::error!(%error, "failed to schedule a redraw"),
    }
}

/// Draws a frame, and sends it to the host if there's anything new in it.
fn redraw(state: &mut State) {
    let nested = nested(state);
    if !nested.configured || nested.frame_pending {
        return;
    }
    // The host doesn't say when a frame will reach its screen. The one after the last is as
    // good a guess as any.
    let output = nested.output.clone();
    let started = monotonic_now();
    let shown_at = started + FRAME;
    state.release_commits_timed_for(&output, shown_at);
    state.before_frame();
    let sent = draw(state, &output);
    state.after_frame(&output);

    let queued = sent == Some(true);
    let nested = self::nested(state);
    nested.frame_pending = queued;
    nested.next_draw = if queued { started } else { started + FRAME };
    // The commits this frame let through go into the next one, which has to be drawn even if
    // this one had nothing new in it, as does one for a commit whose time is coming.
    let released = state.apply_released_commits();
    state.frame_log.record(|| {
        Record::Draw(Draw {
            screen: output.name(),
            started,
            took: monotonic_now().saturating_sub(started),
            queued,
            plan: None,
        })
    });
    let more = sent.is_none() || released || state.held.due_soon(Some(&output));
    // With no frame gone to the host, it won't be saying it's done with one, which is what
    // sets up the next draw. Until something asks for one, nothing needs drawing, unless
    // something is moving by itself or this draw went wrong and has to be tried again.
    if !queued && (more || state.animating(&output)) {
        schedule_redraw(state);
    }
}

/// Renders a frame, and sends it to the host unless it came out the same as the last one.
/// Returns whether it was sent, or `None` when drawing went wrong.
fn draw(state: &mut State, output: &Output) -> Option<bool> {
    let cursor = state.cursor_image();
    let pointer = state.pointer().current_location();
    // Only captures that show the cursor on a window need to know.
    let pointed_window = state
        .capture
        .has_work(&state.space, output)
        .then(|| state.window_contents_under(pointer))
        .flatten();
    let marks = state.marks();

    let Backend::Nested(nested) = &mut state.backend else {
        unreachable!("only the nested backend draws this way");
    };
    let scale = nested.scale.get();
    nested.seat.show_cursor(
        &nested.connection,
        &cursor,
        state.painters.cursor.look(),
        nested.scale.integer(),
    );

    // The surface has to be resized before it's bound, or the old size's buffer gets latched.
    let size = nested.physical_size();
    if nested.egl_size != Some(size) {
        nested.egl_surface.resize(size.w, size.h, 0, 0);
        nested.egl_size = Some(size);
    }
    let age = buffer_age(nested);
    // The capture border goes over everything, and the scene comes last, so that captures can
    // take it on its own.
    let mut elements =
        state
            .capture
            .border_elements(&state.space, &nested.output, scale, Instant::now());
    let scene_start = elements.len();
    let has_damage = {
        let mut framebuffer = match nested.renderer.bind(&mut nested.egl_surface) {
            Ok(framebuffer) => framebuffer,
            Err(error) => {
                tracing::error!(?error, "failed to bind the framebuffer");
                return None;
            }
        };
        elements.extend(scene_elements(
            &mut nested.renderer,
            &state.space,
            &nested.output,
            &mut state.painters,
            &marks,
            scale,
        ));
        match nested.damage_tracker.render_output(
            &mut nested.renderer,
            &mut framebuffer,
            age,
            &elements,
            BACKGROUND,
        ) {
            Ok(result) => {
                let has_damage = result.damage.is_some();
                // Surfaces whose changes didn't make it into a frame keep their feedback for
                // the next.
                if has_damage {
                    nested.presentation = Some(take_presentation_feedback(
                        &state.space,
                        &nested.output,
                        &result.states,
                    ));
                }
                // After the feedback is taken, which is what settles the screen each surface
                // goes by.
                state.held.frame_drawn(&nested.output, &result.states);
                has_damage
            }
            Err(error) => {
                tracing::error!(?error, "failed to render the output");
                return None;
            }
        }
    };

    let mut sent = Some(has_damage);
    if has_damage {
        // The swap commits the surface, so everything else for this frame goes before it.
        match &nested.fractional {
            Some((_, viewport)) => viewport.set_destination(nested.size.w, nested.size.h),
            None if nested.surface.version() >= 3 => {
                nested.surface.set_buffer_scale(nested.scale.integer());
            }
            None => {}
        }
        nested.surface.frame(&nested.qh, ());
        if let Err(error) = nested.egl_surface.swap_buffers(None) {
            tracing::error!(%error, "failed to submit the frame");
            sent = None;
        }
    }

    if state.capture.has_work(&state.space, output) {
        // The host draws the cursor on screen, but captures that want it get custco's.
        let mut pointer = capture::Pointer {
            cursor: &mut state.painters.cursor,
            status: &cursor,
            location: pointer,
            window: pointed_window,
            time: state.start_time.elapsed(),
        };
        state.capture.serve(
            &mut nested.renderer,
            &state.space,
            output,
            &elements[scene_start..],
            &mut pointer,
        );
    }
    sent
}

/// How many frames ago the buffer about to be drawn into was last drawn, which says how much
/// of it is stale, or 0 when there's no telling, and all of it has to be drawn. The damage
/// tracker only finds a frame to have nothing new in it when it's told an age, so this is also
/// what lets a custco with nothing going on stop drawing.
fn buffer_age(nested: &Nested) -> usize {
    // EGL only tells the age of the surface that's being drawn to.
    // SAFETY: the context is only ever current on this thread.
    let current = unsafe {
        nested
            .renderer
            .egl_context()
            .make_current_with_surface(&nested.egl_surface)
    };
    let age = current.ok().and_then(|()| nested.egl_surface.buffer_age());
    age.map_or(0, |age| age.max(0) as usize)
}

/// Picks up a change of size or scale.
fn rescale(state: &mut State) {
    state.remember_window_places();
    nested(state).update_output();
    // Windows have a different amount of room now.
    state.arrange_outputs();
    schedule_redraw(state);
}

impl Dispatch<XdgWmBase, ()> for State {
    fn event(
        _: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for State {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            // Zero means the host leaves the size to custco.
            xdg_toplevel::Event::Configure { width, height, .. } if width > 0 && height > 0 => {
                nested(state).pending_size = Some((width, height).into());
            }
            xdg_toplevel::Event::Close => state.loop_signal.stop(),
            _ => {}
        }
    }
}

impl Dispatch<XdgSurface, ()> for State {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let xdg_surface::Event::Configure { serial } = event else {
            return;
        };
        xdg_surface.ack_configure(serial);
        let nested = nested(state);
        let first = !nested.configured;
        nested.configured = true;
        let resized = nested
            .pending_size
            .take()
            .filter(|size| *size != nested.size);
        if let Some(size) = resized {
            nested.size = size;
        }
        if first || resized.is_some() {
            rescale(state);
        } else if nested.egl_size.is_some() {
            // Nothing to draw differently, but the host only takes the configure as
            // acknowledged with a commit, and there may be no frame coming to bring one.
            // Before the first frame there is, and it has to be what the window's first buffer
            // comes with.
            nested.surface.commit();
        }
    }
}

impl Dispatch<ZxdgToplevelDecorationV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure {
            mode: WEnum::Value(zxdg_toplevel_decoration_v1::Mode::ClientSide),
        } = event
        {
            tracing::info!("the host doesn't decorate custco's window, so it has no title bar");
        }
    }
}

impl Dispatch<WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            let nested = nested(state);
            nested.frame_pending = false;
            // The host doesn't say exactly when the frame reached its screen, or how fast that
            // screen goes, so this is only roughly when it was shown.
            if let Some(mut feedback) = nested.presentation.take() {
                feedback.presented::<_, Monotonic>(
                    Clock::<Monotonic>::new().now(),
                    Refresh::Unknown,
                    0,
                    wp_presentation_feedback::Kind::empty(),
                );
            }
            // Whatever changed for that frame may well still be changing, so another follows
            // it. Things stop once a frame comes out with nothing new in it.
            schedule_redraw(state);
        }
    }
}

impl Dispatch<WlSurface, ()> for State {
    fn event(
        state: &mut Self,
        surface: &WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let nested = nested(state);
        // Cursor surfaces are told the same, but only the window's own matters.
        if *surface != nested.surface {
            return;
        }
        let before = nested.scale.get();
        let scale = &mut nested.scale;
        match event {
            wl_surface::Event::Enter { output } => scale.entered.push(output),
            wl_surface::Event::Leave { output } => scale.entered.retain(|on| *on != output),
            wl_surface::Event::PreferredBufferScale { factor } => scale.preferred = Some(factor),
            _ => {}
        }
        if nested.scale.get() != before {
            rescale(state);
        }
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            let scale = f64::from(scale) / 120.0;
            let nested = nested(state);
            if nested.scale.fractional != Some(scale) {
                nested.scale.fractional = Some(scale);
                rescale(state);
            }
        }
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        output: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let wl_output::Event::Scale { factor } = event else {
            return;
        };
        let nested = nested(state);
        let before = nested.scale.get();
        let scale = &mut nested.scale;
        if let Some(entry) = scale.outputs.iter_mut().find(|o| o.output == *output) {
            entry.scale = factor;
        }
        if nested.scale.get() != before {
            rescale(state);
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let nested = nested(state);
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == WlOutput::interface().name => {
                let output = HostOutput::bind(registry, qh, name, version);
                nested.scale.outputs.push(output);
            }
            wl_registry::Event::GlobalRemove { name } => {
                let before = nested.scale.get();
                let scale = &mut nested.scale;
                let Some(index) = scale.outputs.iter().position(|o| o.name == name) else {
                    return;
                };
                let gone = scale.outputs.remove(index).output;
                scale.entered.retain(|output| *output != gone);
                if gone.version() >= 3 {
                    gone.release();
                }
                if nested.scale.get() != before {
                    rescale(state);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for State {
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

delegate_noop!(State: WlCompositor);
delegate_noop!(State: ZxdgDecorationManagerV1);
delegate_noop!(State: WpFractionalScaleManagerV1);
delegate_noop!(State: WpViewporter);
delegate_noop!(State: WpViewport);
delegate_noop!(State: ZwpKeyboardShortcutsInhibitManagerV1);
