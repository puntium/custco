mod connectors;
pub mod frame_log;
mod pacing;
mod settle;
pub mod udev;
pub mod wayland;

use std::{
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        renderer::{
            element::{
                default_primary_scanout_output_compare, memory::MemoryRenderBufferRenderElement,
                solid::SolidColorRenderElement, surface::WaylandSurfaceRenderElement,
                texture::TextureRenderElement, utils::RescaleRenderElement, AsRenderElements,
                RenderElementStates,
            },
            gles::{GlesRenderer, GlesTexture},
        },
        SwapBuffersError,
    },
    desktop::{
        layer_map_for_output,
        utils::{
            send_frames_surface_tree, surface_presentation_feedback_flags_from_states,
            surface_primary_scanout_output, update_surface_primary_scanout_output,
            OutputPresentationFeedback,
        },
        Space, Window,
    },
    input::{keyboard::LedState, pointer::CursorImageStatus},
    output::Output,
    reexports::{
        calloop::channel::Sender,
        drm::control::crtc,
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{protocol::wl_surface::WlSurface, Resource},
    },
    render_elements,
    utils::{Clock, Monotonic, Physical, Point, Transform},
    wayland::{
        compositor::{send_surface_state, SurfaceData},
        fractional_scale::with_fractional_scale,
    },
};

pub use crate::ui::scene::elements as scene_elements;
use crate::{
    capture,
    config::{Config, CursorConfig, Vrr},
    state::State,
    ui::bar::BarPainter,
    ui::cursor::Cursor,
    ui::fade::{self, FadeProgram, Faded},
    ui::icons::{IconCache, LoadedIcon},
    ui::notices::NoticePainter,
    ui::overlay::OverlayPainters,
    ui::paint::TextPainter,
    ui::titlebar::TitlebarPainter,
    ui::zoom::Zoomed,
    wm::transition,
};

pub(crate) const BACKGROUND: [f32; 4] = [0.1, 0.1, 0.12, 1.0];

render_elements! {
    pub Element<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    /// A window stretched over the place it's passing through.
    Stretched=RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    /// What a window looked like before a transition, fading out over its new contents.
    Snapshot=TextureRenderElement<GlesTexture>,
    Memory=MemoryRenderBufferRenderElement<GlesRenderer>,
    Solid=SolidColorRenderElement,
    Faded=Faded<Element>,
    /// Part of a window that's zooming into place as it appears.
    Zoomed=Zoomed<Element>,
    /// What's behind a surface that asks for it, blurred.
    Backdrop=crate::ui::blur::Backdrop,
    /// A soft drop shadow behind a window on the desktop.
    Shadow=crate::ui::shadow::ShadowElement,
}

/// What draws custco's own graphics, and the shaders they need.
pub struct Painters {
    /// The fonts, and text laid out in them, which the rest of these draw with.
    pub text: TextPainter,
    /// Shared async app-icon cache used by the task bar and the overlays.
    pub icons: IconCache,
    pub titlebar: TitlebarPainter,
    pub notices: NoticePainter,
    pub overlays: OverlayPainters,
    pub bar: BarPainter,
    pub fade: FadeProgram,
    pub blur: crate::ui::blur::BlurPainter,
    pub shadow: crate::ui::shadow::ShadowProgram,
    pub cursor: Cursor,
}

impl Painters {
    /// Loads the fonts and the cursors the config file asks for, and compiles the shaders.
    pub fn new(
        renderer: &mut GlesRenderer,
        cursor: &CursorConfig,
        icons_loaded: Sender<LoadedIcon>,
    ) -> Self {
        Self {
            text: TextPainter::new(),
            icons: IconCache::new(icons_loaded),
            titlebar: TitlebarPainter::default(),
            notices: NoticePainter::default(),
            overlays: OverlayPainters::new(),
            bar: BarPainter::new(),
            fade: FadeProgram::compile(renderer).expect("the fade shader compiles"),
            blur: crate::ui::blur::BlurPainter::compile(renderer)
                .expect("the blur shaders compile"),
            shadow: crate::ui::shadow::ShadowProgram::compile(renderer)
                .expect("the shadow shader compiles"),
            cursor: Cursor::new(crate::ui::cursor::Look::new(cursor)),
        }
    }
}

