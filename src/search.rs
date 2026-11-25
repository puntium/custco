//! Win+/: finding a window by typing some of its name, and going to it.
//!
//! The list (`crate::picker`) has every window there is, the desktop's and the layouts', the
//! most recently used first. A window that's in more than one layout, because it was
//! summoned into another, has a line for each, and the line for whichever of those layouts
//! was up most recently comes first. What's typed narrows the list down without reordering
//! it, so that stays true of what's left. Picking a line brings up the desktop or that
//! layout and focuses the window there.

use smithay::desktop::Window;

use crate::{
    layouts::{LayoutId, Place},
    picker::{self, Picked},
    state::State,
    switcher, titlebar,
};

/// What a line in the list stands for: a window, and the layout to show it in. A window that
/// no layout places, like one of the desktop's or a dialog, has no layout to name.
pub struct Found {
    window: Window,
    layout: Option<LayoutId>,
}

impl State {
    /// Whether one of the lists to pick a window from is up.
    pub fn picker_is_open(&self) -> bool {
        self.summoning.is_open() || self.searching.is_open()
    }

    /// Brings up the list of windows to go to, unless a list is up already or there are no
    /// windows.
    pub fn open_window_search(&mut self) {
        if self.picker_is_open() {
            return;
        }
        let mut windows = self.findable_windows();
        switcher::most_recent_first(&mut windows, |(window, _)| switcher::last_focused(window));

        let mut entries = Vec::new();
        for (window, places) in windows {
            if places.is_empty() {
                let line = self.search_line(&window, None);
                entries.push((
                    Found {
                        window,
                        layout: None,
                    },
                    line,
                ));
                continue;
            }
            for place in places {
                let line = self.search_line(&window, Some(&place));
                entries.push((
                    Found {
                        window: window.clone(),
                        layout: Some(place.layout),
                    },
                    line,
                ));
            }
        }
        if entries.is_empty() {
            return;
        }
        let mut searching = std::mem::take(&mut self.searching);
        self.open_picker(
            &mut searching,
            "window ",
            false,
            entries,
            &self.search_sender,
        );
        self.searching = searching;
    }

    /// Call when a list comes back, to go to what was picked from it.
    pub fn search_picked(&mut self, picked: Picked) {
        if let Some(found) = self.searching.take(picked) {
            self.show_window_in(&found.window, found.layout);
        }
    }

    /// A window's line in the list: the number of the layout the line is for, or the
    /// desktop's for one of its windows, the window's app and title, and where it's a guest
    /// in that layout, whose layout it is. Its icon goes beside it.
    fn search_line(&self, window: &Window, place: Option<&Place>) -> String {
        let (title, app_id) = titlebar::toplevel_names(window);
        let process = titlebar::process_name_of(window);
        let number = place.map(|place| place.number);
        let number = number.or_else(|| self.home_number(window));
        let mut line = picker::window_text(number, &process, app_id.as_deref(), &title);
        if let Some(host) = place.and_then(|place| place.host.as_ref()) {
            let (host_title, host_app_id) = titlebar::toplevel_names(host);
            let host_process = titlebar::process_name_of(host);
            let host = picker::window_text(None, &host_process, host_app_id.as_deref(), "");
            let host = if host.is_empty() { host_title } else { host };
            line.push_str(&beside(&host));
        }
        let ruled = self.window_properties_of(window).icon;
        picker::with_icon(line, ruled.as_deref(), app_id.as_deref())
    }
}

/// What a line ends with when it's for a layout the window is a guest in, which is `host`'s.
fn beside(host: &str) -> String {
    let host = host.replace(['\n', '\r', '\0'], " ");
    if host.is_empty() {
        "  (summoned)".to_owned()
    } else {
        format!("  (beside {host})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guests_line_says_whose_layout_it_is_in() {
        assert_eq!(beside("slack"), "  (beside slack)");
        assert_eq!(beside(""), "  (summoned)");
    }
}
