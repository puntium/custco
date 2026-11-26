# Checking frame pacing and explicit sync on the real session

Status: not started. Written up 2026-11-25, when the protocols were added.

## Why

Fifo, commit timing and explicit sync (`src/held_commits.rs`) were only tried nested and in
the QEMU VM. Neither says how they do on the user's own session:

- Explicit sync is only offered as the root compositor, and in the VM no app used it by
  itself. It was tried there with a test client on the virtio GPU. On the Intel GPU, Mesa
  clients are expected to start using it, which puts most GL and Vulkan apps through the new
  waiting path.
- The VM's GPU finishes page flips at once rather than at a vblank, so nothing there says
  whether timed commits and fifo frames line up with real vblanks.

If something here goes badly wrong there's no switch to turn it off. Going back means
running the build from the commit before.

## What to check

### The globals are there

`wayland-info | grep -E "fifo|commit_timing|syncobj"` should list `wp_fifo_manager_v1`,
`wp_commit_timing_manager_v1` and `wp_linux_drm_syncobj_manager_v1`. If the last is missing,
custco's log says "this GPU can't wait on sync points" near the top, and explicit sync is
simply off.

### Everyday apps still draw (explicit sync)

This is the one that matters most. Windows that freeze, stay blank, show a stale frame, or
flicker between old and new contents would be explicit sync going wrong.

- Open and use the usual ones: Chrome and a PWA, Ghostty, kitty, Slack, Signal, Telegram,
  1Password, Nautilus, kagami, Moonlight.
- Resize a Chrome window and a Ghostty window quickly, and scroll a long page in Chrome. It
  should be as smooth as before, at 120 Hz on the panel.
- Play a video in Chrome and in mpv.
- To see which apps really use it: `WAYLAND_DEBUG=1 <app> 2>&1 | grep syncobj`. Lines with
  `set_acquire_point` mean the app is on explicit sync.
- Leave things running for a while and look in custco's log for "couldn't wait for a
  client's buffer to be drawn" or "Failed to signal syncobj release point".

### Fifo and commit timing at real vblanks

- `mpv --no-config --vo=gpu --gpu-api=vulkan --gpu-context=waylandvk <a 60 fps video>` should
  play without drops or judder, on the panel and on the external screen. With
  `WAYLAND_DEBUG=1` it shows `wp_fifo_v1.set_barrier` and `wait_barrier` once per frame, and
  maybe `wp_commit_timer_v1.set_timestamp`, which it never sent nested.
- Moonlight, and anything else on Vulkan, should feel at least as smooth as before.
- A fifo client should run at the screen's rate, not at half of it. Half would mean frames
  are being let through one vblank late.

### Hidden windows

- With mpv playing through Vulkan, switch to another layout so its window isn't drawn, wait,
  and switch back. It should keep going (at about 10 frames a second while hidden) and pick
  up at full rate again, not hang.
- The same across a VT switch away and back, and across the lid closing and opening.

### Two screens

- A Vulkan window on the external screen while the panel is at 120 Hz, and the other way
  round, then dragged from one to the other while playing.

### Nothing is drawing when it shouldn't

- With a fifo or timed client open but paused or idle, custco's CPU use should drop back to
  what it is with no such client. A screen that keeps drawing every refresh for no reason
  would show up here.

## If something's wrong

Note which app, which of the three protocols it was using (`WAYLAND_DEBUG=1`), and what
custco's log said around then. Explicit sync can be taken out on its own by not creating
`DrmSyncobjState` in `src/backend/udev.rs`, which leaves fifo and commit timing in place.