/// What custco draws on and takes input from.
pub enum Backend {
    /// A window inside another compositor.
    Nested(Box<wayland::Nested>),
    /// The screens and input devices themselves, as the root compositor of a session.
    Session(Box<udev::Udev>),
}

impl Backend {
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        match self {
            Self::Nested(nested) => nested.renderer(),
            Self::Session(udev) => udev.renderer(),
        }
    }

    /// Whether custco is the root compositor of a session, rather than nested in another one.
    pub fn is_session(&self) -> bool {
        matches!(self, Self::Session(_))
    }

    pub fn change_vt(&mut self, vt: i32) {
        if let Self::Session(udev) = self {
            udev.change_vt(vt);
        }
    }

    pub fn update_leds(&mut self, leds: LedState) {
        if let Self::Session(udev) = self {
            udev.update_leds(leds);
        }
    }

    /// Applies new touchpad and pointer settings to the devices there are now. Nested, the
    /// host owns the devices, so all that's left is to say which settings do nothing.
    pub fn apply_pointer_settings(&mut self, config: &Config) {
        match self {
            Self::Session(udev) => udev.apply_pointer_settings(config),
            Self::Nested(_) => {
                if config.sets_accel() {
                    tracing::warn!(
                        "the config file sets pointer acceleration, which only works with \
                         custco as the root compositor. Nested, the host's settings apply"
                    );
                }
                if config.sets_device_scroll_factor() {
                    tracing::warn!(
                        "the config file sets scroll factors for devices, which only work with \
                         custco as the root compositor. Nested, custco can't tell the host's \
                         devices apart"
                    );
                }
            }
        }
    }
}

/// What a backend's render step hands back for the shared frame pipeline to finish.
pub(super) struct RenderedFrame {
    pub(super) states: RenderElementStates,
    pub(super) has_damage: bool,
}

/// Which backend and screen a frame is being drawn for.
#[derive(Clone, Copy)]
pub(super) enum FrameTarget {
    Session {
        crtc: crtc::Handle,
        slot: pacing::Slot,
    },
    Nested,
}

enum FrameError {
    Session(SwapBuffersError),
    Nested,
}

impl State {
    /// Asks for every screen to be drawn again, because something on it may have changed.
    /// Screens are drawn only when asked, nested as well as as the root compositor, so
    /// whatever changes what's on screen has to call this, or be something `animating` knows
    /// of.
    pub fn queue_redraw(&mut self) {
        match &mut self.backend {
            Backend::Session(udev) => udev.queue_redraw(),
            Backend::Nested(nested) => nested.schedule_redraw(),
        }
    }

    /// Brings each screen's VRR into line with the config file. Nested, how the host's screens
    /// refresh is up to the host, so all that's left is to say the setting does nothing.
    pub fn apply_vrr_setting(&mut self) {
        match &self.backend {
            Backend::Session(_) => self.apply_vrr_to_screens(),
            Backend::Nested(_) => {
                if self.config.vrr != Vrr::Off {
                    tracing::warn!(
                        "the config file turns VRR on, which only works with custco as the \
                         root compositor. Nested, the host decides how its screens refresh"
                    );
                }
            }
        }
    }

