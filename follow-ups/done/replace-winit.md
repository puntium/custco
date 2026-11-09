# Replace winit with a plain Wayland backend for nested mode

Status: done 2026-11-08, in commit 80faf4a. Raised 2026-11-08 while adding scroll direction for nested custco.

## What shipped

- `src/backend/wayland.rs` replaces `src/backend/winit.rs` and `src/backend/host.rs`. It opens
  its own wayland-client connection to the host, makes an `xdg_toplevel`, and draws into it
  with the existing GLES renderer through a `wayland-egl` window. The connection's event queue
  is a calloop source (`calloop-wayland-source`) whose handlers get `&mut State` directly, so
  host events are handled in the order the host sent them, with nothing copied ahead into
  `State`.
- Redraws are paced by the host's frame callbacks. A configure resizes custco's output.
  Closing the window from the host stops custco.
- Scale: the host's fractional scale (`wp_fractional_scale_v1` with a viewport) when it has
  one, otherwise `wl_surface.preferred_buffer_scale`, otherwise the largest scale of the
  outputs the window is on.
- `src/backend/wayland/input.rs` turns the host's seat into Smithay input events: pointer
  motion, buttons, and scrolling gathered up per `wl_pointer.frame`, with its real source
  (finger, wheel, continuous), its stops when the fingers lift, wheel clicks in v120, and the
  host's `axis_relative_direction` in the same event. Touchpad swipe, pinch and hold
  gestures come from the host's `zwp_pointer_gestures_v1` and go on to clients. Keyboard keys
  go through as before, and keys still down when the window loses the keyboard are let go of.
- The cursor: the host draws custco's named cursors through `wp_cursor_shape_v1` when it has
  it. Otherwise custco loads them from the cursor theme with `wayland-cursor`, trying the same
  themes in the same order as the session cursor (`cursor::theme_names` in `src/cursor.rs`). A
  client hiding its cursor now hides it on the host too.
- Keyboard shortcut inhibition, from `host.rs`, carries on as it was. The window asks the host
  for server-side decorations, so under custco it gets custco's title bar.
- `State::host_scroll_direction` is gone. Scroll direction comes with each scroll event in
  both backends now, falling back to the config's `natural-scroll` when the host has never
  said.
- `Cargo.toml` drops Smithay's `backend_winit` feature for `renderer_gl`, and adds
  `calloop-wayland-source`, `wayland-egl`, `wayland-cursor` and wayland-protocols' `staging`
  feature. Winit, smithay-client-toolkit and the X11 crates are out of `Cargo.lock`.

Changes in behaviour worth knowing:

- Scroll amounts from the host are in logical pixels. Winit gave physical ones, so under a
  scale-2 host a two-finger window move nested went twice as far as the fingers. It now
  goes as far as they do.
- Touchpad scrolling nested is a finger scroll now, rather than continuous, so the per-app
  touchpad scroll factors apply nested too, and clients get scroll stops.
- The output is called `nested` rather than `winit`.
- If the host won't decorate the window, it has no title bar. Winit drew its own.

Tried nested under headless sway (fractional scale and cursor shapes) and inside a nested
custco (whole scale and theme cursors), driven by a virtual pointer and keyboard: drawing at
scales 2 and 1.5, resizing, typing, Win+arrow snapping, double-click maximize, two-finger
moving over a title bar, host-side close, and theme cursors. Also started under custco as the
root compositor, where it picked up scale 2 from the output.

## Left out

- The host's keymap and key repeat settings. custco still uses its own keymap (from
  systemd-localed and the config) and its own repeat settings, as it did with winit.
- Touch events, which custco doesn't handle in either backend.
- Not tried with a real touchpad or mouse, or under niri, only with virtual input under
  sway and custco.

## The write-up before the work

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
