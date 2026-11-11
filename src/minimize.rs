//! Minimizing, which only ever happens because an app asks for it. A minimized window is taken
//! out of the space, so it isn't drawn, can't be clicked and gets no frame callbacks, and the
//! window switcher is the way back to it.

use smithay::{
    desktop::Window,
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::state::State;

/// A minimized window, and where it was.
pub struct Minimized {
    pub window: Window,
    location: Point<i32, Logical>,
}

impl State {
    /// Hides `window` until the switcher brings it back.
    pub fn minimize(&mut self, window: &Window) {
        let Some(location) = self.space.element_location(window) else {
            return;
        };
        self.drop_resize_anchor(window);
        self.drop_squeeze(window);
        self.space.unmap_elem(window);
        window.set_activated(false);
        if let Some(toplevel) = window.toplevel() {
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        }
        self.minimized.push(Minimized {
            window: window.clone(),
            location,
        });

        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        let focused = keyboard.current_focus().is_some_and(|surface| {
            window
                .toplevel()
                .is_some_and(|t| *t.wl_surface() == surface)
        });
        if focused {
            self.focus_topmost_window(SERIAL_COUNTER.next_serial());
        }
        // Whatever was under the window is under the pointer now.
        let time = self.start_time.elapsed().as_millis() as u32;
        self.move_pointer(self.pointer_location(), time);
    }

    /// Shows a minimized window again where it was, on top and focused.
    pub fn unminimize(&mut self, window: &Window) {
        let Some(index) = self.minimized.iter().position(|m| m.window == *window) else {
            return;
        };
        let Minimized { window, location } = self.minimized.remove(index);
        self.map_window(&window, location, false);
        self.note_shown_here(&window);
        // Its output may have changed or gone while it was hidden.
        self.refit_fullscreen(&window);
        self.rescue_window(&window);
        self.fit_window(&window);
        self.focus_window(&window, SERIAL_COUNTER.next_serial());
    }

    pub fn is_minimized(&self, window: &Window) -> bool {
        self.minimized.iter().any(|m| m.window == *window)
    }

    /// Minimized windows, the most recently minimized first.
    pub fn minimized_windows(&self) -> impl Iterator<Item = &Window> {
        self.minimized.iter().rev().map(|m| &m.window)
    }

    /// Forgets a minimized window that has closed.
    pub fn forget_minimized(&mut self, window: &Window) {
        self.minimized.retain(|m| m.window != *window);
    }
}
