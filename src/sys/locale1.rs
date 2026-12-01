//! The keyboard settings that systemd-localed keeps, which `localectl set-x11-keymap` sets and
//! GNOME and niri read. When the config file doesn't say which keymap to use, custco follows
//! these, as niri does, so a remap like Caps Lock to Ctrl carries over from the rest of the
//! system. Changes are followed live.

use std::collections::HashMap;

use smithay::reexports::calloop::channel::Sender;
use zbus::{
    blocking::{fdo::PropertiesProxy, Connection},
    names::InterfaceName,
    zvariant::OwnedValue,
};

use crate::config::Xkb;

const SERVICE: &str = "org.freedesktop.locale1";
const PATH: &str = "/org/freedesktop/locale1";

/// Sends the settings as they are now, then again each time they change, from another thread.
/// When localed can't be reached, nothing is sent and the keymap stays as it is.
pub fn watch(sender: Sender<Xkb>) {
    std::thread::Builder::new()
        .name("locale1".into())
        .spawn(move || {
            if let Err(error) = follow(&sender) {
                tracing::warn!(
                    %error,
                    "couldn't follow the keyboard settings in systemd-localed, so unless the \
                     config file sets a keymap, it's xkb's default"
                );
            }
        })
        .expect("threads can be spawned");
}

fn follow(sender: &Sender<Xkb>) -> zbus::Result<()> {
    let connection = Connection::system()?;
    let properties = PropertiesProxy::new(&connection, SERVICE, PATH)?;
    let interface = InterfaceName::from_static_str(SERVICE)?;

    // Subscribed before the first read, so no change slips between the two.
    let changes = properties.receive_properties_changed()?;

    let mut xkb = xkb_from(properties.get_all(interface.clone())?);
    tracing::info!(?xkb, "read the keyboard settings from systemd-localed");
    if sender.send(xkb.clone()).is_err() {
        return Ok(());
    }

    for _change in changes {
        let now = xkb_from(properties.get_all(interface.clone())?);
        if now == xkb {
            continue;
        }
        tracing::info!(xkb = ?now, "the keyboard settings in systemd-localed changed");
        xkb = now;
        if sender.send(xkb.clone()).is_err() {
            return Ok(());
        }
    }
    Ok(())
}

fn xkb_from(mut properties: HashMap<String, OwnedValue>) -> Xkb {
    let mut take = |name: &str| {
        properties
            .remove(name)
            .and_then(|value| String::try_from(value).ok())
            .unwrap_or_default()
    };
    Xkb {
        rules: String::new(),
        model: take("X11Model"),
        layout: take("X11Layout"),
        variant: take("X11Variant"),
        options: Some(take("X11Options")).filter(|options| !options.is_empty()),
    }
}
