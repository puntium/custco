//! The socket a running custco answers on, for `custco --list-windows` and
//! `custco --watch-frames`.
//!
//! It's next to the Wayland socket in `XDG_RUNTIME_DIR` and named after it, and only the user
//! can open it. A program that connects says in a line what it's after and is sent that. One
//! that says nothing is sent the windows, which is all there was to ask for at first.
//!
//! The name of what's wanted is all that's ever read from a connection. Nothing sent here
//! changes what custco does, beyond what it sends back.

use std::{
    cell::RefCell,
    ffi::OsStr,
    io::{ErrorKind, Read, Write as _},
    net::Shutdown,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

use smithay::reexports::calloop::{
    generic::Generic,
    timer::{TimeoutAction, Timer},
    Interest, LoopHandle, Mode, PostAction,
};

use crate::{ipc::windows, state::State};

/// How long a program that asked for something gets to take it. The window list fits in the
/// socket's buffer, so this only comes up for one that never reads.
const SEND_TIMEOUT: Duration = Duration::from_millis(100);
/// How long a program gets to say what it's after, before it's taken to want the windows.
const PATIENCE: Duration = Duration::from_millis(200);
/// More than this without a line break isn't a request.
const LONGEST_REQUEST: usize = 64;

/// What a program can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// The list of windows, once.
    Windows,
    /// What happens to each frame, for as long as the connection is open.
    Frames,
}

impl Request {
    /// The request that `said` makes, if it's one there is. Saying nothing asks for the windows.
    fn parse(said: &[u8]) -> Option<Self> {
        match said.trim_ascii() {
            b"" | b"windows" => Some(Self::Windows),
            b"frames" => Some(Self::Frames),
            _ => None,
        }
    }

    /// What to send to make the request. Nothing is sent for the windows, so that a custco
    /// from before there were requests, which reads nothing, is left with nothing unread.
    fn line(self) -> &'static str {
        match self {
            Self::Windows => "",
            Self::Frames => "frames\n",
        }
    }
}

/// Where the custco whose Wayland socket is `wayland_socket` listens.
fn socket_path(wayland_socket: &OsStr) -> Option<PathBuf> {
    let runtime_dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let mut name = OsStr::new("custco-").to_owned();
    name.push(wayland_socket);
    name.push(".sock");
    Some(runtime_dir.join(name))
}

/// Connects to the custco that this was run inside and makes `request`. The answer is there
/// to be read from what's returned.
pub fn connect(request: Request) -> Result<UnixStream, String> {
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
    stream
        .write_all(request.line().as_bytes())
        // That's all there is to say, which tells custco not to wait for more.
        .and_then(|()| stream.shutdown(Shutdown::Write))
        .map_err(|error| format!("couldn't ask custco: {error}"))?;
    Ok(stream)
}

/// Takes the socket away again, for when custco quits.
pub fn stop_serving(wayland_socket: &OsStr) {
    if let Some(path) = socket_path(wayland_socket) {
        let _ = std::fs::remove_file(path);
    }
}

impl State {
    /// Starts answering `custco --list-windows` and `custco --watch-frames`.
    pub fn serve_socket(&mut self, handle: &LoopHandle<'static, State>) {
        let Some(path) = socket_path(&self.socket_name) else {
            tracing::warn!(
                "XDG_RUNTIME_DIR isn't set, so --list-windows and --watch-frames won't work"
            );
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
                tracing::warn!(
                    %error,
                    path = %path.display(),
                    "--list-windows and --watch-frames won't work"
                );
                return;
            }
        };
        let source = Generic::new(listener, Interest::READ, Mode::Level);
        let for_connections = handle.clone();
        let inserted = handle.insert_source(source, move |_, listener, _| {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => hear_out(&for_connections, stream),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(error) => {
                        tracing::warn!(%error, "failed to take a connection to custco's socket");
                        break;
                    }
                }
            }
            Ok(PostAction::Continue)
        });
        if let Err(error) = inserted {
            tracing::warn!(%error, "--list-windows and --watch-frames won't work");
        }
    }

    /// Sends a program what it asked for with `said`.
    fn answer(&mut self, stream: UnixStream, said: &[u8]) {
        match Request::parse(said) {
            Some(Request::Windows) => send(stream, &windows::describe(&self.listed_windows())),
            Some(Request::Frames) => self.watch_frames(stream),
            None => send(stream, "custco has nothing by that name to send\n"),
        }
    }
}

