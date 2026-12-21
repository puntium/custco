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
//! With VRR on, a screen shows a frame whenever one comes, as long as a refresh has gone by
//! since the frame before. So vblanks aren't a refresh apart any more:
//!
//! - After a quiet spell there's no vblank to wait for. A frame is drawn at once, and is taken
//!   to reach the screen as soon as the draw and what comes after it are done.
//! - While frames follow one another, the soonest the screen takes the next is a refresh after
//!   the latest vblank, so that's what a draw is timed for, just as without VRR.
//! - A frame that isn't ready in time shows as soon as it is, a little late rather than a
//!   whole refresh late. Only a frame drawn for the soonest the screen would take it says
//!   anything about how much time has to be left, and it's late when it lands noticeably after
//!   that. However long the frame before it stayed up makes no difference.
//! - Draws that find nothing new aren't a refresh apart either. What stops them following one
//!   another as fast as they're asked for is that, from the second in a row, a draw waits
//!   for the time the one before was for. And since clients draw their next frame when a draw
//!   lets them, only a draw a refresh or more after the last one that did lets them, unless
//!   it put a frame on its way. Otherwise a client with nothing of it showing would be let
//!   draw far more often than the screen refreshes.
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
/// How long after the time it was drawn for a frame can reach a screen with VRR on before it
/// counts as late. A late frame there shows when it's ready, so this is only for how exactly
/// vblanks are stamped, and for a screen whose fastest rate is a shade under its mode's.
const VRR_LATE: Duration = Duration::from_micros(200);
/// How many draws in a row can find nothing new, with VRR on, before each waits for the time
/// the one before was for. The first is often only early: a draw set off by a key press comes
/// before the app has answered it, and the one a vblank sets off can come before an app that
/// draws a little slower than the screen refreshes is done. The draw that follows shouldn't
/// wait because of it.
const FREE_EMPTY_DRAWS: u8 = 1;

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
    /// The vblank it was drawn for. With VRR on, that's when it was expected on screen.
    pub target: Duration,
    /// Whether it got there a vblank or more after that. With VRR on, where a frame shows as
    /// soon as it's ready, it's whether it got there noticeably after that.
    pub late: bool,
    /// Whether its draw went to plan, so that being late or not was something to learn from.
    pub to_plan: bool,
}

#[derive(Debug)]
pub struct Pacer {
    /// How long each frame lasts. With VRR on, that's the least a frame lasts.
    refresh: Duration,
    /// Whether the screen runs at a variable refresh rate.
    vrr: bool,
    /// When the latest vblank was, which every later one is a whole number of refreshes after.
    /// With VRR on, every later one is at least a refresh after it.
    last_vblank: Option<Duration>,
    /// The vblank the latest draw was for. Each draw is for a later vblank than the one before.
    last_target: Option<Duration>,
    /// How long is left between a draw finishing and the vblank it's for.
    spare: Duration,
    /// The longest recent draw, fading as it gets older.
    draw_peak: Duration,
    /// When the latest draw started.
    last_draw: Option<Duration>,
    /// The most time left after a draw that a frame has missed with, and when one last did.
    missed_with: Option<(Duration, Duration)>,
    in_flight: Option<InFlight>,
    /// How many draws in a row have put no frame on its way.
    empty_draws: u8,
    /// When the last draw that let clients draw their next frame started.
    let_clients_draw: Option<Duration>,
}

impl Pacer {
    pub fn new(refresh: Duration) -> Self {
        Self {
            refresh,
            vrr: false,
            last_vblank: None,
            last_target: None,
            spare: refresh.mul_f64(1.0 - INITIAL_START).max(MARGIN),
            draw_peak: Duration::ZERO,
            last_draw: None,
            missed_with: None,
            in_flight: None,
            empty_draws: 0,
            let_clients_draw: None,
        }
    }

