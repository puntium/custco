//! When to draw each frame for a screen: as late before its vblank as drawing can safely start,
//! so that what clients sent in the meantime makes it in, without missing the vblank.
//!
//! The time set aside before a vblank has two parts, learned separately:
//!
//! - How long the draw itself takes, on the CPU. This is the longest recent draw, and one
//!   slow draw stops counting within a few seconds.
//! - How long has to be left after that, for what the GPU and the kernel still have to do,
//!   which can't be measured from here. A frame that misses the vblank it was drawn for
//!   leaves more, and frames that make it slowly give some back. Where a frame last missed is
//!   remembered for a good while, and no less than a little more than that is left until it's
//!   forgotten, so the same limit isn't found again every few seconds by missing it.
//!
//! Times are on the monotonic clock, the one DRM stamps vblanks with.

use std::time::Duration;

/// The least time left after a draw.
const MARGIN: Duration = Duration::from_micros(1_500);
/// How much more time a missed vblank leaves after a draw.
const MISS_STEP: Duration = Duration::from_micros(1_500);
/// How long after a miss before giving any time back.
const HOLD: Duration = Duration::from_secs(5);
/// How much time each frame that makes its vblank gives back, once past the hold.
const GIVE_BACK: Duration = Duration::from_micros(5);
/// How much more is left after a draw than a frame last missed with, while that's remembered.
const CLEAR: Duration = Duration::from_micros(500);
/// How long a miss is remembered. What the GPU needs changes with what's on screen, so after
/// this long it's worth one missed frame to find out whether less will do again.
const REMEMBER: Duration = Duration::from_secs(600);
/// How long it takes for half of the longest draw to be forgotten, so that one slow draw stops
/// mattering after a few seconds, however few frames there are in them.
const PEAK_HALF_LIFE: Duration = Duration::from_secs(1);
/// How far into the frame drawing starts until anything has been learned, which is where custco
/// used to always start.
const INITIAL_START: f64 = 0.6;
/// How late a draw can start or finish and still count as going to plan. Event loop timers can
/// be up to a millisecond late.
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
    /// Whether the draw went to plan: it started when its slot said to, with the slot worked
    /// out from a vblank just before, and took no longer than draws have been taking. A frame
    /// drawn late was never going to make its vblank, and after a while with no frames the
    /// screen may have drifted from where vblanks were expected, so missing a vblank then says
    /// nothing about how much time has to be left after a draw.
    to_plan: bool,
}

/// How a frame did at reaching the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Landing {
    /// The vblank it was drawn for.
    pub target: Duration,
    /// Whether it got there a vblank or more after that.
    pub late: bool,
    /// Whether its draw went to plan, so that being late or not was something to learn from.
    pub to_plan: bool,
}

#[derive(Debug)]
pub struct Pacer {
    refresh: Duration,
    /// When the latest vblank was, which every later one is a whole number of refreshes after.
    last_vblank: Option<Duration>,
    /// The vblank the latest draw was for. Each draw is for a later vblank than the one before.
    last_target: Option<Duration>,
    /// How long is left between a draw finishing and the vblank it's for.
    spare: Duration,
    /// The longest recent draw, fading as it gets older.
    draw_peak: Duration,
    /// When the latest draw started.
    last_draw: Option<Duration>,
    last_miss: Option<Duration>,
    /// The most time left after a draw that a frame has missed with, and when one last did.
    missed_with: Option<(Duration, Duration)>,
    in_flight: Option<InFlight>,
}

impl Pacer {
    pub fn new(refresh: Duration) -> Self {
        Self {
            refresh,
            last_vblank: None,
            last_target: None,
            spare: refresh.mul_f64(1.0 - INITIAL_START).max(MARGIN),
            draw_peak: Duration::ZERO,
            last_draw: None,
            last_miss: None,
            missed_with: None,
            in_flight: None,
        }
    }

    /// For a change of mode. What was learned about drawing still holds.
    pub fn set_refresh(&mut self, refresh: Duration) {
        self.refresh = refresh;
        self.spare = self.spare.min(refresh);
        self.lose_track();
    }

    /// Forgets when vblanks come, for when they stop for a while, like while another session
    /// has the screens. The next one seen starts the count again.
    pub fn lose_track(&mut self) {
        self.last_vblank = None;
        self.last_target = None;
        self.in_flight = None;
    }

    /// How long before a vblank drawing starts.
    pub fn budget(&self) -> Duration {
        (self.draw_peak + self.spare).min(self.refresh)
    }

    /// How long is left between a draw finishing and the vblank it's for.
    pub fn spare(&self) -> Duration {
        self.spare
    }

    /// How long draws are taken to take: the longest recent one.
    pub fn draw_peak(&self) -> Duration {
        self.draw_peak
    }

