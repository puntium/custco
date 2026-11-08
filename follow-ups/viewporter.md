# Support wp_viewporter

Status: idea, not started. Raised 2026-11-08 while testing fullscreen, when mpv wouldn't
open a window at all.

## The problem

custco doesn't offer the `wp_viewporter` protocol. It lets a client say that a surface's
buffer should be cropped and/or scaled to a given size on screen, instead of being shown
at exactly the buffer's size.

Some clients won't start without it. mpv's Wayland video outputs all require it, and
fail with "Compositor doesn't support the required wp_viewporter protocol!", so there's
no window at all. That breaks the video player case that fullscreen is mostly for. Other
clients use it when they can, for cheap scaling of video and for fractional scaling, and
fall back to slower paths without it.

## What a fix would involve

Smithay 0.7 already implements the protocol in `smithay::wayland::viewporter`:

- Create a `ViewporterState` in `State::new` in `src/state.rs`, kept alive in `State` the
  way the other globals are, and add `delegate_viewporter!(State)` in `src/handlers.rs`.
- Smithay's surface state (`on_commit_buffer_handler` and the renderer utilities in
  `backend/renderer/utils/wayland.rs`) already reads the viewport, so a surface's size
  and its rendering, including the crop, should follow without changes in custco's
  render path. Check that it does, along with `window.geometry()` and the stretched
  render elements used by transitions.
- Test with mpv (`--vo=gpu` and `--vo=dmabuf-wayland`) nested, windowed and fullscreen,
  including a video whose aspect ratio doesn't match the output, which should be centred
  over the fullscreen backdrop.

## When

Soon, and small. Until then video players like mpv can't be used in custco at all.
