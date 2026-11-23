//! Telling a window that's a tab pulled out of another window from one the user launched, so
//! that it can join the layout it was pulled from rather than get a layout of its own.
//!
//! Chrome says when this is happening, in its own way. Pulling a tab out of the tab bar starts
//! a drag and drop whose data is in a format only Chrome's tab bars take, and the window for
//! the tab appears once the drag is dropped somewhere that isn't a tab bar. So a window from
//! the client that had such a drag going, or that dropped one a moment ago, is the tab's.
//!
//! A drag that ends on another window's tab bar leaves no window to come. Chrome's tab bars
//! are the only things that take such a drop, so a drop that was taken is one of those, and
//! the tab is forgotten.

use std::time::{Duration, Instant};

use smithay::{
    desktop::Window,
    reexports::wayland_server::{
        backend::ClientId, protocol::wl_data_source::WlDataSource, Resource,
    },
    wayland::selection::data_device::with_source_metadata,
};

use crate::{layouts::LayoutId, state::State};

/// The formats Chrome gives a drag that's a tab on its way out of a window. The first is for
/// when the compositor has no protocol for dragging a whole window about, which custco
/// hasn't, and the second is for when it has.
const TAB_DRAGS: [&str; 2] = ["chromium/x-window-drag", "chromium/x-window"];

/// How long after a tab is dropped its window can take to open.
const WINDOW_WAIT: Duration = Duration::from_secs(3);

/// A tab that has been pulled out of a window, whose own window hasn't opened yet.
pub struct TearOff {
    client: ClientId,
    /// The layout that was up when it was pulled out.
    layout: LayoutId,
    /// When it was dropped, once it has been.
    dropped: Option<Instant>,
}

fn is_tab_drag(mime_types: &[String]) -> bool {
    mime_types
        .iter()
        .any(|mime| TAB_DRAGS.contains(&mime.as_str()))
}

/// Whether a tab that was dropped at `dropped`, or is still being dragged, could have its
/// window open at `now`.
fn still_expected(dropped: Option<Instant>, now: Instant) -> bool {
    dropped.is_none_or(|dropped| now.saturating_duration_since(dropped) < WINDOW_WAIT)
}

impl State {
    /// Call when a client starts a drag and drop, with what it's dragging.
    pub fn drag_started(&mut self, source: Option<&WlDataSource>) {
        // Whatever tab was on its way out before, this drag isn't that one.
        self.tear_off = None;
        let Some(source) = source else {
            return;
        };
        let is_tab = with_source_metadata(source, |data| is_tab_drag(&data.mime_types));
        if !is_tab.unwrap_or(false) {
            return;
        }
        let (Some(client), Some(layout)) = (source.client(), self.layout_up()) else {
            return;
        };
        tracing::info!(layout, "a tab is being pulled out of a window");
        self.tear_off = Some(TearOff {
            client: client.id(),
            layout,
            dropped: None,
        });
    }

    /// Call when a drag and drop that a client started ends. `taken` is whether whatever it
    /// was dropped on took it, which for a tab means it went into another window's tab bar
    /// and has no window of its own to come.
    pub fn drag_dropped(&mut self, taken: bool) {
        let Some(tear_off) = &mut self.tear_off else {
            return;
        };
        tracing::info!(taken, "the tab that was pulled out was dropped");
        if taken {
            self.tear_off = None;
        } else {
            tear_off.dropped = Some(Instant::now());
        }
    }

    /// The layout a new window should join because it's a tab that was pulled out of a window
    /// there. A tab has one window, so the next window isn't taken for the same tab's.
    pub fn torn_off_from(&mut self, window: &Window) -> Option<LayoutId> {
        let client = window.toplevel()?.wl_surface().client()?.id();
        let tear_off = self
            .tear_off
            .take_if(|tear_off| tear_off.client == client)?;
        still_expected(tear_off.dropped, Instant::now()).then_some(tear_off.layout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drag_is_a_tabs_when_it_has_one_of_chromes_formats_for_that() {
        let formats = |mimes: &[&str]| mimes.iter().map(|m| m.to_string()).collect::<Vec<_>>();
        assert!(is_tab_drag(&formats(&["chromium/x-window-drag"])));
        assert!(is_tab_drag(&formats(&["text/plain", "chromium/x-window"])));
        assert!(!is_tab_drag(&formats(&["text/plain", "text/uri-list"])));
        assert!(!is_tab_drag(&[]));
    }

    #[test]
    fn a_tabs_window_is_expected_during_the_drag_and_for_a_while_after_the_drop() {
        let dropped = Instant::now();
        assert!(still_expected(None, dropped));
        assert!(still_expected(Some(dropped), dropped));
        assert!(still_expected(Some(dropped), dropped + WINDOW_WAIT / 2));
        assert!(!still_expected(Some(dropped), dropped + WINDOW_WAIT));
    }
}
