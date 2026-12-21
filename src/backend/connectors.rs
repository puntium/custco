//! What the kernel says about each connector, for the log.
//!
//! custco's own log lines say what it did with a screen. These say what it was told: which
//! connectors have a screen, which monitor it is, the modes it offers, whether it can run at a
//! variable refresh rate and whether it's one tile of a bigger display. A line is written whenever any of that changes for a connector, so the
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
    /// Whether the kernel says the screen can run at a variable refresh rate, from the
    /// connector's `vrr_capable` property. Nothing for a connector without the property.
    pub vrr_capable: Option<bool>,
    /// The rates the monitor says it can refresh at, from its EDID, when it says.
    pub refresh_range: Option<RefreshRange>,
    pub tile: Option<Tile>,
}

impl Report {
    /// Reads what `connector` reports now. The monitor, VRR and tile are only looked up for a
    /// connector with a screen.
    pub fn read(device: &impl ControlDevice, connector: &connector::Info, name: String) -> Self {
        let connected = connector.state() == connector::State::Connected;
        let Properties {
            edid,
            tile,
            vrr_capable,
        } = if connected {
            Properties::read(device, connector.handle())
        } else {
            Properties::default()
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
            vrr_capable,
            refresh_range: edid.as_deref().and_then(RefreshRange::from_edid),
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
            vrr = self.vrr_capable.map(vrr_word),
            refresh_range = self.refresh_range.map(|range| range.to_string()),
            tile = self.tile.as_ref().map(|tile| tile.to_string()),
            modes = self.modes,
            "a connector reports a screen"
        );
    }
}

/// How the log puts a connector's `vrr_capable` property.
fn vrr_word(capable: bool) -> &'static str {
    if capable {
        "capable"
    } else {
        "not capable"
    }
}

/// What a report takes from a connector's properties, whichever of them it has.
#[derive(Debug, Default)]
struct Properties {
    edid: Option<Vec<u8>>,
    tile: Option<Vec<u8>>,
    vrr_capable: Option<bool>,
}

impl Properties {
    fn read(device: &impl ControlDevice, connector: connector::Handle) -> Self {
        let mut found = Self::default();
        let Ok(properties) = device.get_properties(connector) else {
            return found;
        };
        for (handle, value) in properties {
            let Ok(info) = device.get_property(handle) else {
                continue;
            };
            let blob = || {
                info.value_type()
                    .convert_value(value)
                    .as_blob()
                    .and_then(|blob| device.get_property_blob(blob).ok())
            };
            match info.name().to_str() {
                Ok("EDID") => found.edid = blob(),
                Ok("TILE") => found.tile = blob(),
                // 0 or 1, which the kernel works out from the monitor's EDID.
                Ok("vrr_capable") => found.vrr_capable = Some(value != 0),
                _ => {}
            }
        }
        found
    }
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

/// The first block of an EDID, which is all that's read here.
fn first_block(edid: &[u8]) -> Option<&[u8]> {
    const HEADER: [u8; 8] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];
    edid.get(..128).filter(|block| block[..8] == HEADER)
}

/// The descriptor tagged `tag` in an EDID's first block. There are up to four descriptors of
/// 18 bytes, and one that starts with zeroes holds what its tag says rather than a timing.
fn descriptor(block: &[u8], tag: u8) -> Option<&[u8; 18]> {
    block[54..126]
        .as_chunks::<18>()
        .0
        .iter()
        .find(|descriptor| descriptor[..3] == [0, 0, 0] && descriptor[3] == tag)
}

/// The slowest and fastest a monitor says it refreshes, in Hz, from the range limits in the
/// first block of its EDID. With VRR on, a screen's rate moves between the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshRange {
    pub min_hz: u32,
    pub max_hz: u32,
}

