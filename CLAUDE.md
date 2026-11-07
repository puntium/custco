# custco

A custom Wayland compositor/shell in Rust, built with Smithay.

## INTENTS.md

`INTENTS.md` is the record of the user's decisions and stated wants, including a log of changes. Read it before starting work, and treat it as the source of truth for what the user wants.

- When the user states a decision or a want, add it to `INTENTS.md` in the same turn.
- When the user changes something, update "Current intents" so it reflects what's true now, and add a dated entry to "Change log" saying what changed.
- Only record what the user decided or said they want. Agent-made decisions never go in this file, including implementation choices, defaults, and recommendations the user hasn't explicitly adopted.
- If it's unclear whether the user decided something, leave it out or ask.

## Development

- All dev dependencies and the toolchain come from `flake.nix`. Run commands inside the dev shell with `nix develop`, or `nix develop -c <command>` for a single command. To add a dependency, add it to the flake rather than installing it another way.
- Run and test the compositor nested, as a window inside the current Wayland session. Don't run it on a bare TTY or take over the DRM device.
- Start it with `nix develop -c cargo run`. Alt+Enter opens a Ghostty window inside it.
- `nix develop -c custco-vm` boots a QEMU VM in a window, where custco is the root compositor of a GDM session, running the checkout's debug build, with Quickshell running `nix/quickshell/shell.qml`. Ctrl+Alt+Backspace in the VM restarts custco with whatever was built since. `custco-vm --help` covers the rest.
