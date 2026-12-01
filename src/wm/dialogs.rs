//! What a window says about the windows it goes with: the parent it names, as a dialog does,
//! and whether it's modal, meaning its parent is no use until it's been dealt with.
//!
//! custco goes by these the way mutter does. A window opens over its parent
//! (`crate::wm::placement`) and stays stacked above it (`crate::wm::stack`), and focusing a window
//! with a modal dialog focuses the dialog instead. Keeping input from the parent of a modal
//! dialog is left to the client, as `xdg-dialog` has it.

use smithay::{
    desktop::Window,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData},
};

use crate::state::State;

/// The surface of the window that `window`'s client named as its parent.
pub fn parent_surface_of(window: &Window) -> Option<WlSurface> {
    window.toplevel()?.parent()
}

/// Whether `window` named `parent` as its parent.
pub fn is_child_of(window: &Window, parent: &Window) -> bool {
    let parent = parent.toplevel().map(|toplevel| toplevel.wl_surface());
    parent.is_some() && parent_surface_of(window).as_ref() == parent
}

/// Whether a window's client has said it's modal, which it does with `xdg-dialog`.
pub fn is_modal(window: &Window) -> bool {
    let Some(toplevel) = window.toplevel() else {
        return false;
    };
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .is_some_and(|data| data.lock().unwrap().modal)
    })
}

impl State {
    /// The window `window`'s client named as its parent, if it's one of custco's windows.
    pub fn parent_of(&self, window: &Window) -> Option<Window> {
        self.window_for_surface(&parent_surface_of(window)?)
    }

    /// The modal dialog that's in the way of `window`, if one is on screen. A modal dialog can
    /// have one of its own, so this is the last of them. With two side by side it's the one
    /// on top.
    pub fn modal_dialog_of(&self, window: &Window) -> Option<Window> {
        let mut blocked = window;
        let mut dialog = None;
        // No more dialogs deep than there are windows, should a client name parents in a ring.
        for _ in 0..self.space.elements().len() {
            let found = self
                .space
                .elements()
                .rev()
                .find(|other| is_modal(other) && is_child_of(other, blocked));
            let Some(found) = found else {
                break;
            };
            blocked = found;
            dialog = Some(found);
        }
        dialog.filter(|dialog| *dialog != window).cloned()
    }
}
