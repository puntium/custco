//! The config file, `$XDG_CONFIG_HOME/custco/config.kdl`, which is KDL in the style of niri's.
//!
//! A mistake in the file never stops custco from starting. A file that doesn't parse counts as
//! empty, and a node that custco doesn't understand is left out, with a warning in the log either
//! way.

use std::{fs, io::ErrorKind, path::PathBuf};

use kdl::{KdlDocument, KdlNode};
use smithay::input::keyboard::XkbConfig;

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    /// Commands to run once custco is up, each a program followed by its arguments.
    pub spawn_at_startup: Vec<Vec<String>>,
    /// The terminal that Win+Enter opens, a program followed by its arguments.
    pub terminal: Vec<String>,
    /// The launcher that Win+Space opens, a program followed by its arguments.
    pub launcher: Vec<String>,
    /// What the brightness keys run, a program followed by its arguments, in which `{output}`
    /// stands for the screen the pointer is on, as its connector name like `eDP-1`, and
    /// `{change}` for how far to move its brightness, in percent, like `+5` or `-5`. Without one,
    /// custco sets the backlight itself.
    pub brightness_command: Option<Vec<String>>,
    pub keyboard: Keyboard,
    pub touchpad: Touchpad,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            spawn_at_startup: Vec::new(),
            // A plain `ghostty` can hand off to a running single-instance daemon, which opens
            // the window in the host session instead of here.
            terminal: ["ghostty", "--gtk-single-instance=false"]
                .map(str::to_owned)
                .to_vec(),
            launcher: vec!["fuzzel".to_owned()],
            brightness_command: None,
            keyboard: Keyboard::default(),
            touchpad: Touchpad::default(),
        }
    }
}

/// Keyboard settings, from `input { keyboard { ... } }`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Keyboard {
    pub xkb: Xkb,
}

/// The keymap, as xkeyboard-config(7) names, from `input { keyboard { xkb { ... } } }`. Left
/// empty, as niri's is, the settings come from systemd-localed instead, which is what
/// `localectl set-x11-keymap` sets.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Xkb {
    pub rules: String,
    pub model: String,
    pub layout: String,
    pub variant: String,
    pub options: Option<String>,
}

impl Xkb {
    pub fn to_xkb_config(&self) -> XkbConfig<'_> {
        XkbConfig {
            rules: &self.rules,
            model: &self.model,
            layout: &self.layout,
            variant: &self.variant,
            options: self.options.clone(),
        }
    }
}

/// Touchpad settings, from `input { touchpad { ... } }`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Touchpad {
    /// Whether two-finger scrolling moves content along with the fingers.
    pub natural_scroll: bool,
}

impl Config {
    /// Reads the config file, or gives the default config if there isn't one.
    pub fn load() -> Self {
        let Some(path) = path() else {
            tracing::warn!("neither XDG_CONFIG_HOME nor HOME is set, so there's no config file");
            return Self::default();
        };
        match fs::read_to_string(&path) {
            Ok(text) => {
                tracing::info!(path = %path.display(), "reading the config file");
                let (config, problems) = parse(&text);
                for problem in problems {
                    tracing::warn!("{}:{problem}", path.display());
                }
                config
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                tracing::info!(path = %path.display(), "there's no config file, so using defaults");
                Self::default()
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "couldn't read the config file");
                Self::default()
            }
        }
    }
}

fn path() -> Option<PathBuf> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config_home.join("custco").join("config.kdl"))
}

/// Parses a config file, along with what's wrong with it, each starting with its line number.
fn parse(text: &str) -> (Config, Vec<String>) {
    let mut config = Config::default();
    let mut problems = Vec::new();

    let document = match KdlDocument::parse(text) {
        Ok(document) => document,
        Err(error) => {
            for diagnostic in &error.diagnostics {
                let message = diagnostic.message.as_deref().unwrap_or("unexpected error");
                let help = diagnostic
                    .help
                    .as_deref()
                    .map(|help| format!(" ({help})"))
                    .unwrap_or_default();
                problems.push(format!(
                    "{}: {message}{help}",
                    line_of(text, diagnostic.span.offset())
                ));
            }
            problems.push("1: the config file doesn't parse, so none of it is used".into());
            return (config, problems);
        }
    };

    for node in document.nodes() {
        let line = line_of(text, node.span().offset());
        let result = match node.name().value() {
            "spawn-at-startup" => {
                command(node).map(|command| config.spawn_at_startup.push(command))
            }
            "terminal" => command(node).map(|command| config.terminal = command),
            "launcher" => command(node).map(|command| config.launcher = command),
            "brightness-command" => {
                command(node).map(|command| config.brightness_command = Some(command))
            }
            "input" => input(node, text, &mut config, &mut problems),
            name => Err(format!("custco doesn't know `{name}`, so it's left out")),
        };
        if let Err(problem) = result {
            problems.push(format!("{line}: {problem}"));
        }
    }

    (config, problems)
}

