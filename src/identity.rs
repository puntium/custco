//! Who a window is: its title and app ID, as its client gives them, and the program behind
//! it, as it was when the window opened. These are what the title bar and the task bar show,
//! and what the config file's window rules go by.

use smithay::{
    desktop::Window,
    wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData},
};

/// The program behind a window, kept in the window's user data.
struct Process {
    name: String,
    command: String,
}

/// Looks up and keeps the name and command line of the program behind a new window, while its
/// process is known to be the one that made it.
pub fn remember_process(window: &Window, pid: Option<i32>) {
    let cmdline = pid.and_then(|pid| std::fs::read(format!("/proc/{pid}/cmdline")).ok());
    let process = Process {
        name: pid
            .and_then(|pid| process_name(pid, cmdline.as_deref()))
            .unwrap_or_default(),
        command: cmdline.as_deref().map(command_line).unwrap_or_default(),
    };
    window.user_data().insert_if_missing(|| process);
}

/// The name of the program `pid` is running now, or nothing if it can't be read.
pub(crate) fn process_name_of_pid(pid: i32) -> String {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok();
    process_name(pid, cmdline.as_deref()).unwrap_or_default()
}

/// The name of the program behind `window`, as remembered when it opened.
pub(crate) fn process_name_of(window: &Window) -> String {
    window
        .user_data()
        .get::<Process>()
        .map(|process| process.name.clone())
        .unwrap_or_default()
}

/// The command line of the program behind `window`, as remembered when it opened: the program
/// as it was started, path included, and its arguments, separated by spaces. Empty when it
/// isn't known.
pub(crate) fn command_of(window: &Window) -> String {
    window
        .user_data()
        .get::<Process>()
        .map(|process| process.command.clone())
        .unwrap_or_default()
}

/// The program `pid` is running, from its `/proc/<pid>/cmdline` if that could be read, or
/// failing that from the kernel's short name for it.
fn process_name(pid: i32, cmdline: Option<&[u8]>) -> Option<String> {
    let name = cmdline.and_then(program_name).or_else(|| {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        Some(comm.trim().to_string())
    })?;
    Some(unwrapped(&name).to_string())
}

/// The file name of the program in a `/proc/<pid>/cmdline`. That's normally the arguments
/// separated by nulls, but programs like Chrome rewrite it into one string with spaces, so the
/// program is only up to the first space.
fn program_name(cmdline: &[u8]) -> Option<String> {
    let first = cmdline.split(|&byte| byte == 0).next()?;
    let command = String::from_utf8_lossy(first);
    let program = command.split_whitespace().next()?;
    let name = program.rsplit('/').next()?;
    (!name.is_empty()).then(|| name.to_string())
}

/// A `/proc/<pid>/cmdline` as one line, with spaces for the nulls between its arguments.
fn command_line(cmdline: &[u8]) -> String {
    let arguments: Vec<_> = cmdline
        .split(|&byte| byte == 0)
        .map(String::from_utf8_lossy)
        .collect();
    arguments.join(" ").trim_end().to_string()
}

/// The program behind a Nix wrapper, which runs `foo` as `.foo-wrapped`.
fn unwrapped(name: &str) -> &str {
    name.strip_prefix('.')
        .and_then(|name| name.strip_suffix("-wrapped"))
        .unwrap_or(name)
}

/// A window's title and app ID.
pub(crate) fn toplevel_names(window: &Window) -> (String, Option<String>) {
    window
        .toplevel()
        .and_then(|toplevel| {
            with_states(toplevel.wl_surface(), |states| {
                let data = states.data_map.get::<XdgToplevelSurfaceData>()?;
                let data = data.lock().ok()?;
                Some((data.title.clone().unwrap_or_default(), data.app_id.clone()))
            })
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_process_name_is_just_the_program() {
        let args = b"/nix/store/abc-ghostty/bin/ghostty\0--gtk-single-instance=false\0";
        assert_eq!(program_name(args).as_deref(), Some("ghostty"));
        // Chrome turns its command line into one string.
        let chrome =
            b"/opt/google/chrome/chrome --user-data-dir=/tmp/chrome-profile --no-first-run\0";
        assert_eq!(program_name(chrome).as_deref(), Some("chrome"));
        assert_eq!(program_name(b"foot").as_deref(), Some("foot"));
        assert_eq!(program_name(b"").as_deref(), None);
    }

    #[test]
    fn the_command_line_is_the_program_and_its_arguments() {
        let args = b"/nix/store/abc-ghostty/bin/ghostty\0--gtk-single-instance=false\0";
        assert_eq!(
            command_line(args),
            "/nix/store/abc-ghostty/bin/ghostty --gtk-single-instance=false"
        );
        // Chrome turns its command line into one string, padded out with nulls.
        assert_eq!(
            command_line(b"/opt/google/chrome/chrome --no-first-run\0\0\0"),
            "/opt/google/chrome/chrome --no-first-run"
        );
        assert_eq!(command_line(b""), "");
    }

    #[test]
    fn nix_wrappers_show_the_program_they_wrap() {
        assert_eq!(unwrapped(".ghostty-wrapped"), "ghostty");
        assert_eq!(unwrapped("ghostty"), "ghostty");
        assert_eq!(unwrapped(".hidden"), ".hidden");
    }
}
