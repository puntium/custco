//! Semantic validation and error reporting for parsed config files.

use std::fmt;

use super::schema::{Config, Curve, Movement, Xkb};

/// Something wrong with the config file, and the line it's on when it's on one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub line: Option<usize>,
    pub message: String,
}

impl Problem {
    pub(super) fn at(line: usize, message: impl Into<String>) -> Self {
        Self {
            line: Some(line),
            message: message.into(),
        }
    }

    pub(super) fn whole_file(message: impl Into<String>) -> Self {
        Self {
            line: None,
            message: message.into(),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "line {line}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

/// A config as parsed, before validation, with where some of it came from.
pub(super) struct Parsed {
    pub(super) config: Config,
    /// The line of the first `xkb` block.
    pub(super) xkb_line: Option<usize>,
    /// Each acceleration curve, with its line.
    pub(super) curves: Vec<(usize, Movement, Curve)>,
    /// Bindings can come before the rules that name their groups.
    pub(super) group_shortcut_lines: Vec<(usize, char)>,
}

/// Checks references across the file and settings that depend on other libraries.
pub(super) fn validate(parsed: &Parsed) -> Vec<Problem> {
    let mut problems = Vec::new();
    for &(line, letter) in &parsed.group_shortcut_lines {
        let name = &parsed.config.group_shortcuts[&letter];
        if !parsed
            .config
            .window_rules
            .iter()
            .any(|rule| rule.groups.contains(name))
        {
            problems.push(Problem::at(
                line,
                format!("no window rule defines group {name:?}"),
            ));
        }
    }
    let xkb = &parsed.config.keyboard.xkb;
    if *xkb != Xkb::default() && !xkb.compiles() {
        let message = format!(
            "the xkb settings don't make a keymap (layout {:?}, variant {:?}, model {:?}, rules \
             {:?}, options {:?})",
            xkb.layout,
            xkb.variant,
            xkb.model,
            xkb.rules,
            xkb.options.as_deref().unwrap_or("")
        );
        problems.push(Problem {
            line: parsed.xkb_line,
            message,
        });
    }
    for (line, kind, curve) in &parsed.curves {
        if !crate::sys::accel::takes_curve(*kind, curve) {
            problems.push(Problem::at(
                *line,
                "libinput turns this curve down. It takes 2 to 64 points, each from 0 to 10000, \
                 and a step above 0 and up to 10000",
            ));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::super::parse;

    fn lines(text: &str) -> Vec<Option<usize>> {
        parse(text)
            .expect_err("the file should be turned down")
            .iter()
            .map(|problem| problem.line)
            .collect()
    }

    #[test]
    fn validation_turns_down_a_keymap_xkb_cant_make() {
        assert_eq!(
            lines(
                "input {\n    keyboard {\n        xkb { layout \"no-such-layout\"; }\n    }\n}\n"
            ),
            [Some(3)]
        );
    }

    #[test]
    fn validation_turns_down_curves_libinput_wont_take() {
        assert_eq!(
            lines(
                "input {\n\
                 \x20   touchpad { accel-curve step=1 0.5; }\n\
                 \x20   device \"pad\" {\n\
                 \x20       accel-curve step=0 0 1\n\
                 \x20       accel-curve \"scroll\" step=1 0 -1\n\
                 \x20   }\n\
                 }\n",
            ),
            [Some(2), Some(4), Some(5)]
        );
    }
}
