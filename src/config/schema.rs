//! Config schema: data types, defaults, and query helpers.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use regex::Regex;
use smithay::input::keyboard::{xkb, XkbConfig};

/// The app ID that makes a window a managed one without a window rule saying so. The default
/// `terminal` gives its windows this one, and any program that can be told its app ID can be
/// managed the same way.
pub const MANAGED_APP_ID: &str = "custco.managed";

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Commands to run once custco is up, each a program followed by its arguments. These run
    /// at startup only, not again when the config changes.
    pub spawn_at_startup: Vec<Vec<String>>,
    /// The terminal that goes in managed layouts, a program followed by its arguments.
    /// Win+Enter opens it in a layout, and Win+Shift+Enter opens it with a layout of its own.
    /// Its windows only go in managed layouts if they're managed ones: their app ID is
    /// [`MANAGED_APP_ID`], or a window rule says `managed`.
    pub terminal: Vec<String>,
    /// The terminal that Win+Enter opens on the desktop, a program followed by its arguments.
    /// It can be the same program as `terminal`, as long as its windows aren't managed ones.
    pub desktop_terminal: Vec<String>,
    /// The launcher that Win+Space opens, a program followed by its arguments.
    pub launcher: Vec<String>,
    /// What the brightness keys run, a program followed by its arguments, in which `{output}`
    /// stands for the screen the pointer is on, as its connector name like `eDP-1`, and
    /// `{change}` for how far to move its brightness, in percent, like `+5` or `-5`. Without one,
    /// custco sets the backlight itself.
    pub brightness_command: Option<Vec<String>>,
    /// What the volume keys run. `{change}` is a signed percentage (`+10` or `-10`) or a mute
    /// toggle (`mute` for the speakers, `mic-mute` for the microphone). Defaults to `wpctl`.
    pub volume_command: Option<Vec<String>>,
    /// The folder screenshots are saved in, as a full path or one that starts with `~/`, for
    /// the home directory.
    pub screenshot_dir: String,
    /// The gap, in logical pixels, that snapped windows and large-screen maximized windows keep
    /// from the edges of the screen and from each other, and that moved windows keep from the
    /// sides and bottom.
    pub window_margin: i32,
    /// When screens run at a variable refresh rate, from `vrr "on-demand"`.
    pub vrr: Vrr,
    pub layout_bar: LayoutBar,
    pub cursor: CursorConfig,
    pub keyboard: Keyboard,
    pub touchpad: Touchpad,
    pub mouse: Mouse,
    /// Settings for devices picked out by name, from `input { device "name" { ... } }`, in the
    /// order they're in the file.
    pub devices: Vec<Device>,
    /// What particular windows get as they appear, from `window-rules { window ... { ... } }`,
    /// in the order they're in the file.
    pub window_rules: Vec<WindowRule>,
    /// The window group for each configured Super+letter, keyed by lowercase letter.
    pub group_shortcuts: BTreeMap<char, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            spawn_at_startup: Vec::new(),
            // A plain `ghostty` can hand off to a running single-instance daemon, which opens
            // the window in the host session instead of here.
            terminal: [
                "ghostty",
                "--gtk-single-instance=false",
                // Its windows' app ID, which is what makes them managed ones.
                &format!("--class={MANAGED_APP_ID}"),
            ]
            .map(str::to_owned)
            .to_vec(),
            desktop_terminal: vec!["kitty".to_owned()],
            launcher: vec!["fuzzel".to_owned()],
            brightness_command: None,
            volume_command: None,
            screenshot_dir: "~/Screenshots".to_owned(),
            window_margin: 10,
            vrr: Vrr::default(),
            layout_bar: LayoutBar::default(),
            cursor: CursorConfig::default(),
            keyboard: Keyboard::default(),
            touchpad: Touchpad::default(),
            mouse: Mouse::default(),
            devices: Vec::new(),
            window_rules: Vec::new(),
            group_shortcuts: BTreeMap::new(),
        }
    }
}

impl Config {
    /// The acceleration settings for the device called `name`, with the vendor and product
    /// `id`: the touchpad block's, if it's a touchpad, with those of each `device` block that
    /// matches it laid over them in turn.
    pub fn accel_for(&self, name: &str, id: Option<DeviceId>, touchpad: bool) -> Accel {
        let mut accel = if touchpad {
            self.touchpad.accel.clone().resolved()
        } else {
            Accel::default()
        };
        for device in self
            .devices
            .iter()
            .filter(|device| device.matches(name, id))
        {
            accel = accel.overlaid(&device.accel);
        }
        accel
    }

