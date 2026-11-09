# custco as its own portal backend

Status: idea, not started. Asked for 2026-11-08, after screen capture landed.

## The problem

Screen sharing from browsers and apps goes through xdg-desktop-portal, which hands the work
to a backend. custco's backend today is xdg-desktop-portal-wlr (`custco-portals.conf`,
`nix/module.nix`). For each share, xdpw runs the picker (fuzzel, through
`nix/share-picker.sh`), connects to custco as an ordinary Wayland client, captures frames with
ext-image-copy-capture (`src/capture/`), and pushes them into a PipeWire stream that the app
reads. Since 2026-11-09 the picker lists windows as well as screens.

That works, but it's an outside program custco doesn't control:

- Every frame makes an extra trip: custco renders it into xdpw's buffer, and xdpw then hands
  it to PipeWire.
- The picker is a generic dmenu list, not something that looks like custco. It shows each
  window's title and nothing else: no thumbnail, no app name, and nothing to tell apart two
  windows with the same title.
- Sharing a single window goes through ext-foreign-toplevel-list (`src/toplevels.rs`), only
  so that xdpw can name windows back to custco, which knows them already.
- custco can't tell which app is sharing. The portal front end tells the backend the app's
  ID (reliably for Flatpaks, a best guess for others), but that goes to xdpw. So the capture
  border can't say who's sharing, and custco can't stop a share itself.

## What a fix would involve

custco would implement the backend itself, so xdpw goes away. xdg-desktop-portal and
PipeWire stay: apps talk to the first and read the video from the second.

- **D-Bus side:** custco owns a name like `org.freedesktop.impl.portal.desktop.custco` and
  implements `org.freedesktop.impl.portal.ScreenCast` (CreateSession, SelectSources, Start,
  with sessions and requests that can be closed) and `org.freedesktop.impl.portal.Screenshot`.
  A `custco.portal` file is installed under `share/xdg-desktop-portal/portals`, and
  `custco-portals.conf` names `custco` instead of `wlr`. zbus is already a dependency
  (`src/locale1.rs`, `src/notify.rs`).
- **PipeWire side, the bulk of the work:** a stream producer, probably through the
  `pipewire` crate (libpipewire bindings, added to the flake). It negotiates formats and
  dmabuf modifiers with each consumer, keeps a pool of buffers, renders straight into
  them from the same scene elements and damage tracking `src/capture/` already uses, paces
  frames to the requested rate, and attaches cursor and transform metadata. This is most of
  what xdpw's roughly 5,000 lines of C do.
- **A picker drawn by custco,** in the Slab style, listing screens and windows, instead of
  fuzzel.
- **Window sharing** from custco's own window list, with no foreign-toplevel protocol needed.
  Capturing a single window is already there (`Target::Window` in `src/capture/mod.rs`), so
  this is only a matter of what the picker lists.
- **The border** can name the app that's sharing, and custco could offer a way to stop a share.
- **The NixOS module** drops `xdg.portal.wlr` and points the portal config at custco. The
  GTK portal stays for file choosers and the like.
- **Testing:** the private D-Bus and PipeWire harness used for screen capture (a portal
  client that saves frames from the stream with GStreamer), plus a browser in the VM.

For comparison: GNOME puts the PipeWire stream inside mutter and keeps only a thin portal
process, which is the closest model. niri implements GNOME's Mutter ScreenCast D-Bus
interface and PipeWire inside niri and uses xdg-desktop-portal-gnome on top. Hyprland, KDE and
COSMIC each ship their own backend as a separate program.

## When

Whenever xdpw gets in the way: wanting a custco-styled picker, knowing which app is sharing,
or less copying for smoother sharing.