    pub fn refresh(&self) -> Duration {
        self.refresh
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
            start: vblank.saturating_sub(self.budget()).max(now),
            vblank,
        }
    }

    /// Notes a draw for `slot` that started at `started` and took `took`, and whether it put a
    /// frame on its way to the screen.
    pub fn drew(&mut self, slot: Slot, started: Duration, took: Duration, queued: bool) {
        self.last_target = Some(slot.vblank);
        let recent = self
            .last_vblank
            .is_some_and(|last| slot.vblank <= last + self.refresh * 2);
        // A draw that ran over ate into the time that was meant to be left after it.
        let finished_by = slot.vblank.saturating_sub(self.spare) + LATE_TOLERANCE;
        self.in_flight = queued.then_some(InFlight {
            vblank: slot.vblank,
            to_plan: recent
                && started <= slot.start + LATE_TOLERANCE
                && started + took <= finished_by,
        });

        let since = self
            .last_draw
            .map_or(Duration::ZERO, |last| started.saturating_sub(last));
        let remembered = 0.5f64.powf(since.as_secs_f64() / PEAK_HALF_LIFE.as_secs_f64());
        self.draw_peak = took.max(self.draw_peak.mul_f64(remembered));
        self.last_draw = Some(started);
    }

    /// Notes a vblank at `time`, and says how the frame it put on screen did, if there was one.
    pub fn presented(&mut self, time: Duration) -> Option<Landing> {
        self.last_vblank = Some(time);
        let frame = self.in_flight.take()?;
        let late = time > frame.vblank + self.refresh / 2;
        if frame.to_plan {
            if late {
                let level = self
                    .remembered_miss(time)
                    .map_or(self.spare, |level| level.max(self.spare));
                self.missed_with = Some((level, time));
                self.spare = (self.spare + MISS_STEP).min(self.refresh);
                self.last_miss = Some(time);
            } else if self
                .last_miss
                .is_none_or(|miss| time.saturating_sub(miss) >= HOLD)
            {
                self.spare = self
                    .spare
                    .saturating_sub(GIVE_BACK)
                    .max(self.least_spare(time));
            }
        }
        Some(Landing {
            target: frame.vblank,
            late,
            to_plan: frame.to_plan,
        })
    }

    /// The time left after a draw that a frame last missed with, if that's still remembered
    /// at `now`.
    fn remembered_miss(&self, now: Duration) -> Option<Duration> {
        self.missed_with
            .filter(|(_, when)| now.saturating_sub(*when) < REMEMBER)
            .map(|(level, _)| level)
    }

    /// The least time to leave after a draw at `now`.
    fn least_spare(&self, now: Duration) -> Duration {
        let learned = self
            .remembered_miss(now)
            .map_or(Duration::ZERO, |level| level + CLEAR);
        MARGIN.max(learned).min(self.refresh)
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

    /// Draws `frames` frames one after another, each taking half a millisecond, on a screen
    /// where a frame misses its vblank unless `needs` is left after its draw. Returns how many
    /// missed.
    fn draw_frames(pacer: &mut Pacer, frames: usize, needs: Duration) -> usize {
        let took = ms(0.5);
        let mut missed = 0;
        for _ in 0..frames {
            let last = pacer.last_vblank.unwrap();
            // The vblank's event is handled before the time it's stamped with.
            let slot = pacer.slot(last - ms(0.3));
            pacer.drew(slot, slot.start, took, true);
            if slot.start + took + needs <= slot.vblank {
                pacer.presented(slot.vblank);
            } else {
                missed += 1;
                pacer.presented(slot.vblank + REFRESH);
            }
        }
        missed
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
        assert_eq!(slot.start, slot.vblank - pacer.budget());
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
        assert_eq!(slot.start, slot.vblank - pacer.budget());
    }

    #[test]
    fn keeps_its_place_when_vblanks_come_a_little_later_than_expected() {
        let mut pacer = seen_vblank_at(ms(100.0));
        let before = pacer.spare;
        for _ in 0..100 {
            let last = pacer.last_vblank.unwrap();
            // The vblank's event is handled before the time it's stamped with.
            let slot = pacer.slot(last - ms(0.3));
            assert_eq!(slot.vblank, last + REFRESH);
            pacer.drew(slot, slot.start, ms(0.5), true);
            pacer.presented(slot.vblank + Duration::from_micros(1));
        }
        assert!(pacer.spare <= before);
    }

    #[test]
    fn a_missed_vblank_leaves_more_time_after_the_draw() {
        let mut pacer = seen_vblank_at(ms(100.0));
        let before = pacer.spare;
        let slot = pacer.slot(ms(101.0));
        pacer.drew(slot, slot.start, ms(0.5), true);
        let landing = pacer.presented(slot.vblank + REFRESH);
        assert_eq!(pacer.spare, before + MISS_STEP);
        assert_eq!(
            landing,
            Some(Landing {
                target: slot.vblank,
                late: true,
                to_plan: true
            })
        );
    }

    #[test]
    fn a_late_draw_missing_its_vblank_changes_nothing() {
        let mut pacer = seen_vblank_at(ms(100.0));
        let before = pacer.spare;
        let slot = pacer.slot(ms(101.0));
        pacer.drew(slot, slot.start + ms(2.0), ms(0.5), true);
        let landing = pacer.presented(slot.vblank + REFRESH);
        assert_eq!(pacer.spare, before);
        assert!(landing.is_some_and(|landing| landing.late && !landing.to_plan));
    }

    #[test]
    fn a_slow_draw_missing_its_vblank_changes_nothing() {
        let mut pacer = seen_vblank_at(ms(100.0));
        draw_frames(&mut pacer, 10, ms(1.0));
        let before = pacer.spare;
        let slot = pacer.slot(pacer.last_vblank.unwrap());
        pacer.drew(slot, slot.start, ms(6.0), true);
        pacer.presented(slot.vblank + REFRESH);
        assert_eq!(pacer.spare, before);
    }

    #[test]
    fn a_miss_after_a_quiet_spell_changes_nothing() {
        let mut pacer = seen_vblank_at(ms(0.0));
        let before = pacer.spare;
        let slot = pacer.slot(ms(5_000.0));
        pacer.drew(slot, slot.start, ms(0.5), true);
        pacer.presented(slot.vblank + REFRESH);
        assert_eq!(pacer.spare, before);
    }

    #[test]
    fn no_frame_on_its_way_means_nothing_landed() {
        let mut pacer = seen_vblank_at(ms(100.0));
        let slot = pacer.slot(ms(101.0));
        pacer.drew(slot, slot.start, ms(0.5), false);
        assert_eq!(pacer.presented(slot.vblank), None);
    }

    #[test]
    fn frames_that_make_it_give_time_back_down_to_the_margin() {
        let mut pacer = seen_vblank_at(ms(100.0));
        assert!(pacer.spare > MARGIN);
        let missed = draw_frames(&mut pacer, 10_000, ms(1.0));
        assert_eq!(missed, 0);
        assert_eq!(pacer.spare, MARGIN);
        assert_eq!(pacer.budget(), ms(0.5) + MARGIN);
    }

    #[test]
    fn holds_on_to_time_for_a_while_after_a_miss() {
        let mut pacer = seen_vblank_at(ms(0.0));
        let slot = pacer.slot(ms(0.1));
        pacer.drew(slot, slot.start, ms(0.5), true);
        pacer.presented(slot.vblank + REFRESH);
        let after_miss = pacer.spare;

        let slot = pacer.slot(pacer.last_vblank.unwrap() + ms(0.1));
        pacer.drew(slot, slot.start, ms(0.5), true);
        pacer.presented(slot.vblank);
        assert_eq!(pacer.spare, after_miss);
    }

    #[test]
    fn stays_clear_of_where_a_frame_missed() {
        let mut pacer = seen_vblank_at(ms(100.0));
        // Two and a half minutes of frames, on a screen that needs more than the margin.
        let missed = draw_frames(&mut pacer, 18_000, ms(2.2));
        assert_eq!(missed, 1);
        let (level, _) = pacer.missed_with.unwrap();
        assert!(level < ms(2.2));
        assert_eq!(pacer.spare, level + CLEAR);
    }

    #[test]
    fn a_miss_at_the_same_place_moves_further_clear() {
        let mut pacer = seen_vblank_at(ms(100.0));
        draw_frames(&mut pacer, 18_000, ms(2.2));
        let settled = pacer.spare;
        // The screen starts needing a little more than where things had settled.
        let missed = draw_frames(&mut pacer, 18_000, settled + ms(0.1));
        assert_eq!(missed, 1);
        assert_eq!(pacer.spare, settled + CLEAR);
    }

    #[test]
    fn tries_for_less_again_once_a_miss_is_forgotten() {
        let mut pacer = seen_vblank_at(ms(100.0));
        draw_frames(&mut pacer, 18_000, ms(2.2));
        // Eleven minutes on, the screen needs less than it did.
        let missed = draw_frames(&mut pacer, 80_000, ms(1.0));
        assert_eq!(missed, 0);
        assert_eq!(pacer.spare, MARGIN);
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
    fn a_slow_draw_sets_time_aside_only_while_its_remembered() {
        let mut pacer = seen_vblank_at(ms(100.0));
        draw_frames(&mut pacer, 1_000, ms(1.0));
        let settled = pacer.budget();

        let slot = pacer.slot(pacer.last_vblank.unwrap());
        pacer.drew(slot, slot.start, ms(7.0), true);
        pacer.presented(slot.vblank + REFRESH);
        assert_eq!(pacer.budget(), REFRESH);

        // Five seconds of frames later, with nothing given back for any of them.
        draw_frames(&mut pacer, 600, ms(1.0));
        assert!(pacer.budget() < settled + ms(0.3));
    }

    #[test]
    fn never_sets_aside_more_than_a_frame() {
        let mut pacer = seen_vblank_at(ms(0.0));
        let slot = pacer.slot(ms(0.1));
        pacer.drew(slot, slot.start, ms(20.0), true);
        assert_eq!(pacer.budget(), REFRESH);
    }
}