    /// How much to multiply scrolling from the device called `name`, with the vendor and
    /// product `id`, by: the factor from the last `device` block that matches it and gives one,
    /// or 1.
    pub fn device_scroll_factor(&self, name: &str, id: Option<DeviceId>) -> f64 {
        self.devices
            .iter()
            .rev()
            .filter(|device| device.matches(name, id))
            .find_map(|device| device.scroll_factor)
            .unwrap_or(1.0)
    }

    /// Whether any `device` block sets a scroll factor.
    pub fn sets_device_scroll_factor(&self) -> bool {
        self.devices
            .iter()
            .any(|device| device.scroll_factor.is_some())
    }

    /// Whether anything in the config sets pointer acceleration.
    pub fn sets_accel(&self) -> bool {
        self.touchpad.accel != Accel::default()
            || self
                .devices
                .iter()
                .any(|device| device.accel != Accel::default())
    }

    /// What the window rules give `window`: the properties of each rule that matches it, laid
    /// over each other in turn. Group memberships accumulate, while a later setting for
    /// any other property replaces an earlier one. A window whose app ID is
    /// [`MANAGED_APP_ID`] starts out managed, as if a rule ahead of the file's said so.
    pub fn window_properties(&self, window: &WindowNames) -> WindowProperties {
        let mut properties = WindowProperties {
            managed: window.app_id == MANAGED_APP_ID,
            ..WindowProperties::default()
        };
        for rule in self.window_rules.iter().filter(|rule| rule.matches(window)) {
            properties.groups.extend(rule.groups.iter().cloned());
            if let Some(managed) = rule.managed {
                properties.managed = managed;
            }
            if let Some(always_on_top) = rule.always_on_top {
                properties.always_on_top = always_on_top;
            }
            if let Some(full_screen_view) = rule.full_screen_view {
                properties.full_screen_view = full_screen_view;
            }
            if rule.preferred_size.is_some() {
                properties.preferred_size = rule.preferred_size;
            }
            if rule.layout_title.is_some() {
                properties.layout_title = rule.layout_title.clone();
            }
            if rule.layout_name.is_some() {
                properties.layout_name = rule.layout_name.clone();
            }
            if rule.icon.is_some() {
                properties.icon = rule.icon.clone();
            }
            if rule.minimum_width.is_some() {
                properties.minimum_width = rule.minimum_width;
            }
            if rule.minimum_height.is_some() {
                properties.minimum_height = rule.minimum_height;
            }
        }
        properties
    }
}

/// When screens that can run at a variable refresh rate (VRR, or adaptive sync) do, from
/// `vrr "off"`, `vrr "on"` or `vrr "on-demand"`. With VRR on, a screen shows each frame when
/// it's ready rather than at its next fixed refresh, and refreshes as slowly as it can while
/// nothing changes. It only does anything with custco as the root compositor.
///
/// It's off unless the file says otherwise, because having it on can cost power: on some
/// laptop panels it rules out the panel refreshing itself while the picture stands still.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Vrr {
    /// Every screen refreshes at a fixed rate.
    #[default]
    Off,
    /// Every screen that can do VRR does.
    On,
    /// A screen that can do VRR does only while a fullscreen window or a full screen view is
    /// on it, and refreshes at a fixed rate the rest of the time.
    OnDemand,
}

impl Vrr {
    /// The setting as the config file writes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::OnDemand => "on-demand",
        }
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        [Self::Off, Self::On, Self::OnDemand]
            .into_iter()
            .find(|vrr| vrr.name() == text)
    }

    /// Whether a screen that can do VRR should, `occupied` being whether a fullscreen window
    /// or a full screen view is on it.
    pub fn wants(self, occupied: bool) -> bool {
        match self {
            Self::Off => false,
            Self::On => true,
            Self::OnDemand => occupied,
        }
    }
}

