# Built-in brightness for external monitors, starting with the Pro Display XDR

Status: idea, not started. Raised 2026-11-08, right after the brightness keys landed.

## Where things are

The brightness keys (`src/brightness.rs`) change the screen the pointer is on, 5% a
press. With `brightness-command` in the config file, custco runs that with `{output}`
(the connector name, like `DP-1`) and `{change}` (`+5` or `-5`). Without one, custco
sets a backlight through logind, which only covers screens that have a
`/sys/class/backlight` device: in practice, the laptop panel. On an external monitor
the keys do nothing unless a command is configured.

The user wants custco to eventually have built-in logic for external monitors of
different types. The first one that matters is the Apple Pro Display XDR. It already
works in the user's other accounts, through system tools that custco would need to
replicate some of.

## What the other accounts use

All of these are installed system-wide on this machine.

- **`xdr-brightness`**, at `/run/current-system/sw/bin/xdr-brightness`, is a Python
  script: `xdr-brightness get | set <400-50000> | up | down`.
  - The XDR doesn't do DDC/CI. Brightness goes over USB HID instead: a hidraw device
    with `HID_ID=0003:000005AC:00009243` whose report descriptor starts with Usage Page
    Monitor (`05 80 09 01`).
  - Feature report 1 is VESA Brightness (page 0x82, usage 0x10): a little-endian u32
    from 400 to 50000, in hundredths of a nit (4 to 500 nits SDR), then a u16 left at
    0. The report is 7 bytes including the report ID. It is read and written with the
    `HIDIOCGFEATURE` and `HIDIOCSFEATURE` ioctls.
  - `up` and `down` multiply or divide by 1.35, a log scale giving about 16 steps
    from bottom to top, because brightness is perceived roughly logarithmically.
  - It finds the XDR's DRM connector by EDID bytes 8 to 11 (`06 10 2e ae`: vendor APP,
    product 0xae2e).
  - After a change it calls a GNOME Shell extension, `xdr-osd` (session bus,
    `org.homelab.XdrOsd`, `Show(u percent, s connector)`), to show the level as a
    percentage on that log scale.
- **`/etc/udev/rules.d/70-xdr-brightness.rules`** gives the logged-in user access to
  that hidraw device (`TAG+="uaccess"`), so no root is needed.
- **`xdr-untile`**, run by a udev rule in `/etc/udev/rules.d/99-local.rules` on DRM
  hotplug, makes the XDR (and the Studio Display) show up as one 6K stream instead of
  two tiles. It overrides the EDID and forces the second tile's connector off. That's
  separate from brightness, but worth knowing: custco relies on it today to see the
  XDR as one output.

The NixOS config that defines these isn't in `/etc/nixos`. It's somewhere else, so look
for the sources there rather than in the store.

## What a fix would involve

- A small per-type backend in `src/brightness.rs`: given an output, pick how to change
  its brightness. The candidates are the logind backlight (now), XDR HID, and later
  DDC/CI.
- XDR: match the output to the hidraw device. The hidraw side is found by `HID_ID` and
  report descriptor, and the output side by EDID. When there could be two XDRs, match
  hidraw to connector through the USB topology, or through the EDID serial against
  the USB serial, rather than taking the first one found. Then do the feature-report
  read and write in Rust, on the backlight thread so a slow ioctl never blocks the
  compositor.
- Steps: decide with the user whether the keys should step the XDR by the log-scale
  1.35 multiplier, as `xdr-brightness` does, or by `{change}` percent. Percent on a
  linear 400 to 50000 scale would feel very uneven.
- The udev `uaccess` rule stays a system-level requirement. custco can't grant itself
  hidraw access, so it should log clearly when the device is there but can't be
  opened.
- An on-screen level indicator replacing `xdr-osd`, which is GNOME-only. For example,
  custco could draw one itself, or expose the level for Quickshell. That's a separate
  decision, and it ties back to the earlier choice of `{change}` over a target level:
  showing a level means custco has to know it.
- DDC/CI for ordinary external monitors is the next type after the XDR. It needs the
  `i2c-dev` module and access to `/dev/i2c-*`. Each connector links its bus at
  `/sys/class/drm/card0-DP-1/ddc`. Writes take about 50 to 100 ms.

## Until then

Setting `brightness-command` to a small wrapper that calls `xdr-brightness up` or `down`
when `{output}` is the XDR's connector, and falls back otherwise, should get the keys
working on the XDR with no custco changes.

## When

When the user starts using custco with the XDR attached and wants the keys to work
without a wrapper.
