# First-class workspace kinds and decoupled window stacking

Status: idea, not started. Asked for 2026-12-01.

## The problem

`src/layouts/model.rs` (`a5a0c9e`) already pulled the pure workspace rules out of `State`
into a well-tested `Model<W, S>`. Two architectural seams remain in how workspaces and
window stacking work:

1. **Transitional representation of the three hybrid workspace kinds:**
   - `INTENTS.md` defines three distinct workspace kinds: a single floating `Desktop` (with
     task bar, normal minimize, snapping/maximizing, and per-monitor memory), `View`
     workspaces (one window filling the area under panels, no task bar, no title bar), and
     `Managed` layouts (automatically arranged primary, sub, and guest windows, plus future
     workstreams).
   - Inside `src/layouts/model.rs`, `Workspace::Desktop` still lives in separate fields
     (`desktop`, `desktop_stack`), while `Kind::Managed` and `Kind::View` share `Layout<W, S>`
     (so a `View` carries empty `subs` and `guests` vectors). Behavior differences still leak
     out as `desktop_is_up()`, `is_view_window()`, `is_desktop_window()`, and
     `is_placed_by_layout()` checks across modules.
   - `current: Workspace` is global across all outputs rather than per-output, which will
     limit multi-monitor workflows once managed workstreams grow.

2. **Smithay's `Space<Window>` used as the source of truth for on-screen stacking:**
   - Off-screen windows are unmapped from `Space`, creating two parallel window lists
     (`space.elements()` vs `layouts.windows()`) and requiring `sync_screen()` in
     `src/layouts/mod.rs` to unmap, remap, re-apply `AlwaysOnTop`, and call `restore_stack`
     on every workspace switch.
   - Because `Space::map_element` always raises a window to the top of the stack,
     `State::move_window` (`src/stack.rs`) has to collect every window above the moved window
     and re-raise them all on every move.

## What a fix would involve

- Model each workspace kind as a distinct typed struct behind a `Workspace` enum—e.g.
  `DesktopWorkspace`, `ViewWorkspace`, and `ManagedWorkspace`—so each encapsulates its own
  window membership, z-order stack, usable-area rule (task bar vs none), titlebar policy,
  and minimize/close behavior.
- Own window positions and z-order stacking directly in custco's workspace/window model
  (using `WindowId` from `central-window-store.md` and the pure stacking rules already tested
  in `src/stack.rs`), instead of treating Smithay's `Space` as the canonical window stack.
  `Space` can be reduced to an output-layout helper or replaced for window storage altogether
  (as `niri` does), eliminating the `move_window` re-raise workaround and `sync_screen()`
  map/unmap churn.
- Decide while reshaping `Model` whether active workspaces should become per-output or remain
  global-with-home-output.

Things for the user to decide: whether multi-monitor should keep one shared active workspace
across screens or switch workspaces per output, and how managed workstreams should be
grouped/navigated once the managed workspace model settles.

## When

Phase 2–3 (`architecture-refactor-phases.md`): after `central-window-store.md` and as the
managed workspace direction in `INTENTS.md` firms up—ideally before implementing saved
layouts (`saved-layouts.md`) or managed workstream sub-navigation.
