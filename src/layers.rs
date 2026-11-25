use std::sync::Mutex;

use smithay::{
    desktop::{layer_map_for_output, LayerSurface, Window, WindowSurfaceType},
    output::Output,
    reexports::wayland_server::{protocol::wl_surface::WlSurface, DisplayHandle, Resource},
    utils::{Logical, Point, Rectangle, Serial, SERIAL_COUNTER},
    wayland::{
        compositor::{add_post_commit_hook, add_pre_commit_hook, get_role, with_states},
        shell::wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerSurfaceAttributes, LayerSurfaceCachedState,
            LAYER_SURFACE_ROLE,
        },
    },
};

use crate::{
    bar::{self, BarPart},
    layout_switcher,
    state::{State, SurfaceHit, WindowPart},
    switcher::StripPart,
};

/// The layers drawn over windows, topmost first.
pub const ABOVE_WINDOWS: [Layer; 2] = [Layer::Overlay, Layer::Top];
/// The layers drawn under windows, topmost first.
pub const BELOW_WINDOWS: [Layer; 2] = [Layer::Bottom, Layer::Background];

/// What's at some point in the scene.
pub enum Under {
    Window(Window, WindowPart),
    Layer(LayerSurface, SurfaceHit),
    /// The window switcher's strip, which is over everything else while it's up.
    Switcher(StripPart),
    /// The layout switcher, which is over everything else too while it's up.
    LayoutSwitcher(layout_switcher::Part),
    /// The desktop's task bar, along the bottom of the screen.
    Bar(BarPart),
    /// The window finder, which is over everything else while it's up: the card this far
    /// along the ones that match, or the dimming round them.
    Finder(Option<usize>),
    /// The overlay that's over everything while a screenshot is being set up.
    Screenshot,
}

impl Under {
    /// The client surface there, if it isn't part of a window's frame.
    pub fn into_surface(self) -> Option<SurfaceHit> {
        match self {
            Under::Window(_, WindowPart::Surface(hit)) | Under::Layer(_, hit) => Some(hit),
            Under::Window(..)
            | Under::Switcher(_)
            | Under::LayoutSwitcher(_)
            | Under::Bar(_)
            | Under::Finder(_)
            | Under::Screenshot => None,
        }
    }
}

pub fn is_above_windows(layer: &LayerSurface) -> bool {
    ABOVE_WINDOWS.contains(&layer.layer())
}

impl State {
    /// Finds what's at `pos`, in the order the scene is drawn. While a screenshot is being set
    /// up, that's its overlay, wherever `pos` is.
    pub fn under(&self, pos: Point<f64, Logical>) -> Option<Under> {
        if self.is_screenshotting() {
            return Some(Under::Screenshot);
        }
        // So is the window finder, under that.
        if self.is_finding() {
            return Some(Under::Finder(self.finder_under(pos)));
        }
        self.scene_under(pos)
    }

    /// Finds what's at `pos` under the screenshot overlay, in the order the scene is drawn. A
    /// fullscreen window, and what's stacked above it, comes over the top layer but under the
    /// overlay layer. The window switcher's strip and the layout switcher come over all of it. The bar is just under
    /// the top layer.
    pub fn scene_under(&self, pos: Point<f64, Logical>) -> Option<Under> {
        let window_under = |over_panels| {
            self.window_under(pos, over_panels)
                .map(|(window, part)| Under::Window(window, part))
        };
        self.switcher_under(pos)
            .map(Under::Switcher)
            .or_else(|| self.layout_switcher_under(pos).map(Under::LayoutSwitcher))
            .or_else(|| self.layer_under(&[Layer::Overlay], pos))
            .or_else(|| window_under(true))
            .or_else(|| self.layer_under(&[Layer::Top], pos))
            .or_else(|| self.bar_under(pos).map(Under::Bar))
            .or_else(|| window_under(false))
            .or_else(|| self.layer_under(&BELOW_WINDOWS, pos))
    }

    /// The part of the task bar at `pos`, if the bar is there. Every output has one while
    /// the desktop is up.
    fn bar_under(&self, pos: Point<f64, Logical>) -> Option<BarPart> {
        if !self.desktop_is_up() {
            return None;
        }
        let geometry = self.space.output_geometry(self.output_at(pos)?)?;
        let pos = pos - geometry.loc.to_f64();
        // Most of the screen is above the bar, where there's no call to work out what's on it.
        if pos.y < f64::from(geometry.size.h - bar::height_for(geometry.size)) {
            return None;
        }
        self.bar_view()?.part_at(geometry.size, pos)
    }

