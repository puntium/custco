//! The counts apps want shown on their icons, like a chat app's unread messages.
//!
//! Wayland has no protocol for this. What apps use instead is a D-Bus signal left over from
//! Ubuntu's Unity, `com.canonical.Unity.LauncherEntry.Update`, which they broadcast on the
//! session bus for whichever launcher or task bar is listening: Plasma's, GNOME's Dash to Dock,
//! and here custco. Telegram, Thunderbird, Chromium and Electron apps and others send it. The
//! signal names the app by its desktop file, as `application://org.telegram.desktop.desktop`,
//! and carries whichever of the app's properties have changed. `count` and `count-visible` are
//! the ones used here.
//!
//! A count is drawn as a tag on the corner of the app's icon, on the task bar and in the two
//! switchers (or at the right hand end of the button, on the slim task bar, where the icon is
//! too small to carry one), on every window of that app. An app's count is forgotten when the app leaves the
//! bus. There's no asking an app what its count is, so the count of an app that was already
//! running when custco started isn't known until it next changes.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Mutex,
};

use smithay::reexports::calloop::channel::Sender;
use zbus::{
    blocking::{fdo::DBusProxy, Connection, MessageIterator},
    message::Type,
    zvariant::{OwnedValue, Value},
    MatchRule,
};

use crate::{
    bar::{baseline, slab},
    icons,
    titlebar::{rgb, Canvas, Rgb, Text, TitlebarPainter, INK},
};

const INTERFACE: &str = "com.canonical.Unity.LauncherEntry";
const BUS: &str = "org.freedesktop.DBus";

/// What a tag is filled with, and the colour of the number on it.
const FILL: Rgb = rgb(0xe0353b);
const NUMBER: Rgb = rgb(0xffffff);
/// The size of the number, as a share of the icon's and within limits, in logical pixels.
const NUMBER_SHARE: f32 = 0.4;
const NUMBER_SIZE: (f32, f32) = (8.0, 13.0);
/// Counts past this are shown as this and a plus.
const MOST: u32 = 99;

/// What an app has said about its count.
struct Entry {
    /// The bus name of whoever said it.
    sender: String,
    /// The `StartupWMClass` of the app's desktop file, for an app whose windows go by that
    /// rather than by the desktop file's name.
    wm_class: Option<String>,
    count: i64,
    visible: bool,
}

/// Every app's count, by the name of its desktop file, without the `.desktop`.
#[derive(Default)]
struct Badges(BTreeMap<String, Entry>);

/// What an `Update` signal says about a count. Either part can be left out.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Update {
    count: Option<i64>,
    visible: Option<bool>,
}

impl Update {
    fn from_properties(properties: &HashMap<String, OwnedValue>) -> Self {
        let count = properties.get("count").and_then(|value| match &**value {
            Value::I64(count) => Some(*count),
            Value::U64(count) => i64::try_from(*count).ok(),
            Value::I32(count) => Some(i64::from(*count)),
            Value::U32(count) => Some(i64::from(*count)),
            _ => None,
        });
        let visible = properties
            .get("count-visible")
            .and_then(|value| match &**value {
                Value::Bool(visible) => Some(*visible),
                _ => None,
            });
        Self { count, visible }
    }
}

/// The desktop file an `Update` signal's first argument names, without the `.desktop`.
fn desktop_id(app_uri: &str) -> Option<&str> {
    let file = app_uri.strip_prefix("application://")?;
    let id = file.strip_suffix(".desktop").unwrap_or(file);
    (!id.is_empty()).then_some(id)
}

impl Badges {
    /// Takes in what `sender` said about the app `id`. `wm_class` is asked for the first time
    /// an app is heard from. Returns whether the count that's shown changed.
    fn update(
        &mut self,
        sender: &str,
        id: &str,
        update: Update,
        wm_class: impl FnOnce() -> Option<String>,
    ) -> bool {
        let before = self.shown(id);
        let entry = self.0.entry(id.to_owned()).or_insert_with(|| Entry {
            sender: sender.to_owned(),
            wm_class: wm_class(),
            count: 0,
            visible: false,
        });
        sender.clone_into(&mut entry.sender);
        if let Some(count) = update.count {
            entry.count = count;
        }
        if let Some(visible) = update.visible {
            entry.visible = visible;
        }
        self.shown(id) != before
    }

