//! A watchdog for the event loop. Everything custco does happens on the one thread that runs
//! the loop, so when that thread gets stuck, in a lock it already holds or a loop that never
//! ends, the screen freezes and the mouse and keyboard go dead, switching VTs included, with
//! nothing in the log to say why and no way out but the power button.
//!
//! So the loop counts a beat every second, and a second thread watches the count. When it
//! hasn't moved for [`STALL`] checks in a row, that thread logs where the loop's thread is
//! stuck and aborts custco. The abort leaves a core dump with every thread in it
//! (`coredumpctl gdb custco`), and puts the user back at the login screen.
//!
//! The watching thread goes by how many times it has looked itself, not by a clock, so that
//! time custco as a whole spends not running counts for nothing: the machine asleep, the
//! session frozen by systemd on the way into sleep and out of it, a `SIGSTOP`, or a debugger.
//! All of those stop the watching thread along with the loop's, and a thread that isn't
//! running isn't looking. On top of that, a look that comes late says the watching thread was
//! held up itself, whatever by, and starts the count over.

use std::{
    backtrace::Backtrace,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use smithay::reexports::calloop::{
    timer::{TimeoutAction, Timer},
    LoopHandle,
};

use crate::state::State;

/// How often the event loop counts a beat.
const BEAT: Duration = Duration::from_secs(1);
/// How often the watching thread looks at the count.
const CHECK: Duration = Duration::from_secs(1);
/// How many looks in a row without a beat mean the loop is stuck. The longest the loop is
/// held up when all is well is a second or two, setting up screens as a dock comes and goes.
const STALL: u32 = 15;
/// A look this much later than it was due says the watching thread wasn't running either.
const LATE: Duration = Duration::from_secs(1);
/// How long the loop's thread gets to say where it's stuck before custco is aborted anyway.
const LAST_WORDS: Duration = Duration::from_secs(5);

/// The signal that has the loop's thread print where it is.
const DUMP_SIGNAL: libc::c_int = libc::SIGUSR2;

/// Set once the loop's thread has printed where it is.
static DUMPED: AtomicBool = AtomicBool::new(false);

/// What the watching thread has seen so far.
#[derive(Debug, Default)]
struct Watch {
    /// The count at the last look.
    seen: u64,
    /// How many looks in a row found it unchanged.
    missed: u32,
}

impl Watch {
    /// Takes a look, which finds the count at `beats`, and returns whether the loop is stuck.
    /// `late` is whether this look came later than it was due.
    fn look(&mut self, beats: u64, late: bool) -> bool {
        if beats != self.seen || late {
            self.seen = beats;
            self.missed = 0;
            return false;
        }
        self.missed += 1;
        self.missed >= STALL
    }
}

/// Keeps the watchdog going for as long as it's held, and calls it off when dropped, for when
/// custco is quitting and the loop has stopped for good.
pub struct Watchdog {
    called_off: Arc<AtomicBool>,
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.called_off.store(true, Ordering::Relaxed);
    }
}

/// Starts watching the event loop that `handle` belongs to. Call from the thread that's about
/// to run that loop. Failing to start is only logged, since custco works without it.
pub fn start(handle: &LoopHandle<'static, State>) -> Option<Watchdog> {
    let beats = Arc::new(AtomicU64::new(0));
    let counted = beats.clone();
    let timer = handle.insert_source(Timer::from_duration(BEAT), move |_, _, _| {
        counted.fetch_add(1, Ordering::Relaxed);
        TimeoutAction::ToDuration(BEAT)
    });
    if let Err(error) = timer {
        tracing::warn!(%error, "no watchdog, since the event loop can't count beats for it");
        return None;
    }

    // SAFETY: the handler is a plain function that lives as long as the program, and the
    // rest of the struct is zeroed, which is no flags and nothing masked.
    let installed = unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = say_where as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::sigaction(DUMP_SIGNAL, &action, std::ptr::null_mut()) == 0
    };
    if !installed {
        tracing::warn!("the watchdog won't be able to say where the event loop got stuck");
    }
    // SAFETY: always succeeds, and the thread it names is this one, which outlives the
    // watching thread's use of it: that thread is called off before this one finishes.
    let loop_thread = unsafe { libc::pthread_self() };

    let called_off = Arc::new(AtomicBool::new(false));
    let stop = called_off.clone();
    let spawned = thread::Builder::new()
        .name("watchdog".into())
        .spawn(move || watch(&beats, &stop, installed.then_some(loop_thread)));
    match spawned {
        Ok(_) => Some(Watchdog { called_off }),
        Err(error) => {
            tracing::warn!(%error, "no watchdog, since its thread couldn't be started");
            None
        }
    }
}