    /// The window whose own contents are at `pos`, if nothing covers them there.
    pub fn window_contents_under(&self, pos: Point<f64, Logical>) -> Option<Window> {
        match self.under(pos)? {
            Under::Window(window, WindowPart::Surface(_)) => Some(window),
            _ => None,
        }
    }

    /// `LayerMap::layer_under` only looks at bounding boxes, so a surface that lets clicks
    /// through with its input region would still stop the search.
    fn layer_under(&self, layers: &[Layer], pos: Point<f64, Logical>) -> Option<Under> {
        self.space.outputs().find_map(|output| {
            let origin = self.space.output_geometry(output)?.loc;
            let map = layer_map_for_output(output);

            let under = layers
                .iter()
                .flat_map(|&layer| map.layers_on(layer).rev())
                .find_map(|layer| {
                    let location = origin + map.layer_geometry(layer)?.loc;
                    let (surface, surface_loc) =
                        layer.surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)?;
                    let hit = (surface, (surface_loc + location).to_f64());
                    Some(Under::Layer(layer.clone(), hit))
                });
            under
        })
    }

    /// Whether `surface` belongs to a layer surface drawn over the windows, as one of its own
    /// surfaces or one of its popups'. The wallpaper and the rest of what's under the windows
    /// don't count.
    pub fn is_shell_surface(&self, surface: &WlSurface) -> bool {
        self.space.outputs().any(|output| {
            layer_map_for_output(output)
                .layer_for_surface(surface, WindowSurfaceType::ALL)
                .is_some_and(is_above_windows)
        })
    }

    /// The part of the output at `pos` that panels haven't reserved.
    pub fn usable_area_at(&self, pos: Point<f64, Logical>) -> Rectangle<i32, Logical> {
        self.output_at(pos)
            .map_or_else(Rectangle::default, |output| self.usable_area(output))
    }

    /// The part of the output a window is on that panels haven't reserved.
    pub fn usable_area_of(&self, window: &Window) -> Rectangle<i32, Logical> {
        self.output_of_window(window)
            .map_or_else(Rectangle::default, |output| self.usable_area(output))
    }

    /// The part of `output` there is for windows with what's up now: what panels haven't
    /// reserved, less the task bar while the desktop is up.
    pub fn usable_area(&self, output: &Output) -> Rectangle<i32, Logical> {
        if self.desktop_is_up() {
            self.desktop_area(output)
        } else {
            self.area_under_panels(output)
        }
    }

    /// The part of `output` there is for the desktop's windows, whether or not the desktop is
    /// up: what panels haven't reserved, less the task bar.
    pub fn desktop_area(&self, output: &Output) -> Rectangle<i32, Logical> {
        let mut area = self.area_under_panels(output);
        if let Some(geometry) = self.space.output_geometry(output) {
            // The task bar is custco's own, along the bottom of the output.
            let bar_top = geometry.loc.y + geometry.size.h - bar::height_for(geometry.size);
            area.size.h = area.size.h.min(bar_top - area.loc.y).max(0);
        }
        area
    }

    /// The part of `output` that panels haven't reserved, which is what a layout's windows
    /// have, since there's no task bar under them.
    pub fn area_under_panels(&self, output: &Output) -> Rectangle<i32, Logical> {
        let mut area = layer_map_for_output(output).non_exclusive_zone();
        if let Some(geometry) = self.space.output_geometry(output) {
            area.loc += geometry.loc;
        }
        area
    }

    /// Call after a surface commits, in case it's a layer surface. Panels can change their size
    /// and exclusive zone in any commit.
    pub fn on_layer_commit(&mut self, surface: &WlSurface) {
        let is_on = |output: &&_| {
            layer_map_for_output(output)
                .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                .is_some()
        };
        let Some(output) = self.space.outputs().find(is_on) else {
            return;
        };

        // The first configure has to carry the size this works out, so it comes second.
        let mut map = layer_map_for_output(output);
        let room = map.non_exclusive_zone();
        map.arrange();
        let room_changed = map.non_exclusive_zone() != room;

        let configured = with_states(surface, |states| {
            states
                .data_map
                .get::<Mutex<LayerSurfaceAttributes>>()
                .is_some_and(|data| data.lock().unwrap().initial_configure_sent)
        });
        if !configured {
            if let Some(layer) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL) {
                layer.layer_surface().send_configure();
            }
        }
        drop(map);
        // A panel that takes more or less of the screen leaves the windows a different room.
        if room_changed {
            self.arrange_layout();
        }
    }

    /// Gives a pressed layer surface the keyboard, if it wants it. Pressing a panel that doesn't
    /// leaves focus alone, while pressing one below the windows counts as pressing the desktop.
    pub fn focus_pressed_layer(&mut self, layer: &LayerSurface, serial: Serial) {
        if layer.can_receive_keyboard_focus() {
            self.focus_outside_windows(Some(layer.wl_surface().clone()), serial);
        } else if !is_above_windows(layer) {
            self.focus_outside_windows(None, serial);
        }
    }

    /// The surface that has claimed the keyboard for itself, if any. The protocol only promises
    /// this to the layers above windows.
    pub fn exclusive_layer_surface(&self) -> Option<WlSurface> {
        self.space.outputs().find_map(|output| {
            let map = layer_map_for_output(output);
            let surface = ABOVE_WINDOWS
                .iter()
                .flat_map(|&layer| map.layers_on(layer).rev())
                .find(|layer| {
                    !layer.bbox().is_empty()
                        && layer.cached_state().keyboard_interactivity
                            == KeyboardInteractivity::Exclusive
                })
                .map(|layer| layer.wl_surface().clone());
            surface
        })
    }

    /// Puts keyboard focus right after layer surfaces change. Besides surfaces coming and going,
    /// this covers the end of a popup grab, which hands focus to the popup's root surface even
    /// when that's a panel that takes no keyboard input.
    pub fn refresh_layer_focus(&mut self) {
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        if self.keyboard_grabbed_besides_ime() {
            return;
        }
        let focused = keyboard.current_focus();

        if let Some(exclusive) = self.exclusive_layer_surface() {
            if focused.as_ref() != Some(&exclusive) {
                let serial = SERIAL_COUNTER.next_serial();
                self.focus_outside_windows(Some(exclusive), serial);
            }
        } else if focused.is_some_and(|surface| !self.can_keep_keyboard(&surface)) {
            self.focus_topmost_window(SERIAL_COUNTER.next_serial());
        }
    }

    fn can_keep_keyboard(&self, surface: &WlSurface) -> bool {
        if !surface.is_alive() {
            return false;
        }
        self.space.outputs().all(|output| {
            layer_map_for_output(output)
                .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                .is_none_or(LayerSurface::can_receive_keyboard_focus)
        })
    }

    /// Applies idle inhibitors. Smithay only reports the ones that are destroyed politely, so
    /// those of a client that crashed are dropped here.
    pub fn refresh_idle_inhibitors(&mut self) {
        self.idle_inhibitors.retain(Resource::is_alive);
        self.idle_notifier_state
            .set_is_inhibited(!self.idle_inhibitors.is_empty());
    }
}

