# Replace winit with a plain Wayland backend for nested mode

Status: idea, not started. Raised 2026-11-08 while adding scroll direction for nested custco.

## The problem

When custco runs nested, `src/backend/winit.rs` uses Smithay's winit backend to get a
window in the host compositor and input from it. Winit is a cross-platform windowing
abstraction, so it deliberately hides most of Wayland. Everything custco wants from its
host is Wayland-specific, and each thing has needed a side channel around winit:

- Keyboard shortcut inhibition, so the host passes its shortcuts to custco.
- Scroll direction, `wl_pointer.axis_relative_direction`, so two-finger window moving
  follows the fingers whatever the host's natural scrolling setting. Smithay's winit
  input backend hardcodes this to `Identical` because winit never exposes it.

Both live in `src/backend/host.rs`: a second wayland-client connection opened on winit's
own display, with its own event queue and a `wl_seat` and `wl_pointer` of its own. It
works, but it means:

- Events for custco's queue and winit's queue are read off the same socket, and custco
  dispatches all of its pending events before handling each winit event. State like the
  scroll direction can therefore run slightly ahead of the winit event it belongs to.
- Every new host feature is another binding on the side connection, and another piece of
  state copied into `State` before the winit event is processed.

Likely next things that would need the same treatment: the cursor shape protocol instead
of winit's cursor icons, fractional scale details, keyboard layout and repeat info from
the host, and anything custco-to-custco in future.

Extending winit upstream means getting Wayland-only API into a cross-platform crate,
which is slow and often declined.

## The replacement

Smithay's winit backend is a thin layer. A `src/backend/wayland.rs` would need:

- A `wl_surface` with an `xdg_toplevel`, and a configure handler that resizes custco's
  output. `host.rs` already has the connection, registry and dispatch loop.
- An EGL window surface via `wayland-egl` for the existing GLES renderer, in place of
  `WinitGraphicsBackend`.
- One `wl_seat` handler translating pointer, keyboard and touch events into Smithay's
  `InputBackend` traits, with the relative direction, keymap and repeat info read
  straight from the host rather than guessed.
- Frame callbacks to pace redraws.

Then `host.rs` folds into it, and the winit, x11 and sctk dependency tree goes away.

Rough size: a few hundred lines, plus a day of input edge cases such as key repeat,
pointer frames, and the surface being unmapped on close.

## When

Nothing is broken today. Do it the next time winit blocks something, rather than
speculatively.
