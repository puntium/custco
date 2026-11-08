//! The brightness keys. They change the brightness of the screen the pointer is on, either by
//! running the config file's `brightness-command` or, without one, by setting the backlight
//! through logind, which needs no special permissions.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{self, Sender},
};

use zbus::blocking::Connection;

/// How far one press moves the brightness, in percent.
pub const STEP: i32 = 5;

const BACKLIGHTS: &str = "/sys/class/backlight";

/// The brightness command with its placeholders filled in: `{output}` with the screen's name and
/// `{change}` with a signed percentage like `+5`.
pub fn fill_in(template: &[String], output: &str, change: i32) -> Vec<String> {
    let change = format!("{change:+}");
    template
        .iter()
        .map(|argument| {
            argument
                .replace("{output}", output)
                .replace("{change}", &change)
        })
        .collect()
}

/// Whether a connector named like `eDP-1` is a screen built into the machine, which is the one
/// a backlight that isn't tied to a connector belongs to.
fn is_built_in(output: &str) -> bool {
    ["eDP-", "LVDS-", "DSI-"]
        .iter()
        .any(|prefix| output.starts_with(prefix))
}

/// The backlight under `backlights` that belongs to `output`, by name. A backlight from the GPU
/// driver sits under its connector, as `card0-eDP-1/intel_backlight` does. One from the firmware
/// doesn't, so it goes with the built-in screen when no backlight sits under that. With no output
/// to match, as when custco is nested, the only backlight there is counts.
fn backlight_for(backlights: &Path, output: Option<&str>) -> Option<String> {
    let mut found: Vec<(String, Option<String>)> = fs::read_dir(backlights)
        .ok()?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            let device = fs::canonicalize(entry.path()).ok()?;
            let connector = device
                .parent()
                .and_then(|parent| parent.file_name())
                .and_then(|parent| parent.to_str())
                .and_then(|parent| parent.strip_prefix("card"))
                .and_then(|parent| parent.split_once('-'))
                .map(|(_, connector)| connector.to_owned());
            Some((name, connector))
        })
        .collect();
    found.sort();

    let Some(output) = output else {
        return match found.as_slice() {
            [(name, _)] => Some(name.clone()),
            _ => None,
        };
    };
    let under_connector = found
        .iter()
        .find(|(_, connector)| connector.as_deref() == Some(output));
    let loose = || {
        found
            .iter()
            .find(|(_, connector)| connector.is_none())
            .filter(|_| is_built_in(output))
    };
    under_connector.or_else(loose).map(|(name, _)| name.clone())
}

/// The raw brightness that moving `current` by `change` percent of `max` gives. It stops at 1%,
/// because 0 turns some screens' backlight off altogether.
fn stepped(current: u32, max: u32, change: i32) -> u32 {
    let max = i64::from(max);
    let step = max * i64::from(change) / 100;
    let floor = (max / 100).max(1);
    (i64::from(current) + step).clamp(floor.min(max), max) as u32
}

/// Sets backlights through logind, one change at a time, on a thread of its own so a slow
/// D-Bus call never holds up the compositor.
#[derive(Default)]
pub struct Backlight {
    requests: Option<Sender<(String, i32)>>,
}

impl Backlight {
    /// Moves the brightness of the screen `output` names by `change` percent. Nested, there's no
    /// output to go by, so `None` stands for the only backlight there is.
    pub fn change(&mut self, output: Option<&str>, change: i32) {
        let Some(backlight) = backlight_for(Path::new(BACKLIGHTS), output) else {
            tracing::info!(?output, "no backlight belongs to this screen");
            return;
        };
        let request = (backlight, change);
        let request = match &self.requests {
            Some(requests) => match requests.send(request) {
                Ok(()) => return,
                Err(mpsc::SendError(request)) => request,
            },
            None => request,
        };
        let (requests, received) = mpsc::channel();
        requests.send(request).expect("the receiver is right here");
        let spawned = std::thread::Builder::new()
            .name("backlight".into())
            .spawn(move || set_backlights(received));
        match spawned {
            Ok(_) => self.requests = Some(requests),
            Err(error) => tracing::error!(%error, "couldn't start the backlight thread"),
        }
    }
}

