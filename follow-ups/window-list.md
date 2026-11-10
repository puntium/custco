# Window list for the panel

Status: idea, not started. Asked for 2026-11-08.

## The problem

The Quickshell panel in `nix/quickshell/shell.qml` can't show which windows are open or
switch to one, because custco doesn't speak the foreign-toplevel protocol that panels use.
No taskbar, dock or switcher can be built with what it does speak.

Two protocols list windows:

- `ext-foreign-toplevel-list-v1`, which Smithay 0.7 implements
  (`smithay::wayland::foreign_toplevel_list`). It only lists windows with title, app_id
  and an identifier. No activate, close, or state. On its own it's a read-only list.
  custco has had this one since 2026-11-09 (`src/toplevels.rs`), because sharing a single
  window needs it.
- `wlr-foreign-toplevel-management-unstable-v1`, which Quickshell's `ToplevelManager`
  and most existing bars use. It adds activate, close, minimize, maximize and fullscreen
  requests plus the matching state and output info. Smithay doesn't implement it; niri
  carries its own implementation. The protocol bindings are in the
  `wayland-protocols-wlr` crate.

For a usable taskbar it's the wlr one, which means writing the global and its handles in
custco.

## What a fix would involve

- A `foreign_toplevel` module: the manager global, one handle per `Window`, and dispatch
  for the requests. A few hundred lines on the pattern of `src/layers.rs`'s handler
  code.
- Hooks where the window list changes: `new_toplevel`, `toplevel_destroyed`,
  `title_changed` and `app_id_changed` in `src/handlers.rs`, which already keep the ext
  list up to date through `list_window`, `relist_window` and `unlist_window`. The state
  updates come from `focus_window` and
  `set_keyboard_focus` in `src/state.rs`, and from maximize/fullscreen
  (`maximize-fullscreen.md`) once that exists.
- Activate requests call `focus_window`. Close requests use the same path as the title
  bar's X. Minimize depends on whether custco gets minimize at all.
- A task list in `shell.qml` for the VM, so there's something to test with. Quickshell
  has the QML side ready.
- The same ordered list, most recently focused first, is what Alt+Tab (`alt-tab.md`)
  uses, so the two should share a function that produces it. Since 2026-11-09 that order
  comes from when each window was last focused (`src/switcher.rs`), not from
  `space.elements()`, because always-on-top windows stay at the top of the stack whether
  they were used last or not.

Things for the user to decide: wlr versus ext (or both), and whether a panel's activate
request should raise the window as a click does or only focus it.

## When

After maximize/fullscreen, so the handles report the right state from the start, and
around the same time as Alt+Tab, which wants the same list. Needed before any taskbar in
the panel.
