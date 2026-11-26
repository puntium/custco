//! When to draw each frame for a screen: as late before its vblank as drawing can safely start,
//! so that what clients sent in the meantime makes it in, without missing the vblank.
//!
//! How long drawing takes isn't known up front, and part of it happens on the GPU after custco
//! has moved on, so the time set aside for it is learned. It never drops below the longest
//! recent draw measured on the CPU, with a margin. Past that, a frame that misses the vblank it
//! was drawn for sets more time aside, and frames that make it slowly give some back.
//!
//! Times are on the monotonic clock, the one DRM stamps vblanks with.

use std::time::Duration;

/// Set aside on top of the longest recent draw, for what the GPU does after it.
const MARGIN: Duration = Duration::from_millis(1);
/// How much more time a missed vblank sets aside.
const MISS_STEP: Duration = Duration::from_micros(1_500);
/// How long after a miss before giving any time back.
const HOLD: Duration = Duration::from_secs(5);
/// How much time each frame that makes its vblank gives back, once past the hold.
const GIVE_BACK: Duration = Duration::from_micros(5);
/// How long it takes for half of the longest draw to be forgotten, so that one slow draw stops
/// mattering after a few seconds, however few frames there are in them.
const PEAK_HALF_LIFE: Duration = Duration::from_secs(1);
/// How far into the frame drawing starts until anything has been learned, which is where custco
/// used to always start.
const INITIAL_START: f64 = 0.6;
/// How late a draw can start and still count as on time. Event loop timers can be up to a
/// millisecond late.
const LATE_TOLERANCE: Duration = Duration::from_millis(1);

/// A time to start drawing, and the vblank that drawing is for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slot {
    pub start: Duration,
    pub vblank: Duration,
}

/// A frame on its way to the screen.
#[derive(Debug, Clone, Copy)]
struct InFlight {
    vblank: Duration,
    /// Whether drawing started when its slot said to, with the slot worked out from a vblank
    /// just before. A frame drawn late was never going to make its vblank, and after a while
    /// with no frames the screen may have drifted from where vblanks were expected, so missing
    /// a vblank then says nothing about how long drawing takes.
    on_time: bool,
}

#[derive(Debug)]
pub struct Pacer {
    refresh: Duration,
    /// When the latest vblank was, which every later one is a whole number of refreshes after.
    last_vblank: Option<Duration>,
    /// The vblank the latest draw was for. Each draw is for a later vblank than the one before.
    last_target: Option<Duration>,
    /// How long before a vblank drawing starts.
    budget: Duration,
    /// The longest recent draw, fading as it gets older.
    draw_peak: Duration,
    /// When the latest draw started.
    last_draw: Option<Duration>,
    last_miss: Option<Duration>,
    in_flight: Option<InFlight>,
}

impl Pacer {
    pub fn new(refresh: Duration) -> Self {
        Self {
            refresh,
            last_vblank: None,
            last_target: None,
            budget: refresh.mul_f64(1.0 - INITIAL_START),
            draw_peak: Duration::ZERO,
            last_draw: None,
            last_miss: None,
            in_flight: None,
        }
    }

    /// For a change of mode. What was learned about drawing still holds.
    pub fn set_refresh(&mut self, refresh: Duration) {
        self.refresh = refresh;
        self.budget = self.budget.min(refresh);
        self.lose_track();
    }

    /// Forgets when vblanks come, for when they stop for a while, like while another session
    /// has the screens. The next one seen starts the count again.
    pub fn lose_track(&mut self) {
        self.last_vblank = None;
        self.last_target = None;
        self.in_flight = None;
    }

    /// When to draw next. That's for the first vblank after `now` that hasn't been drawn for,
    /// starting the budget before it, or right away if that's already passed. Until a vblank has
    /// been seen there's no telling when they come, so that's right away too.
    ///
    /// The latest vblank is never the one to draw for, even when `now` is before it. Hardware
    /// stamps a vblank with when its first line reaches the screen, which is a little after
    /// its event comes in, so right after a vblank the clock is still short of it.
    pub fn slot(&self, now: Duration) -> Slot {
        let Some(last) = self.last_vblank else {
            return Slot {
                start: now,
                vblank: now + self.refresh,
            };
        };
        let after = self.last_target.unwrap_or(now).max(now).max(last);
        let vblank = next_after(last, self.refresh, after);
        Slot {
            start: vblank.saturating_sub(self.budget).max(now),
            vblank,
        }
    }

