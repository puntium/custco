//! Win+S: picking a window to summon into the managed layout that's up, by typing some of
//! its name.
//!
//! The list (`crate::picker`) is given every window that lives in a managed layout and isn't
//! in this one already, each with the number of the layout it lives in, its app and its
//! title. On the desktop or in a view there's nothing to summon into, and no list.

use smithay::desktop::Window;

use crate::{
    picker::{self, Picked},
    state::State,
    titlebar,
};

impl State {
    /// Whether the list of windows to summon is up.
    pub fn picker_is_open(&self) -> bool {
        self.summoning.is_open()
    }

    /// Brings up the list of windows that could be summoned, unless a list or the window
    /// finder is up already or there are none.
    pub fn open_summon_picker(&mut self) {
        if self.picker_is_open() || self.is_finding() {
            return;
        }
        let entries: Vec<(Window, String)> = self
            .layouts
            .windows()
            .iter()
            .filter(|window| self.can_summon(window))
            .map(|window| (window.clone(), self.summon_line(window)))
            .collect();
        if entries.is_empty() {
            return;
        }
        let mut summoning = std::mem::take(&mut self.summoning);
        self.open_picker(
            &mut summoning,
            "summon ",
            true,
            entries,
            &self.summon_sender,
        );
        self.summoning = summoning;
    }

    /// Call when a list comes back, to summon what was picked from it.
    pub fn summon_picked(&mut self, picked: Picked) {
        if let Some(window) = self.summoning.take(picked) {
            self.summon(&window);
        }
    }

    /// A window's line in the list: the number of the layout it lives in, its app and its
    /// title, with its icon.
    fn summon_line(&self, window: &Window) -> String {
        let (title, app_id) = titlebar::toplevel_names(window);
        let process = titlebar::process_name_of(window);
        let number = self.home_number(window);
        let line = picker::window_text(number, &process, app_id.as_deref(), &title);
        let ruled = self.window_properties_of(window).icon;
        picker::with_icon(line, ruled.as_deref(), app_id.as_deref())
    }
}
