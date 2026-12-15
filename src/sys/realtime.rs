//! The main thread handles input and draws frames. Let it run ahead of ordinary work
//! when it wakes up, even on a busy machine.

use std::io;

use rustix::thread::{capabilities, set_capabilities, CapabilitySet, CapabilitySets};

/// The NixOS session wrapper gives us CAP_SYS_NICE for this one request. Give up the
/// capabilities even if the request failed or the wrapper was run with a utility flag.
/// Do this while we're still single-threaded, before loading config or starting programs.
pub fn setup(compositor: bool) -> io::Result<()> {
    let result = compositor.then(request);

    // Clearing the permitted and inheritable sets clears ambient capabilities too.
    // If we can't drop privileges, it's unsafe to continue.
    let empty = CapabilitySets {
        effective: CapabilitySet::empty(),
        permitted: CapabilitySet::empty(),
        inheritable: CapabilitySet::empty(),
    };
    if capabilities(None)? != empty {
        set_capabilities(None, empty)?;
    }

    match result {
        Some(Ok(())) => {
            tracing::info!("the event loop has real-time scheduling (SCHED_RR, priority 1)")
        }
        Some(Err(error)) => tracing::info!(%error, "continuing without real-time scheduling"),
        None => {}
    }
    Ok(())
}

fn request() -> io::Result<()> {
    // Use Linux's lowest real-time priority, leaving room above us for audio. Reset
    // on fork keeps both worker threads and programs we launch at normal priority.
    let policy = libc::SCHED_RR | libc::SCHED_RESET_ON_FORK;
    let param = libc::sched_param { sched_priority: 1 };
    // SAFETY: zero selects the calling thread, and param lives through the call.
    if unsafe { libc::sched_setscheduler(0, policy, &param) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
