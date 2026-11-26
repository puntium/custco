//! Commits that a client asked to have held back, and when each is let through.
//!
//! Three protocols let a client put a condition on a commit, and until it's met the commit
//! and everything the client sends for that surface after it wait in a queue:
//!
//! - `wp_fifo_v1`: the commit before has been on screen for a frame. This is how a client
//!   shows every frame it draws, one per refresh, without waiting for frame callbacks.
//! - `wp_commit_timer_v1`: a given time has come. The commit is meant to show in the first
//!   frame that reaches the screen at or after it.
//! - `wp_linux_drm_syncobj_surface_v1`: the GPU has finished drawing the buffer. This is
//!   explicit sync, which only works as the root compositor, where there's a DRM device to
//!   wait on the client's fences with.
//!
//! Smithay holds the commits. What's here says when to let go. The first two go by frames, so
//! the backends say when one is about to be drawn and what was in it. Frames only come for
//! what's on screen though, and a client mustn't be left waiting for ever because its window
//! is hidden, so anything that frames don't let through is let through a little later by a
//! timer.

use std::time::Duration;

use smithay::{
    backend::renderer::element::RenderElementStates,
    delegate_commit_timing, delegate_drm_syncobj, delegate_fifo,
    desktop::utils::surface_primary_scanout_output,
    output::{Output, WeakOutput},
    reexports::{
        calloop::{
            timer::{TimeoutAction, Timer},
            LoopHandle,
        },
        wayland_server::{protocol::wl_surface::WlSurface, Client, DisplayHandle, Resource, Weak},
    },
    utils::{Clock, Monotonic, Time},
    wayland::{
        commit_timing::{
            CommitTimerBarrierStateUserData, CommitTimerStateUserData, CommitTimingManagerState,
            Timestamp,
        },
        compositor::{
            add_blocker, add_pre_commit_hook, with_states, BufferAssignment, SurfaceAttributes,
            SurfaceData,
        },
        dmabuf::get_dmabuf,
        drm_syncobj::{DrmSyncPoint, DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState},
        fifo::{FifoBarrierCachedState, FifoCachedState, FifoManagerState},
    },
};

use crate::state::{ClientState, State};

/// How often the timer looks for commits that frames haven't let through. A commit waiting for
/// the one before it to be shown is let through on the second look, so a client whose window
/// is hidden gets to draw between 10 and 20 times a second.
const BACKSTOP: Duration = Duration::from_millis(50);
/// How long past its time a timed commit is left for a frame to pick up.
const LATE: Duration = Duration::from_millis(50);
/// How much before its time a timed commit can be shown. A client works its times out from
/// when earlier frames were shown, and a frame's own time is worked out the same way here, so
/// the two can differ by a rounding error. Without this the commit would then wait a whole
/// frame more.
const EARLY: Duration = Duration::from_micros(500);
/// How far ahead a timed commit keeps frames coming for the screen it's on. One further off
/// waits for the timer to notice it's getting close.
const SOON: Duration = Duration::from_secs(1);

pub struct HeldCommits {
    handle: LoopHandle<'static, State>,
    /// Explicit sync, which the session backend sets up when its DRM device can do it.
    pub syncobj: Option<DrmSyncobjState>,
    /// Every surface that has asked for a commit to be held, for as long as it lives.
    surfaces: Vec<Held>,
    /// Clients with commits that were let through and haven't been applied yet.
    released: Vec<Client>,
    /// Whether the timer is running.
    backstop: bool,
    /// Whether any commit has asked to be held since the timer last looked.
    asked: bool,
    _fifo: FifoManagerState,
    _commit_timing: CommitTimingManagerState,
}

struct Held {
    surface: Weak<WlSurface>,
    /// The screen whose latest frame had the surface in it, if any did.
    shown_on: Option<WeakOutput>,
    /// Whether the timer has already seen the fifo barrier that's up now.
    barrier_seen: bool,
}

impl Held {
    fn is_shown_on(&self, output: &Output) -> bool {
        self.shown_on.as_ref().is_some_and(|shown| shown == output)
    }

    fn is_shown(&self) -> bool {
        self.shown_on
            .as_ref()
            .is_some_and(|shown| shown.upgrade().is_some())
    }
}

impl HeldCommits {
    pub fn new(display: &DisplayHandle, handle: LoopHandle<'static, State>) -> Self {
        Self {
            handle,
            syncobj: None,
            surfaces: Vec::new(),
            released: Vec::new(),
            backstop: false,
            asked: false,
            _fifo: FifoManagerState::new::<State>(display),
            _commit_timing: CommitTimingManagerState::new::<State>(display),
        }
    }

    fn track(&mut self, surface: &WlSurface) {
        self.asked = true;
        let weak = surface.downgrade();
        if !self.surfaces.iter().any(|held| held.surface == weak) {
            self.surfaces.push(Held {
                surface: weak,
                shown_on: None,
                barrier_seen: false,
            });
        }
    }

