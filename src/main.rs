mod accel;
mod arrange;
mod attention;
mod backend;
mod badges;
mod bar;
mod blur;
mod brightness;
mod capture;
mod claim;
mod config;
mod cursor;
mod devices;
mod dialogs;
mod drag_icon;
mod fade;
mod finder;
mod fit;
mod frame_log;
mod fullscreen;
mod geometry;
mod globals;
mod grabs;
mod handlers;
mod handles;
mod held_commits;
mod icons;
mod identity;
mod ime;
mod input;
mod join;
mod launch;
mod layers;
mod layout_switcher;
mod layouts;
mod lid;
mod locale1;
mod notices;
mod notify;
mod overlay;
mod paint;
mod picker;
mod placement;
mod pointer_lock;
mod power_key;
mod protocols;
mod reload;
mod resize;
mod rules;
mod scene;
mod screen_memory;
mod screenshot;
mod scroll_move;
mod shell_click;
mod snap;
mod socket;
mod squeeze;
mod stack;
mod state;
mod summon;
mod super_hover;
mod switcher;
mod tablet;
mod titlebar;
mod toplevel_drag;
mod toplevel_icon;
mod toplevel_management;
mod toplevels;
mod transition;
mod watchdog;
mod windows;

use std::{ffi::OsStr, process::Command};

use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

use crate::state::State;

const USAGE: &str = "usage: custco [--session | --list-devices | --list-windows | --watch-frames]

Runs as a window inside the current Wayland session.

  --session       run as the root compositor of this login session, taking over
                  its screens and input devices
  --list-devices  list the pointer devices, by the names the config file's
                  `device` blocks match, and exit
  --list-windows  list the windows of the custco this is run inside, with each
                  one's layout, process ID, size, app ID and title, and exit
  --watch-frames  print a line of JSON each time the custco this is run inside
                  draws a frame and each time one reaches a screen, until
                  interrupted. custco notes none of this down otherwise";

/// What gets passed on to services that dbus starts, so that they can find this session.
const SESSION_VARIABLES: [(&str, &str); 3] = [
    ("XDG_CURRENT_DESKTOP", "custco"),
    ("XDG_SESSION_DESKTOP", "custco"),
    ("XDG_SESSION_TYPE", "wayland"),
];

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    Nested,
    Session,
    ListDevices,
    ListWindows,
    WatchFrames,
}

/// Works out the mode. Taking over the screens always has to be asked for, so that nothing
/// run from a script or over ssh can do it by accident.
fn parse_mode(
    mut args: impl Iterator<Item = String>,
    inside_wayland: bool,
) -> Result<Mode, String> {
    let mode = match args.next().as_deref() {
        None => Mode::Nested,
        Some("--session") => Mode::Session,
        Some("--list-devices") => Mode::ListDevices,
        Some("--list-windows") => Mode::ListWindows,
        Some("--watch-frames") => Mode::WatchFrames,
        Some(argument) => return Err(format!("unknown argument {argument}\n\n{USAGE}")),
    };
    if let Some(argument) = args.next() {
        return Err(format!("unknown argument {argument}\n\n{USAGE}"));
    }
    if mode == Mode::Session && inside_wayland {
        return Err(
            "--session is for starting a session, but this is already inside one. \
                    Leave out --session to run nested."
                .into(),
        );
    }
    Ok(mode)
}

fn export_session_environment(socket_name: &OsStr) {
    std::env::set_var("WAYLAND_DISPLAY", socket_name);
    for (name, value) in SESSION_VARIABLES {
        std::env::set_var(name, value);
    }

    let status = Command::new("dbus-update-activation-environment")
        .arg("--systemd")
        .arg("WAYLAND_DISPLAY")
        .args(SESSION_VARIABLES.map(|(name, _)| name))
        .status();
    if !status.as_ref().is_ok_and(|status| status.success()) {
        tracing::warn!(
            ?status,
            "failed to update the activation environment, so portals may not work"
        );
    }
}

/// Brings up graphical-session.target, through custco-session.target, so the user services
/// that belong to a graphical session start with this one. Those still running from an earlier
/// session are stopped first, even if it never brought the target up or custco crashed, so they
/// start afresh with this session's environment and see what changed since, such as portal
/// backends a system switch installed. The user's systemd outlives a quick logout and login, so
/// without this they'd carry on from one session to the next.
fn start_graphical_session() {
    // This one waits, so that the start below doesn't cancel it.
    systemctl(&["stop", "graphical-session.target"]);
    systemctl(&["start", "--no-block", "custco-session.target"]);
}

