pub mod connectors;
pub mod pacing;
pub mod settle;
pub mod udev;
pub mod wayland;

use std::{
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

use smithay::{
    backend::renderer::{
        element::{
            default_primary_scanout_output_compare, memory::MemoryRenderBufferRenderElement,
            solid::SolidColorRenderElement, surface::WaylandSurfaceRenderElement,
            texture::TextureRenderElement, utils::RescaleRenderElement, AsRenderElements,
            RenderElementStates,
        },
        gles::{GlesRenderer, GlesTexture},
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
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{protocol::wl_surface::WlSurface, Resource},
    },
    render_elements,
    utils::{Clock, Logical, Monotonic, Physical, Point, Rectangle, Scale, Transform},
    wayland::{
        compositor::{send_surface_state, SurfaceData},
        fractional_scale::with_fractional_scale,
        shell::wlr_layer::Layer,
    },
};

use crate::{
    bar::{BarPainter, BarView},
    config::Config,
    cursor::Cursor,
    drag_icon,
    fade::{self, FadeProgram, Faded},
    finder::{FinderPainter, FinderView},
    frame_log, fullscreen, handles,
    layers::BELOW_WINDOWS,
    layout_switcher::{LayoutSwitcherPainter, LayoutSwitcherView},
    reload::ConfigNotice,
    screenshot::{ScreenshotPainter, ScreenshotView},
    state::State,
    super_hover::{self, HoverButton, Zone},
    switcher::{SwitcherPainter, SwitcherView},
    titlebar::{self, ButtonLook, Look, TitleButton, TitlebarPainter},
    transition,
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
    /// What's behind a surface that asks for it, blurred.
    Backdrop=crate::blur::Backdrop,
}

/// What draws custco's own graphics, and the shaders they need.
pub struct Painters {
    pub titlebar: TitlebarPainter,
    pub switcher: SwitcherPainter,
    pub layout_switcher: LayoutSwitcherPainter,
    pub finder: FinderPainter,
    pub bar: BarPainter,
    pub screenshot: ScreenshotPainter,
    pub fade: FadeProgram,
    pub blur: crate::blur::BlurPainter,
    pub cursor: Cursor,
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

/// What custco shows about what's going on, besides the windows themselves.
pub struct Marks {
    /// The window that scrolling would move right now.
    scroll_movable: Option<Window>,
    /// The title bar button the pointer is doing something to, with its window.
    title_button: Option<(Window, TitleButton, ButtonLook)>,
    /// The window showing its buttons because Win is held over it, and the zone the pointer is
    /// in.
    super_hover: Option<(Window, Zone)>,
    /// Whether to show the prompt to press Ctrl+Alt+Backspace again to quit.
    quit_prompt: bool,
    /// The window to show the size of, because it's being resized or just was.
    showing_size: Option<Window>,
    /// What to say about the config file.
    config_notice: Option<ConfigNotice>,
    /// How faded each window is, leaving out the ones that aren't.
    fades: Vec<(Window, f32)>,
    /// The window switcher, while it's up.
    switcher: Option<SwitcherView>,
    /// The layout switcher, while it's up.
    layout_switcher: Option<LayoutSwitcherView>,
    /// The window finder, while it's up.
    finder: Option<FinderView>,
    /// What the task bar shows, while the desktop is up.
    bar: Option<BarView>,
    /// The overlay of a screenshot being set up.
    screenshot: Option<ScreenshotView>,
    /// How opaque each window is, leaving out the ones that fully are, which is all of them
    /// but the ones fading in as their layout comes up.
    opacities: Vec<(Window, f32)>,
    /// The windows fading out after their layout went, from bottom to top, with where each is
    /// drawn and how opaque.
    leaving: Vec<(Window, Point<i32, Logical>, f32)>,
    /// The picture of what's being dragged in a drag and drop, with where its top left goes.
    drag_icon: Option<(WlSurface, Point<f64, Logical>)>,
    /// When this frame is drawn, since custco started.
    time: Duration,
}

impl Marks {
    /// The same, but for the screenshot overlay, which is how a screenshot sees the screen.
    pub(crate) fn without_screenshot(mut self) -> Self {
        self.screenshot = None;
        self
    }
}

impl State {
    /// Asks for every screen to be drawn again, because something on it may have changed.
    /// Screens are drawn only when asked, nested as well as as the root compositor, so
    /// whatever changes what's on screen has to call this, or be something `animating` knows
    /// of.
    pub fn queue_redraw(&mut self) {
        match self.backend {
            Backend::Session(_) => self.queue_session_redraw(),
            Backend::Nested(_) => wayland::schedule_redraw(self),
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
            || self.resize_ended.is_some()
            || self.switcher.is_some()
            || self.is_cycling_layouts()
            || self.is_finding()
            || self.handles_moving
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

    /// What to show in the frame about to be drawn.
    pub(crate) fn marks(&mut self) -> Marks {
        Marks {
            scroll_movable: self.scroll_movable_window(),
            title_button: self.title_button_look(),
            super_hover: self.super_hover(),
            quit_prompt: self.quit_prompt_showing(),
            showing_size: self.window_showing_size(),
            config_notice: self.config_notice_showing(),
            fades: self.window_fades(Instant::now()),
            switcher: self.switcher_view(),
            layout_switcher: self.layout_switcher_view(Instant::now()),
            finder: self.finder_view(),
            bar: self.bar_view(),
            screenshot: self.screenshot_view(),
            opacities: self.window_opacities(Instant::now()),
            leaving: self.leaving_windows(Instant::now()),
            drag_icon: self.drag_icon_view(),
            time: self.start_time.elapsed(),
        }
    }

    /// Call before drawing any output.
    fn before_frame(&mut self) {
        self.switcher_tick(Instant::now());
        self.layouts_tick(Instant::now());
        self.finder_tick(Instant::now());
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

    /// Call after drawing `output`, to let the clients on it draw their next frame.
    fn after_frame(&mut self, output: &Output) {
        for window in self.space.elements() {
            // A window that isn't on any output yet still has to draw its first frame.
            let outputs = self.space.outputs_for_element(window);
            if !outputs.is_empty() && !outputs.contains(output) {
                continue;
            }
            window.send_frame(
                output,
                self.start_time.elapsed(),
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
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
            layer.send_frame(
                output,
                self.start_time.elapsed(),
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }

        if let Some(icon) = self.drag_icon_surface() {
            send_frames_surface_tree(
                icon,
                output,
                self.start_time.elapsed(),
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }

        self.space.refresh();
        layer_map_for_output(output).cleanup();
        self.popups.cleanup();
    }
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

/// Builds the scene front to back. Each title bar sits directly below its own window, so that
/// a window stacked above it covers both.
pub fn scene_elements(
    renderer: &mut GlesRenderer,
    space: &Space<Window>,
    output: &Output,
    painters: &mut Painters,
    marks: &Marks,
    scale: f64,
) -> Vec<Element> {
    let mut elements = Vec::new();
    let geometry = space.output_geometry(output);
    // The surfaces that want what's behind them blurred, which is seen to once the scene is
    // whole.
    let blurs = crate::blur::Requests::default();
    // What's being dragged goes with the pointer, over everything.
    if let Some((geometry, (icon, location))) = geometry.zip(marks.drag_icon.as_ref()) {
        let location = *location - geometry.loc.to_f64();
        elements.extend(drag_icon::elements(renderer, icon, location, scale));
    }
    // The screenshot overlay is in front of everything else: what marks out the region, then the
    // window being shown whole, which goes in further down, then the dimming.
    let mut raised_at = 0;
    if let Some((geometry, view)) = geometry.zip(marks.screenshot.as_ref()) {
        let Painters {
            titlebar,
            screenshot,
            ..
        } = &mut *painters;
        elements.extend(screenshot.box_elements(renderer, titlebar, view, output, geometry, scale));
        raised_at = elements.len();
        elements.extend(screenshot.dim_elements(view, output));
    }
    if let Some(geometry) = geometry.filter(|_| marks.quit_prompt) {
        match painters
            .titlebar
            .quit_prompt_element(renderer, geometry.size, scale)
        {
            Ok(element) => elements.push(element.into()),
            Err(error) => tracing::error!(?error, "failed to draw the quit prompt"),
        }
    }
    let sized = marks.showing_size.as_ref().and_then(|window| {
        let frame = titlebar::framed(window, space.element_geometry(window)?);
        // Where it is on this output, if it's on it at all.
        let origin = geometry.filter(|geometry| geometry.overlaps(frame))?.loc;
        Some(Rectangle::new(frame.loc - origin, frame.size))
    });
    if let Some(frame) = sized {
        match painters
            .titlebar
            .window_size_element(renderer, frame, None, scale)
        {
            Ok(element) => elements.push(element.into()),
            Err(error) => tracing::error!(?error, "failed to draw a window's size"),
        }
    }
    if let Some(notice) = &marks.config_notice {
        let area = layer_map_for_output(output).non_exclusive_zone();
        match painters
            .titlebar
            .config_notice_element(renderer, notice, area, scale)
        {
            Ok(element) => elements.push(element.into()),
            Err(error) => tracing::error!(?error, "failed to draw the config notice"),
        }
    }
    // The window finder is over everything but those: its cards on the screen it's on, and
    // the dimming behind them on every screen.
    match &marks.finder {
        Some(view) => {
            if view.output == *output {
                let Painters {
                    titlebar, finder, ..
                } = &mut *painters;
                elements.extend(finder.elements(renderer, titlebar, view, scale));
            }
            if let Some(geometry) = geometry {
                let size = geometry.size.to_physical_precise_round(scale);
                elements.push(painters.finder.dim_element(size));
            }
        }
        None => painters.finder.put_away(),
    }
    if let Some((geometry, view)) = geometry.zip(marks.switcher.as_ref()) {
        let Painters {
            titlebar, switcher, ..
        } = painters;
        match switcher.element(renderer, titlebar, view, geometry.size, scale) {
            Ok(element) => elements.push(element.into()),
            Err(error) => tracing::error!(?error, "failed to draw the window switcher"),
        }
    }
    match geometry.zip(marks.layout_switcher.as_ref()) {
        Some((geometry, view)) => {
            let Painters {
                titlebar,
                layout_switcher,
                ..
            } = &mut *painters;
            elements.extend(layout_switcher.elements(
                renderer,
                titlebar,
                view,
                geometry.size,
                scale,
            ));
        }
        None => painters.layout_switcher.put_away(),
    }
    elements.extend(layer_elements(
        renderer,
        output,
        &[Layer::Overlay],
        scale,
        &blurs,
    ));
    // Painted here, while the painters are free, to go in under the top layer.
    let bar = geometry.map_or_else(Vec::new, |geometry| {
        let Painters { titlebar, bar, .. } = &mut *painters;
        let Some(view) = &marks.bar else {
            return Vec::new();
        };
        bar.elements(
            renderer,
            titlebar,
            view,
            geometry.size,
            scale,
            Instant::now(),
        )
    });
    let origin = geometry.map_or_else(Point::default, |geometry| geometry.loc);
    let output_size = geometry.map(|geometry| geometry.size);
    let now = Instant::now();

    // Draws `window` at `location`, `alpha` opaque. That's where the space has it, fully
    // opaque, but for windows fading in and out as layouts come and go.
    let mut push_window = |elements: &mut Vec<Element>,
                           renderer: &mut GlesRenderer,
                           window: &Window,
                           location: Point<i32, Logical>,
                           alpha: f32| {
        let geometry = window.geometry();
        if geometry.size.w <= 0 || geometry.size.h <= 0 {
            return;
        }

        // Mid-transition, the window is drawn where it's passing through instead, stretched
        // to fit there.
        let shown = transition::shown_rect(window, now).map(|rect| {
            let rect = rect.to_i32_round::<i32>();
            let size = (rect.size.w.max(1), rect.size.h.max(1)).into();
            Rectangle::<i32, Logical>::new(rect.loc, size)
        });
        let shown = shown.unwrap_or(Rectangle::new(location, geometry.size));
        let location = shown.loc - origin;
        let stretch = Scale::from((
            f64::from(shown.size.w) / f64::from(geometry.size.w),
            f64::from(shown.size.h) / f64::from(geometry.size.h),
        ));

        // While the switcher is up, everything but the chosen window is faded, title bar
        // included.
        let fade = marks
            .fades
            .iter()
            .find(|(faded, _)| faded == window)
            .map_or(0.0, |(_, amount)| *amount);
        let faded = |element: Element| {
            if fade > 0.0 {
                Element::Faded(Faded::new(element, fade, &painters.fade, marks.time))
            } else {
                element
            }
        };

        // With Win held, the window under the pointer shows what the pointer can do to it from
        // where, over everything of its own.
        let hovered = marks.super_hover.as_ref();
        if let Some((_, zone)) = hovered.filter(|(hovered, _)| hovered == window && alpha >= 1.0) {
            // They're laid out over the window without its title bar.
            let frame = Rectangle::new(location, shown.size);
            let text = &mut painters.titlebar;
            // Its size goes over the buttons, title bar included, as a window rule would
            // give it.
            let whole = titlebar::framed(window, frame);
            let above = super_hover::size_place(frame);
            match text.window_size_element(renderer, whole, Some(above), scale) {
                Ok(element) => elements.push(element.into()),
                Err(error) => tracing::error!(?error, "failed to draw a window's size"),
            }
            for button in HoverButton::ALL {
                let hovered = *zone == Zone::Button(button);
                match super_hover::button_element(
                    renderer, text, window, frame, button, hovered, scale,
                ) {
                    Ok(element) => elements.push(element.into()),
                    Err(error) => tracing::error!(?error, ?button, "failed to draw a button"),
                }
            }
        }

        let corner: Point<i32, _> = location.to_physical_precise_round(scale);
        if let Some(snapshot) = transition::snapshot_element(window, corner, shown.size, now) {
            elements.push(faded(Element::from(snapshot)));
        }
        let surface_origin = corner - geometry.loc.to_physical_precise_round(scale);
        let surfaces = window_surfaces(renderer, window, surface_origin, scale, alpha);
        if shown.size == geometry.size {
            elements.extend(
                surfaces
                    .into_iter()
                    .map(|surface| faded(Element::from(surface))),
            );
        } else {
            elements.extend(surfaces.into_iter().map(|surface| {
                let stretched = RescaleRenderElement::from_element(surface, corner, stretch);
                faded(Element::from(stretched))
            }));
        }
        // A window that's faded or in mid-glide is see-through or stretched as it is, and
        // goes without its blur for the moment.
        if let Some(toplevel) = window
            .toplevel()
            .filter(|_| fade <= 0.0 && stretch == Scale::from(1.0))
        {
            blurs.note(
                toplevel.wl_surface(),
                elements.last(),
                surface_origin,
                scale,
                alpha,
            );
        }

        // Windows that draw their own title bars get none of custco's decorations, only the
        // resize targets around them.
        let decorated = titlebar::has_titlebar(window);
        let bar_height = if decorated {
            titlebar::TITLEBAR_HEIGHT
        } else {
            0
        };
        let bar_location = location - Point::from((0, bar_height));
        if decorated {
            let look = if marks.scroll_movable.as_ref() == Some(window) {
                Look::ScrollMovable
            } else if is_activated(window) {
                Look::Focused
            } else {
                Look::Unfocused
            };
            let button = match &marks.title_button {
                Some((pointed_at, button, look)) if pointed_at == window => Some((*button, *look)),
                _ => None,
            };
            match painters.titlebar.element(
                renderer,
                window,
                Rectangle::new(bar_location, (shown.size.w, bar_height).into()),
                look,
                button,
                scale,
                alpha,
            ) {
                Ok(element) => elements.push(faded(element.into())),
                Err(error) => tracing::error!(?error, "failed to draw a title bar"),
            }
        }

        let frame = Rectangle::new(
            bar_location,
            (shown.size.w, shown.size.h + bar_height).into(),
        );
        let frame_alpha = fade::outline_alpha(fade) * alpha;
        let outline = if decorated {
            titlebar::outline_elements(window, frame, scale, frame_alpha)
        } else {
            Vec::new()
        };
        // A window that's fading in or out isn't there to be resized.
        let handles = if alpha < 1.0 {
            Vec::new()
        } else {
            handles::elements(window, frame, scale)
        };
        elements.extend(handles.into_iter().chain(outline).map(Element::from));

        // Behind a fullscreen window, the whole output is black.
        if let Some(backdrop) = output_size
            .and_then(|size| fullscreen::backdrop_element(window, output, size, scale, frame_alpha))
        {
            elements.push(backdrop.into());
        }
    };

    // A fullscreen window, and whatever is stacked above it, goes over the top layer.
    let order = draw_order(space, marks);
    let cover = fullscreen::cover_start(order.iter().copied(), output).unwrap_or(order.len());
    let (under_panels, over_panels) = order.split_at(cover);
    // Where the space has a window, and how opaque it is.
    let placed = |window: &Window| {
        let location = space.element_location(window)?;
        let opacity = marks.opacities.iter().find(|(fading, _)| fading == window);
        Some((location, opacity.map_or(1.0, |(_, opacity)| *opacity)))
    };
    if let Some(window) = raised_for_screenshot(marks) {
        if let Some((location, alpha)) = placed(window) {
            let mut raised = Vec::new();
            push_window(&mut raised, renderer, window, location, alpha);
            elements.splice(raised_at..raised_at, raised);
        }
    }
    for window in over_panels.iter().rev() {
        if let Some((location, alpha)) = placed(window) {
            push_window(&mut elements, renderer, window, location, alpha);
        }
    }
    elements.extend(layer_elements(
        renderer,
        output,
        &[Layer::Top],
        scale,
        &blurs,
    ));
    elements.extend(bar);
    // The windows of the layout that went fade out over the one that came.
    for (window, location, alpha) in marks.leaving.iter().rev() {
        push_window(&mut elements, renderer, window, *location, *alpha);
    }
    for window in under_panels.iter().rev() {
        if let Some((location, alpha)) = placed(window) {
            push_window(&mut elements, renderer, window, location, alpha);
        }
    }

    elements.extend(layer_elements(
        renderer,
        output,
        &BELOW_WINDOWS,
        scale,
        &blurs,
    ));
    if let Some(geometry) = geometry {
        let size = geometry.size.to_physical_precise_round(scale);
        painters
            .blur
            .resolve(renderer, &mut elements, blurs, size, scale);
    }
    elements
}

/// The window that's drawn in front of everything, the screenshot overlay's dimming included,
/// while a screenshot is being set up and a click would take that window.
fn raised_for_screenshot(marks: &Marks) -> Option<&Window> {
    marks.screenshot.as_ref()?.raised.as_ref()
}

/// The windows from bottom to top as they're drawn. While the switcher is up, the chosen
/// window is drawn on top of the others, which are see-through, without its place in the
/// stack changing until it's chosen for good. The window that a screenshot is showing whole
/// is left out, since it's drawn over more than the windows.
fn draw_order<'a>(space: &'a Space<Window>, marks: &Marks) -> Vec<&'a Window> {
    let mut windows: Vec<&Window> = space.elements().collect();
    if let Some(raised) = raised_for_screenshot(marks) {
        windows.retain(|window| *window != raised);
    }
    if let Some(chosen) = marks.switcher.as_ref().and_then(SwitcherView::chosen) {
        if let Some(index) = windows.iter().position(|window| *window == chosen) {
            let chosen = windows.remove(index);
            windows.push(chosen);
        }
    }
    windows
}

fn layer_elements(
    renderer: &mut GlesRenderer,
    output: &Output,
    layers: &[Layer],
    scale: f64,
    blurs: &crate::blur::Requests,
) -> Vec<Element> {
    let map = layer_map_for_output(output);
    let mut elements = Vec::new();

    for layer in layers.iter().flat_map(|&layer| map.layers_on(layer).rev()) {
        let Some(geometry) = map.layer_geometry(layer) else {
            continue;
        };
        let origin = geometry.loc.to_physical_precise_round(scale);
        elements.extend(
            AsRenderElements::<GlesRenderer>::render_elements::<Element>(
                layer,
                renderer,
                origin,
                scale.into(),
                1.0,
            ),
        );
        blurs.note(layer.wl_surface(), elements.last(), origin, scale, 1.0);
    }

    elements
}

/// Keyboard focus isn't enough here, because a window's open menu takes it from the window.
pub(crate) fn is_activated(window: &Window) -> bool {
    window.toplevel().is_some_and(|toplevel| {
        toplevel.with_pending_state(|state| state.states.contains(xdg_toplevel::State::Activated))
    })
}