    /// Orchestrates one frame for `output`: releases timed commits, runs pre-frame updates,
    /// builds the capture border, cursor and scene elements, delegates surface rendering and
    /// submission to the active backend, serves screen captures, sends frame callbacks,
    /// records frame-log metrics, applies newly released commits, and reschedules if needed.
    pub(super) fn render_output_frame(&mut self, output: &Output, target: FrameTarget) {
        let started = monotonic_now();
        let shown_at = match target {
            FrameTarget::Session { slot, .. } => slot.vblank,
            FrameTarget::Nested => started + wayland::FRAME,
        };
        self.release_commits_timed_for(output, shown_at);
        self.before_frame();

        let scale = output.current_scale().fractional_scale();
        let time = self.start_time.elapsed();
        let pointer_location = self.pointer().current_location();
        let geometry = self.space.output_geometry(output);
        let cursor_image = self.cursor_image();
        // Only captures that show the cursor on a window need to know.
        let pointed_window = self
            .capture
            .has_work(&self.space, output)
            .then(|| self.window_contents_under(pointer_location))
            .flatten();
        let marks = self.marks();

        // The capture border goes over everything, and the scene comes last, so that captures
        // can take it on its own.
        let mut elements = self
            .capture
            .border_elements(&self.space, output, scale, Instant::now());
        match &mut self.backend {
            Backend::Session(udev) => {
                if let Some(geometry) =
                    geometry.filter(|geometry| geometry.to_f64().contains(pointer_location))
                {
                    elements.extend(self.painters.cursor.elements(
                        udev.renderer(),
                        &cursor_image,
                        pointer_location - geometry.loc.to_f64(),
                        scale,
                        time,
                    ));
                }
            }
            Backend::Nested(nested) => {
                nested.show_cursor(&cursor_image, self.painters.cursor.look());
            }
        }
        let scene_start = elements.len();
        elements.extend(scene_elements(
            self.backend.renderer(),
            &self.space,
            output,
            &mut self.painters,
            &marks,
            scale,
        ));

        let rendered = match (&mut self.backend, target) {
            (Backend::Session(udev), FrameTarget::Session { crtc, .. }) => udev
                .render_frame(crtc, &elements)
                .map_err(FrameError::Session),
            (Backend::Nested(nested), FrameTarget::Nested) => nested
                .render_frame(&elements)
                .map(Some)
                .map_err(|()| FrameError::Nested),
            _ => unreachable!("frame target matches the active backend"),
        };

        let submitted = match rendered {
            Ok(Some(frame)) => {
                // Surfaces whose changes didn't make it into a frame keep their feedback for
                // the next. A frame with nothing new in it isn't sent to the screen at all,
                // which is also what lets a screen with VRR on refresh as slowly as it can
                // while nothing changes.
                let feedback = frame
                    .has_damage
                    .then(|| take_presentation_feedback(&self.space, output, &frame.states));
                // After the feedback is taken, which is what settles the screen each surface
                // goes by.
                self.held.frame_drawn(output, &frame.states);

                let queued = match feedback {
                    Some(feedback) => match (&mut self.backend, target) {
                        (Backend::Session(udev), FrameTarget::Session { crtc, .. }) => udev
                            .submit_frame(crtc, feedback)
                            .map(|()| true)
                            .map_err(FrameError::Session),
                        (Backend::Nested(nested), FrameTarget::Nested) => nested
                            .submit_frame(feedback)
                            .map(|()| true)
                            .map_err(|()| FrameError::Nested),
                        _ => unreachable!("frame target matches the active backend"),
                    },
                    None => Ok(false),
                };

                if matches!(queued, Ok(_) | Err(FrameError::Nested))
                    && self.capture.has_work(&self.space, output)
                {
                    let mut pointer = capture::Pointer {
                        cursor: &mut self.painters.cursor,
                        status: &cursor_image,
                        location: pointer_location,
                        window: pointed_window,
                        time,
                    };
                    self.capture.serve(
                        self.backend.renderer(),
                        &self.space,
                        output,
                        &elements[scene_start..],
                        &mut pointer,
                    );
                }
                queued
            }
            Ok(None) => Ok(false),
            Err(error) => Err(error),
        };

        let took = monotonic_now().saturating_sub(started);
        // With VRR on, draws that find nothing new can come closer together than frames can,
        // and clients are let draw their next frame only as often as frames can come.
        let lets_clients_draw = match (&mut self.backend, target) {
            (Backend::Session(udev), FrameTarget::Session { crtc, .. }) => {
                udev.lets_clients_draw(crtc, started, matches!(submitted, Ok(true)))
            }
            _ => true,
        };
        self.after_frame(output, lets_clients_draw);

        let (queued, failed) = match submitted {
            Ok(queued) => (queued, false),
            Err(FrameError::Session(error)) => {
                if let Backend::Session(udev) = &mut self.backend {
                    if udev.recover_from(error) {
                        self.loop_signal.stop();
                    }
                }
                (false, true)
            }
            Err(FrameError::Nested) => (false, true),
        };

        let log_plan = match (&mut self.backend, target) {
            (Backend::Session(udev), FrameTarget::Session { crtc, slot }) => {
                udev.finish_frame(crtc, slot, started, took, queued)
            }
            (Backend::Nested(nested), FrameTarget::Nested) => {
                nested.finish_frame(started, queued);
                Some(None)
            }
            _ => unreachable!("frame target matches the active backend"),
        };
        if let Some(plan) = log_plan {
            self.frame_log.record(|| {
                frame_log::Record::Draw(frame_log::Draw {
                    screen: output.name(),
                    started,
                    took,
                    queued,
                    plan,
                })
            });
        }

        // The commits this frame let through go into the next one, which has to be drawn even
        // if this one had nothing new in it, as does one for a commit whose time is coming,
        // and one to let the clients draw that this one left waiting.
        let released = self.apply_released_commits();
        let more = failed || released || !lets_clients_draw || self.held.due_soon(Some(output));
        // With no frame on its way, nothing will come back to set up the next draw. Until
        // something asks for one, nothing needs drawing, unless something is moving by itself
        // or this draw went wrong and has to be tried again.
        if !queued && (more || self.animating(output)) {
            match (&mut self.backend, target) {
                (Backend::Session(udev), FrameTarget::Session { crtc, .. }) => {
                    udev.schedule_repaint(crtc, udev::Wake::Tick);
                }
                (Backend::Nested(nested), FrameTarget::Nested) => {
                    nested.schedule_redraw();
                }
                _ => unreachable!("frame target matches the active backend"),
            }
        }
    }