/// The `input` block, whose `touchpad` block holds libinput settings as niri's does.
fn input(
    node: &KdlNode,
    text: &str,
    config: &mut Config,
    problems: &mut Vec<String>,
) -> Result<(), String> {
    for section in children(node)? {
        let line = line_of(text, section.span().offset());
        let result = match section.name().value() {
            "keyboard" => keyboard(section, text, &mut config.keyboard, problems),
            "touchpad" => touchpad(section, text, &mut config.touchpad, problems),
            name => Err(format!(
                "custco doesn't know `input {{ {name} }}`, so it's left out"
            )),
        };
        if let Err(problem) = result {
            problems.push(format!("{line}: {problem}"));
        }
    }
    Ok(())
}

fn keyboard(
    node: &KdlNode,
    text: &str,
    keyboard: &mut Keyboard,
    problems: &mut Vec<String>,
) -> Result<(), String> {
    for setting in children(node)? {
        let line = line_of(text, setting.span().offset());
        let result = match setting.name().value() {
            "xkb" => xkb(setting, text, &mut keyboard.xkb, problems),
            name => Err(format!(
                "custco doesn't know `input {{ keyboard {{ {name} }} }}`, so it's left out"
            )),
        };
        if let Err(problem) = result {
            problems.push(format!("{line}: {problem}"));
        }
    }
    Ok(())
}

fn xkb(
    node: &KdlNode,
    text: &str,
    xkb: &mut Xkb,
    problems: &mut Vec<String>,
) -> Result<(), String> {
    for setting in children(node)? {
        let line = line_of(text, setting.span().offset());
        let result = match setting.name().value() {
            "rules" => string(setting).map(|value| xkb.rules = value),
            "model" => string(setting).map(|value| xkb.model = value),
            "layout" => string(setting).map(|value| xkb.layout = value),
            "variant" => string(setting).map(|value| xkb.variant = value),
            "options" => string(setting).map(|value| xkb.options = Some(value)),
            name => Err(format!(
                "custco doesn't know `input {{ keyboard {{ xkb {{ {name} }} }} }}`, so it's \
                 left out"
            )),
        };
        if let Err(problem) = result {
            problems.push(format!("{line}: {problem}"));
        }
    }
    Ok(())
}

fn touchpad(
    node: &KdlNode,
    text: &str,
    touchpad: &mut Touchpad,
    problems: &mut Vec<String>,
) -> Result<(), String> {
    for setting in children(node)? {
        let line = line_of(text, setting.span().offset());
        let result = match setting.name().value() {
            "natural-scroll" => flag(setting).map(|on| touchpad.natural_scroll = on),
            name => Err(format!(
                "custco doesn't know `input {{ touchpad {{ {name} }} }}`, so it's left out"
            )),
        };
        if let Err(problem) = result {
            problems.push(format!("{line}: {problem}"));
        }
    }
    Ok(())
}

/// The nodes in a block like `input { ... }`, which takes nothing but the block.
fn children(node: &KdlNode) -> Result<&[KdlNode], String> {
    let name = node.name().value();
    if !node.entries().is_empty() {
        return Err(format!(
            "`{name}` takes a block and nothing else, so it's left out"
        ));
    }
    Ok(node.children().map_or(&[], |block| block.nodes()))
}

/// A setting that's on when it's there, like `natural-scroll`, or set outright, like
/// `natural-scroll false`.
fn flag(node: &KdlNode) -> Result<bool, String> {
    let name = node.name().value();
    if node.children().is_some() {
        return Err(format!("`{name}` doesn't take a block, so it's left out"));
    }
    match node.entries() {
        [] => Ok(true),
        [entry] if entry.name().is_none() => entry.value().as_bool().ok_or_else(|| {
            format!(
                "`{name}` is on by itself or takes true or false, and `{}` is neither, so it's \
                 left out",
                entry.value()
            )
        }),
        _ => Err(format!(
            "`{name}` takes at most one of true or false, so it's left out"
        )),
    }
}