fn watch(beats: &AtomicU64, called_off: &AtomicBool, loop_thread: Option<libc::pthread_t>) {
    let mut watch = Watch::default();
    loop {
        let before = Instant::now();
        thread::sleep(CHECK);
        if called_off.load(Ordering::Relaxed) {
            return;
        }
        let late = before.elapsed() > CHECK + LATE;
        if watch.look(beats.load(Ordering::Relaxed), late) {
            break;
        }
    }

    tracing::error!(
        "the event loop hasn't come round for {STALL} seconds, so custco is stuck. Aborting, \
         which leaves a core dump (`coredumpctl gdb custco`)"
    );
    if let Some(loop_thread) = loop_thread {
        // SAFETY: the loop's thread is still there, or the watchdog would have been called
        // off, and the signal has a handler.
        unsafe { libc::pthread_kill(loop_thread, DUMP_SIGNAL) };
        let asked = Instant::now();
        while !DUMPED.load(Ordering::Relaxed) && asked.elapsed() < LAST_WORDS {
            thread::sleep(Duration::from_millis(50));
        }
    }
    std::process::abort();
}

/// Runs on the loop's thread, on top of whatever it's stuck in, and prints where that is.
///
/// Working out a backtrace takes memory and locks that a signal handler has no business
/// with, and if the thread is stuck somewhere that has them, this gets stuck too. Nothing is
/// lost by trying: custco is about to be aborted either way, and the watching thread doesn't
/// wait long.
extern "C" fn say_where(_signal: libc::c_int) {
    let trace = Backtrace::force_capture();
    let text = format!("custco: the event loop's thread is stuck here:\n{trace}\n");
    // SAFETY: the pointer and length are those of `text`, which lives until after the call.
    unsafe { libc::write(libc::STDERR_FILENO, text.as_ptr().cast(), text.len()) };
    DUMPED.store(true, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loop_that_keeps_counting_is_never_stuck() {
        let mut watch = Watch::default();
        for beats in 1..1000 {
            assert!(!watch.look(beats, false));
        }
    }

    #[test]
    fn a_loop_that_stops_counting_is_stuck_after_enough_looks() {
        let mut watch = Watch::default();
        assert!(!watch.look(7, false));
        for _ in 1..STALL {
            assert!(!watch.look(7, false));
        }
        assert!(watch.look(7, false));
    }

    #[test]
    fn one_beat_starts_the_count_over() {
        let mut watch = Watch::default();
        watch.look(7, false);
        for _ in 1..STALL {
            assert!(!watch.look(7, false));
        }
        assert!(!watch.look(8, false));
        for _ in 1..STALL {
            assert!(!watch.look(8, false));
        }
        assert!(watch.look(8, false));
    }

    /// Coming back from sleep, or from being stopped, the watching thread can get to look
    /// before the loop's thread has had its turn.
    #[test]
    fn a_late_look_starts_the_count_over() {
        let mut watch = Watch::default();
        watch.look(7, false);
        for _ in 1..STALL {
            assert!(!watch.look(7, false));
        }
        assert!(!watch.look(7, true));
        for _ in 1..STALL {
            assert!(!watch.look(7, false));
        }
        assert!(watch.look(7, false));
    }

    /// A loop that hasn't counted its first beat yet is no different from one that stopped.
    #[test]
    fn a_loop_that_never_starts_is_stuck() {
        let mut watch = Watch::default();
        for _ in 1..STALL {
            assert!(!watch.look(0, false));
        }
        assert!(watch.look(0, false));
    }
}
