//! The scene: what a screen shows, from the front back.
//!
//! [`ORDER`] says what's in front of what, and it's the one place that does. Drawing a screen
//! (`elements`) and finding what's at a point of it (`State::under`) both go down that list,
//! so what the pointer is over is always what's drawn there. [`Piece::DRAWN`] does the same
//! for the parts of one window.

use std::time::{Duration, Instant};

use smithay::{
    backend::renderer::{
        element::{utils::RescaleRenderElement, AsRenderElements},
        gles::GlesRenderer,
    },
    desktop::{layer_map_for_output, Space, Window, WindowSurfaceType},
    output::Output,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Rectangle, Scale},
    wayland::shell::wlr_layer::Layer,
};

use crate::{
    backend::{is_activated, window_surfaces, Element, Painters},
    config::reload::ConfigNotice,
    layers::{Under, BELOW_WINDOWS},
    state::{State, WindowPart},
    ui::bar::BarView,
    ui::blur,
    ui::drag_icon,
    ui::fade::{self, Faded},
    ui::handles,
    ui::overlay::{Overlay, View},
    ui::shadow,
    ui::super_hover::{self, HoverButton, Zone},
    ui::titlebar::{self, ButtonLook, Look, TitleButton},
    ui::zoom::{Zoom, Zoomed},
    wm::fullscreen,
    wm::snap,
    wm::transition,
};

/// One of the things a screen shows, each of which is wholly in front of the ones after it
/// in [`ORDER`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stratum {
    /// The picture of what's being dragged in a drag and drop, which goes with the pointer.
    /// There's nothing of it for the pointer to be over.
    DragIcon,
    /// One of the overlays (`crate::ui::overlay`), while it's up.
    Overlay(Overlay),
    /// What custco has to say for the moment: the prompt to press again to quit, the size of
    /// a window that's being resized, and how the config file fared. They're only to read.
    Notices,
    /// The shell's surfaces on these layers, the first in front: panels, notifications, the
    /// wallpaper.
    Shell(&'static [Layer]),
    /// The windows, from the top of the stack down. A fullscreen window, and whatever is
    /// stacked above it, goes over the panels of its screen. The rest go under them.
    Windows { over_panels: bool },
    /// The desktop's task bar (`crate::ui::bar`), while the desktop is up.
    Bar,
    /// The windows of the layout that went, fading out over the one that came. They've gone
    /// as far as the pointer is concerned.
    Leaving,
}

/// What a screen shows, from the front back.
pub const ORDER: [Stratum; 13] = [
    Stratum::DragIcon,
    Stratum::Overlay(Overlay::Screenshot),
    Stratum::Notices,
    Stratum::Overlay(Overlay::Finder),
    Stratum::Overlay(Overlay::Switcher),
    Stratum::Overlay(Overlay::LayoutSwitcher),
    Stratum::Shell(&[Layer::Overlay]),
    Stratum::Windows { over_panels: true },
    Stratum::Shell(&[Layer::Top]),
    Stratum::Bar,
    Stratum::Leaving,
    Stratum::Windows { over_panels: false },
    Stratum::Shell(&BELOW_WINDOWS),
];

/// One of the parts of a window, each of which is in front of the ones after it in
/// [`Piece::DRAWN`]. A title bar sits directly below its own window, so that a window stacked
/// above it covers both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Piece {
    /// The buttons and the size that show over it while Win is held. What the pointer is on
    /// of these is `State::super_hover`'s to say.
    HoverControls,
    /// What it looked like before a transition, fading out over its new contents.
    Snapshot,
    /// Its menus and the like, which can reach past it.
    Popups,
    /// Its own surfaces.
    Contents,
    Titlebar,
    /// The resize targets round it.
    ResizeTargets,
    Outline,
    /// The soft drop shadow behind a window on the desktop.
    Shadow,
    /// The black round a fullscreen window that doesn't fill its screen.
    Backdrop,
}

impl Piece {
    /// The parts of a window in the order they're drawn in, from the front back.
    const DRAWN: [Piece; 9] = [
        Piece::HoverControls,
        Piece::Snapshot,
        Piece::Popups,
        Piece::Contents,
        Piece::Titlebar,
        Piece::ResizeTargets,
        Piece::Outline,
        Piece::Shadow,
        Piece::Backdrop,
    ];

