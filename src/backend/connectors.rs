//! What the kernel says about each connector, for the log.
//!
//! custco's own log lines say what it did with a screen. These say what it was told: which
//! connectors have a screen, which monitor it is, the modes it offers and whether it's one tile
//! of a bigger display. A line is written whenever any of that changes for a connector, so the
//! log shows a dock's connectors coming and going even when custco never lights them.

use std::fmt;

use smithay::reexports::drm::control::{connector, Device as ControlDevice, ModeTypeFlags};

/// How many modes a log line names before it just counts the rest.
const MODES_SHOWN: usize = 12;

/// What a connector reported at one scan.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub name: String,
    pub connected: bool,
    /// The monitor, from its EDID, when it has one that can be read.
    pub monitor: Option<Monitor>,
    /// The screen's size in millimetres.
    pub size: Option<(u32, u32)>,
    /// The modes on offer, as `modes` writes them.
    pub modes: String,
    pub tile: Option<Tile>,
}

impl Report {
    /// Reads what `connector` reports now. The monitor and tile are only looked up for a
    /// connector with a screen.
    pub fn read(device: &impl ControlDevice, connector: &connector::Info, name: String) -> Self {
        let connected = connector.state() == connector::State::Connected;
        let (edid, tile) = if connected {
            blobs(device, connector.handle())
        } else {
            (None, None)
        };
        Self {
            name,
            connected,
            monitor: edid.as_deref().and_then(Monitor::from_edid),
            size: connector.size().filter(|_| connected),
            modes: if connected {
                modes(connector)
            } else {
                String::new()
            },
            tile: tile.as_deref().and_then(Tile::from_property),
        }
    }

    /// Writes the report to the log.
    pub fn log(&self) {
        if !self.connected {
            tracing::info!(name = self.name, "a connector reports no screen");
            return;
        }
        let monitor = self.monitor.as_ref();
        tracing::info!(
            name = self.name,
            make = monitor.map(|monitor| monitor.make.as_str()),
            model = monitor.and_then(|monitor| monitor.model.as_deref()),
            product = monitor.map(|monitor| format!("{:04x}", monitor.product)),
            serial = monitor.map(|monitor| monitor.serial()),
            size_mm = self.size.map(|(width, height)| format!("{width}x{height}")),
            tile = self.tile.as_ref().map(|tile| tile.to_string()),
            modes = self.modes,
            "a connector reports a screen"
        );
    }
}

/// The connector's EDID and its `TILE` property, whichever of them it has.
fn blobs(
    device: &impl ControlDevice,
    connector: connector::Handle,
) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let Ok(properties) = device.get_properties(connector) else {
        return (None, None);
    };
    let (mut edid, mut tile) = (None, None);
    for (handle, value) in properties {
        let Ok(info) = device.get_property(handle) else {
            continue;
        };
        let slot = match info.name().to_str() {
            Ok("EDID") => &mut edid,
            Ok("TILE") => &mut tile,
            _ => continue,
        };
        *slot = info
            .value_type()
            .convert_value(value)
            .as_blob()
            .and_then(|blob| device.get_property_blob(blob).ok());
    }
    (edid, tile)
}

/// The modes `connector` offers, in the kernel's order, with a star on the ones it prefers.
fn modes(connector: &connector::Info) -> String {
    let mut names: Vec<String> = Vec::new();
    for mode in connector.modes() {
        let (width, height) = mode.size();
        let preferred = mode.mode_type().contains(ModeTypeFlags::PREFERRED);
        let star = if preferred { "*" } else { "" };
        let name = format!("{width}x{height}@{}{star}", mode.vrefresh());
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let more = names.len().saturating_sub(MODES_SHOWN);
    names.truncate(MODES_SHOWN);
    let mut list = names.join(" ");
    if more > 0 {
        list.push_str(&format!(" and {more} more"));
    }
    list
}

/// Which monitor a screen is, from the first block of its EDID.
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// The maker's three-letter ID, such as `APP` for Apple.
    pub make: String,
    /// The maker's code for the model.
    pub product: u16,
    /// The name the monitor gives itself, if it gives one.
    pub model: Option<String>,
    serial_number: u32,
    serial_text: Option<String>,
}

impl Monitor {
    pub fn from_edid(edid: &[u8]) -> Option<Self> {
        const HEADER: [u8; 8] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];
        const MODEL: u8 = 0xfc;
        const SERIAL: u8 = 0xff;

        let block = edid.get(..128)?;
        if block[..8] != HEADER {
            return None;
        }

        // Three letters of five bits each, with A as 1.
        let packed = u16::from_be_bytes([block[8], block[9]]);
        let make = [10, 5, 0]
            .iter()
            .map(|shift| match ((packed >> shift) & 0x1f) as u8 {
                letter @ 1..=26 => (b'A' + letter - 1) as char,
                _ => '?',
            })
            .collect();