    /// Starts telling the program at the other end of `watcher` what happens to each frame,
    /// until it hangs up.
    pub fn watch_frames(&mut self, watcher: UnixStream) {
        let screens = match &self.backend {
            Backend::Nested(nested) => nested.watched_screens(),
            Backend::Session(udev) => udev.watched_screens(),
        };
        let greeting = frame_log::greeting(self.backend.is_session(), monotonic_now(), &screens);
        self.frame_log.add(watcher, &greeting);
    }

    /// Whether something on `output` changes over time by itself, so that it has to be drawn
    /// every frame even when nothing comes in. This includes things that change all at once
    /// after a while, like a notice going away, as well as animations.
    fn animating(&mut self, output: &Output) -> bool {
        let now = Instant::now();
        let cursor = self.cursor_image();
        let scale = output.current_scale().fractional_scale();
        self.config_notice.is_some()
            || self.quit_requested.is_some()
            || self.resizing.ended.is_some()
            || self.overlays_moving()
            || self.resizing.handles_moving
            || self
                .scroll
                .as_ref()
                .is_some_and(|scroll| !scroll.is_over(now))
            || self.capture.is_capturing(&self.space, output, now)
            || self
                .space
                .elements()
                .any(|window| fade::is_fading(window, now) || transition::is_running(window))
            || self.layouts_animating(now)
            || self.painters.bar.is_moving(now)
            || self.painters.cursor.is_animated(&cursor, scale)
    }

    /// Call before drawing any output.
    fn before_frame(&mut self) {
        self.tick_overlays(Instant::now());
        self.layouts_tick(Instant::now());
        self.refresh_layer_focus();
        self.refresh_idle_inhibitors();
        self.refresh_transitions();
        self.update_resize_handles();
        self.capture.refresh(&self.space);

        if let CursorImageStatus::Surface(surface) = &self.cursor_status {
            if !surface.is_alive() {
                self.cursor_status = CursorImageStatus::default_named();
            }
        }
        self.drop_dead_drag_icon();
    }

