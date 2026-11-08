# Reload the config file while custco runs

Status: done 2026-11-08, in commit 5d62352. Asked for 2026-11-08.

## What shipped

custco checks the config file every 250ms and reads it once it has held still for a check,
so saves in place, editors renaming over the file, and symlink swaps are all caught. Each
version is parsed and then validated, which includes compiling the xkb keymap, and is
applied only if neither step finds a problem. That holds at startup too: a file with
problems leaves the defaults in place rather than applying the parts that were fine.

- `src/reload.rs`: the watcher on the calloop loop, `apply_config`, and the notice state.
  `apply_config` destructures `Config`, so a new setting doesn't compile until it says how
  it's applied while running.
- Problems go to the log with their line numbers, and to a banner at the top of the screen
  showing the first one for 10 seconds, painted by `config_notice_element` in
  `src/titlebar.rs`.
- `src/notify.rs`: a desktop notification when a reload is applied, only when custco is the
  root compositor.
- Applying a config switches the keymap between the file's and systemd-localed's as needed,
  and sets natural scrolling on the touchpads that are already there, which `Udev` now
  tracks. `terminal`, `launcher` and `brightness-command` are read when used, so they just
  follow. `spawn-at-startup` still runs only at startup.

## Left out

- Reloading is automatic only. There's no key binding to reload on demand.
- No setting needs a restart yet, so there's no "this takes a restart" message.

## The write-up before the work

### The problem

`Config::load()` runs once, in `src/main.rs`, and the result sits in `state.config` for the
life of the process. Changing `~/.config/custco/config.kdl` means restarting custco, which as
the root compositor means ending the session. niri reloads its config when the file changes,
and that's the model the config file follows everywhere else.

How each setting is consumed today decides how much work reloading is:

- `terminal` and `launcher` are read at the keypress (`src/state.rs`), so they'd pick up a
  new config with no further work.
- `spawn-at-startup` runs once in `main.rs`. A reload must not run it again.
- `input { touchpad { natural-scroll } }` is applied to each libinput device as it appears,
  in `track_input_device` in `src/backend/udev.rs`, and read live when nested in
  `scroll_directions` in `src/input.rs`. A reload has to re-apply it to devices that are
  already there, and `Udev` only remembers keyboards, not touchpads.
- `input { keyboard { xkb } }` is applied once in `State::new`. `on_locale1_xkb` in
  `src/state.rs` already shows how to swap the keymap at runtime with `set_xkb_config`,
  and it also decides whether to follow systemd-localed, which a reload can change.

### What a fix would involve

- Watch the file. Either inotify on the config directory (the file is usually replaced,
  not rewritten, so watching the path itself misses edits), fed into the calloop event
  loop, or a poll every second or so like niri's `notify` watcher. inotify needs a new
  crate in `Cargo.toml`.
- Re-parse with `parse`, and on a parse failure keep the old config rather than falling
  back to defaults, which is what `load` does today. Log the problems the same way.
- Diff the old and new `Config` and apply what changed: re-run the libinput device setup
  for every device custco knows about (so `track_input_device` has to keep all devices),
  re-set the keymap or start/stop following localed, and leave `spawn-at-startup` alone.
- Decide what to do about settings that need a restart, if any appear later. Logging
  "this takes a restart" is enough for now.
- Some way to tell it happened. A log line is the minimum. A short overlay like the quit
  prompt in `src/titlebar.rs` is an option.

Things for the user to decide: whether reloading is automatic on file change, on a key
binding, or both, and whether a bad file should show something on screen rather than
only in the log.

### When

Before per-device acceleration curves (`per-device-acceleration-curves.md`), since tuning
a curve means editing the file many times in a row and restarting the session each time
would make that unbearable. Otherwise whenever config editing starts to be a daily thing.
