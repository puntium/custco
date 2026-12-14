//! Applying the config file's window rules. A window gets `always-on-top` and
//! `full-screen-view` once, as it appears, which is when it first has something drawn. By then
//! it has the title and app ID it opens with, which it may not yet when the client first makes
//! it. They're the window's own from then on, so later changes to its title or to the rules
//! don't take them away, and nor does anything else that changes them afterwards get undone. A
//! window that already matched when its client first said what it was has them from then
//! (`State::admit_window`).
//!
//! `preferred-size` is different: it's read each time a managed layout's windows are arranged
//! (`crate::wm::layouts`) and when a desktop window is sized on a screen it hasn't been seen on
//! before (`crate::wm::screen_memory`), so it follows the rules as they change. So are
//! `layout-title` and `icon`, which are read each time the task bar or a switcher is drawn.

use std::cell::Cell;

use smithay::desktop::Window;

use crate::{state::State, wm::identity};

/// Whether a window has appeared, and so had the rules applied, kept in its user data.
#[derive(Default)]
struct Appeared(Cell<bool>);

impl State {
    /// Call after a window commits, to apply the window rules to it if that made it appear.
    pub fn apply_window_rules(&mut self, window: &Window) {
        let appeared = window.user_data().get_or_insert(Appeared::default);
        if appeared.0.get() || window.geometry().size.is_empty() {
            return;
        }
        appeared.0.set(true);

        let (title, app_id) = identity::toplevel_names(window);
        let app_id = app_id.unwrap_or_default();
        let command = identity::command_of(window);
        let properties = self.window_properties_of(window);
        // Logged so there's a way to find out what a rule for the window has to match.
        tracing::info!(
            title,
            app_id,
            command,
            always_on_top = properties.always_on_top,
            full_screen_view = properties.full_screen_view,
            "a window appeared"
        );
        if properties.always_on_top {
            self.show_everywhere_on_top(window);
        } else if properties.full_screen_view {
            self.show_as_view(window);
        }
        self.window_appeared(window);
    }
}
