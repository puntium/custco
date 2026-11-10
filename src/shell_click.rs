//! Clicks on the shell, meaning the layer surfaces drawn over the windows, like a panel or a
//! notification, and their popups. A click there is often what makes some other app want to
//! show its window, as when its notification is clicked, but that app has no recent input of
//! its own to make an activation token with. So one click on the shell lets through one
//! activation token that would be refused, for a short while after the click.

use std::time::{Duration, Instant};

/// How long after a click on the shell an activation token that would be refused still works.
/// The shell may take a moment to act on the click, as a notification that animates away
/// first does, and then the app has to hear about it and ask.
const GRANT_TIME: Duration = Duration::from_millis(1500);

#[derive(Default)]
pub struct ShellClick {
    /// The button that went down on the shell, until it comes back up.
    pressed: Option<u32>,
    /// When the last click on the shell finished, until an activation uses it up.
    clicked: Option<Instant>,
}

impl ShellClick {
    /// Notes a button going down, on the shell or anywhere else.
    pub fn press(&mut self, button: u32, on_shell: bool) {
        self.pressed = on_shell.then_some(button);
    }

    /// Notes a button coming up, and returns whether that finished a click on the shell. The
    /// click counts from here rather than from the press, since letting go is what shells
    /// act on.
    pub fn release(&mut self, button: u32, now: Instant) -> bool {
        let finished = self.pressed == Some(button);
        if finished {
            self.pressed = None;
            self.clicked = Some(now);
        }
        finished
    }

    /// Whether the shell was clicked just before `now`. Asking uses the click up, so it lets
    /// only one token through.
    pub fn take_grant(&mut self, now: Instant) -> bool {
        self.clicked
            .take()
            .is_some_and(|clicked| now.saturating_duration_since(clicked) < GRANT_TIME)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: u32 = 0x110;
    const RIGHT: u32 = 0x111;

    fn clicked(on_shell: bool, now: Instant) -> ShellClick {
        let mut click = ShellClick::default();
        click.press(LEFT, on_shell);
        click.release(LEFT, now);
        click
    }

    #[test]
    fn a_click_on_the_shell_grants_one_activation() {
        let start = Instant::now();
        let mut click = clicked(true, start);
        assert!(click.take_grant(start + Duration::from_millis(500)));
        assert!(!click.take_grant(start + Duration::from_millis(600)));
    }

    #[test]
    fn a_click_anywhere_else_grants_nothing() {
        let start = Instant::now();
        assert!(!clicked(false, start).take_grant(start));
        assert!(!ShellClick::default().take_grant(start));
    }

    #[test]
    fn the_grant_runs_out() {
        let start = Instant::now();
        assert!(!clicked(true, start).take_grant(start + GRANT_TIME));
        // And a grant that ran out doesn't come back.
        let mut click = clicked(true, start);
        assert!(!click.take_grant(start + GRANT_TIME));
        assert!(!click.take_grant(start));
    }

    #[test]
    fn the_grant_starts_when_the_button_comes_up() {
        let start = Instant::now();
        let mut click = ShellClick::default();
        click.press(LEFT, true);
        assert!(!click.take_grant(start));
        // Held for a long time, then let go.
        let release = start + Duration::from_secs(10);
        click.release(LEFT, release);
        assert!(click.take_grant(release + Duration::from_millis(500)));
    }

    #[test]
    fn only_the_button_that_pressed_the_shell_finishes_the_click() {
        let start = Instant::now();
        let mut click = ShellClick::default();
        click.press(LEFT, true);
        assert!(!click.release(RIGHT, start));
        assert!(!click.take_grant(start));
        // One release makes one click.
        assert!(click.release(LEFT, start));
        assert!(!click.release(LEFT, start + Duration::from_secs(60)));
        assert!(click.take_grant(start + Duration::from_millis(100)));
    }

    #[test]
    fn a_press_elsewhere_forgets_a_press_on_the_shell() {
        let start = Instant::now();
        let mut click = ShellClick::default();
        click.press(LEFT, true);
        click.press(RIGHT, false);
        assert!(!click.release(LEFT, start));
        assert!(!click.take_grant(start));
    }
}
