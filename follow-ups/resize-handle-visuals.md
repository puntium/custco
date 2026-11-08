# Better visuals for the resize handles

Status: idea, not started. Asked for 2026-11-08.

## The problem

The resize grab targets in `src/handles.rs` behave the way the user wants (fade in with
distance, grow outward, corners lead in from the side bars, cursor changes in reach), but
they look like placeholders: flat rectangles of one fixed blue, `COLOR`, drawn with
`SolidColorRenderElement`. Next to the Slab title bars, with their black outline, pastel
per-app colour and engraved slashes, they don't belong to the same design.

## What a fix would involve

First, mockups, the way the title bars went: a few directions for the user to pick from,
then build the one they choose. Likely candidates:

- Take the colour from the window's bar, `app_color` in `src/titlebar.rs`, so each
  window's handles match its title bar, washed out the same way when unfocused.
- A black outline like the bar's, which also makes handles readable over light windows.
- Engraved or hatched fill matching the slashes, if it reads at 10px thick.
- Rounded or mitred ends where a corner's two arms meet.

Technically:

- Anything beyond a flat colour means a painted texture rather than a solid colour
  element. The grow animation changes each handle's size every frame, so either paint
  per size (cheap, they're tiny) or paint once at full size and crop, the way the quit
  prompt and title bars use `MemoryRenderBuffer`.
- `elements()` in `handles.rs` is the one place that turns handle state into render
  elements. The hit-testing (`target_at`, `target_rects`) and the animation
  (`update_resize_handles`) stay as they are. The tests pin the grab area to
  `drawn_rects` at full growth, so a visual change can't quietly move the grab area.
- Keep in mind the user's rule that fully opaque means a click will grab. Any new look
  still needs a clear step between "near" and "in reach".

Things for the user to decide: everything visual, from the mockups.

## When

Whenever the user wants to look at mockups. It's independent of everything else in this
directory.