    /// Notes a draw for `slot` that started at `started` and took `took`, and whether it put a
    /// frame on its way to the screen.
    pub fn drew(&mut self, slot: Slot, started: Duration, took: Duration, queued: bool) {
        self.last_target = Some(slot.vblank);
        let since = self
            .last_draw
            .map_or(Duration::ZERO, |last| started.saturating_sub(last));
        let remembered = 0.5f64.powf(since.as_secs_f64() / PEAK_HALF_LIFE.as_secs_f64());
        self.draw_peak = took.max(self.draw_peak.mul_f64(remembered));
        self.last_draw = Some(started);
        self.budget = self.budget.max(self.floor());
        let recent = self
            .last_vblank
            .is_some_and(|last| slot.vblank <= last + self.refresh * 2);
        self.in_flight = queued.then_some(InFlight {
            vblank: slot.vblank,
            on_time: recent && started <= slot.start + LATE_TOLERANCE,
        });
    }

    /// Notes a vblank at `time` that put the frame in flight on screen.
    pub fn presented(&mut self, time: Duration) {
        self.last_vblank = Some(time);
        let Some(frame) = self.in_flight.take() else {
            return;
        };
        if !frame.on_time {
            return;
        }

        if time > frame.vblank + self.refresh / 2 {
            self.budget = (self.budget + MISS_STEP).min(self.refresh);
            self.last_miss = Some(time);
        } else if self
            .last_miss
            .is_none_or(|miss| time.saturating_sub(miss) >= HOLD)
        {
            self.budget = self.budget.saturating_sub(GIVE_BACK).max(self.floor());
        }
    }

    /// The least time drawing gets.
    fn floor(&self) -> Duration {
        (self.draw_peak + MARGIN).min(self.refresh)
    }
}