/// Stops the services that belong to this session. If custco dies without getting here, the
/// next custco stops them instead.
fn end_graphical_session() {
    systemctl(&["stop", "--no-block", "graphical-session.target"]);
}

fn systemctl(args: &[&str]) {
    let status = Command::new("systemctl").arg("--user").args(args).status();
    if !status.as_ref().is_ok_and(|status| status.success()) {
        tracing::warn!(?args, ?status, "systemctl --user failed");
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let inside_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let mode = parse_mode(std::env::args().skip(1), inside_wayland)?;
    if mode == Mode::ListDevices {
        print!("{}", devices::describe(&devices::list()?));
        return Ok(());
    }
    if mode == Mode::ListWindows {
        print!("{}", windows::ask()?);
        return Ok(());
    }
    if mode == Mode::WatchFrames {
        frame_log::watch()?;
        return Ok(());
    }

    let mut event_loop: EventLoop<State> = EventLoop::try_new()?;
    let display: Display<State> = Display::new()?;

    let mut startup = reload::startup();
    let config = std::mem::take(&mut startup.config);
    let mut state = match mode {
        Mode::Nested => backend::wayland::start(&mut event_loop, display, config)?,
        Mode::Session => {
            let state = backend::udev::start(&mut event_loop, display, config)?;
            export_session_environment(&state.socket_name);
            state.export_cursor_environment();
            start_graphical_session();
            state
        }
        Mode::ListDevices | Mode::ListWindows | Mode::WatchFrames => {
            unreachable!("asking a running custco doesn't start one")
        }
    };

    tracing::info!(socket = ?state.socket_name, "custco is running");

    for argv in &state.config.spawn_at_startup {
        tracing::info!(command = ?argv, "starting a spawn-at-startup program");
        state.spawn_argv(argv);
    }
    state.watch_config(&event_loop.handle(), startup);
    state.serve_socket(&event_loop.handle());

    // From here on the loop is expected to keep coming round, which starting up didn't.
    let watchdog = watchdog::start(&event_loop.handle());

    // This can't wait for the next frame, since there are none while on another VT.
    let result = event_loop.run(None, &mut state, |state| {
        state.settle_pointer_constraint();
        state.refresh_toplevel_management();
        let _ = state.display_handle.flush_clients();
    });
    // Quitting can take as long as it likes.
    drop(watchdog);
    socket::stop_serving(&state.socket_name);
    if mode == Mode::Session {
        end_graphical_session();
    }
    Ok(result?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(args: &[&str], inside_wayland: bool) -> Result<Mode, String> {
        parse_mode(args.iter().map(|arg| arg.to_string()), inside_wayland)
    }

    #[test]
    fn running_with_no_arguments_never_takes_over_the_screens() {
        assert_eq!(mode(&[], true), Ok(Mode::Nested));
        assert_eq!(mode(&[], false), Ok(Mode::Nested));
    }

    #[test]
    fn a_session_has_to_be_asked_for() {
        assert_eq!(mode(&["--session"], false), Ok(Mode::Session));
    }

    #[test]
    fn a_session_wont_start_inside_another_one() {
        assert!(mode(&["--session"], true).is_err());
    }

    #[test]
    fn devices_can_be_listed_from_anywhere() {
        assert_eq!(mode(&["--list-devices"], true), Ok(Mode::ListDevices));
        assert_eq!(mode(&["--list-devices"], false), Ok(Mode::ListDevices));
    }

    #[test]
    fn windows_can_be_listed_from_inside_a_session() {
        assert_eq!(mode(&["--list-windows"], true), Ok(Mode::ListWindows));
    }

    #[test]
    fn frames_can_be_watched_from_inside_a_session() {
        assert_eq!(mode(&["--watch-frames"], true), Ok(Mode::WatchFrames));
    }

    #[test]
    fn unknown_arguments_are_refused() {
        assert!(mode(&["--tty"], false).is_err());
        assert!(mode(&["--session", "--session"], false).is_err());
    }
}
