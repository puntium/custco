# custco

A custom Wayland compositor/shell in Rust, built with Smithay.

## INTENTS.md

`INTENTS.md` is the record of the user's decisions and stated wants, including a log of changes. Read it before starting work, and treat it as the source of truth for what the user wants.

- When the user states a decision or a want, add it to `INTENTS.md` in the same turn.
- When the user changes something, update "Current intents" so it reflects what's true now, and add a dated entry to "Change log" saying what changed.
- Only record what the user decided or said they want. Agent-made decisions never go in this file, including implementation choices, defaults, and recommendations the user hasn't explicitly adopted.
- If it's unclear whether the user decided something, leave it out or ask.

## follow-ups/

`follow-ups/` holds one Markdown file per piece of future work the user has asked to keep track of: what the problem is, what a fix would involve, and when to do it. Add a file there when the user asks for something to be written up for later, and read the relevant one before starting on that work.

Each file starts with a `Status:` line. When a follow-up has been implemented, in the commit that lands it:

- Move the file to `follow-ups/done/`, so the top level of `follow-ups/` is only open work.
- Change the status line to `Status: done <date>, in commit <hash>.`
- Replace the plan sections with a `## What shipped` section saying what was built and where it lives, and a `## Left out` section listing anything from the write-up that wasn't done. Keep the original write-up below, under `## The write-up before the work`.
- Anything left out that the user still wants gets its own file in `follow-ups/`. Don't create one for things they haven't asked for.

## Git

- Commit on `main` and push to `main`. Don't make a branch first, unless the user says otherwise for that piece of work.

## Development

- All dev dependencies and the toolchain come from `flake.nix`. Run commands inside the dev shell with `nix develop`, or `nix develop -c <command>` for a single command. To add a dependency, add it to the flake rather than installing it another way.
- Run and test the compositor nested, as a window inside the current Wayland session. Don't run it on a bare TTY or take over the DRM device.
- Start it with `nix develop -c cargo run`. It starts on the desktop, where windows float and a task bar lists them. Super+Enter there opens the desktop's terminal (kitty by default, set with `desktop-terminal` in the config file) and Super+Space opens the launcher (fuzzel by default, set with `launcher`). Super+Shift+Enter opens a terminal with a managed layout of its own (Ghostty by default, set with `terminal`), and Super+Enter in a managed layout adds another to it. A window goes in a managed layout only if its app ID is `custco.managed`, which the default `terminal` gives its windows with `--class`, or a window rule in the config file says `managed`. Every other window is the desktop's. Super+1 is the desktop, Super+2 and up are the layouts, and Super+Tab goes through them all. Configured Super+letter bindings focus and cycle through groups of windows. Super+/ brings up the window finder, a grid of thumbnails of all the windows that narrows down as a name is typed, and goes to the one picked.
- `custco --watch-frames`, run inside a custco, prints a line of JSON for every frame that custco draws and every vblank, until interrupted: when each draw was planned, started and how long it took, and whether its frame reached the screen late. It works on a custco that's already running, nested or as the root compositor, and custco notes nothing down while nothing is watching. `custco --list-windows` lists its windows the same way.
- `nix develop -c custco-vm` boots a QEMU VM in a window, where custco is the root compositor of a GDM session, running the checkout's debug build, with Quickshell running `nix/quickshell/shell.qml`. Ctrl+Alt+Backspace in the VM restarts custco with whatever was built since. `custco-vm --help` covers the rest.
- A watchdog thread (`src/sys/watchdog.rs`) aborts custco when its event loop hasn't come round for 15 seconds. Before it does, it logs where the loop's thread is stuck, so start with the journal: look for `the event loop's thread is stuck here` and the backtrace under it. The abort also leaves a core dump, for `coredumpctl gdb custco`. To look at a custco that's stuck but still there, from another machine or VT: `gdb -p $(pgrep -x custco) -batch -ex 'thread apply all bt'`.
- Smithay calls `SeatHandler::focus_changed`, and the keyboard's and pointer's grabs and targets, with the keyboard or the pointer locked, sometimes both. Calling a method of `KeyboardHandle` or `PointerHandle` from inside one of them waits for ever on a lock the thread already holds. Put it off until the event loop comes round instead, the way `settle_pointer_constraint` does.