/// Waits for a program that connected to say what it's after, without holding custco up, and
/// answers it. One that hasn't said by the time patience runs out gets the windows.
fn hear_out(handle: &LoopHandle<'static, State>, stream: UnixStream) {
    // Two handles on the one connection: one to wait for the request on, and one to answer
    // with, which goes to whichever of the request and the timeout comes first.
    let listening = stream
        .set_nonblocking(true)
        .and_then(|()| stream.try_clone());
    let listening = match listening {
        Ok(listening) => listening,
        Err(error) => {
            tracing::debug!(%error, "couldn't listen to a program on custco's socket");
            return;
        }
    };
    let unanswered = Rc::new(RefCell::new(Some(stream)));

    let source = Generic::new(listening, Interest::READ, Mode::Level);
    let mut said = Vec::new();
    let waiting = unanswered.clone();
    let heard = handle.insert_source(source, move |_, listening, state| {
        let mut reader: &UnixStream = listening;
        let mut buffer = [0; LONGEST_REQUEST];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    said.extend_from_slice(&buffer[..read]);
                    if said.contains(&b'\n') || said.len() > LONGEST_REQUEST {
                        break;
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    return Ok(PostAction::Continue);
                }
                Err(_) => {
                    waiting.borrow_mut().take();
                    return Ok(PostAction::Remove);
                }
            }
        }
        if let Some(stream) = waiting.borrow_mut().take() {
            state.answer(stream, &said);
        }
        Ok(PostAction::Remove)
    });
    let heard = match heard {
        Ok(heard) => heard,
        Err(error) => {
            tracing::debug!(%error, "couldn't listen to a program on custco's socket");
            return;
        }
    };

    let for_removal = handle.clone();
    let timer = handle.insert_source(Timer::from_duration(PATIENCE), move |_, _, state| {
        if let Some(stream) = unanswered.borrow_mut().take() {
            for_removal.remove(heard);
            state.answer(stream, b"");
        }
        TimeoutAction::Drop
    });
    if let Err(error) = timer {
        tracing::debug!(%error, "couldn't time a program on custco's socket");
    }
}

/// Sends `text` and hangs up, without ever holding custco up for long.
fn send(mut stream: UnixStream, text: &str) {
    let sent = stream
        .set_nonblocking(false)
        .and_then(|()| stream.set_write_timeout(Some(SEND_TIMEOUT)))
        .and_then(|()| stream.write_all(text.as_bytes()));
    if let Err(error) = sent {
        tracing::debug!(%error, "a program asked custco for something and didn't take it");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saying_nothing_asks_for_the_windows() {
        assert_eq!(Request::parse(b""), Some(Request::Windows));
        assert_eq!(Request::parse(b"\n"), Some(Request::Windows));
        assert_eq!(Request::parse(b"windows\n"), Some(Request::Windows));
    }

    #[test]
    fn frames_are_asked_for_by_name() {
        assert_eq!(Request::parse(b"frames\n"), Some(Request::Frames));
        assert_eq!(
            Request::parse(Request::Frames.line().as_bytes()),
            Some(Request::Frames)
        );
    }

    #[test]
    fn anything_else_isnt_a_request() {
        assert_eq!(Request::parse(b"quit\n"), None);
        assert_eq!(Request::parse(b"frames please\n"), None);
        assert_eq!(Request::parse(&[b'x'; 200]), None);
    }
}