    /// For a change of mode. What was learned about drawing still holds.
    pub fn set_refresh(&mut self, refresh: Duration) {
        self.refresh = refresh;
        self.spare = self.spare.min(refresh);
        self.lose_track();
    }

    /// For VRR being switched on or off for the screen. Vblanks come differently from here on,
    /// so when they came before is forgotten. What was learned about drawing still holds.
    pub fn set_vrr(&mut self, vrr: bool) {
        if self.vrr != vrr {
            self.vrr = vrr;
            self.lose_track();
        }
    }

    /// Whether the screen is taken to run at a variable refresh rate.
    pub fn vrr(&self) -> bool {
        self.vrr
    }

    /// Forgets when vblanks come, for when they stop for a while, like while another session
    /// has the screens. The next one seen starts the count again.
    pub fn lose_track(&mut self) {
        self.last_vblank = None;
        self.last_target = None;
        self.in_flight = None;
        self.empty_draws = 0;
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
    ///
    /// With VRR on there's no vblank to wait for once a refresh has gone by since the latest:
    /// the screen shows a frame when it gets one. So the draw is for the soonest a frame can
    /// be on screen, which is a refresh after the latest vblank or the budget from now,
    /// whichever comes later. Once more than one draw in a row has found nothing new, a draw
    /// doesn't start before the time the one before it was for, so such draws can't follow
    /// one another any closer than the budget.
    pub fn slot(&self, now: Duration) -> Slot {
        let Some(last) = self.last_vblank else {
            return Slot {
                start: now,
                vblank: now + self.refresh,
            };
        };
        if self.vrr {
            let budget = self.budget();
            let waits = self.empty_draws > FREE_EMPTY_DRAWS;
            let start = self
                .last_target
                .filter(|_| waits)
                .map_or(now, |target| target.max(now));
            let vblank = (last + self.refresh).max(start + budget);
            return Slot {
                start: vblank - budget,
                vblank,
            };
        }
        let after = self.last_target.unwrap_or(now).max(now).max(last);
        let vblank = next_after(last, self.refresh, after);
        Slot {
            start: vblank.saturating_sub(self.budget()).max(now),
            vblank,
        }
    }

    /// When to draw next when nothing asks for a draw but time passing, as after a draw that
    /// found nothing new while something on screen is due to change. Without VRR that's the
    /// same as `slot`. With VRR on, `slot` would be the budget after the draw before, and that
    /// often is far more often than anything can change, so this is a refresh after what the
    /// draw before was for.
    pub fn tick(&self, now: Duration) -> Slot {
        let slot = self.slot(now);
        match self.last_target {
            Some(target) if self.vrr => {
                let vblank = slot.vblank.max(target + self.refresh);
                Slot {
                    start: vblank - self.budget(),
                    vblank,
                }
            }
            _ => slot,
        }
    }

    /// Notes a draw for `slot` that started at `started` and took `took`, and whether it put a
    /// frame on its way to the screen.
    pub fn drew(&mut self, slot: Slot, started: Duration, took: Duration, queued: bool) {
        self.last_target = Some(slot.vblank);
        self.empty_draws = if queued {
            0
        } else {
            self.empty_draws.saturating_add(1)
        };
        // With VRR on, only a draw for the soonest the screen takes a frame has a time it can
        // miss. One after a gap shows whenever it's ready, and how long that takes says more
        // about a GPU that had gone quiet than about how much time has to be left.
        let within = if self.vrr {
            self.refresh
        } else {
            self.refresh * 2
        };
        let recent = self
            .last_vblank
            .is_some_and(|last| slot.vblank <= last + within);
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

    /// Whether the draw that started at `started` lets clients draw their next frame, `queued`
    /// being whether it put a frame on its way. Call once for each draw.
    ///
    /// Without VRR every draw does, since there's one for each vblank at most. With VRR on, a
    /// draw that found nothing new only does when a refresh has gone by since the last draw
    /// that did, give or take what a timer can be out by. The clients it leaves waiting are
    /// let go on by a later draw, which the caller has to see comes: `tick` says when.
    pub fn lets_clients_draw(&mut self, started: Duration, queued: bool) -> bool {
        let due = !self.vrr
            || queued
            || self
                .let_clients_draw
                .is_none_or(|last| started + LATE_TOLERANCE >= last + self.refresh);
        if due {
            self.let_clients_draw = Some(started);
        }
        due
    }

    /// Notes a vblank at `time`, and says how the frame it put on screen did, if there was one.
    pub fn presented(&mut self, time: Duration) -> Option<Landing> {
        self.last_vblank = Some(time);
        let late_after = if self.vrr {
            // A frame can land well before it was expected to, and the next draw goes by when
            // it did.
            self.last_target = self.last_target.map(|target| target.min(time));
            VRR_LATE
        } else {
            self.refresh / 2
        };
        let frame = self.in_flight.take()?;
        let late = time > frame.vblank + late_after;
        if frame.to_plan {
            if late {
                let level = self
                    .remembered_miss(time)
                    .map_or(self.spare, |level| level.max(self.spare));
                self.missed_with = Some((level, time));
                self.spare = (self.spare + MISS_STEP).min(self.refresh);
            } else if self
                .missed_with
                .is_none_or(|(_, miss)| time.saturating_sub(miss) >= HOLD)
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

    fn vrr_seen_vblank_at(time: Duration) -> Pacer {
        let mut pacer = Pacer::new(REFRESH);
        pacer.set_vrr(true);
        pacer.presented(time);
        pacer
    }

    /// Draws `frames` frames one after another with VRR on, each taking half a millisecond, on
    /// a screen that shows a frame `needs` after its draw, or a refresh after the frame before
    /// if that's later. Returns how many came late.
    fn draw_vrr_frames(pacer: &mut Pacer, frames: usize, needs: Duration) -> usize {
        let took = ms(0.5);
        let mut late = 0;
        for _ in 0..frames {
            let last = pacer.last_vblank.unwrap();
            let slot = pacer.slot(last - ms(0.3));
            assert_eq!(slot.vblank, last + REFRESH);
            pacer.drew(slot, slot.start, took, true);
            let ready = slot.start + took + needs;
            let landing = pacer.presented(ready.max(last + REFRESH)).unwrap();
            assert!(landing.to_plan);
            late += usize::from(landing.late);
        }
        late
    }

    #[test]
    fn with_vrr_on_draws_right_away_after_a_quiet_spell() {
        let pacer = vrr_seen_vblank_at(ms(100.0));
        // Well off where a vblank would have been without VRR.
        let now = ms(100.0) + REFRESH * 50 + ms(1.0);
        let slot = pacer.slot(now);
        assert_eq!(slot.start, now);
        assert_eq!(slot.vblank, now + pacer.budget());
    }

    #[test]
    fn with_vrr_on_draws_right_away_once_a_refresh_has_gone_by() {
        let pacer = vrr_seen_vblank_at(ms(100.0));
        let now = ms(100.0) + REFRESH;
        assert_eq!(pacer.slot(now).start, now);
        // A moment sooner, the draw could still be for a refresh after the latest vblank.
        let sooner = ms(100.0) + REFRESH - pacer.budget();
        let slot = pacer.slot(sooner);
        assert_eq!(slot.start, sooner);
        assert_eq!(slot.vblank, ms(100.0) + REFRESH);
    }

    #[test]
    fn with_vrr_on_frames_one_after_another_are_a_refresh_apart() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        for _ in 0..100 {
            let last = pacer.last_vblank.unwrap();
            // The vblank's event is handled before the time it's stamped with.
            let slot = pacer.slot(last - ms(0.3));
            assert_eq!(slot.vblank, last + REFRESH);
            assert_eq!(slot.start, slot.vblank - pacer.budget());
            pacer.drew(slot, slot.start, ms(0.5), true);
            let landing = pacer.presented(slot.vblank + Duration::from_micros(4));
            assert_eq!(
                landing,
                Some(Landing {
                    target: slot.vblank,
                    late: false,
                    to_plan: true
                })
            );
        }
    }

    #[test]
    fn with_vrr_on_frames_that_make_it_give_time_back_down_to_the_margin() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        assert!(pacer.spare > MARGIN);
        assert_eq!(draw_vrr_frames(&mut pacer, 10_000, ms(1.0)), 0);
        assert_eq!(pacer.spare, MARGIN);
        assert_eq!(pacer.budget(), ms(0.5) + MARGIN);
    }

    #[test]
    fn with_vrr_on_a_frame_that_isnt_ready_in_time_leaves_more_time_after_the_draw() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        let before = pacer.spare;
        let slot = pacer.slot(ms(101.0));
        assert_eq!(slot.vblank, ms(100.0) + REFRESH);
        pacer.drew(slot, slot.start, ms(0.5), true);
        // It shows as soon as it's ready, which is nowhere near a whole refresh late.
        let landing = pacer.presented(slot.vblank + ms(0.6));
        assert_eq!(pacer.spare, before + MISS_STEP);
        assert!(landing.is_some_and(|landing| landing.late && landing.to_plan));
    }

    #[test]
    fn with_vrr_on_stays_clear_of_where_a_frame_was_late() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        // Two and a half minutes of frames, on a screen that needs more than the margin.
        assert_eq!(draw_vrr_frames(&mut pacer, 18_000, ms(2.2)), 1);
        let (level, _) = pacer.missed_with.unwrap();
        assert!(level < ms(2.2));
        assert_eq!(pacer.spare, level + CLEAR);
        assert!(pacer.spare >= ms(2.2));
    }