    /// Call after drawing `output`, to let the clients on it draw their next frame, unless
    /// `lets_clients_draw` says this draw leaves that to a later one, and to tidy up.
    fn after_frame(&mut self, output: &Output, lets_clients_draw: bool) {
        for window in self.space.elements() {
            // A window that isn't on any output yet still has to draw its first frame.
            let outputs = self.space.outputs_for_element(window);
            if !outputs.is_empty() && !outputs.contains(output) {
                continue;
            }
            if lets_clients_draw {
                window.send_frame(
                    output,
                    self.start_time.elapsed(),
                    Some(Duration::ZERO),
                    |_, _| Some(output.clone()),
                );
            }
            // A window on two screens draws for the sharper one.
            let scale = outputs
                .iter()
                .chain([output])
                .map(|output| output.current_scale().fractional_scale())
                .fold(1.0, f64::max);
            window.with_surfaces(|surface, states| send_scale(surface, states, scale));
        }
        let scale = output.current_scale().fractional_scale();
        for layer in layer_map_for_output(output).layers() {
            layer.with_surfaces(|surface, states| send_scale(surface, states, scale));
            if lets_clients_draw {
                layer.send_frame(
                    output,
                    self.start_time.elapsed(),
                    Some(Duration::ZERO),
                    |_, _| Some(output.clone()),
                );
            }
        }

        if let Some(icon) = self.drag_icon_surface().filter(|_| lets_clients_draw) {
            send_frames_surface_tree(
                icon,
                output,
                self.start_time.elapsed(),
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
        if let CursorImageStatus::Surface(surface) = &self.cursor_status {
            if lets_clients_draw {
                send_frames_surface_tree(
                    surface,
                    output,
                    self.start_time.elapsed(),
                    Some(Duration::ZERO),
                    |_, _| Some(output.clone()),
                );
            }
        }

        self.space.refresh();
        layer_map_for_output(output).cleanup();
        self.popups.cleanup();
    }
}

/// `window`'s surfaces and popups as things to draw, with the corner of its geometry's
/// coordinates at `origin`.
pub(crate) fn window_surfaces(
    renderer: &mut GlesRenderer,
    window: &Window,
    origin: Point<i32, Physical>,
    scale: f64,
    alpha: f32,
) -> Vec<WaylandSurfaceRenderElement<GlesRenderer>> {
    AsRenderElements::<GlesRenderer>::render_elements(window, renderer, origin, scale.into(), alpha)
}

/// The time now on the monotonic clock, which vblanks, frame records and presentation times
/// all go by.
pub(crate) fn monotonic_now() -> Duration {
    Clock::<Monotonic>::new().now().into()
}

/// Tells a surface's client the scale to draw it at, if that's news to it. Without this a
/// client has to work the scale out from the screens its surface is on, and Qt 6.12 gets that
/// wrong when a screen's scale changes under a surface it already has: it draws at the new
/// scale while still calling its buffers the old one, so the surface comes out the wrong size.
/// custco never asks clients to turn their buffers, whichever way up the screen is.
///
/// The scale goes out two ways. `wl_surface.preferred_buffer_scale` carries it rounded up to a
/// whole number, and `wp_fractional_scale_v1` carries it as it is. Chrome only listens to the
/// second, and with neither it goes by the screens it knows of, which is 1 whenever there are
/// none, as there are for a moment when the only lit screen is unplugged.
pub(crate) fn send_scale(surface: &WlSurface, states: &SurfaceData, scale: f64) {
    send_surface_state(surface, states, scale.ceil() as i32, Transform::Normal);
    with_fractional_scale(states, |fractional| fractional.set_preferred_scale(scale));
}

/// Takes the presentation feedback that clients asked for from the surfaces drawn into a frame
/// for `output`, to be answered once that frame is on screen. `states` is what the frame was
/// drawn from, which also decides which output a surface on several reports its feedback for.
pub fn take_presentation_feedback(
    space: &Space<Window>,
    output: &Output,
    states: &RenderElementStates,
) -> OutputPresentationFeedback {
    let mut feedback = OutputPresentationFeedback::new(output);
    let note_output = |surface: &WlSurface, data: &SurfaceData| {
        update_surface_primary_scanout_output(
            surface,
            output,
            data,
            states,
            default_primary_scanout_output_compare,
        );
    };
    let flags = |surface: &WlSurface, _: &SurfaceData| {
        surface_presentation_feedback_flags_from_states(surface, states)
    };

    for window in space.elements() {
        window.with_surfaces(note_output);
        window.take_presentation_feedback(&mut feedback, surface_primary_scanout_output, flags);
    }
    for layer in layer_map_for_output(output).layers() {
        layer.with_surfaces(note_output);
        layer.take_presentation_feedback(&mut feedback, surface_primary_scanout_output, flags);
    }
    feedback
}

/// Keyboard focus isn't enough here, because a window's open menu takes it from the window.
pub(crate) fn is_activated(window: &Window) -> bool {
    window.toplevel().is_some_and(|toplevel| {
        toplevel.with_pending_state(|state| state.states.contains(xdg_toplevel::State::Activated))
    })
}
