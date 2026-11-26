# Wayland protocols the user's apps speak that custco doesn't yet

Status: not started. Written up 2026-11-25, when the rest of the list was implemented.

## Where this comes from

On 2026-11-25 the apps in custco's log (Chrome and its PWAs, Ghostty, kitty, Moonlight,
1Password, Telegram, Signal, Slack, OBS, Nautilus, Quickshell, webmux-gtk, kagami, hyo and
others) were checked for the Wayland globals their binaries and libraries know about, and
that was compared with what custco advertises. The ones that mattered most were added the
same day: primary selection, pointer constraints and relative pointer, xdg-foreign,
single-pixel buffers, xdg-toplevel-drag, tablets, the system bell, content type, toplevel
tags, and blur (ext-background-effect and KDE's). The user asked for the rest to be written
down here.

The check shows what an app could use, not what it binds. `WAYLAND_DEBUG=1` on the app shows
what it really asks for, and is worth doing before starting on any of these.

## What's left

Roughly in order of how much the user would notice.

### Frame pacing and explicit sync

`wp_linux_drm_syncobj_manager_v1`, `wp_fifo_manager_v1`, `wp_commit_timing_manager_v1`,
`wp_tearing_control_manager_v1`. Mesa's Vulkan drivers use all four and Chromium uses
syncobj. Everything works without them: clients fall back to implicit sync and frame
callbacks. They'd matter for Vulkan apps and games (Moonlight's decoder output, anything
through Mesa's Vulkan WSI), where fifo and commit-timing replace Mesa's guesses about when a
frame is shown.

Smithay 0.7 has modules for syncobj (`wayland::drm_syncobj`), fifo and commit-timing.
Syncobj needs the DRM device to support syncobj eventfds and only makes sense as the root
compositor, so it would be set up in `src/backend/udev.rs` and left off nested. Fifo and
commit-timing hook into the commit path (`CompositorHandler::commit` in `src/handlers.rs`)
and need a signal when each frame is presented, which `src/backend/pacing.rs` and the
presentation feedback code in `src/backend/mod.rs` are the places for. Tearing control only
means something with a way to do tearing page flips, which custco doesn't have.

### Colour management and HDR

`wp_color_manager_v1`, `wp_color_representation_manager_v1`. GTK4, Qt, Chromium and Mesa
all support them. This is the big one: custco would have to know each screen's colour space
and luminance, convert surfaces between colour spaces as it draws them, and drive HDR
metadata on the DRM connector. Only worth it if HDR on the Pro Display XDR is wanted.
Smithay 0.7 has no module for it.

### Input methods in Chrome and Electron

`zwp_text_input_manager_v1`. custco has text-input v3, which GTK and Qt use, and Chrome only
speaks v3 behind a flag (`--enable-wayland-ime --wayland-text-input-version=3`). Without the
flag Chromium wants v1. The user's WhatsApp PWA is where Japanese input was wanted, so it's
worth checking how that's launched today before doing this. Smithay 0.7 has no v1 module;
it would be a hand-written protocol next to `src/ime.rs`, translating to the same input
method machinery.

### A lock screen

`ext_session_lock_manager_v1`. Quickshell can draw a lock screen through it. Smithay 0.7
has `wayland::session_lock`. custco's part is to show nothing but the lock surfaces while
locked, on every screen, give them the keyboard, and keep everything else from getting
input, including through its own shortcuts. That last part is what takes care, since a hole
there defeats the lock.

### Workspaces for the bar

`ext_workspace_manager_v1`. Quickshell can show and switch workspaces through it, which for
custco would be the desktop and the layouts (`src/layouts.rs`). The layout list custco gives
Quickshell today goes through custco's own protocol (`src/join.rs`, `protocols/`), so this
would be a second, standard way to say the same thing. No Smithay module.

### Session restore

`xx_session_manager_v1` (the experimental name; it's becoming `xdg_session_manager_v1`).
GTK4, Qt and Chromium have experimental support. It lets an app ask for its windows to be
put back where they were last time it ran. It would build on what `src/screen_memory.rs`
remembers. Best left until the protocol is stable.

### Pointer warp

`wp_pointer_warp_v1`. Qt supports it. A client asks for the pointer to be moved to a spot
on its own surface, which some apps do after dragging a value or closing a locked-pointer
mode. Small: check the serial and that the surface has pointer focus, then
`State::move_pointer`. No Smithay module in 0.7.

## Left alone on purpose

`gtk_shell1`, `wl_drm`, `wl_shell`, `zxdg_shell_v6`, Qt's and ChromeOS's private globals
(`qt_*`, `zcr_*`, `zaura_shell`), the Hyprland ones Quickshell knows, and the other KDE
Plasma shell protocols. Apps only use these on the desktops they belong to, or have
standard replacements custco already has.
