# Unify per-frame rendering pipeline across backends

Status: idea, not started. Asked for 2026-12-01.

## The problem

Nested mode now draws only when asked (`4d727a2`), bringing its scheduling much closer to
the root session's, but `src/backend/udev.rs` and `src/backend/wayland.rs` still
independently orchestrate the same per-frame lifecycle:

- `release_commits_timed_for()`
- `before_frame()`
- `marks()`
- `capture.border_elements()` and `scene_elements()`
- render with damage tracking
- `take_presentation_feedback()` and `held.frame_drawn()`
- `capture.serve()`
- `after_frame()`
- `apply_released_commits()`
- `frame_log.record()` and rescheduling via `animating()`

Because this sequence lives in both `State::repaint`/`State::draw` (`src/backend/udev.rs`)
and `redraw`/`draw` (`src/backend/wayland.rs`):

- Every new render-loop feature (like `frame_log`, explicit sync, or capture changes) has to
  be wired into both files and kept in sync by hand.
- Small divergences remain—for example, `udev.rs` sends frame callbacks to client cursor
  surfaces (`CursorImageStatus::Surface`), while `wayland.rs` does not.
- Both backends downcast `&mut state.backend` back to themselves through `unreachable!()`
  helpers (`self.udev()` and `nested(state)`).

## What a fix would involve

- Pull the shared per-frame lifecycle into a single coordinator in `src/backend/mod.rs`
  (e.g. `State::render_output_frame(&mut self, output: &Output, ...)`):
  - Runs commit release, `before_frame()`, `marks()`, and builds the capture border, cursor,
    and scene elements.
  - Delegates only the actual surface bind, damage-tracked render, and buffer/pageflip
    submission to a narrow backend-specific step (`udev` DRM scanout vs `wayland` EGL swap),
    which returns `RenderElementStates` and whether a frame was queued.
  - Runs the shared post-frame steps in one place: `take_presentation_feedback`,
    `held.frame_drawn`, `capture.serve`, `after_frame` (including cursor-surface frame
    callbacks), `apply_released_commits`, and `frame_log.record`.
- Pass backend state cleanly instead of reaching back into `State` and downcasting
  `state.backend`.

## When

Standalone cleanup in Phase 1 (`architecture-refactor-phases.md`). Especially helpful before
further frame pacing work (`frame-pacing-on-real-hardware.md`) or built-in portal streaming
(`portal-backend.md`), so render-loop changes only happen in one place.
