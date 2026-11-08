//! Desktop notifications, through whatever notification daemon the session has, over the
//! freedesktop.org notification spec's D-Bus interface.

use std::{
    collections::HashMap,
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
    let spawned = std::thread::Builder::new()
        .name("notify".into())
        .spawn(move || {
            if let Err(error) = notify(summary, &body) {
                tracing::warn!(%error, summary, "couldn't send a notification");
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "couldn't start a thread to send a notification");
    }
}

fn notify(summary: &str, body: &str) -> zbus::Result<()> {
    let connection = Connection::session()?;
    let replaces = LAST_ID.load(Ordering::Relaxed);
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
            HashMap::<&str, Value>::new(),
            EXPIRE_AFTER,
        ),
    )?;
    let id: u32 = reply.body().deserialize()?;
    LAST_ID.store(id, Ordering::Relaxed);
    Ok(())
}
