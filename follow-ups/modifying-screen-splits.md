# Adjustable screen splits

Status: idea, not started. Asked for 2026-11-08.

## The problem

Snapping in `src/snap.rs` divides the screen in half each way, with `MARGIN` between.
`Slot::frame` computes the left half as `(width - MARGIN) / 2` and the top as
`(height - MARGIN) / 2`, and nothing can change those. A 70/30 split, or a bigger top
quarter, isn't possible without unsnapping and resizing by hand, which then forgets the
snap (`forget_snap` runs when a window is dragged or resized).

## What a fix would involve

- A split position per output, replacing the `/ 2`: a vertical split x and, for each
  side, a horizontal split y. Kept in `State` keyed by `Output`, defaulting to the
  middle. `Slot::frame` takes it as a parameter, and the tests in `snap.rs` get a few
  cases with the split moved.
- Moving the split by dragging. When a resize starts on an edge of a snapped window that
  lies on the split, `start_resize` in `src/resize.rs` should move the split instead of
  just the window, and re-place every snapped window that shares that split, the way
  tiling window managers do. The resize handle on that edge is the natural grab, and
  it's already there. Whether a window snapped alone also moves the split, or only
  resizes itself, is a decision.
- Moving the split by keyboard, say Win+Shift+arrows nudging it by a step, is cheap once
  the state exists and gives a way to do it without the mouse.
- Reset to the middle, maybe when the last snapped window on an output leaves.
- The split belongs in a saved layout (`saved-layouts.md`), and maximize
  (`maximize-fullscreen.md`) should ignore it.

Things for the user to decide: whether dragging the split moves both neighbours or just
the dragged window, the keyboard binding if any, whether splits persist across restarts,
and whether a split can be dragged past some minimum width.

## When

After maximize/fullscreen, before saved layouts. It changes what snap state means, so it
should land before layouts serialise it.
