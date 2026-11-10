# Toggling whether a window is always on top

Status: idea, not started. Asked for 2026-11-09.

## The problem

A window can be always on top, which keeps it above every window that isn't
(`src/stack.rs`). The only way one gets to be is a window rule in the config file, applied
once as the window appears (`src/rules.rs`). There's no way to put a window that's already
open on top, or to take one that a rule put there back down, short of closing and reopening
it under a different rule.

## What a fix would involve

The property itself is already dynamic. `State::set_always_on_top(window, on)` in
`src/stack.rs` changes it at any time and restacks, and `stack::is_always_on_top` reads it.
Rules only run as a window appears, so nothing undoes a toggle afterwards. What's missing is
something for the user to trigger it with, and something to show which windows are on top.

- A trigger. The candidates:
  - A key binding for the focused window, next to the Win+arrow ones in `src/input.rs`.
    Key bindings are hardcoded there, so this is a few lines.
  - A button in custco's title bar, next to the close button (`src/titlebar.rs`). Windows
    that draw their own title bar, like Chrome and its picture-in-picture window, don't get
    custco's, so this can't be the only way.
  - A request from outside, for a panel or a script, which needs the IPC or the wlr
    foreign-toplevel protocol custco doesn't have yet (`window-list.md`).
- An indicator. Nothing shows that a window is always on top today. With a toggle, a window
  staying above the one just clicked needs explaining on screen, for instance in the title
  bar or the outline. Windows without custco's title bar need thinking about here too.
- Tests for whatever state the toggle adds. The restacking itself is covered in
  `src/stack.rs`.

Things for the user to decide: which trigger, and which key if it's a binding; what the
indicator looks like; and whether a window toggled off should count as used just then, which
decides where Alt+Tab lists it.

## When

Whenever the rule alone gets in the way. The key binding on its own is small. The title bar
button and the indicator are a design question first.