    /// The parts of a window in the order the pointer finds them in, which is the order
    /// they're drawn in but for the resize targets. Clients that draw their own borders, like
    /// Chrome, take input a little way past their window, right where the targets are, and
    /// draw their shadows there too. The targets are drawn behind all that and found ahead of
    /// it, so a drag anywhere on one does what it shows rather than whatever the client makes
    /// of it. They never cover the window itself. Menus still come first.
    const FOR_POINTER: [Piece; 9] = Self::for_pointer(Self::DRAWN);

    const fn for_pointer(drawn: [Piece; 9]) -> [Piece; 9] {
        let mut found = drawn;
        let (mut from, mut to) = (0, 0);
        while from < drawn.len() {
            let piece = drawn[from];
            if matches!(piece, Piece::Contents) {
                found[to] = Piece::ResizeTargets;
                to += 1;
            }
            if !matches!(piece, Piece::ResizeTargets) {
                found[to] = piece;
                to += 1;
            }
            from += 1;
        }
        found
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
    /// What each overlay that's up shows.
    overlays: Vec<View>,
    /// What the task bar shows, while the desktop is up.
    bar: Option<BarView>,
    /// How opaque each window is, leaving out the ones that fully are, which is all of them
    /// but the ones fading in as their layout comes up.
    opacities: Vec<(Window, f32)>,
    /// How far out of place each window is, from 0 to 1, leaving out the ones that are in
    /// place, which is all of them but the ones zooming in as they appear.
    zooms: Vec<(Window, f32)>,
    /// The windows fading out after their layout went, from bottom to top, with where each is
    /// drawn, how opaque, and whether it carries a desktop drop shadow.
    leaving: Vec<(Window, Point<i32, Logical>, f32, bool)>,
    /// Whether the desktop workspace is up, where windows carry drop shadows.
    desktop: bool,
    /// Desktop windows maximized edge-to-edge with no margin, which go without drop shadows.
    edge_to_edge: Vec<Window>,
    /// The picture of what's being dragged in a drag and drop, with where its top left goes.
    drag_icon: Option<(WlSurface, Point<f64, Logical>)>,
    /// When this frame is drawn, since custco started.
    time: Duration,
}

impl Marks {
    /// The same, but for `overlay`, which is how the screen looks under it.
    pub(crate) fn without(mut self, overlay: Overlay) -> Self {
        self.overlays.retain(|view| view.overlay() != overlay);
        self
    }

    /// The window an overlay has drawn on top of the others, as [`View::top_window`] has it.
    fn top_window(&self) -> Option<&Window> {
        self.overlays.iter().find_map(View::top_window)
    }