fn set_backlights(requests: mpsc::Receiver<(String, i32)>) {
    let connection = match Connection::system() {
        Ok(connection) => connection,
        Err(error) => {
            tracing::error!(%error, "couldn't reach the system bus to set the brightness");
            return;
        }
    };
    for (backlight, change) in requests {
        if let Err(error) = set_backlight(&connection, &backlight, change) {
            tracing::warn!(%error, backlight, "couldn't set the brightness");
        }
    }
}

fn set_backlight(
    connection: &Connection,
    backlight: &str,
    change: i32,
) -> Result<(), Box<dyn std::error::Error>> {
    let device = PathBuf::from(BACKLIGHTS).join(backlight);
    let read = |file| -> Result<u32, Box<dyn std::error::Error>> {
        Ok(fs::read_to_string(device.join(file))?.trim().parse()?)
    };
    let brightness = stepped(read("brightness")?, read("max_brightness")?, change);
    connection.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1/session/auto",
        Some("org.freedesktop.login1.Session"),
        "SetBrightness",
        &("backlight", backlight, brightness),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn placeholders_take_the_output_and_a_signed_change() {
        let template = ["set-brightness", "--output={output}", "{change}"].map(str::to_owned);
        assert_eq!(
            fill_in(&template, "DP-2", 5),
            ["set-brightness", "--output=DP-2", "+5"]
        );
        assert_eq!(fill_in(&template, "eDP-1", -5)[2], "-5");
    }

    #[test]
    fn steps_stop_at_one_percent_and_the_top() {
        assert_eq!(stepped(20928, 192000, -5), 11328);
        assert_eq!(stepped(5000, 192000, -5), 1920);
        assert_eq!(stepped(190000, 192000, 5), 192000);
        assert_eq!(stepped(1, 50, -5), 1);
    }

    /// A sysfs-like tree, where each backlight links to the device it sits under.
    fn sysfs(name: &str, backlights: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("custco-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let class = root.join("class/backlight");
        fs::create_dir_all(&class).unwrap();
        for (backlight, parent) in backlights {
            let device = root.join("devices").join(parent).join(backlight);
            fs::create_dir_all(&device).unwrap();
            symlink(&device, class.join(backlight)).unwrap();
        }
        class
    }

    #[test]
    fn a_gpu_backlight_goes_with_its_connector() {
        let class = sysfs(
            "gpu",
            &[
                ("intel_backlight", "drm/card0/card0-eDP-1"),
                ("ddcci5", "i2c-5"),
            ],
        );
        assert_eq!(
            backlight_for(&class, Some("eDP-1")).as_deref(),
            Some("intel_backlight")
        );
        assert_eq!(backlight_for(&class, Some("DP-1")), None);
    }

    #[test]
    fn a_firmware_backlight_goes_with_the_built_in_screen() {
        let class = sysfs("firmware", &[("acpi_video0", "LNXVIDEO:00")]);
        assert_eq!(
            backlight_for(&class, Some("eDP-1")).as_deref(),
            Some("acpi_video0")
        );
        assert_eq!(backlight_for(&class, Some("HDMI-A-1")), None);
    }

    #[test]
    fn nested_takes_the_only_backlight() {
        let one = sysfs("one", &[("intel_backlight", "drm/card0/card0-eDP-1")]);
        assert_eq!(
            backlight_for(&one, None).as_deref(),
            Some("intel_backlight")
        );
        let two = sysfs(
            "two",
            &[
                ("a", "drm/card0/card0-eDP-1"),
                ("b", "drm/card0/card0-eDP-2"),
            ],
        );
        assert_eq!(backlight_for(&two, None), None);
    }
}
