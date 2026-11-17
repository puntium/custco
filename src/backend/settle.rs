//! Waiting for a newly plugged-in screen to stay plugged in before using it.
//!
//! While a dock settles, a connector can report a screen and take it back within milliseconds.
//! Lighting such a screen announces it to every app and withdraws it again straight away, and
//! apps handle that badly: Chrome's GTK side crashes when the answer to a question about a
//! screen arrives after the screen has gone. So a screen is only lit once its connector has
//! reported it for a while, and one that's gone again before then is never seen by apps at all.

use std::{
    collections::HashMap,
    hash::Hash,
    time::{Duration, Instant},
};

/// How long a screen must have been plugged in before it's lit. The flaps seen while docking
/// were over within half a second, and a second's wait is lost in how long a monitor takes to
/// wake up anyway.
pub const SETTLE: Duration = Duration::from_secs(1);

/// When each connector, of type `K`, started reporting the screen it has now.
#[derive(Debug)]
pub struct Settling<K> {
    since: HashMap<K, Instant>,
    /// Whether a look has been taken yet. The screens found by the first one are used at once,
    /// as they were there before custco started.
    looked: bool,
}

impl<K> Default for Settling<K> {
    fn default() -> Self {
        Self {
            since: HashMap::new(),
            looked: false,
        }
    }
}

impl<K: Copy + Eq + Hash> Settling<K> {
    /// Takes in which connectors have a screen plugged in at `now`. One that had none at the
    /// last look starts settling, and one that has lost its screen starts over when it next
    /// gets one.
    pub fn look(&mut self, connected: &[K], now: Instant) {
        self.since.retain(|key, _| connected.contains(key));
        for key in connected {
            let since = if self.looked {
                now
            } else {
                now.checked_sub(SETTLE).unwrap_or(now)
            };
            self.since.entry(*key).or_insert(since);
        }
        self.looked = true;
    }

    /// Whether the screen on `key` has been plugged in for long enough to use.
    pub fn is_settled(&self, key: K, now: Instant) -> bool {
        self.since
            .get(&key)
            .is_some_and(|since| now.saturating_duration_since(*since) >= SETTLE)
    }

    /// How long until the next screen that's still settling has settled, if any is.
    pub fn next_due(&self, now: Instant) -> Option<Duration> {
        self.since
            .values()
            .map(|since| SETTLE.saturating_sub(now.saturating_duration_since(*since)))
            .filter(|left| !left.is_zero())
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOMENT: Duration = Duration::from_millis(17);

    /// A time far enough from the clock's start for the first look to backdate from.
    fn start() -> Instant {
        Instant::now() + SETTLE
    }

    #[test]
    fn screens_there_at_startup_are_used_at_once() {
        let now = start();
        let mut settling = Settling::default();
        settling.look(&[1], now);
        assert!(settling.is_settled(1, now));
        assert_eq!(settling.next_due(now), None);
    }

    #[test]
    fn a_newly_plugged_in_screen_waits_until_it_has_settled() {
        let now = start();
        let mut settling = Settling::default();
        settling.look(&[1], now);

        settling.look(&[1, 2], now);
        assert!(settling.is_settled(1, now));
        assert!(!settling.is_settled(2, now));
        assert_eq!(settling.next_due(now), Some(SETTLE));

        let later = now + SETTLE - MOMENT;
        assert!(!settling.is_settled(2, later));
        assert_eq!(settling.next_due(later), Some(MOMENT));

        let settled = now + SETTLE;
        settling.look(&[1, 2], settled);
        assert!(settling.is_settled(2, settled));
        assert_eq!(settling.next_due(settled), None);
    }

    #[test]
    fn a_screen_that_comes_and_goes_in_a_moment_is_never_used() {
        let now = start();
        let mut settling = Settling::default();
        settling.look(&[1], now);

        settling.look(&[1, 2], now);
        settling.look(&[1], now + MOMENT);
        assert!(!settling.is_settled(2, now + SETTLE));
        assert_eq!(settling.next_due(now + MOMENT), None);
    }

    #[test]
    fn a_screen_that_comes_back_starts_settling_again() {
        let now = start();
        let mut settling = Settling::default();
        settling.look(&[1], now);

        settling.look(&[1, 2], now);
        settling.look(&[1], now + MOMENT);
        let back = now + SETTLE - MOMENT;
        settling.look(&[1, 2], back);
        assert!(!settling.is_settled(2, now + SETTLE));
        assert!(settling.is_settled(2, back + SETTLE));
    }
}
