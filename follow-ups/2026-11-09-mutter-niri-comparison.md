# What mutter and niri support that custco doesn't, as of 2026-11-09

Status: reference, not a piece of work. Survey taken 2026-11-09, with custco at commit
`adddbc8`.

This is a snapshot. Nothing here is planned unless it also has its own file in
`follow-ups/`. When a gap gets closed, leave this file as it is and let the dated title
say how old it is; take a new survey rather than editing this one.

## Already closed when this file was committed

Two commits landed on `main` the same day, after the survey and before this file went in.
The tables below still describe `adddbc8`, so read these rows as closed:

- **Apps asking for focus (`xdg-activation`)**: supported since `f29a0a2`.
- **Capturing and sharing a single window**: supported since `976beaf`, with windows listed
  in the same fuzzel picker as screens.

`976beaf` also added `ext-foreign-toplevel-list` (`src/toplevels.rs`), which lists windows
read-only. The window list row stays open: panels need the wlr protocol, which can also
activate and close windows.

## How it was checked

- **custco**: read from the source at `adddbc8`. The protocol list is the set of globals
  created in `src/state.rs` and `src/capture/`. The pointers under "Where custco stands"
  say where each of the less obvious gaps shows in the code.
- **niri**: the protocol list is the set of protocol states created in `src/niri.rs` and
  the handlers in `src/handlers/mod.rs` and `src/protocols/`, on `main` at `593513002994`.
  The feature list is from its README at the same commit.
- **mutter**: the protocol list is the table in `src/meson.build`, on `main` at
  `b766717ac9ad`. A protocol being in that table means mutter builds bindings for it. It
  wasn't checked further than that, which matters most for the newest entries
  (`ext-background-effect`, `xdg-session-management`).
- **Everything that isn't a protocol** in the mutter and niri columns (Xwayland, locking,
  idle, workspaces, output settings, VRR, multiple GPUs, direct scanout, night light, HDR,
  mirroring, remote desktop, IPC, window rules, animations, focus modes, accessibility,
  key bindings, layouts, gestures, dialogs, the drag icon) is from the surveying agent's
  own knowledge of the two projects, not checked against their source on the day.
- "mutter" includes GNOME Shell where the feature lives there: the lock screen, the
  overview, the screenshot UI, the window list.

## Gaps you'd hit in daily use

| Feature | mutter | niri | custco |
|---|---|---|---|
| X11 apps | Built-in Xwayland | Via xwayland-satellite, integrated since 25.08 | None, so X11-only apps can't open |
| Screen lock | Shell's lock screen | `ext-session-lock` (swaylock and the like) | No way to lock |
| Screens off when idle | Built in | `power-off-monitors` action | Idle notifications are sent, but nothing can turn the screens off |
| Workspaces and an overview | Yes | Yes | None |
| Middle-click paste (primary selection) | Yes | Yes | None |
| Clipboard managers (data-control) | No | Yes, wlr and ext | None |
| Apps asking for focus (`xdg-activation`) | Yes | Yes | None, so a clicked link can't bring the browser forward |
| Input methods (CJK, emoji, on-screen keyboards) | `text-input` with IBus | `text-input`, `input-method`, `virtual-keyboard` | None |
| Pointer lock and relative motion (games, Blender, VM viewers) | Yes | Yes | None |
| Touchscreens and drawing tablets | Yes | Yes | The events are dropped |
| Configurable key bindings | gsettings | `binds` block in the config | Hardcoded |
| Keyboard layout switching, repeat rate | Yes | Yes | One layout; repeat fixed at 200 ms delay, 25 per second |
| Dialogs tied to their parent window | Yes, plus `xdg-foreign` and `xdg-dialog` | Yes, plus `xdg-foreign` | The parent is ignored |
| Drag-and-drop icon under the cursor | Yes | Yes | Not drawn |
| Compositor touchpad gestures (three-finger swipes) | Yes | Yes | Gestures only go to apps |

## Displays and rendering

| Feature | mutter | niri | custco |
|---|---|---|---|
| Output settings (mode, position, rotation, scale per screen) | Settings and the DisplayConfig D-Bus API | Config file and `wlr-output-management` | Preferred mode, screens left to right, a scale guessed per screen or `CUSTCO_SCALE` for all of them |
| Fractional scaling | Yes | Yes | Whole numbers only |
| Variable refresh rate | Yes | Yes | None |
| Multiple GPUs | Yes | Yes | Only the primary GPU's connectors |
| Direct scanout of fullscreen windows | Yes | Yes | Cursor plane only |
| Night light | Built in | `wlr-gamma-control` (wlsunset, gammastep) | None |
| HDR and colour management | Yes (`color-management`, `color-representation`) | No | None |
| Explicit sync, FIFO, commit-timing | Yes | No | None |
| DRM lease (VR headsets) | Yes | Yes | None |
| Background blur (`ext-background-effect`) | Yes | Yes | None |
| Mirroring | Yes | No | None |
| `single-pixel-buffer` | Yes | Yes | None |

## Capture, shell integration and the rest

