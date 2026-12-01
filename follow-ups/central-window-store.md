# Central window store

Status: idea, not started. Asked for 2026-12-01.

## The problem

`src/claim.rs` (`a53290d`) already unified snap, fullscreen, squeeze, and resize geometry
ownership into a single `Claim`, and `src/identity.rs` (`e82aa10`) caches matched
`WindowProperties` per `rules_version`. Even so, per-window state is still fragmented across
roughly a dozen separate `Cell`/`RefCell` entries stored in Smithay's `Window::user_data()`:

- Geometry claim and restore serial in `claim::Held` (`src/claim.rs`)
- On/off-screen animation and view flag in `layouts::Shown` (`src/layouts/mod.rs`)
- Process identity and cached window-rule properties in `identity::Process` and
  `identity::Answer<WindowProperties>` (`src/identity.rs`)
- Window-rule applied marker in `rules::Appeared` (`src/rules.rs`)
- Always-on-top tier flag in `stack::AlwaysOnTop` (`src/stack.rs`)
- Glide/crossfade state in `transition::WindowTransition` (`src/transition.rs`)
- Switcher fade ramp in `fade::FadeCell` (`src/fade.rs`)
- Resize handle animation state (`src/handles.rs`), cached title bar buffer
  (`src/titlebar.rs`), per-monitor memory (`src/screen_memory.rs`), capture metadata
  (`src/capture/mod.rs`), attention flag (`src/attention.rs`), MRU timestamp
  (`src/switcher.rs`), and fit size tracking (`src/fit.rs`)

Keeping these as separate `user_data()` islands has three ongoing costs:

- Some invariants still require manual synchronization across modules (for example,
  `Model`'s per-layout `on_top` vs `stack::AlwaysOnTop` via `set_on_top_quietly`, and
  `layouts::Shown::view` duplicating the layout's `Kind::View` solely because `titlebar`
  only receives `&Window`).
- There is still no single inspectable or serializable struct representing a window's state,
  which complicates saved layouts (`saved-layouts.md`) and richer IPC inspection.
- `TypeId`-keyed `Window::user_data()` maps cannot safely cross a dynamic-library (`dlopen`)
  boundary if custco adopts a hot-reloadable policy plugin (`live-reloadable-shell.md`).

`src/layouts/model.rs` already proved how clean it is for window-management logic to work on
generic window handles (`Model<W, S>`).

## What a fix would involve

- Introduce a typed `WindowId` (e.g. a monotonic `u64` or slotmap key) and a central
  `WindowStore` (`HashMap<WindowId, WindowRecord>`) owning custco's per-window state,
  with Smithay's `Window` held on `WindowRecord` and a fast `WlSurface`/object-ID lookup for
  Wayland handlers.
- Separate logical shell state from render caches cleanly:
  - `WindowRecord` (pure shell data): `WindowId`, identity/process/cached `WindowProperties`,
    `Claim`, `Appeared`, `AlwaysOnTop`, `screen_memory::Memory`, attention/MRU timestamps,
    and fit tracking.
  - Render-side caches (keyed by `WindowId` in `Painters`/renderer state): title bar buffer
    cache, resize-handle animations, fade ramps, glide transition snapshots, and capture
    borders.
- Migrate `user_data()` entries one module at a time onto `WindowStore`, replacing runtime
  `RefCell` borrows with ordinary Rust borrowing, and removing the entry in one place on
  `toplevel_destroyed`.
- Let `layouts::Model` store `WindowId` directly instead of cloning `smithay::desktop::Window`
  handles everywhere.

Things for the user to decide: whether transient visual animations (transitions, fades,
handle progress) should live in a render-side `HashMap<WindowId, ...>` or on `WindowRecord`.

## When

Phase 2 (`architecture-refactor-phases.md`): foundational before `typed-workspaces-and-stacking.md`,
`core-shell-layer-split.md`, `saved-layouts.md`, and `live-reloadable-shell.md`. Can be
landed incrementally one `user_data()` struct per commit.