/// A rule for the windows it matches, from a node in the `window-rules` block like
/// `window title="^Picture in picture$" command="chrome" { always-on-top; }` or
/// `window title="." app-id="^firefox$" { preferred-size 1600 1000; layout-title "Fox"; }`. A
/// window matches when every pattern the rule gives matches it.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowRule {
    pub title: Pattern,
    /// A window without an app ID has an empty one, which `app-id="^$"` matches.
    pub app_id: Option<Pattern>,
    /// For the command line of the program that opened the window.
    pub command: Option<Pattern>,
    /// Each `group "name"` adds the window to a group.
    pub groups: BTreeSet<String>,
    /// Whether the window is always on top, when the rule says either way.
    pub always_on_top: Option<bool>,
    /// Whether the window is a full screen view into another system, which gets a layout to
    /// itself and fills the screen under the panels, when the rule says either way.
    pub full_screen_view: Option<bool>,
    /// Whether the window is a managed one, which goes in a managed layout rather than on
    /// the desktop, when the rule says either way.
    pub managed: Option<bool>,
    /// How wide and tall the window would like to be, title bar included, in logical pixels,
    /// when the rule says. Used in managed layouts and when sizing a desktop window on a screen
    /// it hasn't been seen on before; a full screen view fills the screen.
    pub preferred_size: Option<(i32, i32)>,
    /// What the task bar and the layout switcher call the window in place of its title, when
    /// the rule says. Each `{title}` in it stands for the window's own title.
    pub layout_title: Option<String>,
    /// What the task bar and the layout switcher call the window's app in place of its process
    /// name, when the rule says, for apps whose process is named after what they're built on,
    /// like `electron`.
    pub layout_name: Option<String>,
    /// The icon the task bar, the switchers and the window lists show for the window, when the
    /// rule says: an icon theme's name for it, or the path of a PNG or SVG file. It goes in
    /// place of the icon the window sets for itself and of its app's.
    pub icon: Option<String>,
    /// The least wide a layout should make the window when it shares the room out, in logical
    /// pixels, when the rule says. It's a hint for windows that are painful any narrower, like
    /// a terminal under 80 columns, and the layout keeps to it where the room allows.
    pub minimum_width: Option<i32>,
    /// The same for how tall, title bar included.
    pub minimum_height: Option<i32>,
}

impl WindowRule {
    pub fn matches(&self, window: &WindowNames) -> bool {
        let matches = |pattern: &Option<Pattern>, text| {
            pattern
                .as_ref()
                .is_none_or(|pattern| pattern.is_match(text))
        };
        self.title.is_match(window.title)
            && matches(&self.app_id, window.app_id)
            && matches(&self.command, window.command)
    }
}

/// What a window rule's patterns are matched against.
#[derive(Debug, Clone, Copy)]
pub struct WindowNames<'a> {
    pub title: &'a str,
    /// Empty for a window without one.
    pub app_id: &'a str,
    /// The command line of the program that opened the window, its arguments separated by
    /// spaces, or empty when it isn't known.
    pub command: &'a str,
}

/// What the window rules give one window.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WindowProperties {
    pub groups: BTreeSet<String>,
    pub always_on_top: bool,
    /// Whether the window is a full screen view into another system.
    pub full_screen_view: bool,
    /// Whether the window is a managed one, which goes in a managed layout rather than on
    /// the desktop.
    pub managed: bool,
    /// The size the window would like to be, title bar included, if any rule gives one. Used
    /// in managed layouts and when sizing a desktop window on a screen it hasn't been seen on
    /// before.
    pub preferred_size: Option<(i32, i32)>,
    /// What the task bar and the layout switcher call the window in place of its title, if
    /// any rule says, with `{title}` still to be filled in.
    pub layout_title: Option<String>,
    /// What the task bar and the layout switcher call the window's app, in place of its
    /// process name, if any rule says.
    pub layout_name: Option<String>,
    /// The icon to show for the window, in place of the one it sets for itself and of its
    /// app's, if any rule says: an icon theme's name for it, or the path of its file.
    pub icon: Option<String>,
    /// The least wide a layout should make the window, title bar included, if any rule says.
    pub minimum_width: Option<i32>,
    /// The same for how tall.
    pub minimum_height: Option<i32>,
}

impl WindowProperties {
    /// What the task bar and the layout switcher call a window with these properties whose
    /// own title is `title`.
    pub fn title_in_layout_list(&self, title: &str) -> String {
        match &self.layout_title {
            Some(layout_title) => layout_title.replace("{title}", title),
            None => title.to_owned(),
        }
    }
}

/// A regular expression from the config file, in the `regex` crate's syntax. As in niri, it
/// matches when it's found anywhere in the text, so one for the whole of the text starts with
/// `^` and ends with `$`.
#[derive(Debug, Clone)]
pub struct Pattern(Regex);

impl Pattern {
    pub(super) fn new(regex: Regex) -> Self {
        Self(regex)
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.0.is_match(text)
    }
}

impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_str() == other.0.as_str()
    }
}

/// The colours of the desktop's task bar, from `layout-bar { ... }`, which is named for the
/// bar that listed the layouts, whose place the task bar took.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutBar {
    /// The bar itself.
    pub background: Color,
    /// A window's button.
    pub button: Color,
    /// The button of the window that has the keyboard.
    pub active_button: Color,
}

impl Default for LayoutBar {
    fn default() -> Self {
        Self {
            background: Color(0xf4, 0xf1, 0xea),
            button: Color(0xcd, 0xc8, 0xba),
            active_button: Color(0x8f, 0xe6, 0xdc),
        }
    }
}

/// A colour, as red, green and blue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color(pub u8, pub u8, pub u8);

impl Color {
    /// A colour written the way CSS writes them in hex, `#rrggbb` or `#rgb`.
    pub(super) fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix('#')?;
        if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let part = |at: usize, len: usize| {
            let part = u8::from_str_radix(&hex[at * len..(at + 1) * len], 16).ok()?;
            Some(if len == 1 { part * 17 } else { part })
        };
        match hex.len() {
            3 => Some(Self(part(0, 1)?, part(1, 1)?, part(2, 1)?)),
            6 => Some(Self(part(0, 2)?, part(1, 2)?, part(2, 2)?)),
            _ => None,
        }
    }
}

/// The pointer's look, from `cursor { ... }`, named as niri's are. Whatever's left out comes
/// from `XCURSOR_THEME` and `XCURSOR_SIZE` as custco found them, or the defaults.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CursorConfig {
    /// The xcursor theme to draw cursors from, like `Adwaita`.
    pub theme: Option<String>,
    /// How big cursors are, in logical pixels, so at a scale of 2 they're drawn twice this.
    pub size: Option<u32>,
}

/// Keyboard settings, from `input { keyboard { ... } }`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Keyboard {
    pub xkb: Xkb,
}

/// The keymap, as xkeyboard-config(7) names, from `input { keyboard { xkb { ... } } }`. Left
/// empty, as niri's is, the settings come from systemd-localed instead, which is what
/// `localectl set-x11-keymap` sets.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Xkb {
    pub rules: String,
    pub model: String,
    pub layout: String,
    pub variant: String,
    pub options: Option<String>,
}

impl Xkb {
    pub fn to_xkb_config(&self) -> XkbConfig<'_> {
        XkbConfig {
            rules: &self.rules,
            model: &self.model,
            layout: &self.layout,
            variant: &self.variant,
            options: self.options.clone(),
        }
    }

    /// Whether xkbcommon can make a keymap out of these settings.
    pub fn compiles(&self) -> bool {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        xkb::Keymap::new_from_names(
            &context,
            &self.rules,
            &self.model,
            &self.layout,
            &self.variant,
            self.options.clone(),
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .is_some()
    }
}

/// Touchpad settings, from `input { touchpad { ... } }`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Touchpad {
    /// Whether two-finger scrolling moves content along with the fingers.
    pub natural_scroll: bool,
    /// Whether tapping clicks, from `tap`. Off by default, and when it's off every kind of tap
    /// is off: one finger, two and three fingers, and tap-and-drag.
    pub tap: bool,
    /// How much to multiply two-finger scrolling by for particular apps, from
    /// `scroll-factor 0.5 app-id="firefox"`, since apps disagree about how far a given amount of
    /// scrolling should go. Each app is named by the app ID its windows give, which is meant to
    /// match the name of its `.desktop` file.
    pub app_scroll_factors: Vec<AppScrollFactor>,
    pub accel: Accel,
}

impl Touchpad {
    /// How much to multiply two-finger scrolling by for the app with `app_id`.
    pub fn scroll_factor(&self, app_id: Option<&str>) -> f64 {
        app_id
            .and_then(|app_id| {
                self.app_scroll_factors
                    .iter()
                    .find(|factor| factor.app_id == app_id)
            })
            .map_or(1.0, |factor| factor.factor)
    }
}

/// Mouse settings, from `input { mouse { ... } }`. They're for every pointer device that isn't
/// a touchpad, so pointing sticks and trackballs too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mouse {
    /// Whether the wheel moves content the way a touchpad with natural scrolling does, so
    /// rolling it towards you brings up what's further down. On unless `natural-scroll #false`
    /// turns it off.
    pub natural_scroll: bool,
}

