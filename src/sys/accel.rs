//! Pointer acceleration, set on libinput devices from the config file.
//!
//! The flat and adaptive profiles go through the `input` crate. The custom profile came in
//! libinput 1.23, which the crate doesn't wrap, so it goes through `input-sys` directly: a
//! curve is set on an acceleration config, the config is applied to a device, and then it's
//! destroyed, since libinput doesn't refcount it.
//!
//! Each device gets every setting each time, with libinput's default standing in for anything
//! the config leaves out, so a setting taken out of the file goes back to the default on reload.

use input_sys as ffi;
use smithay::reexports::input::{AccelProfile, AsRaw, Device};

use crate::config::{Accel, Curve, Movement, Profile};

/// A libinput acceleration config for the custom profile, destroyed when it's dropped.
struct CustomConfig(*mut ffi::libinput_config_accel);

impl CustomConfig {
    fn new() -> Option<Self> {
        // Safety: this only allocates, and a null comes back on failure.
        let raw = unsafe {
            ffi::libinput_config_accel_create(
                ffi::libinput_config_accel_profile_LIBINPUT_CONFIG_ACCEL_PROFILE_CUSTOM,
            )
        };
        (!raw.is_null()).then_some(Self(raw))
    }

    /// Whether libinput took the curve.
    fn set_curve(&mut self, kind: Movement, curve: &Curve) -> bool {
        let kind = match kind {
            Movement::Motion => ffi::libinput_config_accel_type_LIBINPUT_ACCEL_TYPE_MOTION,
            Movement::Scroll => ffi::libinput_config_accel_type_LIBINPUT_ACCEL_TYPE_SCROLL,
            Movement::Fallback => ffi::libinput_config_accel_type_LIBINPUT_ACCEL_TYPE_FALLBACK,
        };
        // libinput copies the points and doesn't write to them, whatever the binding says.
        let mut points = curve.points.clone();
        // Safety: the config is live, and `points` holds `points.len()` values.
        let status = unsafe {
            ffi::libinput_config_accel_set_points(
                self.0,
                kind,
                curve.step,
                points.len(),
                points.as_mut_ptr(),
            )
        };
        status == ffi::libinput_config_status_LIBINPUT_CONFIG_STATUS_SUCCESS
    }
}

impl Drop for CustomConfig {
    fn drop(&mut self) {
        // Safety: the config is live, and this is the only place it's destroyed.
        unsafe { ffi::libinput_config_accel_destroy(self.0) };
    }
}

/// Whether libinput would take `curve`, which is how the config file's curves are validated.
/// This doesn't need a device.
pub fn takes_curve(kind: Movement, curve: &Curve) -> bool {
    CustomConfig::new().is_some_and(|mut config| config.set_curve(kind, curve))
}

/// Sets `accel` on `device`, with libinput's defaults for whatever it leaves out. Devices
/// without pointer acceleration, like keyboards, are left alone.
pub fn configure(device: &mut Device, accel: &Accel) {
    if !device.config_accel_is_available() {
        return;
    }
    let name = device.name().to_owned();
    let profile = accel
        .profile
        .or_else(|| match device.config_accel_default_profile()? {
            AccelProfile::Flat => Some(Profile::Flat),
            AccelProfile::Adaptive => Some(Profile::Adaptive),
            _ => None,
        });
    let applied = match profile {
        Some(Profile::Custom) => apply_custom(device, accel),
        Some(Profile::Flat) => device.config_accel_set_profile(AccelProfile::Flat).is_ok(),
        Some(Profile::Adaptive) => device
            .config_accel_set_profile(AccelProfile::Adaptive)
            .is_ok(),
        None => true,
    };
    if !applied {
        tracing::warn!(
            device = name,
            ?profile,
            "libinput wouldn't take this acceleration profile"
        );
    }
    // The custom profile ignores it, but libinput still keeps it for later.
    let speed = accel
        .speed
        .unwrap_or_else(|| device.config_accel_default_speed());
    if device.config_accel_set_speed(speed).is_err() {
        tracing::warn!(
            device = name,
            speed,
            "libinput wouldn't take this acceleration speed"
        );
    }
    tracing::info!(
        device = name,
        ?profile,
        speed,
        custom_curves = accel.motion.is_some() as u8
            + accel.scroll.is_some() as u8
            + accel.fallback.is_some() as u8,
        "set pointer acceleration"
    );
}

fn apply_custom(device: &mut Device, accel: &Accel) -> bool {
    let Some(mut config) = CustomConfig::new() else {
        return false;
    };
    let curves = [
        (Movement::Motion, &accel.motion),
        (Movement::Scroll, &accel.scroll),
        (Movement::Fallback, &accel.fallback),
    ];
    for (kind, curve) in curves {
        if let Some(curve) = curve {
            if !config.set_curve(kind, curve) {
                return false;
            }
        }
    }
    // Safety: the device and the config are both live, and libinput copies what it needs.
    let status = unsafe { ffi::libinput_device_config_accel_apply(device.as_raw_mut(), config.0) };
    status == ffi::libinput_config_status_LIBINPUT_CONFIG_STATUS_SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn curve(step: f64, points: &[f64]) -> Curve {
        Curve {
            step,
            points: points.to_vec(),
        }
    }

    #[test]
    fn libinput_takes_a_reasonable_curve() {
        assert!(takes_curve(
            Movement::Motion,
            &curve(0.25, &[0.0, 0.1, 0.4, 1.0])
        ));
        assert!(takes_curve(Movement::Scroll, &curve(1.0, &[0.0, 1.0])));
    }

    #[test]
    fn libinput_turns_down_curves_outside_its_limits() {
        assert!(!takes_curve(Movement::Motion, &curve(1.0, &[1.0])));
        assert!(!takes_curve(Movement::Motion, &curve(0.0, &[0.0, 1.0])));
        assert!(!takes_curve(Movement::Motion, &curve(1.0, &[0.0, -1.0])));
        assert!(!takes_curve(Movement::Motion, &curve(1.0, &[0.0; 65])));
    }
}