    /// The window an overlay has drawn in front of everything, as [`View::lifted_window`] has
    /// it.
    fn lifted_window(&self) -> Option<&Window> {
        self.overlays.iter().find_map(View::lifted_window)
    }
}

impl State {
    /// What to show in the frame about to be drawn.
    pub(crate) fn marks(&mut self) -> Marks {
        let desktop = self.desktop_is_up();
        let edge_to_edge = if desktop {
            self.space
                .elements()
                .filter(|window| {
                    snap::is_maximized(window)
                        && self.maximize_margin(window, self.output_of_window(window)) == 0
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        Marks {
            scroll_movable: self.scroll_movable_window(),
            title_button: self.title_button_look(),
            super_hover: self.super_hover(),
            quit_prompt: self.quit_prompt_showing(),
            showing_size: self.window_showing_size(),
            config_notice: self.config_notice_showing(),
            fades: self.window_fades(Instant::now()),
            overlays: self.overlay_views(Instant::now()),
            bar: self.bar_view(),
            opacities: self.window_opacities(Instant::now()),
            zooms: self.window_zooms(Instant::now()),
            leaving: self.leaving_windows(Instant::now()),
            desktop,
            edge_to_edge,
            drag_icon: self.drag_icon_view(),
            time: self.start_time.elapsed(),
        }
    }

    /// Finds what's at `pos`, going down the scene from the front. An overlay that covers the
    /// screens is what's there wherever `pos` is.
    pub fn under(&self, pos: Point<f64, Logical>) -> Option<Under> {
        self.under_among(&ORDER, pos)
    }

    /// Finds what's at `pos` behind `overlay`, going down the scene from there.
    pub fn under_behind(&self, overlay: Overlay, pos: Point<f64, Logical>) -> Option<Under> {
        let behind = ORDER
            .iter()
            .position(|stratum| *stratum == Stratum::Overlay(overlay))
            .map_or(0, |at| at + 1);
        self.under_among(&ORDER[behind..], pos)
    }

    fn under_among(&self, strata: &[Stratum], pos: Point<f64, Logical>) -> Option<Under> {
        strata.iter().find_map(|stratum| match *stratum {
            Stratum::DragIcon | Stratum::Notices | Stratum::Leaving => None,
            Stratum::Overlay(overlay) => overlay.hit(self, pos).map(Under::Overlay),
            Stratum::Shell(layers) => self.layer_under(layers, pos),
            Stratum::Windows { over_panels } => self
                .window_under(pos, over_panels)
                .map(|(window, part)| Under::Window(window, part)),
            Stratum::Bar => self.bar_under(pos).map(Under::Bar),
        })
    }

    /// Finds the topmost window at `pos`, and which part of it is there, among the windows
    /// drawn over panels at `pos` or those drawn under them. Over panels are a fullscreen window
    /// and anything stacked above it, on its output. This goes by the stack as it really is,
    /// whatever an overlay has drawn out of its place.
    fn window_under(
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
                Some(WindowPart::Surface((surface, surface_loc)))
            };
            // A fullscreen window has nothing around it but its backdrop.
            let fullscreen_on = fullscreen::output_of(window);

            let part = Piece::FOR_POINTER
                .into_iter()
                .find_map(|piece| match piece {
                    Piece::HoverControls | Piece::Snapshot | Piece::Outline | Piece::Shadow => None,
                    Piece::Popups => {
                        surface_under(WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE)
                    }
                    Piece::Contents => {
                        surface_under(WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE)
                    }
                    Piece::ResizeTargets | Piece::Titlebar if fullscreen_on.is_some() => None,
                    Piece::ResizeTargets => {
                        let frame = self.window_frame(window)?;
                        handles::target_at(frame, pos).map(WindowPart::ResizeHandle)
                    }
                    Piece::Titlebar => {
                        let frame = self.window_frame(window)?;
                        let size = (frame.size.w, titlebar::height(window));
                        let titlebar = Rectangle::new(frame.loc, size.into());
                        titlebar.to_f64().contains(pos).then(|| {
                            match titlebar::button_at(frame, pos) {
                                Some(button) => WindowPart::Button(button),
                                None => WindowPart::Titlebar,
                            }
                        })
                    }
                    Piece::Backdrop => {
                        let geometry = self.space.output_geometry(fullscreen_on.as_ref()?)?;
                        geometry
                            .to_f64()
                            .contains(pos)
                            .then_some(WindowPart::Backdrop)
                    }
                })?;
            Some((window.clone(), part))
        })
    }
}

/// Builds the scene for `output`, front to back.
pub fn elements(
    renderer: &mut GlesRenderer,
    space: &Space<Window>,
    output: &Output,
    painters: &mut Painters,
    marks: &Marks,
    scale: f64,
) -> Vec<Element> {
    let order = draw_order(space, marks);
    let cover = fullscreen::cover_start(order.iter().copied(), output).unwrap_or(order.len());
    let mut painting = Painting {
        renderer,
        space,
        output,
        geometry: space.output_geometry(output),
        painters,
        marks,
        scale,
        now: Instant::now(),
        order,
        cover,
        blurs: blur::Requests::default(),
        elements: Vec::new(),
        lift_at: 0,
    };
    for stratum in ORDER {
        painting.draw(stratum);
    }
    painting.finish()
}

/// The windows from bottom to top as they're drawn. A window that an overlay has on top of
/// the others is drawn last, without its place in the stack changing: the window switcher's
/// chosen window, until it's chosen for good. A window that an overlay has in front of
/// everything is left out, since it's drawn over more than the windows.
fn draw_order<'a>(space: &'a Space<Window>, marks: &Marks) -> Vec<&'a Window> {
    let mut windows: Vec<&Window> = space.elements().collect();
    if let Some(lifted) = marks.lifted_window() {
        windows.retain(|window| *window != lifted);
    }
    if let Some(top) = marks.top_window() {
        if let Some(index) = windows.iter().position(|window| *window == top) {
            let top = windows.remove(index);
            windows.push(top);
        }
    }
    windows
}

