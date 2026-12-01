//! Windows asking for attention. Wayland has no request of its own for this, the way X11 has
//! its urgency hint: an app asks for its window to be brought to the front, through
//! xdg-activation, and when the compositor won't do that, because the app has no recent
//! input to show for it, the window is marked as wanting attention instead. That's what
//! mutter, KWin, sway and niri do too. The mark stays until the window is focused, and
//! meanwhile the task bar lights up the window's button, if it's one of the desktop's.

use std::cell::Cell;

use smithay::desktop::Window;

#[derive(Default)]
struct Attention(Cell<bool>);

fn of(window: &Window) -> &Attention {
    window.user_data().get_or_insert(Attention::default)
}

/// Marks `window` as wanting attention. Returns whether it wasn't already.
pub fn ask(window: &Window) -> bool {
    !of(window).0.replace(true)
}

/// Takes the mark off `window`. Returns whether it had one.
pub fn clear(window: &Window) -> bool {
    of(window).0.replace(false)
}

pub fn wanted_by(window: &Window) -> bool {
    of(window).0.get()
}
