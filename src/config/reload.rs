//! Watching the config file and applying each new version of it while custco runs.
//!
//! The file is checked a few times a second rather than through inotify, so that it's followed
//! however it gets replaced: written in place, renamed over by an editor, or swapped as a
//! symlink by a tool like home-manager, including when its directory doesn't exist yet. A change
//! is read only once the file has held still for one check, so a save that's half written isn't
//! read.
//!
//! Which file is the config file is worked out afresh at each check, so the user's own file
//! takes over from the system's as soon as it appears, and the system's takes over again when
//! the user's goes away.
//!
//! A new version goes through `config::read`, which parses and validates it, and only a version
//! with no problems at all is applied. One with problems leaves the running config as it is, and
//! says why in the log and on screen. As the root compositor, a version that's applied pops up a
//! notification. Nested, the notification would land in the host's session, so there's none.

use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use smithay::reexports::calloop::{
    timer::{TimeoutAction, Timer},
    LoopHandle,
};

use crate::{
    config::{self, Config, Keyboard, Problem},
    state::State,
    sys::notify,
    ui::cursor::Look,
};

const CHECK_EVERY: Duration = Duration::from_millis(250);

/// How long the notice that the config was turned down stays up.
const NOTICE_TIME: Duration = Duration::from_secs(10);

/// What custco says on screen when the config file is turned down: its first problem, and how
/// many more there are.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigNotice {
    first: Problem,
    more: usize,
}

impl ConfigNotice {
    /// What the notice says.
    pub fn text(&self) -> String {
        let more = match self.more {
            0 => String::new(),
            n => format!("  (+{n} more in the log)"),
        };
        format!("CONFIG NOT APPLIED  ·  {}{more}", self.first)
    }
}

/// What's known about the file, to tell when it's changed. Following symlinks, so that a link
/// pointed somewhere else counts as a change even when the new target is just as old.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Fingerprint {
    target: Option<PathBuf>,
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
}

/// Nothing when there's no file.
fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(Fingerprint {
        target: std::fs::canonicalize(path).ok(),
        device: metadata.dev(),
        inode: metadata.ino(),
        size: metadata.size(),
        modified: (metadata.mtime(), metadata.mtime_nsec()),
    })
}

/// The config file as of startup, ready for `State::watch_config` once there's a `State`.
pub struct Startup {
    pub config: Config,
    problems: Option<Vec<Problem>>,
    seen: Option<Fingerprint>,
}

/// Reads the config file for startup. A file that's turned down leaves the defaults.
pub fn startup() -> Startup {
    let path = config::path();
    // Before reading, so a change made while reading is still seen as one.
    let seen = fingerprint(&path);
    let (config, problems) = match config::read(&path) {
        Ok(config) => {
            if seen.is_some() {
                tracing::info!(path = %path.display(), "read the config file");
            } else {
                tracing::info!(path = %path.display(), "there's no config file, so using defaults");
            }
            (config, None)
        }
        Err(problems) => {
            log_problems(&path, &problems, "so custco is using the defaults");
            (Config::default(), Some(problems))
        }
    };
    Startup {
        config,
        problems,
        seen,
    }
}

fn log_problems(path: &Path, problems: &[Problem], outcome: &str) {
    for problem in problems {
        match problem.line {
            Some(line) => tracing::warn!("{}:{line}: {}", path.display(), problem.message),
            None => tracing::warn!("{}: {}", path.display(), problem.message),
        }
    }
    tracing::warn!(
        path = %path.display(),
        problems = problems.len(),
        "the config file has problems, {outcome}"
    );
}

impl State {
    /// Shows any problems found at startup, and starts watching the file for changes.
    pub fn watch_config(&mut self, handle: &LoopHandle<'static, State>, startup: Startup) {
        if let Some(problems) = startup.problems {
            self.show_config_problems(problems);
        }
        // As the root compositor, devices get the config as they're added, and screens as
        // they're lit.
        if !self.backend.is_session() {
            self.backend.apply_pointer_settings(&self.config);
            self.apply_vrr_setting();
        }

        // What was last read, and what the last check found, which may not have been read yet.
        let mut read = startup.seen.clone();
        let mut last_check = startup.seen;
        let timer = handle.insert_source(Timer::from_duration(CHECK_EVERY), move |_, _, state| {
            let path = config::path();
            let now = fingerprint(&path);
            let settled = now == last_check;
            last_check = now.clone();
            if settled && now != read {
                read = now;
                state.reload_config(&path);
            }
            TimeoutAction::ToDuration(CHECK_EVERY)
        });
        if let Err(error) = timer {
            tracing::error!(%error, "couldn't watch the config file, so changes need a restart");
        }
    }

