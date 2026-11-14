//! Input methods, such as fcitx5 with Mozc for typing Japanese.
//!
//! An app and an input method never talk to each other. The app tells custco about its text
//! field over `text-input-v3`, the input method takes the keyboard and hands back text over
//! `input-method-v2`, and it passes on the keys it has no use for over `virtual-keyboard-v1`.
//! Smithay carries all of that between the two. What's left for custco is the input method's
//! popup, the list of candidates, which goes by the text cursor, and keeping the input
//! method's hold on the keyboard from being taken for a menu's.

use smithay::{
    delegate_input_method_manager, delegate_text_input_manager, delegate_virtual_keyboard_manager,
    desktop::{utils::bbox_from_surface_tree, PopupKind, PopupManager},
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Rectangle},
    wayland::input_method::{InputMethodHandler, InputMethodKeyboardGrab, PopupSurface},
};

use crate::state::State;

impl InputMethodHandler for State {
    fn new_popup(&mut self, surface: PopupSurface) {
        self.place_ime_popup(&surface);
        if let Err(error) = self.popups.track_popup(PopupKind::from(surface)) {
            tracing::warn!(%error, "failed to track an input method's popup");
        }
    }

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        if let Some(parent) = surface.get_parent().map(|parent| parent.surface.clone()) {
            let _ = PopupManager::dismiss_popup(&parent, &PopupKind::from(surface));
        }
    }

    fn popup_repositioned(&mut self, surface: PopupSurface) {
        self.place_ime_popup(&surface);
    }

    /// Only the corner is used, as what Smithay takes off again when it draws the popup. That
    /// leaves the popup's place as one from the corner of the surface, which is what the
    /// app's text cursor is given from.
    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        self.window_for_surface(parent)
            .map(|window| window.geometry())
            .unwrap_or_default()
    }
}

impl State {
    /// Puts an input method's popup under the text cursor, or above it when there's no room
    /// below on the screen, and keeps it from going off the screen's sides. It's called again
    /// as the popup's size changes, which it does as candidates come and go.
    pub fn place_ime_popup(&self, popup: &PopupSurface) {
        let Some(parent) = popup.get_parent() else {
            return;
        };
        let cursor = popup.text_input_rectangle();
        let size = bbox_from_surface_tree(popup.wl_surface(), (0, 0)).size;
        let mut location = Point::from((cursor.loc.x, cursor.loc.y + cursor.size.h));

        // The screen the text cursor is on, from the corner of the parent's surface.
        let screen = self.popup_root_location(&parent.surface).and_then(|root| {
            let origin = root - parent.location.loc;
            let output = self.output_at((origin + cursor.loc).to_f64())?;
            let mut geometry = self.space.output_geometry(output)?;
            geometry.loc -= origin;
            Some(geometry)
        });
        if let Some(screen) = screen {
            let above = cursor.loc.y - size.h;
            if location.y + size.h > screen.loc.y + screen.size.h && above >= screen.loc.y {
                location.y = above;
            }
            let rightmost = screen.loc.x + screen.size.w - size.w;
            location.x = location.x.min(rightmost).max(screen.loc.x);
        }

        popup.set_location(location);
    }

    /// Whether something has grabbed the keyboard that isn't an input method. An input method
    /// holds a grab for as long as a text field is in use, to get the keys first, and that's
    /// no reason to refuse a menu its own grab or to leave keyboard focus where it is.
    pub fn keyboard_grabbed_besides_ime(&self) -> bool {
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        keyboard
            .with_grab(|_, grab| !grab.is::<InputMethodKeyboardGrab>())
            .unwrap_or(false)
    }
}

delegate_text_input_manager!(State);
delegate_input_method_manager!(State);
delegate_virtual_keyboard_manager!(State);
