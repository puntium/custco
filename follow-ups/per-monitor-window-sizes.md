# Remembering a window's size on each monitor

Status: idea, not started. Asked for 2026-11-09.

## The problem

A window has one size, wherever it is. Take a window from the laptop's screen to a bigger
monitor, make it bigger there, and drag it back: it arrives on the laptop's screen at the
big monitor's size, and has to be resized by hand again. Going the other way has the same
problem in reverse.

What's wanted: a window remembers the size it had on each monitor. When it's dragged back to
a monitor it has been on before, it goes back to the size it had there, and it does so
while it's still being dragged, not after it's dropped.

How things stand today:

- A move keeps the size the window had when the move started. `Squeeze::free_start` in
  `src/squeeze.rs` holds it, and every step of the move works from it.
- A move already knows which monitor it's over. Both kinds of move hand `squeeze_move` the
  usable area of the output under the pointer: `WindowGrab::motion` in `src/grabs.rs` for
  drags, and `src/scroll_move.rs` for two-finger moves.
- Since 2026-11-24 the desktop's windows do remember their place and size on each monitor
  (`src/screen_memory.rs`), but that's only noted and put back when monitors are plugged in
  and unplugged. A drag from one lit monitor to another doesn't look at it. A fix here could
  read the same memory, which already tells monitors apart by their EDID rather than by
  `Output::name()`.
- A move doesn't fit the window to the monitor it lands on. `squeezed_frame` only squeezes
  against the sides, and a window too tall for the screen keeps its height. Fitting
  (`src/fit.rs`) runs when a window appears, when its client resizes it, and when screens
  change, but not when a drag crosses to a smaller monitor.

## What a fix would involve

- Somewhere to keep the sizes: a map from output to size in the window's user data, like
  the snap and squeeze state. Keyed by `Output::name()` rather than the `Output` itself, so
  it survives the monitor being unplugged and plugged back in.
- Recording. The size to remember is the window's free size, the one it has when nothing is
  squeezing or snapping it, on the monitor it's on (`State::output_of_window`). It changes
  when a resize drag ends (`finish_resize` in `src/resize.rs`), when the client resizes the
  window itself, and when fitting shrinks it, so those are the places to record from. A
  squeezed size isn't one to remember, and nor is a snapped or maximized one, which is
  worked out from the screen anyway.
- Restoring during a move. When the output under the pointer changes mid-move, and the
  window has a size remembered for the new one, swap the size in `Squeeze::free_start` for
  it. `squeeze_move` then asks the client for it and lays the window out while the client
  catches up, the same way it does for a squeeze. The grabs hold their `Squeeze` immutably
  today, so that has to change, or the swap has to live inside `squeeze_move`.
- Keeping the window under the pointer. A window that shrinks as it crosses can shrink out
  from under the pointer that's dragging it. The frame's position has to be worked out again
  so the pointer keeps the same relative place on the title bar. `scroll_move.rs` already
  clamps its grab point to the frame for much the same reason.
- Tests for the pure parts: which size a window gets on which output, and where the frame
  goes when its size changes under the pointer.

Things for the user to decide:

- What a window gets on a monitor it has never been on. Keeping its current size is the
  least surprising, but a window too big for the smaller monitor should probably be fitted
  as it crosses, which a move doesn't do today.
- Whether the same memory applies when a window changes monitor some other way: when its
  monitor is unplugged and it's rescued to another (`rescue_window` in `src/state.rs`), or
  when clamshell mode moves everything to the external screen and back.
- Whether the change of size should glide and crossfade like snapping does
  (`src/transition.rs`), or just happen, as a squeeze does.
- Whether the sizes should outlast the window. Kept in the window's user data they're gone
  when it closes. Remembering them per app across restarts overlaps with
  `saved-layouts.md`.

## When

No dependency on the other follow-ups. It builds on window fitting, so after that has been
used for a while and its rules have settled.