        // Up to four descriptors of 18 bytes, which hold text when they start with zeroes.
        let text = |tag: u8| {
            block[54..126]
                .as_chunks::<18>()
                .0
                .iter()
                .find(|descriptor| descriptor[..3] == [0, 0, 0] && descriptor[3] == tag)
                .map(|descriptor| {
                    let text: Vec<u8> = descriptor[5..]
                        .iter()
                        .copied()
                        .take_while(|&byte| byte != b'\n')
                        .collect();
                    String::from_utf8_lossy(&text).trim().to_string()
                })
                .filter(|text| !text.is_empty())
        };

        Some(Self {
            make,
            product: u16::from_le_bytes([block[10], block[11]]),
            model: text(MODEL),
            serial_number: u32::from_le_bytes([block[12], block[13], block[14], block[15]]),
            serial_text: text(SERIAL),
        })
    }

    /// What tells this monitor from every other, the same each time it's plugged in: its
    /// maker, model code and serial.
    pub fn identity(&self) -> String {
        format!("{} {:04x} {}", self.make, self.product, self.serial())
    }

    /// The serial the monitor spells out, or failing that its serial number.
    pub fn serial(&self) -> String {
        self.serial_text
            .clone()
            .unwrap_or_else(|| self.serial_number.to_string())
    }
}

/// Where a connector's screen sits in a display that's driven as several tiles, as the kernel
/// works it out from the EDID.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tile {
    /// The same for every tile of one display.
    pub group: u32,
    pub columns: u32,
    pub rows: u32,
    pub column: u32,
    pub row: u32,
    pub width: u32,
    pub height: u32,
}

impl Tile {
    /// Reads a `TILE` property, which is the text
    /// `group:flags:columns:rows:column:row:width:height`.
    pub fn from_property(property: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(property).ok()?;
        let mut fields = text
            .trim_end_matches('\0')
            .split(':')
            .map(|field| field.trim().parse::<u32>().ok());
        let mut next = || fields.next().flatten();
        let group = next()?;
        let _flags = next()?;
        Some(Self {
            group,
            columns: next()?,
            rows: next()?,
            column: next()?,
            row: next()?,
            width: next()?,
            height: next()?,
        })
    }
}

impl fmt::Display for Tile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}x{} at {},{} of {}x{} in group {}",
            self.width, self.height, self.column, self.row, self.columns, self.rows, self.group
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first block of an EDID with only the parts read here filled in.
    fn edid(make: [u8; 2], product: u16, serial: u32, descriptors: &[(u8, &str)]) -> Vec<u8> {
        let mut block = vec![0u8; 128];
        block[..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
        block[8..10].copy_from_slice(&make);
        block[10..12].copy_from_slice(&product.to_le_bytes());
        block[12..16].copy_from_slice(&serial.to_le_bytes());
        for (slot, (tag, text)) in descriptors.iter().enumerate() {
            let at = 54 + slot * 18;
            block[at + 3] = *tag;
            let mut padded = text.as_bytes().to_vec();
            if padded.len() < 13 {
                padded.push(b'\n');
            }
            padded.resize(13, b' ');
            block[at + 5..at + 18].copy_from_slice(&padded);
        }
        // The rest of the descriptors are timings, which never start with zeroes.
        for slot in descriptors.len()..4 {
            block[54 + slot * 18] = 0x01;
        }
        block
    }

    #[test]
    fn the_maker_model_and_serial_are_read_from_an_edid() {
        // 0x0610 is how Apple's "APP" is packed.
        let edid = edid(
            [0x06, 0x10],
            0xae3a,
            7,
            &[(0xfc, "StudioDisplay"), (0xff, "ABC123")],
        );
        let monitor = Monitor::from_edid(&edid).unwrap();
        assert_eq!(monitor.make, "APP");
        assert_eq!(monitor.product, 0xae3a);
        assert_eq!(monitor.model.as_deref(), Some("StudioDisplay"));
        assert_eq!(monitor.serial(), "ABC123");
        assert_eq!(
            monitor.identity(),
            format!("{} {:04x} ABC123", monitor.make, monitor.product)
        );
    }

    #[test]
    fn a_monitor_with_no_text_falls_back_on_its_serial_number() {
        let monitor = Monitor::from_edid(&edid([0x06, 0x10], 1, 4242, &[])).unwrap();
        assert_eq!(monitor.model, None);
        assert_eq!(monitor.serial(), "4242");
    }

    #[test]
    fn something_that_isnt_an_edid_names_no_monitor() {
        assert_eq!(Monitor::from_edid(&[0u8; 128]), None);
        assert_eq!(Monitor::from_edid(&[0x00, 0xff, 0xff]), None);
    }

    #[test]
    fn a_tile_property_says_where_the_tile_sits() {
        let tile = Tile::from_property(b"3:1:2:1:1:0:2560:2880\0").unwrap();
        assert_eq!(
            tile,
            Tile {
                group: 3,
                columns: 2,
                rows: 1,
                column: 1,
                row: 0,
                width: 2560,
                height: 2880,
            }
        );
        assert_eq!(tile.to_string(), "2560x2880 at 1,0 of 2x1 in group 3");
    }

    #[test]
    fn a_tile_property_cut_short_is_no_tile() {
        assert_eq!(Tile::from_property(b"3:1:2:1"), None);
        assert_eq!(Tile::from_property(b""), None);
    }
}
