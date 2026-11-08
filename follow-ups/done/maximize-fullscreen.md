# Maximize and fullscreen

Status: done 2026-11-08, in commit 738250d. Asked for 2026-11-08.

## What shipped

Maximize had mostly landed already, before this was written up, in c8ba0b7: double-clicking
a title bar maximizes with a glide, keeping the 10px snap margin and the title bar, and
clients' maximize and unmaximize requests work. This work added the rest.

- **Win+Up** maximizes an unsnapped window, and Win+Down puts it back (`next_place` in
  `src/snap.rs`). Going into or out of maximized from the keyboard glides like the double
  click does.
- **Fullscreen**, only ever at a client's asking, with no custco shortcut. It lives in
  `src/fullscreen.rs`. The window covers the output the client names (or the one it's
  mostly on) with no title bar, resize targets, dragging or scroll-moving, over a black
  backdrop, centred when it doesn't fill the output. It's drawn and hit-tested above the top
  layer and below the overlay, along with anything stacked above it (`scene_elements` in
  `src/backend/mod.rs`, `State::under` in `src/layers.rs`). Entering sets the snap aside and
  leaving restores it, so a maximized or snapped window goes back to that (`set_snap_aside`
  and `restore_set_aside` in `src/snap.rs`). Both ways glide. Fullscreen windows refit when
  their output changes size and leave fullscreen when it goes away.
- **Minimize** hides the window by taking it out of the space (`src/minimize.rs`). The
  Alt+Tab switcher lists minimized windows after the rest, and choosing one brings it back
  where it was, focused.
- custco advertises fullscreen, maximize and minimize as its `wm_capabilities`, and no
  longer the window menu, which it doesn't have (`State::new` in `src/state.rs`).
- Maximize and unmaximize requests from a fullscreen or minimized window are answered with a
  configure and otherwise ignored.

## Left out

- Dragging a maximized window still behaves as before: it stops being maximized but keeps
  its size, rather than going back to its old size first.
- While the switcher's cursor is on a minimized window, there's no window to show, only its
  icon in the strip.
- mpv couldn't be tested, since it needs `wp_viewporter`. That's `follow-ups/viewporter.md`.

## The write-up before the work

### The problem

custco doesn't handle maximize or fullscreen at all. `XdgShellHandler` in
`src/handlers.rs` leaves Smithay's defaults in place: `maximize_request` and
`fullscreen_request` send a configure with nothing changed, and the unmaximize,
unfullscreen and minimize requests do nothing. So a browser's F11, mpv's fullscreen,
or a GTK app's maximize button all silently fail, and video players show their controls
over a window that didn't grow. There's also no custco shortcut for either.

Pieces that help:

- Snapping already keeps a "where to go back to" rectangle (`Snapped.unsnapped` in
  `src/snap.rs`) and places windows with `place_window`. Maximize is a snap to the whole
  usable area, with the same undo.
- `usable_area_of` in `src/layers.rs` already excludes panels, which is the maximized
  size. The full output geometry from `space.output_geometry` is the fullscreen size.
- The render order in `src/backend/mod.rs` draws `ABOVE_WINDOWS` layers over windows. A
  fullscreen window has to go over the top layer but under overlay, which needs a change
  there.

### What a fix would involve

- Implement the five requests. Set `Maximized` or `Fullscreen` in the toplevel's pending
  state, set the size, remember the previous frame, send the configure. On un-requests,
  restore. `fullscreen_request` names an output, which decides where the window goes.
- Hide the title bar, resize handles and squeeze while fullscreen. Decide whether a
  maximized window keeps its title bar and the 10px margin that snapping uses.
- Shortcuts in `on_key` in `src/input.rs`: the keys are the user's call. Double-click on
  the title bar toggling maximize is also conventional.
- Clear snap, squeeze and resize-anchor state on the way in, as `place_window` does, and
  make dragging a maximized window's title bar unmaximize it first.
- A black backdrop behind a fullscreen window that doesn't fill the output, and
  `focus_window` raising fullscreen windows above layer-shell top surfaces.
- Minimize is a separate decision. Without a window list (`window-list.md`) there's
  nowhere to get a minimized window back from, so either leave it a no-op or do it with
  the window list.
- Check what `wm_capabilities` custco advertises with `XdgShellState::new`, so clients
  show the right buttons.

Things for the user to decide: the keybindings, whether maximize keeps the title bar and
margin, and whether to do minimize now.

### When

Soon. It's the only item here that's a correctness gap rather than a new feature:
clients ask for these today and get nothing.