impl Default for Mouse {
    fn default() -> Self {
        Self {
            natural_scroll: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppScrollFactor {
    pub app_id: String,
    pub factor: f64,
}

/// Settings for one device, from `input { device "name" { ... } }`, or from
/// `input { device "name" id="093a:0274" { ... } }` to tell apart devices with the same name.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    /// The name libinput and the kernel give the device, which `custco --list-devices` lists.
    pub name: String,
    /// The vendor and product, when the block gives them. Without them, the name is enough.
    pub id: Option<DeviceId>,
    pub accel: Accel,
    /// How much to multiply all of the device's scrolling by, from `scroll-factor 1.5`, on top
    /// of any factor for the app being scrolled.
    pub scroll_factor: Option<f64>,
}

impl Device {
    /// Whether this block is for the device called `name`, with the vendor and product `id`.
    pub fn matches(&self, name: &str, id: Option<DeviceId>) -> bool {
        self.name == name && self.id.is_none_or(|wanted| Some(wanted) == id)
    }
}

/// A device's vendor and product, the USB-style IDs the kernel gives every input device,
/// written like `093a:0274` as `custco --list-devices` lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceId {
    pub vendor: u32,
    pub product: u32,
}

impl DeviceId {
    pub(super) fn parse(text: &str) -> Option<Self> {
        let (vendor, product) = text.split_once(':')?;
        let hex = |part: &str| {
            (!part.is_empty() && part.len() <= 4 && part.chars().all(|c| c.is_ascii_hexdigit()))
                .then(|| u32::from_str_radix(part, 16).ok())
                .flatten()
        };
        Some(Self {
            vendor: hex(vendor)?,
            product: hex(product)?,
        })
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{:04x}:{:04x}", self.vendor, self.product)
    }
}

/// Pointer acceleration settings, as libinput has them. Anything left unset is libinput's
/// default for the device.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Accel {
    /// The profile named with `accel-profile`.
    pub profile: Option<Profile>,
    /// From -1 to 1, for the flat and adaptive profiles. The custom one ignores it.
    pub speed: Option<f64>,
    /// The curves for the custom profile, one for each kind of movement.
    pub motion: Option<Curve>,
    pub scroll: Option<Curve>,
    pub fallback: Option<Curve>,
}

impl Accel {
    pub(super) fn has_curves(&self) -> bool {
        self.motion.is_some() || self.scroll.is_some() || self.fallback.is_some()
    }

    /// The profile these settings pick: the one they name, or else the custom one when they
    /// give a curve. So a curve on its own is enough to use it, and naming another profile
    /// switches it off while leaving the curve in the file.
    pub fn chosen_profile(&self) -> Option<Profile> {
        self.profile
            .or_else(|| self.has_curves().then_some(Profile::Custom))
    }

    /// These settings with the profile they pick spelled out.
    fn resolved(mut self) -> Self {
        self.profile = self.chosen_profile();
        self
    }

    /// These settings with `over`'s laid on top. A block that gives any curve gives all of
    /// them, so curves from underneath don't carry through into one that sets its own.
    fn overlaid(self, over: &Accel) -> Accel {
        let curves = if over.has_curves() { over } else { &self };
        Accel {
            profile: over.chosen_profile().or(self.chosen_profile()),
            speed: over.speed.or(self.speed),
            motion: curves.motion.clone(),
            scroll: curves.scroll.clone(),
            fallback: curves.fallback.clone(),
        }
    }

    pub(super) fn curve_mut(&mut self, kind: Movement) -> &mut Option<Curve> {
        match kind {
            Movement::Motion => &mut self.motion,
            Movement::Scroll => &mut self.scroll,
            Movement::Fallback => &mut self.fallback,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Flat,
    Adaptive,
    Custom,
}

/// The kinds of movement libinput's custom profile takes a curve for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Movement {
    /// Moving the pointer.
    Motion,
    /// Scrolling, by two fingers on a touchpad or by a mouse's wheel.
    Scroll,
    /// Everything else, like pinching, and motion or scrolling that has no curve of its own.
    Fallback,
}

/// A curve for the custom profile: the output speeds for input speeds of 0, `step`, 2 × `step`
/// and so on, in device units per millisecond. Between the points libinput interpolates, and
/// past the last one it carries on along the line through the last two.
#[derive(Debug, Clone, PartialEq)]
pub struct Curve {
    pub step: f64,
    pub points: Vec<f64>,
}