    /// Forgets what `sender` said, now that it's gone. Returns whether a count that was shown
    /// went with it.
    fn forget(&mut self, sender: &str) -> bool {
        let shown = |entry: &Entry| entry.sender == sender && entry.shown().is_some();
        let changed = self.0.values().any(shown);
        self.0.retain(|_, entry| entry.sender != sender);
        changed
    }

    fn shown(&self, id: &str) -> Option<u32> {
        self.0.get(id).and_then(Entry::shown)
    }

    /// The count to show on the windows whose app ID is `app_id`.
    fn count_for(&self, app_id: &str) -> Option<u32> {
        let named = self
            .0
            .iter()
            .find(|(id, _)| id.eq_ignore_ascii_case(app_id))
            .and_then(|(_, entry)| entry.shown());
        named.or_else(|| {
            let is_class = |class: &String| class.eq_ignore_ascii_case(app_id);
            self.0
                .values()
                .filter(|entry| entry.wm_class.as_ref().is_some_and(is_class))
                .find_map(Entry::shown)
        })
    }
}

impl Entry {
    fn shown(&self) -> Option<u32> {
        (self.visible && self.count > 0).then(|| u32::try_from(self.count).unwrap_or(u32::MAX))
    }
}

/// Written by the thread that listens to the bus, and read when icons are drawn.
static BADGES: Mutex<Badges> = Mutex::new(Badges(BTreeMap::new()));

fn badges() -> std::sync::MutexGuard<'static, Badges> {
    BADGES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The count to show on the icon of a window whose app ID is `app_id`, if its app has one.
pub fn of(app_id: Option<&str>) -> Option<u32> {
    badges().count_for(app_id?)
}

