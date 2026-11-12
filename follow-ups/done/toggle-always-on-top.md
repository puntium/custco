# Toggling whether a window is always on top

Status: done 2026-11-11, in commit bc67881. Asked for 2026-11-09.

## What shipped

- **A button on the window, shown while Super is held over it.** It sits in the middle of the
  window's own area, under the title bar, and a left press on it toggles whether the window
  is always on top. Its box is filled in and the button is yellow while the window is. It
  works on windows that draw their own title bar too, since it isn't part of custco's. The
  button, its hit testing and its painting are in `src/super_hover.rs`, and the press is
  handled in `src/input.rs`.
- **Always on top is per layout.** Each layout keeps whether a window is always on top in it
  (`Spot::on_top` in `src/layouts.rs`), and the button changes the current layout only
  (`State::toggle_always_on_top`). What `src/stack.rs` keeps is how the window is on screen
  now, set from the layout as it comes up, or as a window comes back from minimized.
- **Window rules apply to every layout.** A rule's `always-on-top` turns it on in all of them
  as the window appears (`State::set_always_on_top_everywhere`), and the button then changes
  one layout at a time.
- **Resize zones came with it.** The same Super hover shows bands along the sides and corners
  where a drag or a two-finger scroll resizes the window. They aren't part of this write-up.

## Left out

- **An indicator.** Nothing shows that a window is always on top unless Super is held over
  it, which is when the button shows its state.
- **A key binding, and a request from outside** for a panel or a script. The button is the
  only trigger.
- **Tests for the per-layout state.** The zones' and button's hit testing is covered in
  `src/super_hover.rs`, and the restacking in `src/stack.rs`, but nothing tests a layout
  switch carrying the state.
- Whether a window toggled off counts as used just then wasn't decided. Pressing the button
  focuses the window either way, as any press on a window does.

## The write-up before the work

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