/// A screen's scene while it's being put together.
struct Painting<'a> {
    renderer: &'a mut GlesRenderer,
    space: &'a Space<Window>,
    output: &'a Output,
    /// The output's place among the screens, if it has one.
    geometry: Option<Rectangle<i32, Logical>>,
    painters: &'a mut Painters,
    marks: &'a Marks,
    scale: f64,
    /// When the windows' transitions are drawn as of.
    now: Instant,
    /// The windows from bottom to top as they're drawn, and where the ones over the panels
    /// start.
    order: Vec<&'a Window>,
    cover: usize,
    /// The surfaces that want what's behind them blurred, which is seen to once the scene is
    /// whole.
    blurs: blur::Requests,
    /// The scene so far, front to back.
    elements: Vec<Element>,
    /// Where the window that an overlay has in front of everything goes among `elements`.
    lift_at: usize,
}

impl<'a> Painting<'a> {
    fn draw(&mut self, stratum: Stratum) {
        match stratum {
            Stratum::DragIcon => self.drag_icon(),
            Stratum::Overlay(overlay) => self.overlay(overlay),
            Stratum::Notices => self.notices(),
            Stratum::Shell(layers) => {
                let surfaces =
                    layer_elements(self.renderer, self.output, layers, self.scale, &self.blurs);
                self.elements.extend(surfaces);
            }
            Stratum::Windows { over_panels } => self.windows(over_panels),
            Stratum::Bar => self.bar(),
            // From the top one down.
            Stratum::Leaving => {
                let marks = self.marks;
                for (window, location, alpha, shadow) in marks.leaving.iter().rev() {
                    self.window(window, *location, *alpha, *shadow, false);
                }
            }
        }
    }

    fn drag_icon(&mut self) {
        if let Some((geometry, (icon, location))) = self.geometry.zip(self.marks.drag_icon.as_ref())
        {
            let location = *location - geometry.loc.to_f64();
            let icon = drag_icon::elements(self.renderer, icon, location, self.scale);
            self.elements.extend(icon);
        }
    }

    fn overlay(&mut self, overlay: Overlay) {
        let Painters {
            text,
            icons,
            overlays,
            ..
        } = &mut *self.painters;
        let mut views = self.marks.overlays.iter();
        let Some(view) = views.find(|view| view.overlay() == overlay) else {
            return overlay.put_away(overlays);
        };
        let drawn = view.draw(
            self.renderer,
            overlays,
            text,
            icons,
            self.output,
            self.geometry,
            self.scale,
        );
        self.elements.extend(drawn.in_front);
        if view.lifted_window().is_some() {
            self.lift_at = self.elements.len();
        }
        self.elements.extend(drawn.behind);
    }

    fn notices(&mut self) {
        let Painters { text, notices, .. } = &mut *self.painters;
        if let Some(geometry) = self.geometry.filter(|_| self.marks.quit_prompt) {
            match notices.quit_prompt_element(self.renderer, text, geometry.size, self.scale) {
                Ok(element) => self.elements.push(element.into()),
                Err(error) => tracing::error!(?error, "failed to draw the quit prompt"),
            }
        }
        let sized = self.marks.showing_size.as_ref().and_then(|window| {
            let frame = titlebar::framed(window, self.space.element_geometry(window)?);
            // Where it is on this output, if it's on it at all.
            let origin = self.geometry.filter(|geometry| geometry.overlaps(frame))?;
            Some(Rectangle::new(frame.loc - origin.loc, frame.size))
        });
        if let Some(frame) = sized {
            match notices.window_size_element(self.renderer, text, frame, None, self.scale) {
                Ok(element) => self.elements.push(element.into()),
                Err(error) => tracing::error!(?error, "failed to draw a window's size"),
            }
        }
        if let Some(notice) = &self.marks.config_notice {
            let area = layer_map_for_output(self.output).non_exclusive_zone();
            match notices.config_notice_element(self.renderer, text, notice, area, self.scale) {
                Ok(element) => self.elements.push(element.into()),
                Err(error) => tracing::error!(?error, "failed to draw the config notice"),
            }
        }
    }

    fn bar(&mut self) {
        let (Some(geometry), Some(view)) = (self.geometry, &self.marks.bar) else {
            return;
        };
        let Painters {
            text, icons, bar, ..
        } = &mut *self.painters;
        let now = Instant::now();
        let bar = bar.elements(
            self.renderer,
            text,
            icons,
            view,
            geometry.size,
            self.scale,
            now,
        );
        self.elements.extend(bar);
    }

