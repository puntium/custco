//! `custco --list-windows`, which lists the windows a running custco has.
//!
//! The running custco listens on a socket of its own, next to its Wayland socket in
//! `XDG_RUNTIME_DIR` and named after it, that only the user can open. Whatever connects is sent
//! the list and hung up on. Nothing is read from a connection, so there's nothing it can ask
//! custco to do.

use std::{
    ffi::OsStr,
    fmt::Write as _,
    io::{ErrorKind, Read, Write as _},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    time::Duration,
};

use smithay::{
    desktop::Window,
    reexports::{
        calloop::{generic::Generic, Interest, LoopHandle, Mode, PostAction},
        wayland_server::Resource,
    },
    utils::{Logical, Size},
};

use crate::{state::State, titlebar};

/// How long a program that asked for the list gets to take it. The list fits in the socket's
/// buffer, so this only comes up for one that never reads.
const SEND_TIMEOUT: Duration = Duration::from_millis(100);

/// A window as the list has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// The number that brings up where it lives: 1 for the desktop, and from 2 for the
    /// layouts. Dialogs and windows shown whatever is up have none.
    pub layout: Option<usize>,
    /// The process that opened it.
    pub pid: Option<i32>,
    pub app_id: Option<String>,
    /// Title bar included, in logical pixels, which is what a window rule's `preferred-size`
    /// takes.
    pub size: Size<i32, Logical>,
    pub title: String,
}

/// Where the custco whose Wayland socket is `wayland_socket` listens.
fn socket_path(wayland_socket: &OsStr) -> Option<PathBuf> {
    let runtime_dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let mut name = OsStr::new("custco-").to_owned();
    name.push(wayland_socket);
    name.push(".sock");
    Some(runtime_dir.join(name))
}

/// Asks the custco that this was run inside for its windows, and gives the list as it's
/// printed.
pub fn ask() -> Result<String, String> {
    let wayland_socket = std::env::var_os("WAYLAND_DISPLAY")
        .ok_or("WAYLAND_DISPLAY isn't set, so there's no custco to ask. Run this inside one.")?;
    let path = socket_path(&wayland_socket).ok_or("XDG_RUNTIME_DIR isn't set")?;
    let mut stream = UnixStream::connect(&path).map_err(|error| {
        format!(
            "couldn't reach custco at {}: {error}. Is {} a custco?",
            path.display(),
            wayland_socket.to_string_lossy(),
        )
    })?;
    let mut text = String::new();
    stream
        .read_to_string(&mut text)
        .map_err(|error| format!("couldn't read the list from custco: {error}"))?;
    Ok(text)
}

/// Takes the socket away again, for when custco quits.
pub fn stop_serving(wayland_socket: &OsStr) {
    if let Some(path) = socket_path(wayland_socket) {
        let _ = std::fs::remove_file(path);
    }
}

impl State {
    /// Starts answering `custco --list-windows`.
    pub fn serve_window_list(&mut self, handle: &LoopHandle<'static, State>) {
        let Some(path) = socket_path(&self.socket_name) else {
            tracing::warn!("XDG_RUNTIME_DIR isn't set, so --list-windows won't work");
            return;
        };
        // The Wayland socket's name is this custco's alone, so a file here is one that an
        // earlier custco left behind.
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).and_then(|listener| {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            listener.set_nonblocking(true)?;
            Ok(listener)
        });
        let listener = match listener {
            Ok(listener) => listener,
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "--list-windows won't work");
                return;
            }
        };
        let source = Generic::new(listener, Interest::READ, Mode::Level);
        let inserted = handle.insert_source(source, |_, listener, state| {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => send(stream, &describe(&state.listed_windows())),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(error) => {
                        tracing::warn!(%error, "failed to take a --list-windows connection");
                        break;
                    }
                }
            }
            Ok(PostAction::Continue)
        });
        if let Err(error) = inserted {
            tracing::warn!(%error, "--list-windows won't work");
        }
    }

    /// Every window there is, in the order they opened.
    fn listed_windows(&self) -> Vec<Listed> {
        let listed = |window: &Window| {
            let (title, app_id) = titlebar::toplevel_names(window);
            let pid = window
                .toplevel()
                .and_then(|toplevel| toplevel.wl_surface().client())
                .and_then(|client| client.get_credentials(&self.display_handle).ok())
                .map(|credentials| credentials.pid);
            let size = window.geometry().size;
            Listed {
                layout: self.home_number(window),
                pid,
                app_id,
                size: (size.w, size.h + titlebar::height(window)).into(),
                title,
            }
        };
        self.layouts.windows().iter().map(listed).collect()
    }
}

