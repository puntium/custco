# Intents

The user's decisions and stated wants for this project, plus a log of how they change.
Everything here comes from the user. Agent-made decisions do not belong in this file.

## Current intents

### Project

- Build a custom Wayland compositor/shell.
- Write it in Rust.
- Use Smithay.
- The repo is `puntium/custco`.
- The git author email is `self@puntium.me`.
- custco can be the root compositor in a Wayland session.

### Development

- Use Nix facilities for dev dependencies and the toolchain.
- Agents and the user test within a nested Wayland session, because the compositor will need restarting a lot in the early days.
- There is a QEMU-based nested test space that the user can play with, for trying custco as the root compositor.
- The test VM runs Quickshell with a sample configuration on startup.
- Resizing the test VM's window resizes custco's screen to match.

### Rendering

- Use the GLES renderer for now.

### Behavior

- A key sequence opens a new Ghostty window. It doesn't have to be Win+Enter, because it's just for testing.
- Windows are floating.
- Windows have title bars.
- Windows can be dragged around.
- Windows can be resized by dragging their corners and edges.
- Unlike other shells, resize grab targets appear and fade in as the mouse gets close to them, so it is super clear what the user is aiming for.
- Quickshell is supported in custco.
- Windows can be moved around with the keyboard.
- Win+Left snaps a window to the left half of the screen and Win+Right snaps it to the right half, with 10px of margin.
- Snapping is stateful. From the left half, Win+Up snaps to the upper left quarter. Win+Down from there returns to the whole left half, and Win+Down again snaps to the bottom left.
- A window snapped to the left half goes back to its unsnapped position on Win+Right. Another Win+Right snaps it to the right half.
- When custco runs nested inside another compositor, these bindings use Ctrl+Alt+Win instead of Win by itself.

### Process

- `INTENTS.md` stores all of the user's decisions and the things they said they want, including a log of changes.
- `CLAUDE.md` indicates this.
- No agent-made decisions go in `INTENTS.md`.

## Change log

### 2026-11-04

- Created the repo `puntium/custco`.
- Set up `INTENTS.md` as the record of user decisions, with `CLAUDE.md` pointing to it.
- Set the project goal: a custom Wayland compositor/shell in Rust using Smithay.
- Set the git author email to `self@puntium.me`.
- Chose Nix facilities for dev dependencies and the toolchain.
- Chose testing within a nested Wayland session, for both agents and the user.
- Chose the GLES renderer for now.
- Asked for a basic implementation: Win+Enter opens a new Ghostty window, and windows float with title bars and can be dragged around.
- Relaxed the Ghostty key: it can be a different key sequence, because it's just for testing.
- Asked for corner and edge drag resize, with grab targets that appear and fade in as the mouse gets close to them.
- Asked for Quickshell support in custco.

### 2026-11-05

- Asked for keyboard window movement, starting with stateful Win+arrow snapping to halves and quarters with 10px of margin.
- Chose Ctrl+Shift+Win instead of Win as the modifier when custco runs nested.
- Changed the nested modifier from Ctrl+Shift+Win to Ctrl+Alt+Win.

### 2026-11-06

- Asked for custco to be able to run as the root compositor in a Wayland session.

### 2026-11-07

- Asked for a QEMU-based nested test space to play with.
- Asked for the test VM to run Quickshell with a sample configuration on startup.
- Asked for custco to resize along with the test VM's window.
