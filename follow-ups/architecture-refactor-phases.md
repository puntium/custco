# Architectural refactoring phases

Status: idea, not started. Asked for 2026-12-01.

## The problem

The `architecture-refinements` merge (`91de9c4`) already landed several major structural
improvements: on-demand nested redraws (`4d727a2`), a single overlay interface and unified
scene Z-order (`src/overlay.rs`, `src/scene.rs`), single geometry ownership (`src/claim.rs`),
a pure workspace model (`src/layouts/model.rs`), `titlebar.rs` split into `paint.rs` /
`notices.rs` / `identity.rs` with cached window-rule properties, and grouped `State` fields
(`src/protocols.rs`, `Overlays`, `Resizing`, `Presses`).

The seven remaining architectural follow-ups written up on 2026-12-01 build directly on that
foundation, touching overlapping parts of custco (`backend/`, `icons.rs`, `Window::user_data()`,
`layouts/`, `stack.rs`, `State`, and `socket.rs`). Doing them in the wrong order—for example,
building a live-reloadable shell before `Window::user_data()` and `State` are decoupled, or
rewriting stacking before window state lives in one store—would create churn and throwaway
glue code.

This file records a recommended, incremental sequence across those seven follow-ups so each
phase delivers value on its own, stays verifiable in nested mode and `custco-vm`, and sets up
the prerequisites for the next phase.

## What a fix would involve

### Phase 1: Low-risk hygiene and frame-loop wins

Goal: improve 120 Hz smoothness and simplify the backend and directory layout without
changing any window-management or Wayland protocol semantics.

1. **`shared-async-icon-cache.md`** — Start here. Moving `.desktop` scanning and PNG/SVG
   decoding off the main render thread delivers an immediate 120 Hz responsiveness win and
   collapses the four separate per-painter `Icons` caches into one shared cache on `Painters`.
   No window-management logic has to move.
2. **`unify-backend-frame-pipeline.md`** — Pull the duplicated frame/post-frame lifecycle out
   of `src/backend/udev.rs` and `src/backend/wayland.rs` into `src/backend/mod.rs`. Best done
   before further frame pacing work (`frame-pacing-on-real-hardware.md`) or built-in portal
   streaming (`portal-backend.md`) so frame-loop changes only happen in one place.
3. **`module-layout-and-config-split.md`** — Group the 71 flat `src/` modules into domain
   subdirectories (`backend/`, `protocols/`, `wm/`, `ui/`, `config/`, `sys/`, `ipc/`) and
   split `src/config.rs`. Doing this early (as pure `git mv` commits) keeps diffs in Phases
   2–4 clean and enforces module visibility boundaries as code moves. (Alternatively, move
   directories incrementally as each phase touches them.)

### Phase 2: Centralize per-window state

Goal: eliminate the remaining `Window::user_data()` `Cell`/`RefCell` sprawl and give the rest
of the compositor typed `WindowId` handles.

4. **`central-window-store.md`** — Introduce `WindowId` and `WindowStore` (`WindowRecord`),
   migrating the remaining `Window::user_data()` structs one module at a time and separating
   shell state from render caches. Builds naturally on `src/claim.rs`, `src/identity.rs`, and
   `src/layouts/model.rs`, and can land in small, behavior-preserving commits.

### Phase 3: First-class workspaces, direct stacking, and the Core/Shell seam

Goal: align the workspace model with the hybrid design in `INTENTS.md`, drop the `Space`
stacking workarounds, unlock full-shell headless tests, and establish the Core/Shell seam.

5. **`typed-workspaces-and-stacking.md`** — Turn `Desktop`, `View`, and `Managed` into
   explicit typed workspaces and own window positions and z-order stacking directly instead
   of routing them through Smithay's `Space` (`State::move_window` re-raise dance,
   `sync_screen` map/unmap churn). Depends on `central-window-store.md` so workspaces and
   stacks operate on `WindowId`s cleanly.
6. **`core-shell-layer-split.md`** — Separate `State` into explicit `Core`, `Shell`, and
   `RenderState` layers with narrow boundaries, tighten `Overlays` exclusivity, and add a
   headless simulation test harness over `Shell`. This is also the natural point to land
   `modifying-screen-splits.md` and `saved-layouts.md`, since window and workspace state now
   live in one serializable model.

### Phase 4: Live iteration without restarting the session

Goal: iterate on daily-driver behavior without tearing down running Wayland clients.

7. **`live-reloadable-shell.md`** — With `central-window-store.md`,
   `typed-workspaces-and-stacking.md`, and `core-shell-layer-split.md` in place, the
   plain-data Core/Shell seam already exists. Expanding `src/socket.rs` into a typed
   bidirectional IPC protocol can actually start earlier on its own whenever convenient;
   picking and wiring the reload mechanism (out-of-process companion over IPC, hot-reloaded
   Rust `cdylib` policy plugin, or embedded scripting/WASM) comes last once the `Shell`
   boundary has settled in practice.

### Dependency summary

- Independent and safe to start anytime: `shared-async-icon-cache.md`,
  `unify-backend-frame-pipeline.md`, `module-layout-and-config-split.md`, and the typed IPC
  expansion of `src/socket.rs` in `live-reloadable-shell.md`.
- Core dependency chain:
  `central-window-store.md` -> `typed-workspaces-and-stacking.md` ->
  `core-shell-layer-split.md` -> `live-reloadable-shell.md`.

## When

Use this as the sequencing guide whenever picking up any of the architectural follow-ups.
Each phase is intended to land in small, shippable commits tested in nested mode and
`custco-vm`, rather than as one big-bang rewrite.
