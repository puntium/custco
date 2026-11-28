//! Who a window is: its title and app ID, as its client gives them, and the program behind
//! it, as it was when the window opened. These are what the title bar and the task bar show,
//! and what the config file's window rules go by.
//!
//! What the rules make of a window is worked out here too, and kept with the window, since
//! it's asked for every frame by the task bar and whenever a layout's windows are arranged,
//! and working it out means trying every rule's patterns on the window.

use std::cell::RefCell;

use smithay::{
    desktop::Window,
    wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData},
};

use crate::{
    config::{WindowNames, WindowProperties},
    state::State,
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

/// Something worked out from a window's title and app ID and from the window rules, kept
/// with what it was worked out from, to tell when it has to be worked out again.
struct Answer<T> {
    title: String,
    app_id: String,
    /// Which window rules these were, as `State::rules_version` counts them.
    rules: u64,
    value: T,
}

/// What `work_out` makes of a window with this title and app ID under the window rules numbered
/// `rules`, which is what `kept` has if that's what it was worked out from. `work_out` has to
/// depend on nothing else that changes: then this is always what it would give.
fn answer<T: Clone>(
    kept: &mut Option<Answer<T>>,
    title: &str,
    app_id: &str,
    rules: u64,
    work_out: impl FnOnce() -> T,
) -> T {
    let fresh = |answer: &&Answer<T>| {
        answer.rules == rules && answer.title == title && answer.app_id == app_id
    };
    if let Some(answer) = kept.as_ref().filter(fresh) {
        return answer.value.clone();
    }
    let value = work_out();
    *kept = Some(Answer {
        title: title.to_owned(),
        app_id: app_id.to_owned(),
        rules,
        value: value.clone(),
    });
    value
}

impl State {
    /// What the config file's window rules give `window`, as it is now. It's worked out when
    /// the window's title or app ID has changed since it was last asked for, or the rules
    /// have, and otherwise it's what was worked out then. The window's command, which is the
    /// other thing a rule can go by, is the same for as long as the window is there.
    pub fn window_properties_of(&self, window: &Window) -> WindowProperties {
        let (title, app_id) = toplevel_names(window);
        let app_id = app_id.unwrap_or_default();
        let kept = window
            .user_data()
            .get_or_insert(|| RefCell::new(None::<Answer<WindowProperties>>));
        let work_out = || {
            self.config.window_properties(&WindowNames {
                title: &title,
                app_id: &app_id,
                command: &command_of(window),
            })
        };
        answer(
            &mut kept.borrow_mut(),
            &title,
            &app_id,
            self.rules_version,
            work_out,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// Asks for an answer the way `window_properties_of` does, with `worked_out` counting how
    /// often it had to be worked out. The answer is the names and the rules put together, so
    /// that a stale one shows.
    fn ask(
        kept: &mut Option<Answer<String>>,
        worked_out: &Cell<u32>,
        title: &str,
        app_id: &str,
        rules: u64,
    ) -> String {
        answer(kept, title, app_id, rules, || {
            worked_out.set(worked_out.get() + 1);
            format!("{title}|{app_id}|{rules}")
        })
    }

    #[test]
    fn an_answer_is_worked_out_once_while_nothing_it_goes_by_changes() {
        let (mut kept, worked_out) = (None, Cell::new(0));
        for _ in 0..3 {
            let answer = ask(&mut kept, &worked_out, "notes", "editor", 0);
            assert_eq!(answer, "notes|editor|0");
        }
        assert_eq!(worked_out.get(), 1);
    }

    #[test]
    fn an_answer_is_worked_out_again_when_what_it_goes_by_changes() {
        let (mut kept, worked_out) = (None, Cell::new(0));
        // Each differs from the one before in one thing: the title, the app ID, the rules,
        // and then the title back to what it was at first.
        let asked = [
            ("notes", "editor", 0),
            ("todo", "editor", 0),
            ("todo", "viewer", 0),
            ("todo", "viewer", 1),
            ("notes", "viewer", 1),
        ];
        for (count, (title, app_id, rules)) in (1..).zip(asked) {
            let answer = ask(&mut kept, &worked_out, title, app_id, rules);
            assert_eq!(answer, format!("{title}|{app_id}|{rules}"));
            assert_eq!(worked_out.get(), count);
        }
    }

    #[test]
    fn a_kept_answer_is_always_what_working_it_out_would_give() {
        let (mut kept, worked_out) = (None, Cell::new(0));
        let titles = ["a", "b", "a", "a", "b", "b", "a"];
        let app_ids = ["x", "x", "y", "y", "x", "x", "x"];
        let rules = [0, 0, 0, 1, 1, 1, 2];
        for ((title, app_id), rules) in titles.into_iter().zip(app_ids).zip(rules) {
            for _ in 0..2 {
                let answer = ask(&mut kept, &worked_out, title, app_id, rules);
                assert_eq!(answer, format!("{title}|{app_id}|{rules}"));
            }
        }
    }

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
