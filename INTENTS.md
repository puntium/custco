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

### Development

- Use Nix facilities for dev dependencies and the toolchain.
- Agents and the user test within a nested Wayland session, because the compositor will need restarting a lot in the early days.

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