impl RefreshRange {
    pub fn from_edid(edid: &[u8]) -> Option<Self> {
        const RANGE_LIMITS: u8 = 0xfd;
        let limits = descriptor(first_block(edid)?, RANGE_LIMITS)?;
        // A rate over 255 Hz is written as what it is over 255, with a flag to say so: one
        // for the fastest rate alone, another for both.
        let (min_over, max_over) = match limits[4] & 0b11 {
            0b10 => (0, 255),
            0b11 => (255, 255),
            _ => (0, 0),
        };
        let min_hz = u32::from(limits[5]) + min_over;
        let max_hz = u32::from(limits[6]) + max_over;
        (min_hz > 0 && min_hz <= max_hz).then_some(Self { min_hz, max_hz })
    }
}

impl fmt::Display for RefreshRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{} Hz", self.min_hz, self.max_hz)
    }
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
        const MODEL: u8 = 0xfc;
        const SERIAL: u8 = 0xff;

        let block = first_block(edid)?;

        // Three letters of five bits each, with A as 1.
        let packed = u16::from_be_bytes([block[8], block[9]]);
        let make = [10, 5, 0]
            .iter()
            .map(|shift| match ((packed >> shift) & 0x1f) as u8 {
                letter @ 1..=26 => (b'A' + letter - 1) as char,
                _ => '?',
            })
            .collect();

        let text = |tag: u8| {
            descriptor(block, tag)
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

    /// `edid` with range limits as its last descriptor: the flags for rates over 255 Hz, then
    /// the slowest and the fastest rate as they're written.
    fn with_range_limits(mut edid: Vec<u8>, flags: u8, min: u8, max: u8) -> Vec<u8> {
        let at = 54 + 3 * 18;
        edid[at..at + 18].copy_from_slice(&[
            0, 0, 0, 0xfd, flags, min, max, 0xf4, 0xf4, 0x4a, 0x01, 0x0a, 0x20, 0x20, 0x20, 0x20,
            0x20, 0x20,
        ]);
        edid
    }

    #[test]
    fn the_rates_a_monitor_refreshes_at_are_read_from_its_edid() {
        // What the BOE NE135A1M-NY1 says: 30 to 120 Hz.
        let edid = with_range_limits(edid([0x09, 0xe5], 0x0cb4, 0, &[]), 0x00, 0x1e, 0x78);
        let range = RefreshRange::from_edid(&edid).unwrap();
        assert_eq!(
            range,
            RefreshRange {
                min_hz: 30,
                max_hz: 120
            }
        );
        assert_eq!(range.to_string(), "30-120 Hz");
        // The descriptor doesn't get in the way of naming the monitor.
        assert_eq!(Monitor::from_edid(&edid).unwrap().make, "BOE");
    }

    #[test]
    fn rates_over_255_hz_are_read_with_their_flags() {
        let fast = with_range_limits(edid([0x06, 0x10], 1, 1, &[]), 0b10, 48, 105);
        assert_eq!(
            RefreshRange::from_edid(&fast),
            Some(RefreshRange {
                min_hz: 48,
                max_hz: 360
            })
        );
        let both = with_range_limits(edid([0x06, 0x10], 1, 1, &[]), 0b11, 5, 105);
        assert_eq!(
            RefreshRange::from_edid(&both),
            Some(RefreshRange {
                min_hz: 260,
                max_hz: 360
            })
        );
    }

    #[test]
    fn an_edid_without_range_limits_gives_no_rates() {
        let plain = edid([0x06, 0x10], 1, 1, &[(0xfc, "StudioDisplay")]);
        assert_eq!(RefreshRange::from_edid(&plain), None);
        assert_eq!(RefreshRange::from_edid(&[0u8; 128]), None);
        assert_eq!(RefreshRange::from_edid(&[0x00, 0xff, 0xff]), None);
    }

    #[test]
    fn range_limits_that_make_no_sense_give_no_rates() {
        let backwards = with_range_limits(edid([0x06, 0x10], 1, 1, &[]), 0x00, 120, 30);
        assert_eq!(RefreshRange::from_edid(&backwards), None);
        let nothing = with_range_limits(edid([0x06, 0x10], 1, 1, &[]), 0x00, 0, 0);
        assert_eq!(RefreshRange::from_edid(&nothing), None);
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
