//! The laptop's lid, for clamshell mode. With the lid closed and another screen lit, the laptop's
//! own screen is turned off and the others carry on. With the lid closed and nothing else lit,
//! the laptop's own screen stays on, and logind suspends the machine as it always does.
//!
//! logind doesn't suspend when the lid closes on a docked laptop, which it counts as one with a
//! screen lit besides its own: a connector whose sysfs `enabled` attribute says so. That only
//! follows custco turning screens on and off, so custco turning the other screens off when
//! they're unplugged is what tells logind the laptop isn't docked any more. But logind only looks
//! again when something wakes it up, and the unplug itself can wake it before custco has turned
//! the screen off. So, like GNOME, custco holds logind's lid switch inhibitor while another screen
//! is lit, and lets go of it a few seconds after the last one goes. Letting go wakes logind, which
//! looks at the lid again, and with it closed and nothing else lit, it suspends.
//!
//! All of this relies on logind's lid settings being their defaults, which is why custco logs
//! them once it finds a lid, and warns about the ones that change how clamshell mode behaves.

use std::{
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    time::{Duration, Instant},
};

use zbus::{
    blocking::{fdo::PropertiesProxy, Connection},
    names::InterfaceName,
    zvariant::OwnedFd,
};

const SERVICE: &str = "org.freedesktop.login1";
const PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";

/// How long after the last other screen goes before letting logind act on the lid, so that
/// replugging a screen, or one dropping out for a moment, doesn't suspend the laptop. GNOME
/// waits the same.
const GRACE: Duration = Duration::from_secs(8);

/// Whether a connector named like `eDP-1` is a screen built into the machine. That's the one
/// that goes dark when the lid closes, and the one a backlight that isn't tied to a connector
/// belongs to.
pub fn is_built_in(output: &str) -> bool {
    ["eDP-", "LVDS-", "DSI-"]
        .iter()
        .any(|prefix| output.starts_with(prefix))
}

/// Whether the lid is closed now, as logind sees it. libinput only says when the lid moves, and
/// not always where it is to begin with, so this is for starting out. Without logind, the lid
/// counts as open.
pub fn is_closed() -> bool {
    let read = || -> zbus::Result<bool> {
        let connection = Connection::system()?;
        let properties = PropertiesProxy::new(&connection, SERVICE, PATH)?;
        let closed = properties.get(InterfaceName::from_static_str(MANAGER)?, "LidClosed")?;
        Ok(bool::try_from(closed)?)
    };
    read().unwrap_or_else(|error| {
        tracing::warn!(%error, "couldn't ask logind whether the lid is closed, so it counts as open");
        false
    })
}

