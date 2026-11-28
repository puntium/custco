# Saved layouts

Status: idea, not started. Asked for 2026-11-08.

## The problem

Every arrangement of windows is lost when custco restarts or when the windows close.
Getting back to "terminal on the left half, browser on the right, chat in the bottom
right quarter" means redoing each snap by hand.

What a layout would be made of already exists per window, just not in one place or on
disk:

- Position and size: `space.element_location` and `window.geometry()`.
- Snap state: `Snapped` in `src/snap.rs`, with the slot and the unsnapped rectangle to go
  back to. It's kept in the window's `Claim` (`src/claim.rs`), the one place in its user
  data that says what has its place and size.
- Squeeze state: `Moved` in `src/squeeze.rs`, kept in the same `Claim`.
- An identity to match a window on when restoring: app_id and title from
  `toplevel_names`, and the process name that `remember_process` keeps, both in
  `src/identity.rs`.

## What a fix would involve

- A `Layout` type: a list of entries, each an identity (app_id, falling back to process
  name) plus a frame rectangle and snap slot, per output. Written as KDL alongside the
  config, probably under `$XDG_STATE_HOME/custco/layouts/<name>.kdl` rather than in
  `config.kdl`, so saving doesn't rewrite a hand-edited file.
- Save: walk `space.elements()` and write the entries.
- Restore to open windows: for each entry, find a window with that identity and place
  it. `place_window` in `snap.rs` does the move-and-configure, and is private; it and the
  snap bookkeeping would move somewhere shared.
- Restore when windows aren't open yet: optionally launch each entry's command with
  `spawn_argv`, and keep a queue of pending placements that `new_toplevel` in
  `src/handlers.rs` checks before falling back to `next_window_location`. Matching by
  pid is more reliable than by app_id for the ones custco launched itself.
- Two windows of the same app, and a layout saved on a different screen size, both need
  a rule. Snap slots adapt to screen size on their own; absolute frames don't.
- Keybindings or a launcher entry to pick a layout by name.

Things for the user to decide: whether a layout records what to launch or only where
to put things that are open, whether there's one layout per output or one for all, and
whether custco should restore the last layout on startup by itself.

Related: adjustable splits (`modifying-screen-splits.md`) add a split position per
output that a layout should also carry.

## When

After maximize/fullscreen and adjustable splits, so the state a layout saves has settled
down first. Otherwise the format gets a migration every time a window gains a new kind of
state.