    /// Reads the config file again, and applies it if it comes through parsing and validation
    /// with no problems at all.
    fn reload_config(&mut self, path: &Path) {
        match config::read(path) {
            Ok(config) => {
                tracing::info!(path = %path.display(), "the config file changed, so applying it");
                self.apply_config(config);
                // Whatever was wrong before isn't any more.
                self.config_notice = None;
                if self.backend.is_session() {
                    notify::send("Config reloaded", path.display().to_string());
                }
            }
            Err(problems) => {
                log_problems(path, &problems, "so custco is keeping the config it has");
                self.show_config_problems(problems);
            }
        }
        self.queue_redraw();
    }

    /// Switches to `config`, bringing everything it controls into line with it.
    ///
    /// Every setting has to be accounted for here, which the destructuring below enforces: a
    /// new field in `Config` doesn't compile until it says how it's applied while running.
    pub fn apply_config(&mut self, config: Config) {
        let old = std::mem::replace(&mut self.config, config);
        let Config {
            // Only ever run once, at startup.
            spawn_at_startup: _,
            // Read each time the binding is pressed.
            terminal: _,
            desktop_terminal: _,
            launcher: _,
            group_shortcuts: _,
            brightness_command: _,
            volume_command: _,
            // Read each time a screenshot is saved.
            screenshot_dir: _,
            window_margin,
            vrr,
            // Read each time the bar is drawn.
            layout_bar: _,
            cursor,
            keyboard: Keyboard { xkb },
            touchpad,
            mouse,
            devices,
            // Whether a window is always on top, a full screen view or a managed one is read
            // as it appears, and windows already open keep where they got put. The sizes windows would like are
            // read as they're arranged.
            window_rules,
        } = &self.config;
        let keymap_changed = *xkb != old.keyboard.xkb;
        let pointers_changed =
            *touchpad != old.touchpad || *mouse != old.mouse || *devices != old.devices;
        // Moves read the margin as they go.
        let margin_changed = *window_margin != old.window_margin;
        let vrr_changed = *vrr != old.vrr;
        let cursor_changed = *cursor != old.cursor;
        let rules_changed = *window_rules != old.window_rules;
        let arrangement_changed = margin_changed || rules_changed;
        let look = Look::new(cursor);

        // What the old rules gave each window is out of date, and has to be before anything
        // below asks what the rules give.
        if rules_changed {
            self.rules_version += 1;
        }
        if keymap_changed {
            self.refresh_keymap();
        }
        // Nested, natural scrolling is read on each scroll instead, when the host doesn't say.
        if pointers_changed {
            self.backend.apply_pointer_settings(&self.config);
        }
        if margin_changed {
            self.refit_windows();
        }
        // The screens that are lit switch over straight away. Nested there are none to switch.
        if vrr_changed {
            self.apply_vrr_setting();
        }
        if arrangement_changed {
            self.arrange_layout();
        }
        // Clients that ask for cursors by name get the new ones straight away. Those that draw
        // their own keep what they started with, and programs started from now on get the
        // new settings.
        if cursor_changed {
            self.painters.cursor.set_look(look);
            if self.backend.is_session() {
                self.export_cursor_environment();
            }
        }
    }

    fn show_config_problems(&mut self, mut problems: Vec<Problem>) {
        if problems.is_empty() {
            return;
        }
        let more = problems.len() - 1;
        let first = problems.swap_remove(0);
        self.config_notice = Some((ConfigNotice { first, more }, Instant::now()));
    }

    /// The notice about the config file to show now, if there is one.
    pub fn config_notice_showing(&mut self) -> Option<ConfigNotice> {
        let (notice, since) = self.config_notice.as_ref()?;
        if since.elapsed() >= NOTICE_TIME {
            self.config_notice = None;
            return None;
        }
        Some(notice.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_problem_notice_gives_the_first_problem_and_counts_the_rest() {
        let first = Problem {
            line: Some(3),
            message: "custco doesn't know `wallpaper`".to_owned(),
        };
        let notice = ConfigNotice {
            first: first.clone(),
            more: 0,
        };
        assert_eq!(
            notice.text(),
            "CONFIG NOT APPLIED  ·  line 3: custco doesn't know `wallpaper`"
        );
        let notice = ConfigNotice { first, more: 2 };
        assert!(notice.text().ends_with("(+2 more in the log)"));
    }

    #[test]
    fn a_file_replaced_by_rename_is_a_change() {
        let dir = std::env::temp_dir().join(format!("custco-reload-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.kdl");
        assert_eq!(fingerprint(&path), None);

        std::fs::write(&path, "terminal \"foot\"\n").unwrap();
        let before = fingerprint(&path);
        assert!(before.is_some());

        // The same size and, quite likely, the same mtime, as an editor's save often is.
        let temporary = dir.join("config.kdl.tmp");
        std::fs::write(&temporary, "terminal \"kitt\"\n").unwrap();
        std::fs::rename(&temporary, &path).unwrap();
        assert_ne!(fingerprint(&path), before);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
