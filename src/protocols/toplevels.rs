//! The list of open windows that other programs can ask for, through ext-foreign-toplevel-list.
//! It says which windows there are, each with a title, an app ID and an identifier, and nothing
//! can be done to a window through it. Screen sharing uses it to offer windows to share: a
//! capture source for a window is made from the window's handle in this list.

use smithay::{
    delegate_foreign_toplevel_list,
    desktop::Window,
    wayland::foreign_toplevel_list::{
        ForeignToplevelHandle, ForeignToplevelListHandler, ForeignToplevelListState,
    },
};

use crate::{state::State, wm::identity};

impl ForeignToplevelListHandler for State {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.protocols.foreign_toplevel_list_state
    }
}

delegate_foreign_toplevel_list!(State);

/// A window's entry in the list, kept in its user data.
fn handle_of(window: &Window) -> Option<&ForeignToplevelHandle> {
    window.user_data().get::<ForeignToplevelHandle>()
}

impl State {
    /// Adds a new window to the list.
    pub fn list_window(&mut self, window: &Window) {
        let (title, app_id) = identity::toplevel_names(window);
        let handle = self
            .protocols
            .foreign_toplevel_list_state
            .new_toplevel::<Self>(title, app_id.unwrap_or_default());
        window.user_data().insert_if_missing(|| handle);
    }

    /// Tells the list's readers `window`'s title and app ID, if either has changed.
    pub fn relist_window(&mut self, window: &Window) {
        let Some(handle) = handle_of(window) else {
            return;
        };
        let (title, app_id) = identity::toplevel_names(window);
        let app_id = app_id.unwrap_or_default();
        if handle.title() == title && handle.app_id() == app_id {
            return;
        }
        handle.send_title(&title);
        handle.send_app_id(&app_id);
        handle.send_done();
    }

    /// Takes a window that has closed off the list.
    pub fn unlist_window(&mut self, window: &Window) {
        if let Some(handle) = handle_of(window) {
            self.protocols
                .foreign_toplevel_list_state
                .remove_toplevel(handle);
        }
    }

    /// The window that `handle` is the list's entry for, whether it's on screen or not.
    pub fn window_for_handle(&self, handle: &ForeignToplevelHandle) -> Option<Window> {
        let identifier = handle.identifier();
        self.layouts
            .windows()
            .find(|window| handle_of(window).is_some_and(|own| own.identifier() == identifier))
            .cloned()
    }
}
