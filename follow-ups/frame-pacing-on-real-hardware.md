# Checking frame pacing and explicit sync on the real session

Status: in progress. Written up 2026-11-25, when the protocols were added. A first round was
run the same day from a shell in the `viber` session. It found a bug in when frames are
drawn, whose fix hasn't been tried on the real session yet. What's left is under "What's
left to check".

## Why

Fifo, commit timing and explicit sync (`src/held_commits.rs`) were only tried nested and in
the QEMU VM. Neither says how they do on the user's own session:

- Explicit sync is only offered as the root compositor, and in the VM no app used it by
  itself. It was tried there with a test client on the virtio GPU.
- The VM's GPU finishes page flips at once rather than at a vblank, so nothing there says
  whether timed commits and fifo frames line up with real vblanks.

If something here goes badly wrong there's no switch to turn it off. Going back means
running the build from the commit before.

## What the first round found (2026-11-25)

Run against the build of a6492ba as the root compositor: Intel Arc B390 (Panther Lake) on
the `xe` driver, Mesa 26.1.8, the panel alone (eDP-1, 2880x1920 at 120 Hz). Everything was
measured from clients, with nothing added to custco.

### What works

- All three globals are advertised: `wp_fifo_manager_v1`, `wp_commit_timing_manager_v1`
  and `wp_linux_drm_syncobj_manager_v1`.
- Mesa's Vulkan clients use all three at once. mpv on Vulkan sent a fifo barrier, an
  acquire point and a release point with every frame, and a timestamp with all but the
  first two. Nested it never sent timestamps.
- No frame was lost and none showed early. A 60 fps video in mpv on Vulkan had 600 of its
  601 presents shown in the 10 seconds it ran, none discarded, and no timed commit in any
  run showed before its time.
- A paused Vulkan mpv doesn't keep the screen drawing. custco used 4% of a core with it
  open and 4% without.
- custco's log had nothing about sync points or held commits, and no warnings beyond the
  two it always prints at startup.

### Only Vulkan clients use explicit sync

The write-up expected most GL and Vulkan apps to go through the new waiting path. On this
Mesa only the Vulkan ones do. mpv on OpenGL and kitty both saw
`wp_linux_drm_syncobj_manager_v1` in the registry and never bound it. Chrome wasn't
checked, since a traced launch hands off to the instance that's already running.

### Frames were drawn at the wrong time

Full-rate Vulkan clients didn't reach 120 fps, and anything that commits in answer to a
presentation event got 60.

| Client | How it paces | Result |
|---|---|---|
| vkcube, FIFO, 1000 frames | fifo and commit timing | 98.3 fps. 776 frames a refresh apart, 220 two apart |
| mpv on Vulkan, one present per refresh | fifo and commit timing | 98.8 fps. 751 a refresh apart, 205 two apart |
| mpv on Vulkan, 60 fps video | fifo and commit timing | 60 fps, each frame a refresh later than asked |
| mpv on OpenGL, one frame per refresh | frame callbacks | 120 fps. 704 of 708 a refresh apart |
| `weston-presentation-shm -f` | frame callbacks | 120 fps, 16 ms from commit to screen |
| `weston-presentation-shm -p` | presented events | 60 fps, 17 ms from commit to screen |

- Timed commits were always a refresh late. Mesa asks for a time half a millisecond before
  a vblank, and all but 8 of the 1,946 timed commits in the two full-rate Vulkan runs showed
  8.83 ms after their time, on the vblank after the first one they could have had. The
  other 8 were three refreshes late. All 598 in the 60 fps run were one late too.
- It isn't the new protocols. `weston-presentation-shm` uses none of them, and with `-p -d N`
  it commits N ms after each presented event. For every N from 0 to 7 it got every second
  vblank.
- custco was drawing at the very start of each refresh. Frame callbacks, which are sent as
  a draw finishes, reached the probe 0.6 ms after the vblank on average, 577 of 596 within
  1 ms. The draw for the next vblank was over before a client could answer the one before.

### Why, and the fix

The kernel stamps a vblank with a time a little after its event arrives. Presented events
reached the probe between 0.40 ms before and 0.49 ms after the time they carried, 0.25 ms
before on average, and custco handles the event earlier still. `Pacer::slot`
(`src/backend/pacing.rs`) took the first vblank after "now" as the one to draw for, and
with the clock still short of the stamp that was the vblank that had just happened. From
there:

- The time to start drawing for a vblank already past is at once, so every draw came right
  after a vblank instead of just before the next.
- Each frame then landed a refresh after the vblank it was noted as being for, which counts
  as a miss, so the time set aside for drawing grew to the whole refresh and stayed there.
- Timed commits are let through by the vblank a frame is for
  (`release_commits_timed_for`), and going by the wrong one held each back a refresh.

Once in that state it stays in it for as long as frames follow one another. The VM never
showed it because its flips finish at once, so a stamp there is never ahead of the clock.

The fix is in the commit that added this section, "Never draw for a vblank that has already
happened": `slot` no longer picks a vblank at or before the latest one seen. Two tests in
`pacing.rs` model the real timestamps and failed before it.

Before a6492ba, Mesa's Vulkan clients would have paced by frame callbacks like the OpenGL
ones and been at 120 fps, so that commit probably took them down to about 98. The old build
wasn't measured.

## What's left to check

### The fix, on the real session

Not yet tried. It needs the session to be running a build with the fix. Then:

- `nix shell nixpkgs#weston -c weston-presentation-shm -p` should print `seq` going up by
  1 a frame and `p2p` near 8333 us, where it was 2 and 16667. With `-d N` it should hold for
  small N and fall back to 2 once N gets within custco's drawing time of the next vblank,
  which says how late custco now starts drawing.
- `WAYLAND_DEBUG=1 nix shell nixpkgs#vulkan-tools -c vkcube --wsi wayland --present_mode 2 --c 1000`
  should take about 8.3 seconds rather than 10. In its trace, the lines from
  `{mesa vk surface N swapchain N queue}` with `wp_presentation_feedback.presented` carry
  the vblank count as their last argument but one, which should go up by 1 each time.
- Timed commits should show about 0.5 ms after their time rather than 8.83 ms: pair each
  `wp_commit_timer_v1.set_timestamp` in that trace with the `presented` of the feedback
  made in the same commit.
- Whether the GPU now makes frames miss for real. custco will start drawing a few
  milliseconds before each vblank, 3.3 ms to begin with, and learns from misses. If windows
  stutter or the probe above shows doubled frames coming back after a while, the time set
  aside is being pushed up again and it needs logging from inside the pacer to see why.
- That scrolling and dragging feel no worse than before. Everything is now drawn later in
  the refresh than it has been since the pacer was written.

### Everyday apps still draw

Windows that freeze, stay blank, show a stale frame, or flicker between old and new
contents would be explicit sync going wrong. Only Vulkan apps go through it here, so those
are the ones to watch.

- Open and use the usual ones: Chrome and a PWA, Ghostty, kitty, Slack, Signal, Telegram,
  1Password, Nautilus, kagami, Moonlight.
- Resize a Chrome window and a Ghostty window quickly, and scroll a long page in Chrome. It
  should be as smooth as before, at 120 Hz on the panel.
- Play a video in Chrome and in mpv.
- To see which apps really use it: `WAYLAND_DEBUG=1 <app> 2>&1 | grep syncobj`. Lines with
  `set_acquire_point` mean the app is on explicit sync. Chrome needs all its windows closed
  first.
- Leave things running for a while and look in custco's log for "couldn't wait for a
  client's buffer to be drawn" or "Failed to signal syncobj release point".

### Hidden windows

- With `mpv --no-config --vo=gpu --gpu-api=vulkan --gpu-context=waylandvk --loop <a video>`
  playing, switch to another layout so its window isn't drawn, wait, and switch back. It
  should keep going (at about 10 frames a second while hidden) and pick up at full rate
  again, not hang.
- The same across a VT switch away and back, and across the lid closing and opening.

### Two screens

Only the panel was connected for the first round.

- A Vulkan window on the external screen while the panel is at 120 Hz, and the other way
  round, then dragged from one to the other while playing.

## If something's wrong

Note which app, which of the three protocols it was using (`WAYLAND_DEBUG=1`), and what
custco's log said around then. Explicit sync can be taken out on its own by not creating
`DrmSyncobjState` in `src/backend/udev.rs`, which leaves fifo and commit timing in place.

`WAYLAND_DEBUG` stamps its lines with the wall clock and presented events carry the
monotonic one, so comparing the two needs the difference between the clocks, read from
both at the same moment.