    /// The windows over the panels or the ones under them, from the top one down.
    fn windows(&mut self, over_panels: bool) {
        // The window that an overlay has in front of everything is put together here, the
        // first of the windows, and goes in further up, where the overlay has it. What it
        // wants blurred behind it is seen to in the order things are put together in.
        if over_panels {
            self.lifted_window();
        }
        let (under, over) = self.order.split_at(self.cover);
        let windows = if over_panels { over } else { under };
        let windows: Vec<&Window> = windows.iter().rev().copied().collect();
        let desktop = self.marks.desktop;
        for window in windows {
            if let Some((location, alpha)) = self.placed(window) {
                let foreground = self.is_foreground(window);
                self.window(window, location, alpha, desktop, foreground);
            }
        }
    }

    fn lifted_window(&mut self) {
        let marks = self.marks;
        let Some(window) = marks.lifted_window() else {
            return;
        };
        let Some((location, alpha)) = self.placed(window) else {
            return;
        };
        let scene = std::mem::take(&mut self.elements);
        self.window(window, location, alpha, marks.desktop, true);
        let lifted = std::mem::replace(&mut self.elements, scene);
        self.elements.splice(self.lift_at..self.lift_at, lifted);
    }

    /// Whether `window` is the foreground window for visual emphasis such as drop shadows.
    fn is_foreground(&self, window: &Window) -> bool {
        if let Some(top) = self.marks.top_window() {
            top == window
        } else {
            is_activated(window)
        }
    }

    /// Where the space has a window, and how opaque it is.
    fn placed(&self, window: &Window) -> Option<(Point<i32, Logical>, f32)> {
        let location = self.space.element_location(window)?;
        let opacities = &self.marks.opacities;
        let opacity = opacities.iter().find(|(fading, _)| fading == window);
        Some((location, opacity.map_or(1.0, |(_, opacity)| *opacity)))
    }