    #[test]
    fn with_vrr_on_frames_any_time_apart_never_count_as_late() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        let before = pacer.spare;
        // Gaps from just over a refresh to several seconds, as a video, a blinking cursor
        // and someone typing would leave them. Each frame takes a different while to show.
        let gaps = [9.0, 41.7, 16.7, 33.3, 500.0, 11.0, 2_000.0, 8.4, 20.0, 12.5];
        for round in 0..200 {
            let gap = ms(gaps[round % gaps.len()]);
            let now = pacer.last_vblank.unwrap() + gap;
            let slot = pacer.slot(now);
            assert_eq!(slot.start, now);
            pacer.drew(slot, slot.start, ms(0.5), true);
            // Sometimes sooner than expected, sometimes a good deal later.
            let showed = slot.start + ms(0.5) + ms(0.3 + (round % 7) as f64);
            let landing = pacer.presented(showed).unwrap();
            assert!(!landing.to_plan, "a frame after a {gap:?} gap counted");
            assert_eq!(landing.target, slot.vblank);
            assert_eq!(landing.late, showed > slot.vblank + VRR_LATE);
        }
        assert_eq!(pacer.spare, before);
        assert_eq!(pacer.missed_with, None);
    }

    #[test]
    fn without_vrr_the_same_gaps_would_have_been_misses() {
        // What the test above guards against: taking vblanks to be on a grid when they aren't.
        let mut pacer = seen_vblank_at(ms(100.0));
        let before = pacer.spare;
        let slot = pacer.slot(ms(101.0));
        pacer.drew(slot, slot.start, ms(0.5), true);
        pacer.presented(slot.vblank + ms(5.0));
        assert!(pacer.spare > before);
    }

    #[test]
    fn with_vrr_on_the_next_draw_goes_by_when_a_frame_really_showed() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        let now = ms(500.0);
        let slot = pacer.slot(now);
        pacer.drew(slot, slot.start, ms(0.5), true);
        // It showed sooner than the budget allowed for.
        let showed = slot.vblank - ms(1.0);
        pacer.presented(showed);
        let next = pacer.slot(showed - ms(0.3));
        assert_eq!(next.vblank, showed + REFRESH);
        assert_eq!(next.start, next.vblank - pacer.budget());
    }

    #[test]
    fn with_vrr_on_one_draw_that_found_nothing_new_doesnt_hold_up_the_next() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        // The draw a vblank sets off, before an app that takes a little longer is done.
        let slot = pacer.slot(ms(101.0));
        pacer.drew(slot, slot.start, ms(0.5), false);

        // The app's frame comes just after, and is drawn at once.
        let now = slot.start + ms(0.8);
        let next = pacer.slot(now);
        assert_eq!(next.start, now);
        assert_eq!(next.vblank, now + pacer.budget());
    }

    #[test]
    fn with_vrr_on_draws_that_keep_finding_nothing_new_cant_follow_closer_than_the_budget() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        let mut now = ms(300.0);
        let mut slot = pacer.slot(now);
        pacer.drew(slot, slot.start, ms(0.5), false);
        // Something asks for a draw every tenth of a millisecond, and none finds anything.
        let mut starts = vec![slot.start];
        while now < ms(400.0) {
            now += ms(0.1);
            let next = pacer.slot(now);
            if next.start <= now {
                pacer.drew(next, next.start, ms(0.5), false);
                starts.push(next.start);
                slot = next;
            }
        }
        // The first two are as close as they were asked for, and the rest keep their distance.
        assert_eq!(starts[1], starts[0] + ms(0.1));
        for pair in starts[1..].windows(2) {
            assert!(pair[1] >= pair[0] + pacer.budget(), "{pair:?}");
        }

        // Something new later than the time the last draw was for is drawn at once.
        let later = slot.vblank + ms(3.0);
        assert_eq!(pacer.slot(later).start, later);
        // And a frame going out starts the count again.
        let next = pacer.slot(later);
        pacer.drew(next, next.start, ms(0.5), true);
        pacer.presented(next.vblank);
        let after = pacer.slot(next.vblank - ms(0.3));
        pacer.drew(after, after.start, ms(0.5), false);
        let now = after.start + ms(0.8);
        assert_eq!(pacer.slot(now).start, now);
    }

    #[test]
    fn without_vrr_every_draw_lets_clients_draw() {
        let mut pacer = seen_vblank_at(ms(100.0));
        assert!(pacer.lets_clients_draw(ms(101.0), false));
        assert!(pacer.lets_clients_draw(ms(101.1), false));
        assert!(pacer.lets_clients_draw(ms(101.2), true));
    }

    #[test]
    fn with_vrr_on_draws_that_find_nothing_new_let_clients_draw_once_a_refresh() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        assert!(pacer.lets_clients_draw(ms(200.0), false));
        // Draws that find nothing new can come a couple of milliseconds apart, and a client
        // that draws whenever it's let mustn't be let that often.
        assert!(!pacer.lets_clients_draw(ms(202.0), false));
        assert!(!pacer.lets_clients_draw(ms(204.0), false));
        assert!(!pacer.lets_clients_draw(ms(206.0), false));
        // A refresh on from the one that did, give or take a late timer.
        assert!(pacer.lets_clients_draw(ms(200.0) + REFRESH - ms(0.5), false));
        assert!(!pacer.lets_clients_draw(ms(200.0) + REFRESH + ms(2.0), false));
    }

    #[test]
    fn with_vrr_on_a_draw_that_puts_a_frame_on_its_way_always_lets_clients_draw() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        assert!(pacer.lets_clients_draw(ms(200.0), false));
        // The screen takes frames no closer than a refresh apart, so these can't come often.
        assert!(pacer.lets_clients_draw(ms(201.0), true));
        assert!(!pacer.lets_clients_draw(ms(203.0), false));
    }

    #[test]
    fn with_vrr_on_a_tick_comes_in_time_to_let_waiting_clients_draw() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        let first = pacer.slot(ms(300.0));
        assert!(pacer.lets_clients_draw(first.start, false));
        pacer.drew(first, first.start, ms(0.5), false);
        // A client with nothing showing answers at once, and its draw lets no one draw.
        let second = pacer.slot(first.start + ms(0.6));
        assert!(!pacer.lets_clients_draw(second.start, false));
        pacer.drew(second, second.start, ms(0.5), false);
        // The tick after that is far enough on to.
        let tick = pacer.tick(second.start + ms(0.5));
        assert!(pacer.lets_clients_draw(tick.start, false));
    }

    #[test]
    fn with_vrr_on_draws_that_find_nothing_new_tick_a_refresh_apart() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        let mut slot = pacer.slot(ms(300.0));
        for _ in 0..10 {
            pacer.drew(slot, slot.start, ms(0.5), false);
            let next = pacer.tick(slot.start + ms(0.5));
            assert_eq!(next.vblank, slot.vblank + REFRESH);
            assert_eq!(next.start, next.vblank - pacer.budget());
            slot = next;
        }
    }

    #[test]
    fn without_vrr_a_tick_is_the_next_slot() {
        let mut pacer = seen_vblank_at(ms(100.0));
        let slot = pacer.slot(ms(101.0));
        pacer.drew(slot, slot.start, ms(0.5), false);
        let now = slot.start + ms(0.6);
        assert_eq!(pacer.tick(now), pacer.slot(now));
    }

    #[test]
    fn switching_vrr_on_forgets_where_vblanks_were_and_keeps_what_was_learned() {
        let mut pacer = seen_vblank_at(ms(100.0));
        draw_frames(&mut pacer, 10_000, ms(1.0));
        let (spare, draw_peak) = (pacer.spare, pacer.draw_peak);
        let slot = pacer.slot(pacer.last_vblank.unwrap());
        pacer.drew(slot, slot.start, ms(0.5), true);

        pacer.set_vrr(true);
        assert!(pacer.vrr());
        assert_eq!((pacer.spare, pacer.draw_peak), (spare, draw_peak));
        // The frame that was on its way isn't judged by the new rules.
        assert_eq!(pacer.presented(slot.vblank + ms(3.0)), None);
        assert_eq!(pacer.spare, spare);
        // From its vblank on, frames are paced the VRR way.
        let now = slot.vblank + ms(3.0) + REFRESH * 20 + ms(2.0);
        assert_eq!(pacer.slot(now).start, now);
    }

    #[test]
    fn switching_vrr_off_goes_back_to_vblanks_a_refresh_apart() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        draw_vrr_frames(&mut pacer, 100, ms(1.0));
        let spare = pacer.spare;

        pacer.set_vrr(false);
        assert!(!pacer.vrr());
        assert_eq!(pacer.spare, spare);
        // Until a vblank is seen there's no telling when they come.
        assert_eq!(pacer.slot(ms(5_000.0)).start, ms(5_000.0));
        pacer.presented(ms(5_010.0));
        let slot = pacer.slot(ms(5_010.0) + REFRESH * 50 + ms(1.0));
        assert_eq!(slot.vblank, ms(5_010.0) + REFRESH * 51);
        assert_eq!(slot.start, slot.vblank - pacer.budget());
    }

    #[test]
    fn setting_vrr_to_what_it_already_is_keeps_track_of_vblanks() {
        let mut pacer = seen_vblank_at(ms(100.0));
        pacer.set_vrr(false);
        assert_eq!(pacer.slot(ms(101.0)).vblank, ms(100.0) + REFRESH);
    }

    #[test]
    fn a_change_of_mode_leaves_vrr_as_it_was() {
        let mut pacer = vrr_seen_vblank_at(ms(100.0));
        pacer.set_refresh(REFRESH * 2);
        assert!(pacer.vrr());
    }

    #[test]
    fn never_sets_aside_more_than_a_frame() {
        let mut pacer = seen_vblank_at(ms(0.0));
        let slot = pacer.slot(ms(0.1));
        pacer.drew(slot, slot.start, ms(20.0), true);
        assert_eq!(pacer.budget(), REFRESH);
    }
}