/// Sends the list and hangs up, without ever holding custco up for long.
fn send(mut stream: UnixStream, text: &str) {
    let sent = stream
        .set_nonblocking(false)
        .and_then(|()| stream.set_write_timeout(Some(SEND_TIMEOUT)))
        .and_then(|()| stream.write_all(text.as_bytes()));
    if let Err(error) = sent {
        tracing::debug!(%error, "a program asked for the windows and didn't take them");
    }
}

/// The list as it's printed, a window to a line. The title comes last, since it's the one with
/// spaces in it.
pub fn describe(windows: &[Listed]) -> String {
    if windows.is_empty() {
        return "There are no windows.\n".to_owned();
    }
    let or_dash = |text: Option<String>| text.filter(|text| !text.is_empty());
    let rows: Vec<[String; 5]> = windows
        .iter()
        .map(|window| {
            [
                or_dash(window.layout.map(|layout| layout.to_string())),
                or_dash(window.pid.map(|pid| pid.to_string())),
                Some(format!("{}x{}", window.size.w, window.size.h)),
                or_dash(window.app_id.as_deref().map(one_line)),
                or_dash(Some(one_line(&window.title))),
            ]
            .map(|cell| cell.unwrap_or_else(|| "-".to_owned()))
        })
        .collect();
    let headings = ["LAYOUT", "PID", "SIZE", "APP-ID", "TITLE"].map(str::to_owned);

    let mut widths = [0; 5];
    for row in std::iter::once(&headings).chain(&rows) {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut text = String::new();
    for row in std::iter::once(&headings).chain(&rows) {
        let [layout, pid, size, app_id, title] = row;
        let [layout_width, pid_width, size_width, app_id_width, _] = widths;
        let _ = writeln!(
            text,
            "{layout:<layout_width$}  {pid:>pid_width$}  {size:<size_width$}  \
             {app_id:<app_id_width$}  {title}",
        );
    }
    text
}

/// What a window calls itself, kept to its line: a title could otherwise carry a line break
/// and pass the rest of itself off as another window.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(layout: Option<usize>, pid: Option<i32>, app_id: &str, title: &str) -> Listed {
        Listed {
            layout,
            pid,
            app_id: Some(app_id.to_owned()),
            size: (815, 1408).into(),
            title: title.to_owned(),
        }
    }

    #[test]
    fn windows_are_listed_a_line_each_in_columns() {
        let text = describe(&[
            window(
                Some(1),
                Some(636104),
                "google-chrome",
                "New Tab - Google Chrome",
            ),
            window(Some(12), Some(4242), "signal", "Signal"),
        ]);
        assert_eq!(
            text,
            "LAYOUT     PID  SIZE      APP-ID         TITLE\n\
             1       636104  815x1408  google-chrome  New Tab - Google Chrome\n\
             12        4242  815x1408  signal         Signal\n"
        );
    }

    #[test]
    fn whatever_isnt_known_is_a_dash() {
        let text = describe(&[window(None, None, "", "")]);
        assert_eq!(
            text.lines().nth(1),
            Some("-         -  815x1408  -       -")
        );
    }

    #[test]
    fn a_title_cant_pass_itself_off_as_another_window() {
        let text = describe(&[window(
            Some(1),
            Some(7),
            "evil",
            "Mine\n2  1  1x1  bank  Bank",
        )]);
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn no_windows_says_so() {
        assert_eq!(describe(&[]), "There are no windows.\n");
    }
}