/// A setting that takes one string, like `layout "us"`.
fn string(node: &KdlNode) -> Result<String, String> {
    let name = node.name().value();
    if node.children().is_some() {
        return Err(format!("`{name}` doesn't take a block, so it's left out"));
    }
    match node.entries() {
        [entry] if entry.name().is_none() => {
            entry.value().as_string().map(str::to_owned).ok_or_else(|| {
                format!(
                    "`{name}` takes a string, and `{}` isn't one, so it's left out",
                    entry.value()
                )
            })
        }
        _ => Err(format!(
            "`{name}` takes exactly one string, so it's left out"
        )),
    }
}

/// A node like `spawn-at-startup "qs" "-c" "bar"`, whose arguments are a program and what to
/// pass it.
fn command(node: &KdlNode) -> Result<Vec<String>, String> {
    let name = node.name().value();
    if node.children().is_some() {
        return Err(format!("`{name}` doesn't take a block, so it's left out"));
    }
    let mut command = Vec::new();
    for entry in node.entries() {
        if let Some(property) = entry.name() {
            return Err(format!(
                "`{name}` doesn't take properties like `{}=`, so it's left out",
                property.value()
            ));
        }
        let Some(argument) = entry.value().as_string() else {
            return Err(format!(
                "`{name}` takes strings, and `{}` isn't one, so it's left out",
                entry.value()
            ));
        };
        command.push(argument.to_owned());
    }
    if command.is_empty() {
        return Err(format!("`{name}` needs a program to run, so it's left out"));
    }
    Ok(command)
}

