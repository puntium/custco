//! Win+S: picking a window to summon into the layout that's up, by typing some of its name.
//!
//! The list is fuzzel's, run as a dmenu, which is the launcher's type-ahead with windows in
//! it instead of programs. It's given every window that lives in a layout and isn't in this
//! one already, each with the number of the layout it lives in, its app and its title, and it
//! says which was picked by where it came in the list.

use std::{
    io::{Read, Write},
    process::{Command, Stdio},
};

use smithay::{desktop::Window, reexports::calloop::channel::Sender};

use crate::{state::State, titlebar};

/// What runs the list. `--index` has it print where the pick came in the list, rather than
/// its text, which two windows can share.
const PICKER: [&str; 5] = ["fuzzel", "--dmenu", "--index", "--prompt", "summon "];

/// A list that's up, or was last.
#[derive(Default)]
pub struct Summoning {
    /// The windows in the list, in its order.
    candidates: Vec<Window>,
    /// Which list this is, so that an answer to an older one isn't taken for this one's.
    round: u64,
    /// Whether the list is still up.
    open: bool,
}

/// What a list came back with: which list it was, and where the pick came in it, if anything
/// was picked.
pub type Picked = (u64, Option<usize>);

impl State {
    /// Brings up the list of windows that could be summoned, unless it's up already or there
    /// are none.
    pub fn open_summon_picker(&mut self) {
        if self.summoning.open {
            return;
        }
        let candidates: Vec<Window> = self
            .layouts
            .windows()
            .iter()
            .filter(|window| self.can_summon(window))
            .cloned()
            .collect();
        if candidates.is_empty() {
            return;
        }
        let mut lines = String::new();
        for window in &candidates {
            lines.push_str(&self.picker_line(window));
            lines.push('\n');
        }

        let mut command = Command::new(PICKER[0]);
        command.args(&PICKER[1..]);
        self.as_client(&mut command);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                tracing::error!(%error, "failed to start fuzzel to pick a window to summon");
                return;
            }
        };

        self.summoning.round += 1;
        self.summoning.candidates = candidates;
        self.summoning.open = true;
        let round = self.summoning.round;
        let sender: Sender<Picked> = self.summon_sender.clone();
        std::thread::spawn(move || {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(lines.as_bytes());
            }
            let mut answer = String::new();
            if let Some(mut stdout) = child.stdout.take() {
                let _ = stdout.read_to_string(&mut answer);
            }
            let picked = child.wait().ok().filter(|status| status.success());
            let index = picked.and_then(|_| answer.trim().parse().ok());
            let _ = sender.send((round, index));
        });
    }

    /// Call when a list comes back, to summon what was picked from it.
    pub fn summon_picked(&mut self, (round, index): Picked) {
        if round != self.summoning.round {
            return;
        }
        self.summoning.open = false;
        let candidates = std::mem::take(&mut self.summoning.candidates);
        if let Some(window) = index.and_then(|index| candidates.get(index)) {
            self.summon(window);
        }
    }

    /// A window's line in the list: the number of the layout it lives in, its app and its
    /// title, and after a NUL, which fuzzel doesn't show, the icon to put beside it.
    fn picker_line(&self, window: &Window) -> String {
        let (title, app_id) = titlebar::toplevel_names(window);
        let process = titlebar::process_name_of(window);
        let number = self.home_number(window);
        let line = picker_text(number, &process, app_id.as_deref(), &title);
        match app_id.filter(|app_id| !app_id.is_empty()) {
            Some(app_id) => format!("{line}\0icon\x1f{app_id}"),
            None => line,
        }
    }
}

/// What a window's line in the list says.
fn picker_text(number: Option<usize>, process: &str, app_id: Option<&str>, title: &str) -> String {
    let app = if process.is_empty() {
        app_id.unwrap_or_default()
    } else {
        process
    };
    // A line is one line, whatever the title has in it.
    let title = title.replace(['\n', '\r', '\0'], " ");
    let name = match (app.is_empty(), title.is_empty()) {
        (false, false) => format!("{app}  —  {title}"),
        (false, true) => app.to_owned(),
        (true, _) => title,
    };
    match number {
        Some(number) => format!("{number}  {name}"),
        None => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_has_the_layouts_number_the_app_and_the_title() {
        assert_eq!(
            picker_text(Some(3), "chrome", Some("google-chrome"), "Inbox"),
            "3  chrome  —  Inbox"
        );
        assert_eq!(picker_text(None, "", Some("foot"), ""), "foot");
        assert_eq!(picker_text(Some(1), "", None, "Untitled"), "1  Untitled");
    }

    #[test]
    fn a_title_with_a_line_break_stays_on_one_line() {
        assert_eq!(picker_text(None, "a", None, "b\nc"), "a  —  b c");
    }
}