    /// Goes through the surfaces that are still around, and notes the client of each one that
    /// `let_through` says had a commit let through.
    fn release(
        &mut self,
        mut let_through: impl FnMut(&WlSurface, &SurfaceData, &mut Held) -> bool,
    ) {
        let released = &mut self.released;
        self.surfaces.retain_mut(|held| {
            let Ok(surface) = held.surface.upgrade() else {
                return false;
            };
            if with_states(&surface, |data| let_through(&surface, data, held)) {
                if let Some(client) = surface.client() {
                    if !released.iter().any(|other| other.id() == client.id()) {
                        released.push(client);
                    }
                }
            }
            true
        });
    }

    /// Lets through the timed commits that belong in a frame for `output` that reaches the
    /// screen at `shown_at`, on the monotonic clock. A surface that isn't showing anywhere
    /// goes by whichever screen draws.
    fn release_timed(&mut self, output: &Output, shown_at: Duration) {
        let until = Time::<Monotonic>::from(shown_at + EARLY);
        self.release(|_, data, held| {
            if held.is_shown() && !held.is_shown_on(output) {
                return false;
            }
            data.data_map
                .get::<CommitTimerBarrierStateUserData>()
                .is_some_and(|timers| timers.lock().unwrap().signal_until(until))
        });
    }

    /// Notes a frame drawn for `output` from `states`. A surface in it has now had a frame
    /// with its latest commit, so a commit waiting on that is let through. It gets applied
    /// by [`State::apply_released_commits`], and shows in the next frame at the earliest.
    pub fn frame_drawn(&mut self, output: &Output, states: &RenderElementStates) {
        self.release(|surface, data, held| {
            // A surface on two screens goes by the one it's mostly on, like its frame
            // callbacks, rather than by both at once.
            let here = states.element_was_presented(surface)
                && surface_primary_scanout_output(surface, data)
                    .is_none_or(|primary| primary == *output);
            if !here {
                if held.is_shown_on(output) {
                    held.shown_on = None;
                }
                return false;
            }
            held.shown_on = Some(output.downgrade());
            held.barrier_seen = false;
            clear_barrier(data)
        });
    }

    /// Whether a surface showing on `output` has a timed commit coming up, so that frames
    /// have to keep being drawn there for one to pick it up at the right time.
    pub fn due_soon(&self, output: Option<&Output>) -> bool {
        let horizon = Timestamp::from(Time::<Monotonic>::from(monotonic_now() + SOON));
        self.surfaces.iter().any(|held| {
            let shown = match output {
                Some(output) => held.is_shown_on(output),
                None => held.is_shown(),
            };
            shown
                && held.surface.upgrade().is_ok_and(|surface| {
                    with_states(&surface, |data| {
                        next_deadline(data).is_some_and(|deadline| deadline <= horizon)
                    })
                })
        })
    }

    /// Lets through what frames haven't, and returns whether anything is still held or has
    /// asked to be since the last look.
    fn look(&mut self) -> bool {
        let overdue = Time::<Monotonic>::from(monotonic_now().saturating_sub(LATE));
        let mut waiting = false;
        self.release(|_, data, held| {
            let mut released = false;
            if let Some(timers) = data.data_map.get::<CommitTimerBarrierStateUserData>() {
                let mut timers = timers.lock().unwrap();
                released |= timers.signal_until(overdue);
                waiting |= timers.next_deadline().is_some();
            }
            if !has_barrier(data) {
                held.barrier_seen = false;
            } else if held.barrier_seen {
                held.barrier_seen = false;
                released |= clear_barrier(data);
            } else {
                held.barrier_seen = true;
                waiting = true;
            }
            released
        });
        std::mem::take(&mut self.asked) || waiting
    }
}

fn has_barrier(data: &SurfaceData) -> bool {
    data.cached_state
        .get::<FifoBarrierCachedState>()
        .current()
        .barrier
        .is_some()
}

/// Takes down the surface's fifo barrier, and returns whether there was one.
fn clear_barrier(data: &SurfaceData) -> bool {
    let barrier = data
        .cached_state
        .get::<FifoBarrierCachedState>()
        .current()
        .barrier
        .take();
    match barrier {
        Some(barrier) => {
            barrier.signal();
            true
        }
        None => false,
    }
}

/// The time of the surface's earliest timed commit that's still held.
fn next_deadline(data: &SurfaceData) -> Option<Timestamp> {
    data.data_map
        .get::<CommitTimerBarrierStateUserData>()?
        .lock()
        .unwrap()
        .next_deadline()
}

