# Checking frame pacing and explicit sync on the real session

Status: in progress. Written up 2026-11-25, when the protocols were added. A first round was
run the same day from a shell in the `viber` session. It found a bug in when frames are
drawn. A second round that night, on a build with the fix, found Vulkan clients at 120 fps,
and that the time custco sets aside for drawing moves about more than it should. That has
been changed since, along with a way to watch what custco does with each frame, and neither
has been run on the real session. What's left is under "What's left to check".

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

## What the second round found (night of 2026-11-25)

The same checks, run against the build of 961cfce as the root compositor, a minute or so
after logging in.

### The fix works

| Client | First round | With the fix |
|---|---|---|
| vkcube, FIFO, 1000 frames | 98.3 fps, 220 frames two refreshes apart | 120.0 fps, all 996 a refresh apart |
| mpv on Vulkan, one present per refresh | 98.8 fps, 205 two apart | 120.0 fps, all 955 a refresh apart |
| `weston-presentation-shm -p` | 60 fps, 17 ms from commit to screen | 120 fps, 8.7 ms from commit to screen |
| Timed commits, full-rate runs | 8.83 ms after their time | 0.50 ms after it, on the vblank asked for |

Of the 1,945 timed commits in the two full-rate runs, 1,929 showed on the first vblank at
or after their time, 8 on the next, and 8 three late as each client started up. None
showed early and none was discarded. The log again had only the two startup warnings, and
custco idled at 4% of a core.

### The time set aside for drawing moves about too much

With the bug gone the pacer does what it was written to for the first time on real
hardware, and that turns out to be unsteady. A 30 second run of `weston-presentation-shm -f`,
which draws every refresh, shows it: frame callbacks reach a client as a draw finishes, and
where in the 8.33 ms refresh they arrive says when custco drew.

| Seconds in | Draws finished, into the refresh | Vblanks skipped |
|---|---|---|
| 0 to 4 | 0.8 ms | 0 |
| 5 to 14 | moving later by about 0.6 ms a second, to 6.7 ms | 0 |
| 15 | 7.3 to 7.6 ms, then back to 5.6 ms | 1 |
| 16 to 20 | 5.7 ms | 0 |
| 21 to 22 | moving later, to 8.0 ms, then back to 5.1 ms | 1 |
| 23 to 29 | 5.1 ms, then moving later again | 0 |

- It starts out setting aside the whole refresh. A minute after login draws were still
  starting right at the vblank. One slow draw is enough to put it there (the time set aside
  never drops below the longest recent draw plus a margin), and time is only given back 5
  microseconds for each frame that makes its vblank, so with nothing drawing it stays put,
  and with every refresh drawn it takes about 10 seconds to come down.
- Opening a window puts it back up. The 30 second run brought draws to within 2 or 3 ms of
  the next vblank. Three test windows later, the probe that commits N ms after each
  presented event made the next vblank for N of 1 and never for 2 or more, so draws were
  starting within 2 ms of the vblank before again.
- At the bottom it gives time back until a frame misses. A draw that finished later than
  about 7.3 ms into the refresh, 1 ms before the vblank's time, missed. That happened once
  every 7 seconds or so of steady drawing, each time a refresh where nothing new showed.
  The 1 ms `MARGIN` on top of the draw is just under what this GPU needs.
- A client that commits a few milliseconds after each vblank gets caught as the time moves
  past it. mpv on Vulkan playing a 60 fps video commits 2 to 3 ms after a vblank. Of its
  599 frames, 564 were two refreshes after the one before, 18 one and 16 three, where the
  first round had 595 at two. 565 of its 598 timed commits were still a refresh late.

None of this costs full-rate clients frames, since they queue commits ahead. It costs
latency for everything while the time set aside is large, a skipped refresh every few
seconds of animation while it's small, and judder for clients that draw one frame per
presented event.

## What's left to check

### How long before a vblank drawing starts

`src/backend/pacing.rs` was changed after the second round, and the change hasn't been run
on the real session yet. The time set aside before a vblank is now two things learned
separately: how long draws take (the longest recent one, which fades in seconds), and how
much is left after a draw for the GPU and the kernel. On top of that:

- At least 1.5 ms is left after a draw, where it was 1 ms.
- The most time left after a draw that a frame missed with is remembered for 10 minutes,
  and half a millisecond more than that is left until it's forgotten. A miss while resting
  there moves it another half millisecond clear.
- A slow draw raises the time set aside only while it's remembered, about a second, and a
  frame that misses because its own draw ran over isn't taken to mean more has to be left.

To check, watch custco's own account of its frames rather than working it out from clients:

    custco --watch-frames > frames.jsonl

prints a line of JSON for every draw and every vblank until interrupted, with times in
microseconds on the monotonic clock. custco notes nothing down while nothing is watching.
A `draw` line has when the draw was planned to start and when it did, how long it took, the
vblank it was for, and `spare_us` and `draw_peak_us`, which add up to the time set aside. A
`vblank` line has the hardware's time for it, when custco saw it, and for the frame it put
on screen the vblank that was drawn for, whether it was `late`, and whether the draw went
`to_plan` and so counted. With that running:

- Draw every refresh for a few minutes (`weston-presentation-shm -f`, or a video).
  `spare_us` should come down to rest and stay there, with one late frame at most on the
  way and no more after it.
- Open and close windows meanwhile. `draw_peak_us` should jump and be back within a few
  seconds, and `spare_us` shouldn't move for it.
- Right after login, and right after a window opens, `weston-presentation-shm -p -d N`
  should make every vblank for N up to 4 or so.
- mpv on Vulkan with a 60 fps video should show each timed commit on the vblank it asks
  for, and frames two refreshes apart throughout.
- Leave it for more than 10 minutes with something drawing. One late frame as it tries for
  less again is expected, and no more.

Also still to do by eye: that scrolling and dragging feel no worse than before. Everything
is now drawn later in the refresh than it has been since the pacer was written.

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
