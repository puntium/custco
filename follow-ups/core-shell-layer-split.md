# Core vs. Shell layer split

Status: idea, not started. Asked for 2026-12-01.

## The problem

`149f2d3` grouped `State`'s fields nicely (`Protocols`, `Overlays`, `Resizing`, `Presses`,
`Painters`, `Layouts`), and `a5a0c9e` pulled the workspace rules out into a pure
`layouts::model::Model`. However, `State` (`src/state.rs`) still merges all layers into one
struct, and dozens of modules write `impl State` blocks that directly mix Wayland protocol
calls, renderer/backend access, and window-management policy.

As a result:

- Only isolated pieces (`layouts::model`, `claim`, `stack`, `arrange`) can be tested
  headlessly; full multi-step window-management scenarios (open window -> apply rules ->
  join layout -> summon -> switch workspace -> unplug monitor -> restore screen memory)
  still require a live Wayland session or QEMU VM.
- There is no clean boundary separating the long-lived compositor **Core** (Wayland display,
  clients, surfaces, protocols, DRM/GBM/GLES renderer, input devices) from the fast-changing
  **Shell** (windows, workspaces, focus/stacking, grabs, keybinding/action dispatch,
  overlays, config), which is the prerequisite for iterating on behavior without restarting
  the daily session (`live-reloadable-shell.md`).
- Note also that `Overlays` (`src/overlay.rs`) still stores `screenshot`, `finder`, and
  `switcher` as separate `Option<...>` fields (with `LayoutSwitcher` state in `Layouts`),
  leaving overlapping modal states representable.

## What a fix would involve

- Split `State` into explicit collaborating layers with narrow boundaries:
  - `Core` (or `WaylandCore`): `Protocols`, `DisplayHandle`, `Seat`, `PopupManager`,
    `Backend`, `HeldCommits`, `Capture`, `FrameLog`, and client/output lifecycle.
  - `Shell`: `WindowStore` (`central-window-store.md`), typed workspaces and stacking
    (`typed-workspaces-and-stacking.md`), focus, grabs/scroll-move, `Overlays`, `Config`,
    and key/action dispatch.
  - `RenderState`: `Painters`, custom shaders, shared `IconCache`
    (`shared-async-icon-cache.md`), and per-window render caches keyed by `WindowId`.
- Move `impl State` methods onto the layer that owns their data, letting `Shell` emit small
  plain-data effects (focus surface, send configure, queue redraw, spawn command, change VT,
  update backlight) that `Core` executes.
- Tighten `Overlays` so mutually exclusive modal overlays (or explicitly allowed pairs like
  Print Screen over an overlay) are encoded in the type rather than independent `Option`s.
- Add a fast headless simulation test harness over `Shell` that exercises full multi-step
  window-management workflows without Smithay's `Display` or a GPU.

Things for the user to decide: how strict the Core/Shell effect boundary should be—direct
struct splits inside `State` (faster refactor) vs a pure command-emitting `Shell` (more up
front, directly unlocks headless simulation tests and hot-reloadable policy).

## When

Phase 3 (`architecture-refactor-phases.md`): after `central-window-store.md` and
`typed-workspaces-and-stacking.md`, and before `live-reloadable-shell.md`. Also gives
`saved-layouts.md` and `modifying-screen-splits.md` a single clean, serializable `Shell`
model to persist.