/// Follows the counts apps announce on the session bus, from another thread, and sends word
/// each time one that's shown changes. Without a session bus there are no counts.
pub fn watch(changed: Sender<()>) {
    let spawned = std::thread::Builder::new()
        .name("badges".into())
        .spawn(move || {
            if let Err(error) = follow(&changed) {
                tracing::warn!(
                    %error,
                    "couldn't follow the session bus for the counts apps put on their icons, \
                     so none are shown"
                );
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "couldn't start a thread to follow the counts on apps' icons");
    }
}

fn follow(changed: &Sender<()>) -> zbus::Result<()> {
    let connection = Connection::session()?;
    let updates = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface(INTERFACE)?
        .member("Update")?
        .build();
    // Names that have lost their owner, which is every app that leaves the bus.
    let gone = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(BUS)?
        .interface(BUS)?
        .member("NameOwnerChanged")?
        .arg(2, "")?
        .build();
    let messages = MessageIterator::from(&connection);
    let bus = DBusProxy::new(&connection)?;
    bus.add_match_rule(updates)?;
    bus.add_match_rule(gone)?;
    tracing::info!("listening for the counts apps put on their icons ({INTERFACE})");

    for message in messages {
        let message = message?;
        let header = message.header();
        if header.message_type() != Type::Signal {
            continue;
        }
        let interface = header.interface().map(|interface| interface.as_str());
        let member = header.member().map(|member| member.as_str());
        let sender = header.sender().map(|sender| sender.as_str());
        let changed_now = match (interface, member, sender) {
            (Some(INTERFACE), Some("Update"), Some(sender)) => {
                type Body = (String, HashMap<String, OwnedValue>);
                match message.body().deserialize::<Body>() {
                    Ok((app_uri, properties)) => updated(sender, &app_uri, &properties),
                    Err(error) => {
                        tracing::debug!(%error, sender, "a count update that can't be read");
                        false
                    }
                }
            }
            (Some(BUS), Some("NameOwnerChanged"), Some(BUS)) => {
                match message.body().deserialize::<(String, String, String)>() {
                    Ok((name, _, new_owner)) if new_owner.is_empty() => badges().forget(&name),
                    _ => false,
                }
            }
            _ => false,
        };
        if changed_now && changed.send(()).is_err() {
            break;
        }
    }
    Ok(())
}

/// Takes in an `Update` signal. Returns whether the count that's shown changed.
fn updated(sender: &str, app_uri: &str, properties: &HashMap<String, OwnedValue>) -> bool {
    let Some(id) = desktop_id(app_uri) else {
        tracing::debug!(
            sender,
            app_uri,
            "a count update that doesn't name a desktop file"
        );
        return false;
    };
    let update = Update::from_properties(properties);
    if update == Update::default() {
        // Progress, or urgency, which aren't shown.
        return false;
    }
    // Looked up before taking the lock, since it reads files. Only a new app's is used.
    let known = badges().0.contains_key(id);
    let wm_class = if known {
        None
    } else {
        icons::startup_wm_class(id)
    };
    let mut badges = badges();
    let changed = badges.update(sender, id, update, || wm_class.clone());
    let shown = badges.shown(id);
    drop(badges);
    if !known {
        tracing::info!(
            app = id,
            sender,
            wm_class = wm_class.as_deref().unwrap_or(""),
            count = update.count,
            visible = update.visible,
            "an app has started putting a count on its icon"
        );
    } else if changed {
        tracing::debug!(app = id, ?shown, "the count on an app's icon changed");
    }
    changed
}

/// What a count is written as.
fn label(count: u32) -> String {
    if count > MOST {
        format!("{MOST}+")
    } else {
        count.to_string()
    }
}

/// A count written on a tag, ready to be drawn.
pub(crate) struct Tag {
    number: Text,
    /// The size of the number, in logical pixels, and the canvas's scale.
    size: f32,
    s: f32,
    pub width: i32,
    pub height: i32,
}

impl Tag {
    /// A tag for `count`, with the number `size` logical pixels high, on a canvas at a scale
    /// of `s`.
    pub(crate) fn new(text: &mut TitlebarPainter, count: u32, size: f32, s: f32) -> Self {
        let number = text.shape_narrow(&label(count), size * s, 0.0);
        let height = (size * 1.5 * s).round() as i32;
        let side = (size * 0.35 * s).round() as i32;
        let width = (number.width().ceil() as i32 + 2 * side).max(height);
        Self {
            number,
            size,
            s,
            width,
            height,
        }
    }

    /// Draws the tag with its top right corner at (`right`, `top`), its colour put through
    /// `tint` if there is one.
    pub(crate) fn draw(
        &self,
        canvas: &mut Canvas,
        text: &mut TitlebarPainter,
        right: i32,
        top: i32,
        tint: Option<fn(Rgb) -> Rgb>,
    ) {
        let line = (self.s as i32).max(1);
        let (left, bottom) = (right - self.width, top + self.height);
        let fill = tint.map_or(FILL, |tint| tint(FILL));
        slab(canvas, left, top, right, bottom, line, INK, fill);
        let x = (left + right) as f32 / 2.0 - self.number.width() / 2.0;
        let y = baseline(top, bottom, self.size, self.s);
        text.draw_text_in(canvas, &self.number, x, y, NUMBER, 1.0);
    }
}

/// Draws `count` as a tag on the top right corner of an icon `icon` pixels across, whose top
/// right corner is at (`icon_right`, `icon_top`), sticking out of it a little. `s` is the
/// canvas's scale, and `tint` what the icon's colours were put through, if anything.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint(
    canvas: &mut Canvas,
    text: &mut TitlebarPainter,
    count: u32,
    icon_right: i32,
    icon_top: i32,
    icon: i32,
    s: f32,
    tint: Option<fn(Rgb) -> Rgb>,
) {
    let size = (icon as f32 / s * NUMBER_SHARE).clamp(NUMBER_SIZE.0, NUMBER_SIZE.1);
    let tag = Tag::new(text, count, size, s);
    let out = tag.height / 3;
    tag.draw(canvas, text, icon_right + out, icon_top - out, tint);
}

#[cfg(test)]
mod tests {
    use super::*;

    const TELEGRAM: &str = "org.telegram.desktop";

    fn count(count: i64, visible: bool) -> Update {
        Update {
            count: Some(count),
            visible: Some(visible),
        }
    }

    #[test]
    fn the_app_is_the_desktop_file_the_signal_names() {
        let uri = "application://org.telegram.desktop.desktop";
        assert_eq!(desktop_id(uri), Some(TELEGRAM));
        assert_eq!(desktop_id("application://firefox"), Some("firefox"));
        assert_eq!(desktop_id("application://"), None);
        assert_eq!(desktop_id("org.telegram.desktop.desktop"), None);
    }