/// Whether the commit being made on a surface sets or waits on a fifo barrier, or has a time.
fn asks_to_be_held(data: &SurfaceData) -> bool {
    let fifo = *data.cached_state.get::<FifoCachedState>().pending();
    // Smithay moves the time from the first of these to the second as the commit is made, and
    // which has happened by now depends on whose hook ran first.
    let timed = data
        .data_map
        .get::<CommitTimerStateUserData>()
        .is_some_and(|timer| timer.borrow().timestamp.is_some());
    fifo.set_barrier || fifo.wait_barrier || timed || next_deadline(data).is_some()
}

/// The point on a client's timeline at which the buffer in the commit being made is ready to
/// be read, if it's a dmabuf that came with one.
fn pending_acquire_point(data: &SurfaceData) -> Option<DrmSyncPoint> {
    let point = data
        .cached_state
        .get::<DrmSyncobjCachedState>()
        .pending()
        .acquire_point
        .clone()?;
    let mut attributes = data.cached_state.get::<SurfaceAttributes>();
    match attributes.pending().buffer.as_ref()? {
        BufferAssignment::NewBuffer(buffer) if get_dmabuf(buffer).is_ok() => Some(point),
        _ => None,
    }
}

fn monotonic_now() -> Duration {
    Clock::<Monotonic>::new().now().into()
}

impl State {
    /// Has every commit on `surface` looked at as it's made, for whether it's to be held.
    pub fn watch_for_held_commits(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, |state, _, surface| {
            if with_states(surface, asks_to_be_held) {
                state.held.track(surface);
                state.start_backstop();
            }
            if state.held.syncobj.is_some() {
                if let Some(point) = with_states(surface, pending_acquire_point) {
                    state.hold_until_drawn(surface, &point);
                }
            }
        });
    }

    /// Holds the commit being made on `surface` until the GPU work up to `point` is done.
    /// Without this, a buffer the client is still drawing into could be put on screen.
    fn hold_until_drawn(&mut self, surface: &WlSurface, point: &DrmSyncPoint) {
        let Some(client) = surface.client() else {
            return;
        };
        let (blocker, source) = match point.generate_blocker() {
            Ok(pair) => pair,
            Err(error) => {
                tracing::warn!(%error, "couldn't wait for a client's buffer to be drawn");
                return;
            }
        };
        let inserted = self.held.handle.insert_source(source, move |(), _, state| {
            if !state
                .held
                .released
                .iter()
                .any(|other| other.id() == client.id())
            {
                state.held.released.push(client.clone());
            }
            if state.apply_released_commits() {
                state.queue_redraw();
            }
            Ok(())
        });
        match inserted {
            Ok(_) => add_blocker(surface, blocker),
            Err(error) => {
                tracing::warn!(%error, "couldn't wait for a client's buffer to be drawn");
            }
        }
    }

    /// Call before drawing a frame for `output` that's expected on screen at `shown_at`, on
    /// the monotonic clock, so that the commits timed for it are in it.
    pub fn release_commits_timed_for(&mut self, output: &Output, shown_at: Duration) {
        self.held.release_timed(output, shown_at);
        self.apply_released_commits();
    }

    /// Applies the commits that have been let through, and returns whether there were any.
    /// They may change what's on screen, so a frame has to follow.
    pub fn apply_released_commits(&mut self) -> bool {
        let clients = std::mem::take(&mut self.held.released);
        if clients.is_empty() {
            return false;
        }
        let display = self.display_handle.clone();
        for client in &clients {
            // A client that has gone since has nothing left to apply.
            if let Some(data) = client.get_data::<ClientState>() {
                data.compositor_state.blocker_cleared(self, &display);
            }
        }
        // A commit applied now may be what the next one in the queue waits on. That one was
        // looked at when it was made, and won't be again, so the timer has to be running in
        // case no frame comes for it.
        self.held.asked = true;
        self.start_backstop();
        true
    }

    /// Starts the timer that lets through what frames don't. It stops by itself once nothing
    /// is held and nothing has asked to be for a while.
    fn start_backstop(&mut self) {
        if self.held.backstop {
            return;
        }
        let timer = Timer::from_duration(BACKSTOP);
        let inserted = self.held.handle.insert_source(timer, |_, _, state| {
            let waiting = state.held.look();
            let applied = state.apply_released_commits();
            // A timed commit that's getting close needs frames to be coming, which they may
            // not be on a screen where nothing has changed.
            if applied || state.held.due_soon(None) {
                state.queue_redraw();
            }
            if waiting || applied {
                TimeoutAction::ToDuration(BACKSTOP)
            } else {
                state.held.backstop = false;
                TimeoutAction::Drop
            }
        });
        match inserted {
            Ok(_) => self.held.backstop = true,
            Err(error) => tracing::error!(%error, "failed to start the timer for held commits"),
        }
    }
}

impl DrmSyncobjHandler for State {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.held.syncobj.as_mut()
    }
}

delegate_fifo!(State);
delegate_commit_timing!(State);
delegate_drm_syncobj!(State);
