# Screen capture

Status: idea, not started. Asked for 2026-11-08.

## The problem

Nothing can capture custco's screen. Screenshot tools like grim, recorders like
wf-recorder and OBS, Quickshell's screencopy views, and screen sharing in browsers all
fail, because custco doesn't speak any capture protocol. Smithay 0.7 doesn't implement
one either, so custco would have to write its own.

Two Wayland protocols do this, and both have bindings in crates that are already in
`Cargo.lock`:

- `wlr-screencopy-unstable-v1`, in `wayland-protocols-wlr` 0.3.12. It's the one most
  existing tools use: grim, wf-recorder, xdg-desktop-portal-wlr, and Quickshell. It
  captures a whole output or a region of one, into a shm or dmabuf buffer the client
  provides, with an option to include the cursor and a "copy with damage" mode for
  recorders.
- `ext-image-copy-capture-v1` with `ext-image-capture-source-v1`, in `wayland-protocols`
  0.32.13 (staging). This is the newer standard that replaces screencopy. It separates
  *what* is captured (a source) from the capture session, and has two kinds of source:
  outputs, and single windows through `ext-foreign-toplevel-list-v1`. It reports
  damage per frame and has a separate cursor session. Recent grim and
  xdg-desktop-portal-wlr releases support it, but support isn't universal yet.

Browsers and most apps on Wayland don't use either protocol directly. They go through
xdg-desktop-portal's ScreenCast and Screenshot interfaces, and the frames come back over
PipeWire. The portal picks a backend from `XDG_CURRENT_DESKTOP`, which custco sets to
`custco` in `src/main.rs`, so custco needs a `custco-portals.conf` that names one. There
are two ways to get one:

- **xdg-desktop-portal-wlr.** It implements ScreenCast and Screenshot on top of the
  protocols above, so once custco has them it works with no D-Bus code in custco. Its
  output picker is an external command (slurp, wofi or similar) set in its own config.
- **niri's route.** niri implements GNOME's `org.gnome.Mutter.ScreenCast` D-Bus
  interface and a PipeWire stream inside the compositor, and uses
  xdg-desktop-portal-gnome on top. That gives GNOME's picker, including window
  sharing, but means custco carries PipeWire and a D-Bus service itself. It's a lot
  more work.

## What a fix would involve

- A capture module with the protocol globals, the per-capture frame or session objects,
  and the buffer constraints custco advertises: shm formats, and dmabuf formats from the
  renderer.
- Rendering into the client's buffer. The same element list the screen gets,
  `scene_elements` in `src/backend/mod.rs`, is rendered with the `GlesRenderer` into the
  client's buffer, on the frame after the request. Pending copies are served from
  `after_frame`, or from the draw paths in `src/backend/udev.rs` and
  `src/backend/wayland.rs`, so a capture always matches what was just shown.
- Damage, so recorders and screen sharing only get new frames when something changed,
  rather than polling at full rate. The output damage tracker already knows this.
- The cursor: drawn into the frame when asked for (screencopy's `overlay_cursor`), or
  sent as its own session (ext).
- Window capture, if it's wanted, needs `ext-foreign-toplevel-list-v1` for the window
  handles, which is part of `window-list.md`, and rendering one window's elements on
  their own.
- The portal side: a `custco-portals.conf` naming the chosen backend for ScreenCast and
  Screenshot, with the GTK portal for everything else, plus PipeWire and the portal
  backend in the test VM (`nix/vm.nix`) and in the user's own session.
- Testing: `grim` in a nested session for screencopy, `wf-recorder` for damage, and a
  browser screen-share test page in the VM for the whole portal path.

Things for the user to decide:

- wlr-screencopy, ext-image-copy-capture, or both. Both is the most compatible right
  now. ext alone is the direction things are going.
- xdg-desktop-portal-wlr or niri's in-compositor route for screen sharing, and which
  picker to show when an app asks to share.
- Whether sharing individual windows matters, or whole screens are enough to start with.
- Whether custco should show that the screen is being captured, and whether a client
  should have to be allowed to capture. As written, any client can.
- What captures show of custco's own visuals: the Alt+Tab switcher's faded windows,
  the orange two-finger-move title bar, resize grab targets, and title bars in window
  captures.

## When

Whenever screen sharing or screenshots are needed in the user's own session. Whole-screen
capture through screencopy or ext and xdg-desktop-portal-wlr can land on its own. Window
capture is best done after the window list, which brings in the toplevel handles it
needs.
