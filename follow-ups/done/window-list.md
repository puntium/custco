# Window list for the panel

Status: done 2026-11-21, in commit 541d9e3. Asked for 2026-11-08.

## What shipped

- **`wlr-foreign-toplevel-management-unstable-v1`, version 3**, in
  `src/toplevel_management.rs`: the manager global, a handle per window for each client,
  and the requests. The ext list in `src/toplevels.rs` stays as it was, so custco speaks
  both.
- **What a client is told about each window:** its title and app ID, whether it's focused,
  maximized or fullscreen, the screen it's on, and its parent if it's a dialog. Every
  window is listed, whichever layout it's in. One that the layout that's up doesn't show
  is on no screen.
- **No hooks.** Rather than calls from `new_toplevel`, `focus_window` and the rest, as the
  write-up had it, `State::refresh_toplevel_management` runs once each turn of the event
  loop (`src/main.rs`), works out what's true of every window and sends what differs from
  what was last sent. It does nothing while no client is attached.
- **Requests.** Activate goes through `State::show_window`, as a click on an icon in the
  Alt+Tab strip does: the window's layout comes up if it isn't on screen, and the window
  is raised and focused. Close is the title bar's X (`close_or_dismiss`). Maximize and
  unmaximize share `State::set_maximized` (`src/snap.rs`) with the window's own requests.
  Minimize is `dismiss`, as the window's own minimize request is.
- **A task list in the VM's panel** (`nix/quickshell/shell.qml`): a button per window from
  Quickshell's `ToplevelManager`, the focused one lit up. A click goes to the window and
  a middle click closes it.

## Left out

- **Fullscreen requests from a panel** are ignored, since fullscreen is only ever the
  window's own app's to ask for.
- **A minimized state.** No window is ever reported as minimized, and a request to
  unminimize does nothing.
- **`set_rectangle`**, which tells the compositor where a window's button is so that a
  minimize animation can aim at it.
- **An order shared with Alt+Tab.** Windows are announced in the order they opened. The
  protocol has no notion of order, so there was nothing for the shared function to feed.

## The write-up before the work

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