    #[test]
    fn a_count_shows_on_its_apps_windows_while_its_visible_and_not_zero() {
        let mut badges = Badges::default();
        assert!(badges.update(":1.5", TELEGRAM, count(3, true), || None));
        assert_eq!(badges.count_for(TELEGRAM), Some(3));
        assert_eq!(badges.count_for("Org.Telegram.Desktop"), Some(3));
        assert_eq!(badges.count_for("org.telegram"), None);
        // The same again changes nothing.
        assert!(!badges.update(":1.5", TELEGRAM, count(3, true), || None));
        assert!(badges.update(":1.5", TELEGRAM, count(0, true), || None));
        assert_eq!(badges.count_for(TELEGRAM), None);
        assert!(badges.update(":1.5", TELEGRAM, count(4, true), || None));
        assert!(badges.update(":1.5", TELEGRAM, count(4, false), || None));
        assert_eq!(badges.count_for(TELEGRAM), None);
    }

    #[test]
    fn an_update_only_changes_what_it_mentions() {
        let mut badges = Badges::default();
        let only_count = |count| Update {
            count: Some(count),
            visible: None,
        };
        let only_visible = |visible| Update {
            count: None,
            visible: Some(visible),
        };
        // A count isn't shown until the app says it's visible.
        assert!(!badges.update(":1.5", TELEGRAM, only_count(7), || None));
        assert_eq!(badges.count_for(TELEGRAM), None);
        assert!(badges.update(":1.5", TELEGRAM, only_visible(true), || None));
        assert_eq!(badges.count_for(TELEGRAM), Some(7));
        assert!(badges.update(":1.5", TELEGRAM, only_count(8), || None));
        assert_eq!(badges.count_for(TELEGRAM), Some(8));
    }

    #[test]
    fn a_count_goes_when_the_app_leaves_the_bus() {
        let mut badges = Badges::default();
        badges.update(":1.5", TELEGRAM, count(3, true), || None);
        badges.update(":1.9", "thunderbird", count(2, true), || None);
        assert!(!badges.forget(":1.7"));
        assert!(badges.forget(":1.5"));
        assert_eq!(badges.count_for(TELEGRAM), None);
        assert_eq!(badges.count_for("thunderbird"), Some(2));
        // One that wasn't showing a count goes quietly.
        badges.update(":1.9", "thunderbird", count(0, true), || None);
        assert!(!badges.forget(":1.9"));
    }

    #[test]
    fn windows_that_go_by_the_desktop_files_wm_class_get_the_count() {
        let mut badges = Badges::default();
        let class = || Some("spotify".to_owned());
        badges.update(":1.5", "com.spotify.Client", count(1, true), class);
        assert_eq!(badges.count_for("Spotify"), Some(1));
        assert_eq!(badges.count_for("com.spotify.Client"), Some(1));
        // The class is only asked for the first time.
        let update = count(2, true);
        badges.update(":1.5", "com.spotify.Client", update, || unreachable!());
        assert_eq!(badges.count_for("spotify"), Some(2));
    }

    #[test]
    fn the_properties_are_read_whatever_kind_of_number_the_count_is() {
        let properties = |count: Value<'static>| {
            HashMap::from([
                ("count".to_owned(), OwnedValue::try_from(count).unwrap()),
                ("count-visible".to_owned(), OwnedValue::from(true)),
                ("progress".to_owned(), OwnedValue::from(0.5)),
            ])
        };
        assert_eq!(
            Update::from_properties(&properties(Value::I64(12))),
            count(12, true)
        );
        assert_eq!(
            Update::from_properties(&properties(Value::I32(12))),
            count(12, true)
        );
        assert_eq!(
            Update::from_properties(&properties(Value::U32(12))),
            count(12, true)
        );
        let progress = HashMap::from([("progress".to_owned(), OwnedValue::from(0.5))]);
        assert_eq!(Update::from_properties(&progress), Update::default());
    }

    #[test]
    fn big_counts_are_cut_short() {
        assert_eq!(label(7), "7");
        assert_eq!(label(99), "99");
        assert_eq!(label(100), "99+");
        assert_eq!(label(u32::MAX), "99+");
    }
}