/// The 1-based line that `offset` is on.
fn line_of(text: &str, offset: usize) -> usize {
    1 + text
        .char_indices()
        .take_while(|(index, _)| *index < offset)
        .filter(|(_, character)| *character == '\n')
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn startup(text: &str) -> Vec<Vec<String>> {
        let (config, problems) = parse(text);
        assert_eq!(problems, Vec::<String>::new());
        config.spawn_at_startup
    }

    fn problems(text: &str) -> Vec<String> {
        parse(text).1
    }

    #[test]
    fn an_empty_file_is_the_default_config() {
        assert_eq!(parse(""), (Config::default(), vec![]));
        assert_eq!(parse("// nothing here\n"), (Config::default(), vec![]));
    }

    #[test]
    fn spawn_at_startup_takes_a_program_and_its_arguments() {
        assert_eq!(
            startup(
                r#"
                spawn-at-startup "qs"
                spawn-at-startup "swayidle" "-w" "timeout" "180" "lock"
                "#
            ),
            vec![
                vec!["qs".to_owned()],
                ["swayidle", "-w", "timeout", "180", "lock"]
                    .map(str::to_owned)
                    .to_vec(),
            ]
        );
    }

    #[test]
    fn the_terminal_and_launcher_are_ghostty_and_fuzzel_unless_set() {
        let config = Config::default();
        assert_eq!(config.terminal, ["ghostty", "--gtk-single-instance=false"]);
        assert_eq!(config.launcher, ["fuzzel"]);

        let (config, problems) = parse(
            r#"
            terminal "foot" "-e" "tmux"
            launcher "wofi" "--show" "drun"
            "#,
        );
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(config.terminal, ["foot", "-e", "tmux"]);
        assert_eq!(config.launcher, ["wofi", "--show", "drun"]);
    }

    #[test]
    fn a_bad_terminal_or_launcher_leaves_the_default() {
        let (config, problems) = parse("terminal\nlauncher 3\n");
        assert_eq!(config.terminal, Config::default().terminal);
        assert_eq!(config.launcher, Config::default().launcher);
        let lines: Vec<_> = problems
            .iter()
            .map(|problem| problem.split(':').next().unwrap())
            .collect();
        assert_eq!(lines, ["1", "2"]);
    }

    #[test]
    fn the_brightness_command_is_unset_unless_given() {
        assert_eq!(Config::default().brightness_command, None);
        let (config, problems) =
            parse(r#"brightness-command "ddc-brightness" "{output}" "{change}""#);
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(
            config.brightness_command.unwrap(),
            ["ddc-brightness", "{output}", "{change}"]
        );
    }

    #[test]
    fn niri_style_kdl_v1_still_reads() {
        // Raw strings are written differently in KDL v1, which niri configs have used.
        assert_eq!(
            startup(r##"spawn-at-startup "sh" "-c" r#"echo "hi""#"##),
            vec![["sh", "-c", r#"echo "hi""#].map(str::to_owned).to_vec()]
        );
    }

    #[test]
    fn a_bad_node_is_left_out_and_the_rest_still_counts() {
        let (config, problems) = parse(
            "spawn-at-startup\n\
             spawn-at-startup \"qs\" 3\n\
             spawn-at-startup \"qs\" config=\"bar\"\n\
             spawn-at-startup \"qs\" { child; }\n\
             layout { gaps 16; }\n\
             spawn-at-startup \"qs\"\n",
        );
        assert_eq!(config.spawn_at_startup, vec![vec!["qs".to_owned()]]);
        let lines: Vec<_> = problems
            .iter()
            .map(|problem| problem.split(':').next().unwrap())
            .collect();
        assert_eq!(lines, ["1", "2", "3", "4", "5"]);
    }

    #[test]
    fn natural_scroll_is_off_unless_the_touchpad_block_turns_it_on() {
        assert!(!parse("").0.touchpad.natural_scroll);
        assert!(!parse("input { touchpad { } }").0.touchpad.natural_scroll);
        assert!(
            parse("input { touchpad { natural-scroll; } }")
                .0
                .touchpad
                .natural_scroll
        );
        assert!(
            parse("input { touchpad { natural-scroll #true; } }")
                .0
                .touchpad
                .natural_scroll
        );
        assert!(
            !parse("input { touchpad { natural-scroll #false; } }")
                .0
                .touchpad
                .natural_scroll
        );
        assert_eq!(
            problems("input { touchpad { natural-scroll; } }"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn unknown_input_settings_are_left_out_with_their_line() {
        let (config, problems) = parse(
            "input {\n\
             \x20   touchpad {\n\
             \x20       tap\n\
             \x20       natural-scroll \"yes\"\n\
             \x20       natural-scroll\n\
             \x20   }\n\
             \x20   mouse { natural-scroll; }\n\
             }\n\
             input \"x\" { }\n",
        );
        assert!(config.touchpad.natural_scroll);
        let lines: Vec<_> = problems
            .iter()
            .map(|problem| problem.split(':').next().unwrap())
            .collect();
        assert_eq!(lines, ["3", "4", "7", "9"]);
    }

    #[test]
    fn xkb_settings_read_as_niri_has_them() {
        let (config, problems) = parse(
            r#"
            input {
                keyboard {
                    xkb {
                        layout "us,ru"
                        model "pc104"
                        options "grp:win_space_toggle,ctrl:nocaps"
                    }
                }
            }
            "#,
        );
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(
            config.keyboard.xkb,
            Xkb {
                rules: String::new(),
                model: "pc104".to_owned(),
                layout: "us,ru".to_owned(),
                variant: String::new(),
                options: Some("grp:win_space_toggle,ctrl:nocaps".to_owned()),
            }
        );
    }

    #[test]
    fn an_empty_xkb_block_is_the_default_so_localed_is_asked() {
        let (config, problems) = parse("input { keyboard { xkb { } } }");
        assert_eq!(problems, Vec::<String>::new());
        assert_eq!(config.keyboard.xkb, Xkb::default());
    }

    #[test]
    fn bad_xkb_settings_are_left_out_with_their_line() {
        let (config, problems) = parse(
            "input {\n\
             \x20   keyboard {\n\
             \x20       xkb {\n\
             \x20           layout 3\n\
             \x20           options \"a\" \"b\"\n\
             \x20           file \"x.xkb\"\n\
             \x20           variant \"intl\"\n\
             \x20       }\n\
             \x20       numlock\n\
             \x20   }\n\
             }\n",
        );
        assert_eq!(config.keyboard.xkb.variant, "intl");
        assert_eq!(config.keyboard.xkb.layout, "");
        assert_eq!(config.keyboard.xkb.options, None);
        let lines: Vec<_> = problems
            .iter()
            .map(|problem| problem.split(':').next().unwrap())
            .collect();
        assert_eq!(lines, ["4", "5", "6", "9"]);
    }

    #[test]
    fn a_file_that_doesnt_parse_counts_as_empty() {
        let (config, problems) = parse("spawn-at-startup \"qs\"\nspawn-at-startup \"unclosed\n");
        assert_eq!(config, Config::default());
        assert!(!problems.is_empty());
    }

    #[test]
    fn the_problems_say_which_line() {
        assert!(problems("\n\nwallpaper \"x\"\n")[0].starts_with("3: "));
    }
}
