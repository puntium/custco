# Custom pointer acceleration curves per input device

Status: done 2026-11-08, in commit 17fd5e3. Asked for 2026-11-08.

## What shipped

- `custco --list-devices` lists the pointer devices as `device "name"` lines ready to paste,
  with each one's kind, vendor:product and current `eventN`. It reads udev (`src/devices.rs`),
  so it works without custco running and without access to `/dev/input`. The names are the
  kernel's, the same ones libinput gives, and stay the same across restarts.
- The config file's `input { touchpad { ... } }` block and new `input { device "name" { ... } }`
  blocks take `accel-profile` (`"flat"`, `"adaptive"` or `"custom"`), `accel-speed` (-1 to 1)
  and `accel-curve [kind] step=S p0 p1 ...`, with kind `"motion"` (the default), `"scroll"` or
  `"fallback"`. A curve on its own selects the custom profile; naming another profile switches
  it off while leaving it in the file. A device block overrides the touchpad block setting by
  setting, and a block with any curve replaces all the curves under it. Parsing is in
  `src/config.rs`, with `Config::accel_for` working out a device's settings.
- Validation hands each curve to libinput, which needs no device for it, so a curve libinput
  won't take turns the file down with its line number.
- `src/accel.rs` sets the settings on libinput devices. The custom profile goes through
  `input-sys` with its `libinput_1_23` feature, turned on from `Cargo.toml`. Every pointer
  device gets every setting each time, with libinput's defaults for what's left out, so taking a
  setting out of the file undoes it on reload.
- `Udev` tracks every device with pointer acceleration, configures each one as it's added and
  again when the config changes, and logs device blocks that name nothing that's plugged in.
  Nested, custco logs that the acceleration settings are ignored.
- Tried in the test VM, with a virtio mouse added for the test: a custom curve, then flat, then
  libinput's default, applied across reloads with no complaints from libinput.

Worth knowing when writing a curve: on a touchpad, libinput's custom profile takes speeds in
the touchpad's raw units per millisecond, not normalized to 1000 dpi as its other profiles are,
so the right numbers depend on the touchpad's resolution.

## Left out

- No `mouse { }` block for every mouse at once. A `device` block covers one mouse.
- No vendor:product tiebreaker for two devices with the same name.
- Curves are libinput's raw points. There's nothing that writes them in physical units.

## The write-up before the work

### The problem

custco leaves pointer acceleration at libinput's defaults. There's no way to pick the
flat or adaptive profile, set the speed, or define a custom curve, and no way to treat
one device differently from another. The only libinput setting the config file has is
`input { touchpad { natural-scroll } }`, applied to every touchpad alike in
`track_input_device` in `src/backend/udev.rs`.

libinput supports exactly this since 1.23: the "custom" acceleration profile takes a
list of points, each the output speed for an input speed, spaced `step` apart, for each
of three movement types (motion, scroll, and fallback). The dev shell has libinput 1.31.
The hard part is on the Rust side:

- The `input` crate custco uses through Smithay (`input` 0.9.1) exposes only
  `AccelProfile::Flat`/`Adaptive` and `config_accel_set_speed`. The custom profile isn't
  wrapped.
- `input-sys` 1.19.0 does have the raw bindings, `libinput_config_accel_create`,
  `libinput_config_accel_set_points`, `libinput_device_config_accel_apply`, and
  `libinput_config_accel_destroy`, but only with its `libinput_1_23` feature or newer on.
  Smithay's `backend_libinput` feature turns on `input` with its defaults, which is
  `libinput_1_21`.

### What a fix would involve

- Turn on the `libinput_1_23` (or later) feature of `input` from custco's `Cargo.toml`,
  and check Smithay still builds with it.
- A small safe wrapper around the four FFI calls, probably its own module, since the
  accel config object isn't refcounted and must be destroyed after applying.
- Config shape, in the style of niri's `input` block, with a way to name a device.
  libinput gives a name, vendor and product ID, and a sysfs path; name is the readable
  choice, with vendor:product as the tiebreaker. Something like:

  ```kdl
  input {
      touchpad {
          accel-profile "custom"
          accel-points motion step=1.0 0.0 0.5 1.0 1.5 2.0
      }
      device "Logitech USB Receiver Mouse" {
          accel-profile "flat"
          accel-speed 0.2
      }
  }
  ```

  Per-type blocks (`touchpad`, `mouse`) set the default, and a `device` block overrides
  it for one device. The exact keys are the user's call.
- Apply on `DeviceAdded` in `track_input_device`, alongside the existing tap and
  clickfinger setup, and again on a config reload (`config-reload.md`).
- Nested mode can't do any of this. The host owns the pointer, so log that the settings
  are being ignored rather than pretending.
- The flat and adaptive profiles and `accel-speed` fall out for free and are worth
  wiring up at the same time.

### When

After config reload. Curve tuning is iterative, and without reload each try is a session
restart. Otherwise whenever the default acceleration gets in the way.
