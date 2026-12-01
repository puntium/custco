# Reorganize flat module layout and split config.rs

Status: done 2026-12-01, in commits 3da4883 and beb7c98. Asked for 2026-12-01.

## What shipped

- Reorganized the flat `src/` modules via `git mv` (`3da4883`) into domain subdirectories,
  reducing `src/main.rs` from 71 flat `mod` declarations to 11 domain modules (`backend`,
  `capture`, `config`, `input`, `ipc`, `layers`, `protocols`, `state`, `sys`, `ui`, `wm`):
  - `src/backend/` — `udev`, `wayland`, `frame_log`, plus private `connectors`, `pacing`,
    `settle`
  - `src/protocols/` — `mod.rs` (`Protocols`), `handlers`, `join`, `held_commits`,
    `toplevel_icon`, `toplevel_management`, `toplevel_drag`, `toplevels`, `pointer_lock`,
    `globals`, plus private `ime`, `tablet`
  - `src/wm/` — `layouts/`, `attention`, `fullscreen`, `geometry`, `grabs`, `identity`,
    `picker`, `resize`, `screen_memory`, `scroll_move`, `snap`, `stack`, `transition`, plus
    private `arrange`, `claim`, `dialogs`, `fit`, `placement`, `rules`, `squeeze`, `summon`
  - `src/ui/` — `paint`, `icons`, `notices`, `overlay`, `scene`, `titlebar`, `bar`, `switcher`,
    `layout_switcher`, `finder`, `handles`, `super_hover`, `screenshot`, `fade` (+ `fade.frag`),
    `blur` (+ `blur_down.frag`, `blur_up.frag`), `cursor`, `badges`, `drag_icon`
  - `src/config/` — `mod.rs`, `schema.rs`, `parse.rs`, `validate.rs`, `reload.rs`
  - `src/sys/` — `brightness`, `lid`, `locale1`, `notify`, `power_key`, `devices`, `launch`,
    `accel`, `shell_click`, `watchdog`
  - `src/ipc/` — `socket`, `windows`
- Tightened visibility for domain-internal modules (`connectors`, `pacing`, `settle`, `ime`,
  `tablet`, `arrange`, `claim`, `dialogs`, `fit`, `placement`, `rules`, `squeeze`, `summon`)
  from `pub mod` to private `mod`.
- Split `src/config/mod.rs` (`beb7c98`) into `schema.rs` (data types, defaults, and query
  methods), `parse.rs` (KDL decoding and parser tests), `validate.rs` (`Problem`, semantic
  checks, and validation tests), and a thin `mod.rs` entry point (`path`, `read`, `parse`,
  re-exports, and `pub mod reload`).

## Left out

- Nothing from the write-up was left out.

## The write-up before the work

## The problem

`src/main.rs` declares 71 flat top-level modules in `src/`, ranging from small helpers
(`attention.rs`, `power_key.rs`, `rules.rs`) to 2,400+ line `config.rs`. Only `backend/`,
`capture/`, and `layouts/` have been grouped into subdirectories so far.

At this size:

- It is hard to tell from the directory tree which modules are Wayland protocol plumbing,
  which are window-management policy, which are UI painters, and which are system/host
  integrations.
- Flat modules make `pub(crate)` cross-imports across unrelated layers easy to introduce
  accidentally.
- `src/config.rs` mixes schema structs, KDL parsing, semantic validation, error formatting,
  and tests in a single large file, making every new config option noisy to review and edit.

## What a fix would involve

- Group the flat `src/` modules into cohesive domain directories with tighter visibility
  boundaries:
  - `backend/` — `udev`, `wayland`, `pacing`, `settle`, `connectors`, `frame_log`
  - `protocols/` — `mod.rs` (`Protocols`), `handlers`, `join`, `held_commits`,
    `toplevel_icon`, `toplevel_management`, `toplevel_drag`, `toplevels`, `ime`,
    `pointer_lock`, `tablet`, `globals`
  - `wm/` — `layouts/`, `arrange`, `claim`, `snap`, `squeeze`, `fit`, `placement`,
    `fullscreen`, `dialogs`, `stack`, `screen_memory`, `rules`, `identity`, `transition`,
    `resize`, `grabs`, `scroll_move`, `attention`, `summon`, `picker`, `geometry`
  - `ui/` — `paint`, `icons`, `notices`, `overlay`, `scene`, `titlebar`, `bar`, `switcher`,
    `layout_switcher`, `finder`, `handles`, `super_hover`, `screenshot`, `fade`, `blur`,
    `cursor`, `badges`, `drag_icon`
  - `config/` — `schema.rs` (data types and defaults), `parse.rs` (KDL decoding),
    `validate.rs` (semantic checks and error reporting), and `reload.rs` (file watching and
    live application)
  - `sys/` — `brightness`, `lid`, `locale1`, `notify`, `power_key`, `devices`, `launch`,
    `accel`, `shell_click`, `watchdog`
  - `ipc/` — `socket`, `windows` (and any future control protocol from
    `live-reloadable-shell.md`)
- Move files with `git mv` in dedicated, behavior-preserving commits so `git log --follow`
  stays intact and diffs stay easy to review.

Things for the user to decide: exact top-level folder names and whether to do the directory
reorganization as one standalone commit or directory-by-directory alongside other refactors.

## When

Low-risk cleanup in Phase 1 (`architecture-refactor-phases.md`), before the deeper Phase 2–3
refactors so later diffs stay clean and visibility boundaries are enforced as code moves.