/// Lets clients commit a surface after destroying its layer surface, which Qt does whenever a
/// panel is hidden. Smithay 0.7 keeps checking the state of such a surface, finds it reset to
/// an invalid size, and disconnects the client. Fixed in Smithay after 0.7, so this can go once
/// there's a release to update to.
///
/// Call for each new surface, so that these hooks run before Smithay's.
pub fn allow_commits_after_layer_destroyed(surface: &WlSurface) {
    add_pre_commit_hook::<State, _>(surface, |state, _: &DisplayHandle, surface| {
        if is_destroyed_layer(state, surface) {
            set_cached_anchor(surface, Anchor::all());
        }
    });
    // The surface might become a layer surface again, and shouldn't start with this anchor.
    add_post_commit_hook::<State, _>(surface, |state, _: &DisplayHandle, surface| {
        if is_destroyed_layer(state, surface) {
            set_cached_anchor(surface, Anchor::empty());
        }
    });
}

fn is_destroyed_layer(state: &State, surface: &WlSurface) -> bool {
    get_role(surface) == Some(LAYER_SURFACE_ROLE)
        && !state
            .layer_shell_state
            .layer_surfaces()
            .any(|layer| layer.wl_surface() == surface)
}

fn set_cached_anchor(surface: &WlSurface, anchor: Anchor) {
    with_states(surface, |states| {
        let mut cached = states.cached_state.get::<LayerSurfaceCachedState>();
        cached.pending().anchor = anchor;
        cached.current().anchor = anchor;
    });
}
