//! `custco --list-devices`, which lists the pointer devices a `device` block in the config file
//! can name.
//!
//! It asks udev rather than libinput, so it works without custco running and without the
//! access to `/dev/input` that only the session's compositor gets. libinput takes a device's
//! name from the kernel, the same place udev does, so the names match what custco sees. They
//! come from the hardware, so they stay the same across restarts and reboots, unlike the
//! `eventN` nodes.

use std::fmt::Write;

use smithay::reexports::udev;

/// A pointer device as udev has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    /// Like `touchpad` or `mouse`.
    pub kind: &'static str,
    /// The USB-style IDs, like `093a:0274`.
    pub id: String,
    /// Like `event6`.
    pub node: String,
}

/// The udev properties that make libinput treat a device as a pointer, and what to call each.
const POINTER_KINDS: [(&str, &str); 5] = [
    ("ID_INPUT_TOUCHPAD", "touchpad"),
    ("ID_INPUT_POINTINGSTICK", "pointing stick"),
    ("ID_INPUT_TRACKBALL", "trackball"),
    ("ID_INPUT_MOUSE", "mouse"),
    ("ID_INPUT_TABLET", "tablet"),
];

pub fn list() -> Result<Vec<Listed>, String> {
    let mut enumerator =
        udev::Enumerator::new().map_err(|error| format!("couldn't ask udev: {error}"))?;
    enumerator
        .match_subsystem("input")
        .and_then(|()| enumerator.match_property("ID_INPUT", "1"))
        .map_err(|error| format!("couldn't ask udev: {error}"))?;
    let devices = enumerator
        .scan_devices()
        .map_err(|error| format!("couldn't ask udev: {error}"))?;

    let mut listed: Vec<Listed> = devices
        .filter_map(|device| {
            let node = device.sysname().to_str()?.to_owned();
            if !node.starts_with("event") || property(&device, "LIBINPUT_IGNORE_DEVICE") == "1" {
                return None;
            }
            let kind = POINTER_KINDS
                .iter()
                .find(|(property_name, _)| property(&device, property_name) == "1")?
                .1;
            let parent = device.parent()?;
            let attribute = |name: &str| {
                parent
                    .attribute_value(name)
                    .and_then(|value| value.to_str())
                    .unwrap_or("")
                    .trim()
                    .to_owned()
            };
            Some(Listed {
                name: attribute("name"),
                kind,
                id: format!("{}:{}", attribute("id/vendor"), attribute("id/product")),
                node,
            })
        })
        .collect();
    listed.sort_by_key(|device| {
        device
            .node
            .trim_start_matches("event")
            .parse::<u32>()
            .unwrap_or(u32::MAX)
    });
    Ok(listed)
}

fn property(device: &udev::Device, name: &str) -> String {
    device
        .property_value(name)
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_owned()
}

/// The list as it's printed, with each device as the start of a `device` block to paste. A
/// device whose name another one shares gets its `id=` too, since the name alone would match
/// both.
pub fn describe(devices: &[Listed]) -> String {
    if devices.is_empty() {
        return "udev doesn't list any pointer devices.\n".to_owned();
    }
    let mut text = String::from(
        "Pointer devices, as an `input { device \"name\" { ... } }` block in the config file names \
         them:\n\n",
    );
    let selectors: Vec<String> = devices
        .iter()
        .map(|device| {
            let shared = devices
                .iter()
                .filter(|other| other.name == device.name)
                .count()
                > 1;
            if shared {
                format!("{} id={}", quoted(&device.name), quoted(&device.id))
            } else {
                quoted(&device.name)
            }
        })
        .collect();
    let width = selectors
        .iter()
        .map(|selector| selector.chars().count())
        .max()
        .unwrap_or(0);
    for (device, selector) in devices.iter().zip(&selectors) {
        let _ = writeln!(
            text,
            "    device {selector:width$}  // {}, {}, now {}",
            device.kind, device.id, device.node,
        );
    }
    text.push_str(
        "\nThe names come from the hardware, so they're the same after a restart. The eventN \
         nodes can change. A block can add `id=\"vendor:product\"` after the name to match only \
         the device with those IDs.\n",
    );
    text
}

/// A name as a KDL string.
fn quoted(name: &str) -> String {
    format!("{:?}", name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_are_listed_as_blocks_to_paste() {
        let text = describe(&[
            Listed {
                name: "PIXA3854:00 093A:0274 Touchpad".to_owned(),
                kind: "touchpad",
                id: "093a:0274".to_owned(),
                node: "event6".to_owned(),
            },
            Listed {
                name: "Mouse".to_owned(),
                kind: "mouse",
                id: "0002:0006".to_owned(),
                node: "event7".to_owned(),
            },
        ]);
        assert!(text.contains(
            "    device \"PIXA3854:00 093A:0274 Touchpad\"  // touchpad, 093a:0274, now event6\n"
        ));
        assert!(text.contains(
            "    device \"Mouse\"                           // mouse, 0002:0006, now event7\n"
        ));
    }

    #[test]
    fn devices_that_share_a_name_are_listed_with_their_ids() {
        let mouse = |id: &str, node: &str| Listed {
            name: "USB Optical Mouse".to_owned(),
            kind: "mouse",
            id: id.to_owned(),
            node: node.to_owned(),
        };
        let text = describe(&[
            mouse("046d:c077", "event5"),
            mouse("1bcf:0005", "event9"),
            Listed {
                name: "Pad".to_owned(),
                kind: "touchpad",
                id: "093a:0274".to_owned(),
                node: "event6".to_owned(),
            },
        ]);
        assert!(text.contains(
            "    device \"USB Optical Mouse\" id=\"046d:c077\"  // mouse, 046d:c077, now event5\n"
        ));
        assert!(text.contains(
            "    device \"USB Optical Mouse\" id=\"1bcf:0005\"  // mouse, 1bcf:0005, now event9\n"
        ));
        assert!(text.contains(
            "    device \"Pad\"                               // touchpad, 093a:0274, now event6\n"
        ));
    }

    #[test]
    fn a_name_with_quotes_is_still_a_kdl_string() {
        assert_eq!(quoted(r#"Weird "Mouse""#), r#""Weird \"Mouse\"""#);
    }
}
