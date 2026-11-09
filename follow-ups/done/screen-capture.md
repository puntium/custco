# Screen capture

Status: done 2026-11-08, in commit 04570f9. Asked for 2026-11-08.

## What shipped

- **Both capture protocols, for whole screens**, in `src/capture/`. `screencopy.rs` is
  wlr-screencopy v3 (whole outputs and regions, `copy` and `copy_with_damage`, shm and
  dmabuf). `ext.rs` is ext-image-copy-capture with ext-output-image-capture-source,
  including the separate cursor session (enter, leave, position, hotspot, and frames of the
  cursor image on a transparent background). `mod.rs` holds what they share.
- **Captures match what was just shown.** Both draw paths (`src/backend/udev.rs`,
  `src/backend/wayland.rs`) hand the frame's scene elements to `Capture::serve` right after
  drawing the output. Each capturing client (a screencopy manager per output, or an ext
  session) has an offscreen texture and damage tracker. A capture renders into that texture,
  so damage is what changed since that client's last capture, and then it's copied into the
  client's buffer: read back for shm, rendered for dmabuf. `copy_with_damage` and ext frames
  wait until something has changed.
- **Buffers follow the output's transform**, as both protocols expect. Captures are rendered
  at the output's mode size with its transform, damage is reported in buffer coordinates, and
  ext frames carry the transform. Clients turn the image the right way round themselves.
- **The cursor** is drawn into captures only when asked (`overlay_cursor`, `paint_cursors`).
  `Cursor` moved from the udev backend into `Painters`, so nested custco can draw it into
  captures too, even though the host draws it on screen. `Cursor::hotspot` is new.
- **The capture border.** A red border 3 logical pixels thick goes round a screen while
  anything is capturing it, and for 2 seconds after the last captured frame. It's drawn on
  screen but left out of the captures (`Capture::border_elements`). Any client can capture.
- **Screen sharing through the portal.** `custco-portals.conf` sends ScreenCast and
  Screenshot to xdg-desktop-portal-wlr and everything else to the GTK portal. The custco
  package installs it in `share/xdg-desktop-portal`. The flake exports `nixosModules.default`
  (`nix/module.nix`): `programs.custco.enable` installs custco and its session, turns on the
  portals with xdg-desktop-portal-wlr and the GTK portal, sets xdg-desktop-portal-wlr's
  picker to `fuzzel --dmenu`, gives its service grim and slurp for screenshots, and turns on
  PipeWire. The test VM imports the same module, with a stand-in package for the dev build,
  and has Firefox for trying screen sharing.
- The dev shell has `wf-recorder` and `ffmpeg` for testing captures.

Tested nested: grim (which uses ext), `grim -c`, `grim -g`, wf-recorder with shm and with
dmabuf through VA-API (screencopy with damage), a test client for the ext cursor session, and
the whole portal path (ScreenCast and Screenshot) on a private D-Bus and PipeWire, with the
fuzzel picker showing in custco.

Things noticed while testing:

- Nested custco's output reports a `Flipped180` transform, because its GL surface is
  upside down. Clients that apply the transform get the right picture. wf-recorder's VA-API
  path doesn't apply its flip, so a nested recording made that way comes out upside down.
  On a real screen the transform is Normal, so this doesn't come up.
- xdg-desktop-portal-wlr asks for the next ext frame before destroying the last one. custco
  allows that once the last frame has been sent ready or failed, as wlroots does.

## Left out

- Capturing single windows. Only whole screens for now, as decided. It needs the window
  handles from `window-list.md`.

## The write-up before the work

### The problem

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

### What a fix would involve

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

### When

Whenever screen sharing or screenshots are needed in the user's own session. Whole-screen
capture through screencopy or ext and xdg-desktop-portal-wlr can land on its own. Window
capture is best done after the window list, which brings in the toplevel handles it
needs.