    /// Draws `window` at `location`, `alpha` opaque. That's where the space has it, fully
    /// opaque, but for windows fading in and out as layouts come and go. One that's appearing
    /// is drawn a little smaller and higher up than that, on its way into place.
    fn window(
        &mut self,
        window: &Window,
        location: Point<i32, Logical>,
        alpha: f32,
        with_shadow: bool,
        foreground: bool,
    ) {
        let geometry = window.geometry();
        if geometry.size.w <= 0 || geometry.size.h <= 0 {
            return;
        }
        let (marks, scale) = (self.marks, self.scale);
        let origin = self
            .geometry
            .map_or_else(Point::default, |geometry| geometry.loc);

        // Mid-transition, the window is drawn where it's passing through instead, stretched
        // to fit there.
        let shown = transition::shown_rect(window, self.now).map(|rect| {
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
        let corner: Point<i32, _> = location.to_physical_precise_round(scale);
        let surface_origin = corner - geometry.loc.to_physical_precise_round(scale);

        // While the switcher is up, everything but the chosen window is faded, title bar
        // included.
        let fade = marks
            .fades
            .iter()
            .find(|(faded, _)| faded == window)
            .map_or(0.0, |(_, amount)| *amount);

        // Windows that draw their own title bars get none of custco's decorations, only the
        // resize targets around them.
        let decorated = titlebar::has_titlebar(window);
        let bar_height = if decorated {
            titlebar::TITLEBAR_HEIGHT
        } else {
            0
        };
        let bar_location = location - Point::from((0, bar_height));
        let frame = Rectangle::new(
            bar_location,
            (shown.size.w, shown.size.h + bar_height).into(),
        );
        let frame_alpha = fade::outline_alpha(fade) * alpha;

        // A fullscreen window has the whole screen as its place, backdrop and all, and comes
        // up there without zooming in.
        let adrift = marks.zooms.iter().find(|(zooming, _)| zooming == window);
        let zoom = adrift
            .filter(|_| !fullscreen::is_fullscreen(window))
            .and_then(|(_, adrift)| Zoom::of(frame, scale, *adrift));
        let first = self.elements.len();

        for piece in Piece::DRAWN {
            match piece {
                // With Win held, the window under the pointer shows what the pointer can do
                // to it from where, over everything of its own.
                Piece::HoverControls => {
                    let hovered = marks.super_hover.as_ref();
                    let hovered = hovered.filter(|(hovered, _)| hovered == window && alpha >= 1.0);
                    let Some((_, zone)) = hovered else {
                        continue;
                    };
                    // They're laid out over the window without its title bar.
                    let body = Rectangle::new(location, shown.size);
                    let Painters { text, notices, .. } = &mut *self.painters;
                    // Its size goes over the buttons, title bar included, as a window rule
                    // would give it.
                    let whole = titlebar::framed(window, body);
                    let above = super_hover::size_place(body);
                    let size =
                        notices.window_size_element(self.renderer, text, whole, Some(above), scale);
                    match size {
                        Ok(element) => self.elements.push(element.into()),
                        Err(error) => tracing::error!(?error, "failed to draw a window's size"),
                    }
                    for button in HoverButton::ALL {
                        let hovered = *zone == Zone::Button(button);
                        match super_hover::button_element(
                            self.renderer,
                            text,
                            window,
                            body,
                            button,
                            hovered,
                            scale,
                        ) {
                            Ok(element) => self.elements.push(element.into()),
                            Err(error) => {
                                tracing::error!(?error, ?button, "failed to draw a button")
                            }
                        }
                    }
                }
                Piece::Snapshot => {
                    let snapshot =
                        transition::snapshot_element(window, corner, shown.size, self.now);
                    if let Some(snapshot) = snapshot {
                        self.push_faded(Element::from(snapshot), fade);
                    }
                }
                // Smithay hands over a window's popups and its own surfaces together, the
                // popups in front, so they're drawn in one go.
                Piece::Popups => {
                    let surfaces =
                        window_surfaces(self.renderer, window, surface_origin, scale, alpha);
                    for surface in surfaces {
                        let element = if shown.size == geometry.size {
                            Element::from(surface)
                        } else {
                            let stretched =
                                RescaleRenderElement::from_element(surface, corner, stretch);
                            Element::from(stretched)
                        };
                        self.push_faded(element, fade);
                    }
                    // A window that's faded or in mid-glide is see-through or stretched as it
                    // is, and goes without its blur for the moment.
                    if let Some(toplevel) = window
                        .toplevel()
                        .filter(|_| fade <= 0.0 && stretch == Scale::from(1.0))
                    {
                        self.blurs.note(
                            toplevel.wl_surface(),
                            self.elements.last(),
                            surface_origin,
                            scale,
                            alpha,
                            zoom,
                        );
                    }
                }
                Piece::Contents => {}
                Piece::Titlebar => {
                    if !decorated {
                        continue;
                    }
                    let look = if marks.scroll_movable.as_ref() == Some(window) {
                        Look::ScrollMovable
                    } else if is_activated(window) {
                        Look::Focused
                    } else {
                        Look::Unfocused
                    };
                    let button = match &marks.title_button {
                        Some((pointed_at, button, look)) if pointed_at == window => {
                            Some((*button, *look))
                        }
                        _ => None,
                    };
                    let Painters { text, titlebar, .. } = &mut *self.painters;
                    match titlebar.element(
                        self.renderer,
                        text,
                        window,
                        Rectangle::new(bar_location, (shown.size.w, bar_height).into()),
                        look,
                        button,
                        scale,
                        alpha,
                    ) {
                        Ok(element) => self.push_faded(element.into(), fade),
                        Err(error) => tracing::error!(?error, "failed to draw a title bar"),
                    }
                }
                // A window that's fading in or out isn't there to be resized.
                Piece::ResizeTargets => {
                    if alpha >= 1.0 {
                        let targets = handles::elements(window, frame, scale);
                        self.elements.extend(targets.into_iter().map(Element::from));
                    }
                }
                Piece::Outline => {
                    if decorated {
                        let outline = titlebar::outline_elements(window, frame, scale, frame_alpha);
                        self.elements.extend(outline.into_iter().map(Element::from));
                    }
                }
                Piece::Shadow => {
                    if !with_shadow
                        || fullscreen::is_fullscreen(window)
                        || marks.edge_to_edge.contains(window)
                    {
                        continue;
                    }
                    // Fade the shadow out completely on unselected windows in Alt+Tab, and faster
                    // than the window body during workspace fades, so a CSD window's interior
                    // shadow never darkens it while translucent.
                    let shadow_alpha = (1.0 - fade) * alpha * alpha;
                    if let Some(shadow) = shadow::element(
                        window,
                        frame,
                        decorated,
                        foreground,
                        shadow_alpha,
                        &self.painters.shadow,
                    ) {
                        self.elements.push(shadow.into());
                    }
                }
                // Behind a fullscreen window, the whole output is black.
                Piece::Backdrop => {
                    let backdrop = self.geometry.and_then(|geometry| {
                        let output = self.output;
                        let size = geometry.size;
                        fullscreen::backdrop_element(window, output, size, scale, frame_alpha)
                    });
                    if let Some(backdrop) = backdrop {
                        self.elements.push(backdrop.into());
                    }
                }
            }
        }

        // All of it zooms as one thing.
        if let Some(zoom) = zoom {
            let parts: Vec<Element> = self.elements.drain(first..).collect();
            let zoomed = parts.into_iter().map(|part| Zoomed::new(part, zoom).into());
            self.elements.extend(zoomed);
        }
    }

    /// Adds `element` to the scene, faded by `fade` if that's anything.
    fn push_faded(&mut self, element: Element, fade: f32) {
        self.elements.push(if fade > 0.0 {
            Element::Faded(Faded::new(
                element,
                fade,
                &self.painters.fade,
                self.marks.time,
            ))
        } else {
            element
        });
    }

    /// The scene, with what its surfaces want blurred behind them seen to.
    fn finish(mut self) -> Vec<Element> {
        if let Some(geometry) = self.geometry {
            let size = geometry.size.to_physical_precise_round(self.scale);
            self.painters.blur.resolve(
                self.renderer,
                &mut self.elements,
                self.blurs,
                size,
                self.scale,
            );
        }
        self.elements
    }
}

/// `output`'s shell surfaces on `layers`, front to back.
fn layer_elements(
    renderer: &mut GlesRenderer,
    output: &Output,
    layers: &[Layer],
    scale: f64,
    blurs: &blur::Requests,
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
        blurs.note(
            layer.wl_surface(),
            elements.last(),
            origin,
            scale,
            1.0,
            None,
        );
    }

    elements
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(stratum: Stratum) -> usize {
        let found = ORDER.iter().position(|other| *other == stratum);
        found.expect("it's in the scene")
    }

    #[test]
    fn every_layer_of_the_shells_is_in_the_scene_once() {
        let layers = ORDER.iter().filter_map(|stratum| match stratum {
            Stratum::Shell(layers) => Some(layers.iter().copied()),
            _ => None,
        });
        let layers: Vec<Layer> = layers.flatten().collect();
        assert_eq!(
            layers,
            [Layer::Overlay, Layer::Top, Layer::Bottom, Layer::Background]
        );
    }

    #[test]
    fn the_overlays_are_in_front_of_the_shell_and_the_windows() {
        let front_of_shell = place(Stratum::Shell(&[Layer::Overlay]));
        for overlay in Overlay::all() {
            assert!(place(Stratum::Overlay(overlay)) < front_of_shell);
        }
        // A screenshot being set up dims the other overlays with everything else.
        let screenshot = place(Stratum::Overlay(Overlay::Screenshot));
        for overlay in Overlay::all().filter(|other| *other != Overlay::Screenshot) {
            assert!(screenshot < place(Stratum::Overlay(overlay)));
        }
    }

    #[test]
    fn a_fullscreen_window_covers_the_panels_and_the_bar_and_the_rest_dont() {
        let over = place(Stratum::Windows { over_panels: true });
        let under = place(Stratum::Windows { over_panels: false });
        let panels = place(Stratum::Shell(&[Layer::Top]));
        let bar = place(Stratum::Bar);
        assert!(over < panels && panels < bar && bar < under);
        // Notifications and the like still come over a fullscreen window.
        assert!(place(Stratum::Shell(&[Layer::Overlay])) < over);
        assert!(under < place(Stratum::Shell(&BELOW_WINDOWS)));
    }

    #[test]
    fn the_pointer_finds_a_windows_parts_as_drawn_but_for_the_resize_targets() {
        assert_eq!(
            Piece::FOR_POINTER,
            [
                Piece::HoverControls,
                Piece::Snapshot,
                Piece::Popups,
                Piece::ResizeTargets,
                Piece::Contents,
                Piece::Titlebar,
                Piece::Outline,
                Piece::Shadow,
                Piece::Backdrop,
            ]
        );
        // Taking the targets out of both leaves the same order.
        let without_targets = |pieces: [Piece; 9]| -> Vec<Piece> {
            let pieces = pieces.into_iter();
            pieces
                .filter(|piece| *piece != Piece::ResizeTargets)
                .collect()
        };
        assert_eq!(
            without_targets(Piece::FOR_POINTER),
            without_targets(Piece::DRAWN)
        );
    }
}
