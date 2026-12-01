# Live-reloadable shell architecture (iterate without restarting the session)

Status: idea, not started. Asked for 2026-12-01 (initial desire recorded in `INTENTS.md` on 2026-11-22).

## The problem

Iterating on custco's window-management behavior, layouts, keybindings, and built-in UI
currently requires restarting the compositor. While nested mode and `custco-vm` help for
development, restarting the root compositor in the daily `viber` session tears down every
running Wayland client (Chrome, Ghostty, Slack, Quickshell, etc.).

Unlike X11, a full compositor `exec()` restart is impractical on Wayland: `wayland-server`
object ID tables, client socket state, and DRM/GBM/EGL buffer lifetimes live inside the
compositor process, so restarting the core process disconnects clients.

On top of that, custco's current structure still blocks partial reloading:

- `State` (`src/state.rs`) combines Wayland protocol globals, DRM/GLES rendering, window
  management, and UI overlays in one struct.
- Per-window state still lives in `TypeId`-keyed `Window::user_data()` maps across roughly a
  dozen modules, which cannot safely cross a dynamic-library (`dlopen`) boundary.
- `src/socket.rs` already generalized the Unix socket into a multi-request listener
  (`windows` and `frames`), which is a great start, but it is still read-only and has no
  action or event-subscription protocol for external controllers.

## What a fix would involve

Keep a minimal, rock-solid **Core** process running continuously (Wayland display, clients,
surfaces, DRM/GBM/GLES renderer, input devices, standard Wayland protocols) and make the
**Shell / Policy** layer swappable. Three concrete architectures fit custco's performance and
daily-driver goals:

1. **Typed bidirectional IPC + out-of-process shell/controller (building on `src/socket.rs`):**
   - Evolve `src/socket.rs` into a structured JSON/line-delimited request/response and event
     stream (similar to `niri msg` / `swaymsg`), exposing window/workspace/output snapshots
     and actions (focus, move, resize, arrange, switch workspace, summon, open overlay).
   - Move fast-iterating UI (task bar, switchers, finder) or layout controllers into a
     companion process (Rust or Quickshell) that can be rebuilt and restarted freely without
     risking the Wayland session.
   - Pros: crash-isolated (a bug in the companion never kills the session), simplest
     boundary, zero ABI hazards, and can start incrementally on top of `src/socket.rs`.
     Cons: IPC round-trip latency for frame-coupled animations or interactive drag visuals.

2. **Hot-reloadable Rust `cdylib` policy plugin:**
   - Extract policy modules (`arrange`, workspace transitions, keybinding dispatch, window
     rule evaluation, and pure-data UI layout) into a separate crate compiled as a `cdylib`
     and reloaded via `dlopen` on rebuild.
   - Pass a plain-data / C-ABI (or serialized) state snapshot (`WindowRecord`s + output
     geometries + input event -> desired placements/commands) across the boundary, keeping
     all Smithay types and GPU handles strictly on the Core side.
   - Pros: full native Rust performance, supports frame-coupled animations and layout logic.
     Cons: requires careful ABI discipline and `catch_unwind` / crash hygiene because a
     segfault in a `cdylib` still takes down the root compositor.

3. **Embedded fast scripting or WASM runtime (e.g. LuaJIT or Wasmtime/Extism) for policy:**
   - Keep rendering, input, and protocols in Rust Core, and run layout/workspace/binding
     policy inside a sandboxed, hot-reloadable VM.
   - Pros: fast reload, memory-safe against crashing the daily session, good performance for
     policy decisions (not per-pixel rendering). Cons: introduces a second language/toolchain
     or WASM build step, and isn't a natural fit for custom GLES shaders or Wayland
     protocols.

Note on adding new Wayland protocols on the fly (raised in `INTENTS.md` on 2026-11-22):
hot-loading new Wayland protocols is substantially harder than reloading shell policy because
it requires dynamically registering/retiring `wl_registry` globals and managing client-bound
resource lifetimes across reloads. Separating **shell policy** from **protocol plumbing**
first lets you cover the vast majority of daily tweaks cleanly, while keeping protocol
additions in the stable Core.

Things for the user to decide:
- Which of the three mechanisms (IPC + external companion, Rust `cdylib` plugin, or embedded
  scripting/WASM—or a combination, such as typed IPC first plus a `cdylib` for layout/UI)
  best fits the daily workflow.
- Which parts of custco need live swapping most urgently: layout algorithms, keybindings,
  built-in UI visuals, or new Wayland protocols.

## When

Phase 4 (`architecture-refactor-phases.md`): after `central-window-store.md`,
`typed-workspaces-and-stacking.md`, and `core-shell-layer-split.md` establish the plain-data
Core/Shell seam. Expanding `src/socket.rs` into a typed IPC protocol can be started earlier
on its own if desired.
