# Support wp_viewporter

Status: done 2026-11-08, in commit 53e0329. Raised 2026-11-08 while testing fullscreen, when
mpv wouldn't open a window at all.

## What shipped

- custco offers `wp_viewporter`: a `ViewporterState` in `State` (`src/state.rs`) and
  `delegate_viewporter!(State)` in `src/handlers.rs`. Nothing else needed changing.
  `on_commit_buffer_handler` already validates each surface's viewport on commit, and the
  render path takes surface sizes from Smithay's surface state, so the viewport's crop and
  destination size apply to plain windows, `window.geometry()` and the stretched elements
  used by transitions alike.
- mpv is in the dev shell's test clients in `flake.nix`.
- Tried nested, under headless sway on the GPU, with `mpv 'av://lavfi:testsrc=size=640x200'`:
  `--vo=gpu` and `--vo=dmabuf-wayland` both open a window and play, windowed and with `--fs`.
  With dmabuf-wayland custco does the scaling, and the 640x200 video comes out at 900x281
  in a 900x500 window and at 1280x400 fullscreen, centred over black.

Worth knowing: `--vo=dmabuf-wayland` also needs `zwp_linux_dmabuf_v1` version 4, which custco
only offers when its EGL display has a render node. Under a host that renders without the GPU
(sway's pixman renderer, say), custco falls back to version 3 and dmabuf-wayland won't start,
though `--vo=gpu` still does.

## Left out

- Not tried as the root compositor or in the test VM, only nested.
- Not tried with a real video file, only mpv's generated test source.

## The write-up before the work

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