| Feature | mutter | niri | custco |
|---|---|---|---|
| Capturing and sharing a single window | Yes | Yes | Whole screens only, which was the choice for the first step of screen capture |
| Built-in screenshot UI | In the Shell | Yes | None; outside tools work through screencopy |
| Remote desktop and injected input | RemoteDesktop API with libei, headless mode, virtual monitors | `virtual-keyboard`, `virtual-pointer` | None |
| Window list for panels (`foreign-toplevel`) | Internal to the Shell | Yes, the wlr protocol | None |
| Workspace list for panels (`ext-workspace`) | Internal to the Shell | Yes | None |
| IPC and scripting | D-Bus | `niri msg` and an event stream | None |
| Window rules | Limited | Yes, and layer rules | Only the scroll factor per app |
| Sandboxed clients (`security-context`) | No | Yes | None |
| Open and close animations | Yes | Yes, with custom shaders | Glides and crossfades only |
| Focus follows mouse | Optional | Optional | Click to focus only |
| Accessibility (screen reader, sticky keys, magnifier) | All of these | Screen reader | None |
| "App not responding" handling | Yes | No | None |
| Session restore (`xdg-session-management`) | Yes | No | None |
| `pointer-warp`, `xdg-system-bell`, `xdg-toplevel-drag`, `xdg-toplevel-tag` | Yes | No | None |

## Left out on purpose

Tiling itself: niri's scrolling columns and tabs, and mutter's drag-to-edge tiling. custco's
keyboard snapping and squeezing against the sides is a different design, not a gap.

Also left out is anything custco has that one of the other two lacks, such as
`wlr-layer-shell`, server-side decorations and screencopy, none of which mutter has.

## Where custco stands

The globals custco creates: `wl_compositor`, `wl_shm`, `linux-dmabuf`, `wl_seat` with a
keyboard and a pointer, `wl_output`, `xdg-output`, `wl_data_device`, `xdg-shell`,
`xdg-decoration`, KDE server decorations, `wlr-layer-shell`, `idle-notify`, `idle-inhibit`,
`keyboard-shortcuts-inhibit`, `cursor-shape`, `pointer-gestures`, `presentation-time`,
`viewporter`, `wlr-screencopy`, and `ext-image-copy-capture` with its output capture
source.

Where the less obvious gaps show in the code:

- Touch and tablets: `src/input.rs` has no arms for touch or tablet events, and the seat
  in `src/state.rs` gets only a keyboard and a pointer.
- Key repeat: `add_keyboard(..., 200, 25)` in `src/state.rs`.
- Key bindings: matched against fixed keysyms in `src/input.rs`.
- Drag icon: `ClientDndGrabHandler` in `src/handlers.rs` is an empty impl, so the icon
  surface a drag starts with is never kept or drawn.
- Dialog parents: `src/handlers.rs` only walks parents for subsurfaces and popups, never
  a toplevel's parent.
- Output settings: `turn_on_screen`, `preferred_mode`, `guess_scale` and
  `configured_scale` in `src/backend/udev.rs`, and `arrange_outputs` in `src/state.rs`.
- Multiple GPUs: `start` in `src/backend/udev.rs` opens `primary_gpu` and nothing else.
- Direct scanout: `FRAME_FLAGS` in `src/backend/udev.rs` allows cursor plane scanout only.
- Screens off when idle: `turn_off_screen` in `src/backend/udev.rs` is only reached from
  unplugging and the lid.

## The protocol lists on the day

niri: `wl_compositor`, `wl_shm`, `linux-dmabuf`, `wl_seat`, `wl_output`, `xdg-output`,
`wl_data_device`, `primary-selection`, `wlr-data-control`, `ext-data-control`,
`xdg-shell`, `xdg-decoration`, KDE server decorations, `wlr-layer-shell`,
`xdg-activation`, `xdg-foreign`, `ext-session-lock`, `idle-notify`, `idle-inhibit`,
`keyboard-shortcuts-inhibit`, `cursor-shape`, `pointer-gestures`, `pointer-constraints`,
`relative-pointer`, `tablet`, `text-input`, `input-method`, `virtual-keyboard`,
`wlr-virtual-pointer`, `presentation-time`, `viewporter`, `fractional-scale`,
`single-pixel-buffer`, `security-context`, `drm-lease`, `ext-background-effect`,
`wlr-screencopy`, `ext-image-copy-capture` with its capture sources,
`wlr-foreign-toplevel-management`, `wlr-gamma-control`, `wlr-output-management`,
`ext-workspace`, and `mutter-x11-interop`.

mutter, beyond the core protocols: `xdg-shell`, `xdg-output`, `linux-dmabuf`,
`presentation-time`, `viewporter`, `primary-selection`, `xdg-activation`, `xdg-foreign`
v1 and v2, `xdg-dialog`, `xdg-system-bell`, `xdg-toplevel-drag`, `xdg-toplevel-tag`,
`xdg-session-management`, `idle-inhibit`, `keyboard-shortcuts-inhibit`, `cursor-shape`,
`pointer-gestures`, `pointer-constraints`, `relative-pointer`, `pointer-warp`, `tablet`
v2, `text-input` v3, `fractional-scale`, `single-pixel-buffer`, `linux-drm-syncobj`,
`commit-timing`, `fifo`, `color-management`, `color-representation`, `drm-lease`,
`ext-background-effect`, `xwayland-keyboard-grab`, `gtk-shell`, and `mutter-x11-interop`.

## How this meets the open follow-ups

- The window list gap is `window-list.md`.
- Single-window capture was left out of `done/screen-capture.md` on purpose, and has since
  shipped in `976beaf`. `portal-backend.md` covers what's left there: a picker custco draws
  itself.
- Nothing else in the tables has a follow-up yet.

## The surveying agent's suggested order

A suggestion from the agent that ran the survey, not something the user has decided. For
custco as a daily session:

1. Screen lock, together with turning the screens off when idle.
2. Xwayland.
3. Primary selection and `xdg-activation`.
4. Output settings, with fractional scaling.
