//! The power key, which does nothing in a custco session. That's a power button, and also the
//! key some keyboards send for a combination that's easy to hit by accident, like Fn+Escape on
//! an HHKB.
//!
//! logind watches the key itself and by default powers the machine off, unless the session's
//! compositor holds its power key inhibitor, which says the compositor handles the key. custco
//! holds it for as long as it runs, and handles the key by having no shortcut on it. A long
//! press is a separate logind setting, and the firmware's forced power off after several
//! seconds is out of anyone's hands, so both still work.

use zbus::{blocking::Connection, zvariant::OwnedFd};

/// Takes logind's power key inhibitor for the rest of the process's life, from a thread of its
/// own, so a slow D-Bus call never holds up the compositor.
pub fn ignore() {
    let spawned = std::thread::Builder::new()
        .name("power-key".into())
        .spawn(|| match inhibit() {
            Ok(fd) => {
                tracing::info!("holding logind's power key inhibitor");
                // The inhibitor lasts as long as the file descriptor stays open, so it's never
                // closed.
                std::mem::forget(fd);
            }
            Err(error) => tracing::warn!(
                %error,
                "couldn't take logind's power key inhibitor, so the power key does whatever \
                 logind's HandlePowerKey says"
            ),
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "couldn't start a thread to take logind's power key inhibitor");
    }
}

fn inhibit() -> zbus::Result<OwnedFd> {
    let connection = Connection::system()?;
    let reply = connection.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1",
        Some("org.freedesktop.login1.Manager"),
        "Inhibit",
        &(
            "handle-power-key",
            "custco",
            "custco handles the power key",
            "block",
        ),
    )?;
    reply.body().deserialize()
}
