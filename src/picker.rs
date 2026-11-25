//! A type-ahead list to pick one thing from, which Win+S (`crate::summon`) and Win+/
//! (`crate::search`) both bring up.
//!
//! The list is fuzzel's, run as a dmenu, which is the launcher's type-ahead with something
//! other than programs in it. It says which line was picked by where it came in the list,
//! since two lines can read the same.

use std::{
    io::{Read, Write},
    process::{Command, Stdio},
};

use smithay::reexports::calloop::channel::Sender;

use crate::state::State;

/// What a list came back with: which list it was, and where the pick came in it, if anything
/// was picked.
pub type Picked = (u64, Option<usize>);

/// A list that's up, or was last, and what each of its lines stands for.
pub struct Picker<T> {
    /// What the lines stand for, in the list's order.
    candidates: Vec<T>,
    /// Which list this is, so that an answer to an older one isn't taken for this one's.
    round: u64,
    /// Whether the list is still up.
    open: bool,
}

impl<T> Default for Picker<T> {
    fn default() -> Self {
        Self {
            candidates: Vec::new(),
            round: 0,
            open: false,
        }
    }
}

impl<T> Picker<T> {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Call when a list comes back: what was picked from it, if it's this list and anything
    /// was.
    pub fn take(&mut self, (round, index): Picked) -> Option<T> {
        if round != self.round {
            return None;
        }
        self.open = false;
        let mut candidates = std::mem::take(&mut self.candidates);
        let index = index.filter(|index| *index < candidates.len())?;
        Some(candidates.swap_remove(index))
    }
}

impl State {
    /// Brings up a list with a line for each of `entries`, in their order, under `prompt`.
    /// With `sorted`, fuzzel puts the lines that match what's typed best first, and without,
    /// it leaves the ones that match in the order they were given. What's picked comes back
    /// through `sender`, for `Picker::take`.
    pub fn open_picker<T>(
        &self,
        picker: &mut Picker<T>,
        prompt: &str,
        sorted: bool,
        entries: Vec<(T, String)>,
        sender: &Sender<Picked>,
    ) {
        let mut lines = String::new();
        let mut candidates = Vec::with_capacity(entries.len());
        for (candidate, line) in entries {
            lines.push_str(&line);
            lines.push('\n');
            candidates.push(candidate);
        }

        let mut command = Command::new("fuzzel");
        // `--index` has it print where the pick came in the list, rather than its text.
        command.args(["--dmenu", "--index", "--prompt", prompt]);
        if !sorted {
            command.arg("--no-sort");
        }
        self.as_client(&mut command);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                tracing::error!(%error, prompt, "failed to start fuzzel for a list to pick from");
                return;
            }
        };

        picker.round += 1;
        picker.candidates = candidates;
        picker.open = true;
        let round = picker.round;
        let sender = sender.clone();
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
}

/// A window's line in a list: the number of a layout it's in, its app and its title.
pub fn window_text(
    number: Option<usize>,
    process: &str,
    app_id: Option<&str>,
    title: &str,
) -> String {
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

/// Has fuzzel show an icon beside `line`: the one a window rule gives the window, `ruled`, or
/// else that of the app `app_id`. It goes after a NUL that fuzzel doesn't show.
pub fn with_icon(line: String, ruled: Option<&str>, app_id: Option<&str>) -> String {
    match ruled.or(app_id).filter(|icon| !icon.is_empty()) {
        Some(icon) => format!("{line}\0icon\x1f{icon}"),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_rules_icon_goes_beside_a_line_in_place_of_the_apps() {
        let line = || "chrome".to_owned();
        assert_eq!(
            with_icon(line(), None, Some("google-chrome")),
            "chrome\0icon\x1fgoogle-chrome"
        );
        assert_eq!(
            with_icon(line(), Some("chrome-ken"), Some("google-chrome")),
            "chrome\0icon\x1fchrome-ken"
        );
        assert_eq!(with_icon(line(), None, Some("")), "chrome");
        assert_eq!(with_icon(line(), None, None), "chrome");
    }

    #[test]
    fn a_line_has_the_layouts_number_the_app_and_the_title() {
        assert_eq!(
            window_text(Some(3), "chrome", Some("google-chrome"), "Inbox"),
            "3  chrome  —  Inbox"
        );
        assert_eq!(window_text(None, "", Some("foot"), ""), "foot");
        assert_eq!(window_text(Some(1), "", None, "Untitled"), "1  Untitled");
    }

    #[test]
    fn a_title_with_a_line_break_stays_on_one_line() {
        assert_eq!(window_text(None, "a", None, "b\nc"), "a  —  b c");
    }

    #[test]
    fn an_answer_is_only_taken_by_the_list_it_was_for() {
        let mut picker = Picker {
            candidates: vec!["a", "b"],
            round: 2,
            open: true,
        };
        assert_eq!(picker.take((1, Some(0))), None);
        assert!(picker.is_open());
        assert_eq!(picker.take((2, Some(1))), Some("b"));
        assert!(!picker.is_open());
    }

    #[test]
    fn a_list_that_was_called_off_picks_nothing() {
        let mut picker = Picker {
            candidates: vec!["a"],
            round: 1,
            open: true,
        };
        assert_eq!(picker.take((1, None)), None);
        assert!(!picker.is_open());
    }
}
