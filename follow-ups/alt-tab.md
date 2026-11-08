# Alt+Tab window switching

Status: prototype built 2026-11-08, being tested. Asked for 2026-11-08.

## The prototype

Alt+Tab brings up a strip of the windows' icons, most recently used first, with the cursor on
the second one. Tab and Right move the cursor on, Shift+Tab and Left move it back, Escape
cancels, a click cancels, and letting go of Alt focuses and raises the chosen window. Every
window but the chosen one is faded and desaturated, easing over 180ms as the cursor moves.

- `src/switcher.rs`: the switching state on `State`, and the strip's painter. The strip is a
  paper slab in the Slab style, with the chosen cell filled in its app's colour and the other
  icons washed out like the windows behind them.
- `src/fade.rs` and `src/fade.frag`: a custom texture shader, and a `Faded` render element
  that wraps a window's elements and swaps the shader in while they draw. Per-window fade
  state lives in the window's user data.
- `src/icons.rs`: freedesktop icon lookup, PNG only (the `png` crate). An app with only an SVG
  icon gets a tile in its colour with its initial on it.
- The switcher works even when the focused client inhibits shortcuts, like Win+Escape.
- While the switcher is up, other keys are swallowed rather than sent to the client.

Still open: whether to raise the chosen window while the cursor is on it (it isn't, so a
chosen window under others only shows where it peeks out); SVG icons; whether the strip
should show on every output (it does) or only the pointer's; and the window-list follow-up
wants the same ordered list.

## The problem

The only ways to change which window has focus are clicking one or closing the focused
one, after which `focus_topmost_window` in `src/state.rs` picks whatever is on top. There's
no keyboard switcher at all.

The pieces that exist:

- `on_key` in `src/input.rs` intercepts shortcuts into an `Action` enum, but it only acts
  on key presses. A switcher that commits when the modifier is released has to look at
  releases too, and at the modifier state on its own.
- `space.elements()` is the stacking order, bottom to top, and `focus_window` raises the
  window it focuses. So while that stays true, the stacking order is also the
  most-recently-used order, and no separate MRU list is needed.
- `src/titlebar.rs` already paints a centred overlay with cosmic-text for the quit prompt
  (`quit_prompt_element`, composed in `src/backend/mod.rs`). A switcher overlay can be
  built the same way, and would carry the same Slab look, per-app colours included.
- A client that inhibits shortcuts swallows everything but Win+Escape. The switcher
  probably wants to be exempt too, the way Win+Escape is.

## What a fix would involve

- On the first Tab with the modifier held, snapshot the window list in MRU order and
  start a "switching" state in `State` with a cursor at the second entry. Each further
  Tab moves the cursor, Shift+Tab moves it back, Escape cancels.
- On the modifier's release, `focus_window` the entry under the cursor and clear the
  state. Smithay's `keyboard.input` filter sees releases, so this is a matter of not
  returning `Forward` early for them when switching is on.
- An overlay listing the candidates, with the current one marked. Name and title are
  available from `toplevel_names` and the process name in `titlebar.rs`. Live thumbnails
  would mean rendering windows to an offscreen texture, which is a separate, larger job.
- Windows that disappear while the switcher is up must drop out of the snapshot.
- The same ordered list is what a panel's task list wants (`window-list.md`).

Things for the user to decide: which modifier (Alt as the file name says, or Win, which
is what every other custco shortcut uses), whether to raise windows as the cursor moves
so the choice is previewed, and whether a window moving under the pointer during
switching should change the hover highlight on title bars.

## When

Early. It's self-contained, it's used all day, and the overlay it needs is the first
reuse of the quit prompt's painting code, which will show whether that code should
become a general overlay module.
