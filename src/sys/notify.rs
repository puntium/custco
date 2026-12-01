//! Desktop notifications, through whatever notification daemon the session has, over the
//! freedesktop.org notification spec's D-Bus interface.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
};

use zbus::{blocking::Connection, zvariant::Value};

/// The last notification sent, so the next one replaces it rather than piling up beside it.
static LAST_ID: AtomicU32 = AtomicU32::new(0);

/// How long a notification stays up, in milliseconds.
const EXPIRE_AFTER: i32 = 3000;

/// Pops up a notification, from another thread so that a slow or missing daemon can't hold up
/// the compositor. Failing to send one is only logged.
pub fn send(summary: &'static str, body: String) {
    send_with_image(summary, body, None);
}

/// Pops up a notification that shows the picture in the file at `image`, if there is one and
/// the daemon shows pictures.
pub fn send_with_image(summary: &'static str, body: String, image: Option<PathBuf>) {
    let spawned = std::thread::Builder::new()
        .name("notify".into())
        .spawn(move || {
            if let Err(error) = notify(summary, &body, image) {
                tracing::warn!(%error, summary, "couldn't send a notification");
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "couldn't start a thread to send a notification");
    }
}

fn notify(summary: &str, body: &str, image: Option<PathBuf>) -> zbus::Result<()> {
    let connection = Connection::session()?;
    let replaces = LAST_ID.load(Ordering::Relaxed);
    let image = image.map(|path| path.to_string_lossy().into_owned());
    let mut hints = HashMap::<&str, Value>::new();
    if let Some(image) = &image {
        hints.insert("image-path", Value::from(image.as_str()));
    }
    let reply = connection.call_method(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        Some("org.freedesktop.Notifications"),
        "Notify",
        &(
            "custco",
            replaces,
            "",
            summary,
            body,
            Vec::<&str>::new(),
            hints,
            EXPIRE_AFTER,
        ),
    )?;
    let id: u32 = reply.body().deserialize()?;
    LAST_ID.store(id, Ordering::Relaxed);
    Ok(())
}
