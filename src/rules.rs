//! Applying the config file's window rules. A window gets what the rules give it once, as it
//! appears, which is when it first has something drawn. By then it has the title and app ID
//! it opens with, which it doesn't yet when the client first makes it. What it gets is the
//! window's own from then on, so later changes to its title or to the rules don't take it
//! away, and nor does anything else that changes it afterwards get undone.

use std::cell::Cell;

use smithay::desktop::Window;

use crate::{config::WindowNames, state::State, titlebar};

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

        let (title, app_id) = titlebar::toplevel_names(window);
        let app_id = app_id.unwrap_or_default();
        let command = titlebar::command_of(window);
        let properties = self.config.window_properties(&WindowNames {
            title: &title,
            app_id: &app_id,
            command: &command,
        });
        // Logged so there's a way to find out what a rule for the window has to match.
        tracing::info!(
            title,
            app_id,
            command,
            always_on_top = properties.always_on_top,
            "a window appeared"
        );
        if properties.always_on_top {
            self.set_always_on_top_everywhere(window);
        }
    }
}
