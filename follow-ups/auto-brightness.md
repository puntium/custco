# Screen brightness from the ambient light sensor

Status: idea, not started. Raised 2026-11-08.

## Where things are

The user's laptop is a Framework Laptop 13 Pro (Intel Core Ultra Series 3). It has an
ambient light sensor, and the kernel already drives it:

- It's an IIO device, `/sys/bus/iio/devices/iio:device0`, named `als`, on the
  `hid_sensor_als` driver (through `hid_sensor_hub`). There's an `als-dev0` trigger
  next to it at `/sys/bus/iio/devices/trigger0`.
- `in_illuminance_raw` reads in lux, because `in_illuminance_scale` is 1.0 and
  `in_illuminance_offset` is 0. `in_illuminance_sampling_frequency` is 1 Hz. There
  are also `in_illuminance_hysteresis` and `in_intensity_both_raw`.
- The sysfs files are world-readable, so custco can read them with no udev rule.
- When this was written, it read 2 lux on every sample over several seconds. That's
  either a dark room or a stale value. HID sensors sometimes keep reporting an old
  value until their buffer is enabled. Shining a light on the sensor (top bezel, near
  the camera) and reading the file again tells which. If it doesn't move, custco would
  need to enable the buffer and read from `/dev/iio:device0` instead of polling
  sysfs, and that needs write access to the device's `buffer/` and `scan_elements/`
  files, which are root-owned.
- `iio-sensor-proxy`, the usual D-Bus service for these sensors, isn't installed.

The screen side already exists. The panel's backlight is `intel_backlight` (max
192000). `src/brightness.rs` sets it through logind's `Session.SetBrightness`, which
needs no special permissions, on a `backlight` thread that starts on the first
brightness key press. The keys move it 5% of max a press, never below 1%.

## What a fix would involve

- Reading the sensor: poll `in_illuminance_raw` about once a second, on its own
  thread or the backlight thread, never on the compositor's loop. Find the device by
  its `name` being `als` rather than hardcoding `iio:device0`, and do nothing when
  there's no sensor (desktops, the VM, nested on a machine without one).
- Mapping lux to brightness: perceived brightness and lux are both roughly
  logarithmic, so a curve from log(lux) to a brightness level, with a floor so the
  screen is never unreadably dim.
- Smoothing: average the readings over a few seconds, only act on a change bigger
  than some threshold, and fade the backlight towards the new level over a second or
  so rather than jumping. That avoids flicker when a hand passes over the sensor or a
  cloud goes by.
- Fading means many `SetBrightness` calls in a row. The backlight thread already
  serialises them; it would need to handle a target level and steps towards it, not
  only key presses.
- How the brightness keys and the automatic level interact is for the user to decide.
  The common choices: a key press shifts the whole curve up or down (GNOME and macOS
  roughly do this), or a key press pauses automatic brightness until something like
  a big change in light.
- Whether it's on by default, and whether the config file can turn it off or shape
  the curve, are also for the user to decide. Anything in the config file has to
  reload on the fly like the rest of it.
- Only the built-in panel has a sensor next to it. External monitors could follow the
  same reading once `follow-ups/external-monitor-brightness.md` gives custco a way to
  set them, but that's a separate question.

## When

When the user wants the laptop screen to follow the room's light.