/// The first vblank strictly after `time`, given one at `last` and `refresh` between them.
fn next_after(last: Duration, refresh: Duration, time: Duration) -> Duration {
    if time < last || refresh.is_zero() {
        return last;
    }
    let periods = (time - last).as_nanos() / refresh.as_nanos() + 1;
    last + refresh * periods as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFRESH: Duration = Duration::from_nanos(8_333_333);

    fn ms(ms: f64) -> Duration {
        Duration::from_secs_f64(ms / 1000.0)
    }

    fn seen_vblank_at(time: Duration) -> Pacer {
        let mut pacer = Pacer::new(REFRESH);
        pacer.presented(time);
        pacer
    }

    #[test]
    fn draws_right_away_before_any_vblank() {
        let pacer = Pacer::new(REFRESH);
        assert_eq!(pacer.slot(ms(5.0)).start, ms(5.0));
    }

    #[test]
    fn starts_the_budget_before_the_next_vblank() {
        let pacer = seen_vblank_at(ms(100.0));
        let slot = pacer.slot(ms(101.0));
        assert_eq!(slot.vblank, ms(100.0) + REFRESH);
        assert_eq!(slot.start, slot.vblank - pacer.budget);
    }

    #[test]
    fn lines_up_with_vblanks_long_after_the_last() {
        let pacer = seen_vblank_at(ms(100.0));
        let slot = pacer.slot(ms(100.0) + REFRESH * 50 + ms(1.0));
        assert_eq!(slot.vblank, ms(100.0) + REFRESH * 51);
    }

    #[test]
    fn draws_right_away_when_the_start_has_passed() {
        let pacer = seen_vblank_at(ms(100.0));
        let late = ms(100.0) + REFRESH - ms(0.5);
        let slot = pacer.slot(late);
        assert_eq!(slot.start, late);
        assert_eq!(slot.vblank, ms(100.0) + REFRESH);
    }

    #[test]
    fn never_draws_twice_for_the_same_vblank() {
        let mut pacer = seen_vblank_at(ms(100.0));
        let slot = pacer.slot(ms(101.0));
        pacer.drew(slot, slot.start, ms(0.5), false);
        let next = pacer.slot(slot.start + ms(0.6));
        assert_eq!(next.vblank, slot.vblank + REFRESH);
    }

    #[test]
    fn draws_for_the_vblank_after_one_stamped_ahead_of_the_clock() {
        let pacer = seen_vblank_at(ms(100.0));
        let slot = pacer.slot(ms(99.7));
        assert_eq!(slot.vblank, ms(100.0) + REFRESH);
        assert_eq!(slot.start, slot.vblank - pacer.budget);
    }

    #[test]
    fn keeps_its_place_when_vblanks_come_a_little_later_than_expected() {
        let mut pacer = seen_vblank_at(ms(100.0));
        let before = pacer.budget;
        for _ in 0..100 {
            let last = pacer.last_vblank.unwrap();
            // The vblank's event is handled before the time it's stamped with.
            let slot = pacer.slot(last - ms(0.3));
            assert_eq!(slot.vblank, last + REFRESH);
            pacer.drew(slot, slot.start, ms(0.5), true);
            pacer.presented(slot.vblank + Duration::from_micros(1));
        }
        assert!(pacer.budget <= before);
    }

    #[test]
    fn a_missed_vblank_sets_more_time_aside() {
        let mut pacer = seen_vblank_at(ms(100.0));
        let before = pacer.budget;
        let slot = pacer.slot(ms(101.0));
        pacer.drew(slot, slot.start, ms(0.5), true);
        pacer.presented(slot.vblank + REFRESH);
        assert_eq!(pacer.budget, before + MISS_STEP);
    }

    #[test]
    fn a_late_draw_missing_its_vblank_changes_nothing() {
        let mut pacer = seen_vblank_at(ms(100.0));
        let before = pacer.budget;
        let slot = pacer.slot(ms(101.0));
        pacer.drew(slot, slot.start + ms(2.0), ms(0.5), true);
        pacer.presented(slot.vblank + REFRESH);
        assert_eq!(pacer.budget, before);
    }

    #[test]
    fn a_miss_after_a_quiet_spell_changes_nothing() {
        let mut pacer = seen_vblank_at(ms(0.0));
        let before = pacer.budget;
        let slot = pacer.slot(ms(5_000.0));
        pacer.drew(slot, slot.start, ms(0.5), true);
        pacer.presented(slot.vblank + REFRESH);
        assert_eq!(pacer.budget, before);
    }

    #[test]
    fn frames_that_make_it_give_time_back_down_to_the_longest_draw() {
        let mut pacer = seen_vblank_at(ms(0.0));
        for _ in 0..10_000 {
            let slot = pacer.slot(pacer.last_vblank.unwrap() + ms(0.1));
            pacer.drew(slot, slot.start, ms(1.0), true);
            pacer.presented(slot.vblank);
        }
        assert!(pacer.budget >= ms(1.0) + MARGIN);
        assert!(pacer.budget < ms(2.1));
    }

    #[test]
    fn holds_on_to_time_for_a_while_after_a_miss() {
        let mut pacer = seen_vblank_at(ms(0.0));
        let slot = pacer.slot(ms(0.1));
        pacer.drew(slot, slot.start, ms(0.5), true);
        pacer.presented(slot.vblank + REFRESH);
        let after_miss = pacer.budget;

        let slot = pacer.slot(pacer.last_vblank.unwrap() + ms(0.1));
        pacer.drew(slot, slot.start, ms(0.5), true);
        pacer.presented(slot.vblank);
        assert_eq!(pacer.budget, after_miss);
    }

    #[test]
    fn a_slow_draw_is_forgotten_with_time() {
        let mut pacer = seen_vblank_at(ms(0.0));
        let slot = pacer.slot(ms(0.1));
        pacer.drew(slot, ms(0.1), ms(8.0), false);
        let slot = pacer.slot(ms(3_000.0));
        pacer.drew(slot, ms(3_000.1), ms(0.5), false);
        // Three half-lives on, an 8ms draw counts for 1ms.
        assert!((pacer.draw_peak.as_secs_f64() - 0.001).abs() < 1e-6);
    }

    #[test]
    fn never_sets_aside_more_than_a_frame() {
        let mut pacer = seen_vblank_at(ms(0.0));
        let slot = pacer.slot(ms(0.1));
        pacer.drew(slot, slot.start, ms(20.0), true);
        assert_eq!(pacer.budget, REFRESH);
    }
}