/// Logs logind's lid settings, warning about any that change how clamshell mode behaves, from a
/// thread of its own, since nothing waits on it.
pub fn check_logind_settings() {
    let spawned = std::thread::Builder::new()
        .name("lid-settings".into())
        .spawn(|| {
            if let Err(error) = log_logind_settings() {
                tracing::warn!(%error, "couldn't read logind's lid settings");
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "couldn't start a thread to read logind's lid settings");
    }
}

fn log_logind_settings() -> zbus::Result<()> {
    let connection = Connection::system()?;
    let properties = PropertiesProxy::new(&connection, SERVICE, PATH)?;
    let manager = InterfaceName::from_static_str(MANAGER)?;
    let get = |name: &str| -> zbus::Result<String> {
        Ok(String::try_from(properties.get(manager.clone(), name)?)?)
    };
    let lid = get("HandleLidSwitch")?;
    let external_power = get("HandleLidSwitchExternalPower")?;
    let docked = get("HandleLidSwitchDocked")?;
    tracing::info!(
        HandleLidSwitch = lid,
        HandleLidSwitchExternalPower = external_power,
        HandleLidSwitchDocked = docked,
        "logind's lid settings"
    );
    for problem in setting_problems(&lid, &external_power, &docked) {
        tracing::warn!("{problem}");
    }
    Ok(())
}

/// What's different about clamshell mode with these logind settings. Each is what logind does
/// with the lid: `HandleLidSwitch` in general, `HandleLidSwitchExternalPower` on AC power when
/// it's set, and `HandleLidSwitchDocked` while another screen is lit.
fn setting_problems(lid: &str, external_power: &str, docked: &str) -> Vec<String> {
    let stays_awake = |action: &str| matches!(action, "ignore" | "lock");
    let mut problems = Vec::new();
    let unplug = "closing the lid with no other screen, or unplugging the last other screen \
                  with the lid closed, doesn't put the laptop to sleep";
    if external_power.is_empty() {
        if stays_awake(lid) {
            problems.push(format!("logind's HandleLidSwitch is `{lid}`, so {unplug}"));
        }
    } else {
        if stays_awake(lid) {
            problems.push(format!(
                "logind's HandleLidSwitch is `{lid}`, so on battery {unplug}"
            ));
        }
        if stays_awake(external_power) {
            problems.push(format!(
                "logind's HandleLidSwitchExternalPower is `{external_power}`, so on AC power \
                 {unplug}"
            ));
        }
    }
    if docked != "ignore" {
        problems.push(format!(
            "logind's HandleLidSwitchDocked is `{docked}`, so logind would act on the lid \
             closing even with another screen lit. custco's lid switch inhibitor, held while \
             another screen is lit, is what stops it, so if the laptop reacts to the lid while \
             docked, look for a warning about taking that inhibitor"
        ));
    }
    problems
}

/// logind's lid switch inhibitor, taken and let go of on a thread of its own, so a slow D-Bus
/// call never holds up the compositor.
#[derive(Default)]
pub struct Inhibitor {
    wanted: bool,
    requests: Option<Sender<bool>>,
}

impl Inhibitor {
    /// Takes the inhibitor if `wanted`, or lets go of it after the grace period if not.
    pub fn want(&mut self, wanted: bool) {
        if wanted == self.wanted {
            return;
        }
        self.wanted = wanted;
        if let Some(requests) = &self.requests {
            if requests.send(wanted).is_ok() {
                return;
            }
        }
        if !wanted {
            // With no thread, nothing is held.
            return;
        }

        let (requests, received) = mpsc::channel();
        requests.send(wanted).expect("the receiver is right here");
        let spawned = std::thread::Builder::new()
            .name("lid".into())
            .spawn(move || hold(received));
        match spawned {
            Ok(_) => self.requests = Some(requests),
            Err(error) => tracing::error!(%error, "couldn't start the lid inhibitor thread"),
        }
    }
}

fn hold(requests: Receiver<bool>) {
    let mut held: Option<OwnedFd> = None;
    let mut release_at: Option<Instant> = None;
    loop {
        let request = match release_at {
            Some(at) => requests.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => requests.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match request {
            Ok(true) => {
                release_at = None;
                if held.is_none() {
                    match inhibit() {
                        Ok(fd) => {
                            tracing::info!("holding logind's lid switch inhibitor");
                            held = Some(fd);
                        }
                        Err(error) => tracing::warn!(
                            %error,
                            "couldn't take logind's lid switch inhibitor, so unplugging the \
                             last other screen with the lid closed may not suspend right away"
                        ),
                    }
                }
            }
            Ok(false) => {
                if held.is_some() && release_at.is_none() {
                    release_at = Some(Instant::now() + GRACE);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                release_at = None;
                if held.take().is_some() {
                    tracing::info!("let go of logind's lid switch inhibitor");
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// The inhibitor lasts as long as the file descriptor logind hands back stays open.
fn inhibit() -> zbus::Result<OwnedFd> {
    let connection = Connection::system()?;
    let reply = connection.call_method(
        Some(SERVICE),
        PATH,
        Some(MANAGER),
        "Inhibit",
        &(
            "handle-lid-switch",
            "custco",
            "A screen besides the laptop's own is in use",
            "block",
        ),
    )?;
    reply.body().deserialize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_fine() {
        assert!(setting_problems("suspend", "", "ignore").is_empty());
        assert!(setting_problems("suspend", "suspend", "ignore").is_empty());
    }

    #[test]
    fn ignoring_the_lid_means_no_sleep_on_unplug() {
        let problems = setting_problems("ignore", "", "ignore");
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("HandleLidSwitch is `ignore`"));
        assert!(!problems[0].contains("battery"));
    }

    #[test]
    fn external_power_is_its_own_setting_when_set() {
        let problems = setting_problems("suspend", "lock", "ignore");
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("on AC power"));

        let problems = setting_problems("ignore", "suspend", "ignore");
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("on battery"));
    }

    #[test]
    fn acting_on_the_lid_while_docked_is_flagged() {
        let problems = setting_problems("suspend", "", "suspend");
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("HandleLidSwitchDocked is `suspend`"));
    }
}
