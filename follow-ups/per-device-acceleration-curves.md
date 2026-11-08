# Custom pointer acceleration curves per input device

Status: idea, not started. Asked for 2026-11-08.

## The problem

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

## What a fix would involve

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

## When

After config reload. Curve tuning is iterative, and without reload each try is a session
restart. Otherwise whenever the default acceleration gets in the way.
