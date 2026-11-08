//! The config file, `$XDG_CONFIG_HOME/custco/config.kdl`, which is KDL in the style of niri's.
//!
//! A config file counts only as a whole. Reading it goes through two steps, parsing and then
//! validation, and any problem in either one turns the whole file down, so nothing from a
//! half-right file is ever used. A file turned down at startup leaves custco on the defaults,
//! and one turned down later leaves custco on the config it already has. Either way custco
//! carries on, and the problems go to the log and the screen. `crate::reload` watches the file
//! and applies each new version that comes through both steps.

use std::{
    fmt, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use kdl::{KdlDocument, KdlNode};
use smithay::input::keyboard::{xkb, XkbConfig};

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Commands to run once custco is up, each a program followed by its arguments. These run
    /// at startup only, not again when the config changes.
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
#[derive(Debug, Default, Clone, PartialEq, Eq)]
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

    /// Whether xkbcommon can make a keymap out of these settings.
    pub fn compiles(&self) -> bool {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        xkb::Keymap::new_from_names(
            &context,
            &self.rules,
            &self.model,
            &self.layout,
            &self.variant,
            self.options.clone(),
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .is_some()
    }
}

/// Touchpad settings, from `input { touchpad { ... } }`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Touchpad {
    /// Whether two-finger scrolling moves content along with the fingers.
    pub natural_scroll: bool,
    /// How much to multiply two-finger scrolling by for particular apps, from
    /// `scroll-factor 0.5 app-id="firefox"`, since apps disagree about how far a given amount of
    /// scrolling should go. Each app is named by the app ID its windows give, which is meant to
    /// match the name of its `.desktop` file.
    pub app_scroll_factors: Vec<AppScrollFactor>,
}

impl Touchpad {
    /// How much to multiply two-finger scrolling by for the app with `app_id`.
    pub fn scroll_factor(&self, app_id: Option<&str>) -> f64 {
        app_id
            .and_then(|app_id| {
                self.app_scroll_factors
                    .iter()
                    .find(|factor| factor.app_id == app_id)
            })
            .map_or(1.0, |factor| factor.factor)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppScrollFactor {
    pub app_id: String,
    pub factor: f64,
}

/// Something wrong with the config file, and the line it's on when it's on one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub line: Option<usize>,
    pub message: String,
}

impl Problem {
    fn at(line: usize, message: impl Into<String>) -> Self {
        Self {
            line: Some(line),
            message: message.into(),
        }
    }

    fn whole_file(message: impl Into<String>) -> Self {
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

/// Where the config file is, or nothing when there's no home directory to find it in.
pub fn path() -> Option<PathBuf> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config_home.join("custco").join("config.kdl"))
}

/// Reads, parses and validates the config file at `path`. No file at all is the default config.
pub fn read(path: &Path) -> Result<Config, Vec<Problem>> {
    match fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(vec![Problem::whole_file(format!(
            "custco couldn't read the file: {error}"
        ))]),
    }
}

/// Parses and validates a config file. Only a file without a single problem makes a config.
pub fn parse(text: &str) -> Result<Config, Vec<Problem>> {
    let (parsed, mut problems) = parse_document(text)?;
    problems.extend(validate(&parsed));
    if problems.is_empty() {
        Ok(parsed.config)
    } else {
        Err(problems)
    }
}

/// A config as parsed, before validation, with where some of it came from.
struct Parsed {
    config: Config,
    /// The line of the first `xkb` block.
    xkb_line: Option<usize>,
}

/// Checks what parsing alone can't, which is whether the settings work once they're handed to
/// the libraries that use them.
fn validate(parsed: &Parsed) -> Vec<Problem> {
    let mut problems = Vec::new();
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
        problems.push(match parsed.xkb_line {
            Some(line) => Problem::at(line, message),
            None => Problem::whole_file(message),
        });
    }
    problems
}

/// Turns the KDL into a config, along with each node in it that's wrong. A file that isn't KDL
/// at all gets no config.
fn parse_document(text: &str) -> Result<(Parsed, Vec<Problem>), Vec<Problem>> {
    let mut parsed = Parsed {
        config: Config::default(),
        xkb_line: None,
    };
    let mut problems = Vec::new();

    let document = KdlDocument::parse(text).map_err(|error| {
        error
            .diagnostics
            .iter()
            .map(|diagnostic| {
                let message = diagnostic.message.as_deref().unwrap_or("unexpected error");
                let help = diagnostic
                    .help
                    .as_deref()
                    .map(|help| format!(" ({help})"))
                    .unwrap_or_default();
                Problem::at(
                    line_of(text, diagnostic.span.offset()),
                    format!("{message}{help}"),
                )
            })
            .collect::<Vec<_>>()
    })?;

    for node in document.nodes() {
        let line = line_of(text, node.span().offset());
        let result = match node.name().value() {
            "spawn-at-startup" => {
                command(node).map(|command| parsed.config.spawn_at_startup.push(command))
            }
            "terminal" => command(node).map(|command| parsed.config.terminal = command),
            "launcher" => command(node).map(|command| parsed.config.launcher = command),
            "brightness-command" => {
                command(node).map(|command| parsed.config.brightness_command = Some(command))
            }
            "input" => input(node, text, &mut parsed, &mut problems),
            name => Err(format!("custco doesn't know `{name}`")),
        };
        if let Err(message) = result {
            problems.push(Problem::at(line, message));
        }
    }

    Ok((parsed, problems))
}

/// The `input` block, whose `touchpad` block holds libinput settings as niri's does.
fn input(
    node: &KdlNode,
    text: &str,
    parsed: &mut Parsed,
    problems: &mut Vec<Problem>,
) -> Result<(), String> {
    for section in children(node)? {
        let line = line_of(text, section.span().offset());
        let result = match section.name().value() {
            "keyboard" => keyboard(section, text, parsed, problems),
            "touchpad" => touchpad(section, text, &mut parsed.config.touchpad, problems),
            name => Err(format!("custco doesn't know `input {{ {name} }}`")),
        };
        if let Err(message) = result {
            problems.push(Problem::at(line, message));
        }
    }
    Ok(())
}

fn keyboard(
    node: &KdlNode,
    text: &str,
    parsed: &mut Parsed,
    problems: &mut Vec<Problem>,
) -> Result<(), String> {
    for setting in children(node)? {
        let line = line_of(text, setting.span().offset());
        let result = match setting.name().value() {
            "xkb" => {
                parsed.xkb_line.get_or_insert(line);
                xkb(setting, text, &mut parsed.config.keyboard.xkb, problems)
            }
            name => Err(format!(
                "custco doesn't know `input {{ keyboard {{ {name} }} }}`"
            )),
        };
        if let Err(message) = result {
            problems.push(Problem::at(line, message));
        }
    }
    Ok(())
}

fn xkb(
    node: &KdlNode,
    text: &str,
    xkb: &mut Xkb,
    problems: &mut Vec<Problem>,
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
                "custco doesn't know `input {{ keyboard {{ xkb {{ {name} }} }} }}`"
            )),
        };
        if let Err(message) = result {
            problems.push(Problem::at(line, message));
        }
    }
    Ok(())
}

fn touchpad(
    node: &KdlNode,
    text: &str,
    touchpad: &mut Touchpad,
    problems: &mut Vec<Problem>,
) -> Result<(), String> {
    for setting in children(node)? {
        let line = line_of(text, setting.span().offset());
        let result = match setting.name().value() {
            "natural-scroll" => flag(setting).map(|on| touchpad.natural_scroll = on),
            "scroll-factor" => app_scroll_factor(setting).and_then(|factor| {
                if touchpad
                    .app_scroll_factors
                    .iter()
                    .any(|earlier| earlier.app_id == factor.app_id)
                {
                    return Err(format!(
                        "`{}` already has a scroll factor further up",
                        factor.app_id
                    ));
                }
                touchpad.app_scroll_factors.push(factor);
                Ok(())
            }),
            name => Err(format!(
                "custco doesn't know `input {{ touchpad {{ {name} }} }}`"
            )),
        };
        if let Err(message) = result {
            problems.push(Problem::at(line, message));
        }
    }
    Ok(())
}

/// A scroll factor for one app, like `scroll-factor 0.5 app-id="firefox"`.
fn app_scroll_factor(node: &KdlNode) -> Result<AppScrollFactor, String> {
    if node.children().is_some() {
        return Err("`scroll-factor` doesn't take a block".to_owned());
    }
    let mut factor = None;
    let mut app_id = None;
    for entry in node.entries() {
        match entry.name().map(|name| name.value()) {
            None if factor.is_none() => {
                let value = entry.value();
                let number = value
                    .as_float()
                    .or_else(|| value.as_integer().map(|integer| integer as f64))
                    .ok_or_else(|| {
                        format!("`scroll-factor` takes a number, and `{value}` isn't one")
                    })?;
                if !(number.is_finite() && number > 0.0) {
                    return Err(format!(
                        "a scroll factor has to be more than 0, and {number} isn't"
                    ));
                }
                factor = Some(number);
            }
            Some("app-id") if app_id.is_none() => {
                let value = entry.value().as_string().ok_or_else(|| {
                    format!("`app-id` takes a string, and `{}` isn't one", entry.value())
                })?;
                app_id = Some(value.to_owned());
            }
            _ => {
                return Err(
                    "`scroll-factor` takes one number and one `app-id=\"...\"`".to_owned(),
                )
            }
        }
    }
    match (factor, app_id) {
        (Some(factor), Some(app_id)) => Ok(AppScrollFactor { app_id, factor }),
        (None, _) => Err("`scroll-factor` needs a number, like `scroll-factor 0.5`".to_owned()),
        (_, None) => Err(
            "`scroll-factor` needs the app it's for, like `app-id=\"firefox\"`".to_owned(),
        ),
    }
}

/// The nodes in a block like `input { ... }`, which takes nothing but the block.
fn children(node: &KdlNode) -> Result<&[KdlNode], String> {
    let name = node.name().value();
    if !node.entries().is_empty() {
        return Err(format!("`{name}` takes a block and nothing else"));
    }
    Ok(node.children().map_or(&[], |block| block.nodes()))
}

/// A setting that's on when it's there, like `natural-scroll`, or set outright, like
/// `natural-scroll false`.
fn flag(node: &KdlNode) -> Result<bool, String> {
    let name = node.name().value();
    if node.children().is_some() {
        return Err(format!("`{name}` doesn't take a block"));
    }
    match node.entries() {
        [] => Ok(true),
        [entry] if entry.name().is_none() => entry.value().as_bool().ok_or_else(|| {
            format!(
                "`{name}` is on by itself or takes true or false, and `{}` is neither",
                entry.value()
            )
        }),
        _ => Err(format!("`{name}` takes at most one of true or false")),
    }
}

/// A setting that takes one string, like `layout "us"`.
fn string(node: &KdlNode) -> Result<String, String> {
    let name = node.name().value();
    if node.children().is_some() {
        return Err(format!("`{name}` doesn't take a block"));
    }
    match node.entries() {
        [entry] if entry.name().is_none() => {
            entry.value().as_string().map(str::to_owned).ok_or_else(|| {
                format!("`{name}` takes a string, and `{}` isn't one", entry.value())
            })
        }
        _ => Err(format!("`{name}` takes exactly one string")),
    }
}

/// A node like `spawn-at-startup "qs" "-c" "bar"`, whose arguments are a program and what to
/// pass it.
fn command(node: &KdlNode) -> Result<Vec<String>, String> {
    let name = node.name().value();
    if node.children().is_some() {
        return Err(format!("`{name}` doesn't take a block"));
    }
    let mut command = Vec::new();
    for entry in node.entries() {
        if let Some(property) = entry.name() {
            return Err(format!(
                "`{name}` doesn't take properties like `{}=`",
                property.value()
            ));
        }
        let Some(argument) = entry.value().as_string() else {
            return Err(format!(
                "`{name}` takes strings, and `{}` isn't one",
                entry.value()
            ));
        };
        command.push(argument.to_owned());
    }
    if command.is_empty() {
        return Err(format!("`{name}` needs a program to run"));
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

    fn ok(text: &str) -> Config {
        parse(text).unwrap_or_else(|problems| panic!("{problems:?}"))
    }

    /// The lines of the problems that turn `text` down.
    fn lines(text: &str) -> Vec<Option<usize>> {
        parse(text)
            .expect_err("the file should be turned down")
            .iter()
            .map(|problem| problem.line)
            .collect()
    }

    #[test]
    fn an_empty_file_is_the_default_config() {
        assert_eq!(parse(""), Ok(Config::default()));
        assert_eq!(parse("// nothing here\n"), Ok(Config::default()));
    }

    #[test]
    fn no_file_is_the_default_config() {
        let missing = Path::new("/nonexistent/custco/config.kdl");
        assert_eq!(read(missing), Ok(Config::default()));
    }

    #[test]
    fn spawn_at_startup_takes_a_program_and_its_arguments() {
        assert_eq!(
            ok(r#"
                spawn-at-startup "qs"
                spawn-at-startup "swayidle" "-w" "timeout" "180" "lock"
                "#)
            .spawn_at_startup,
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

        let config = ok(r#"
            terminal "foot" "-e" "tmux"
            launcher "wofi" "--show" "drun"
            "#);
        assert_eq!(config.terminal, ["foot", "-e", "tmux"]);
        assert_eq!(config.launcher, ["wofi", "--show", "drun"]);
    }

    #[test]
    fn a_bad_terminal_or_launcher_turns_the_file_down() {
        assert_eq!(lines("terminal\nlauncher 3\n"), [Some(1), Some(2)]);
    }

    #[test]
    fn the_brightness_command_is_unset_unless_given() {
        assert_eq!(Config::default().brightness_command, None);
        let config = ok(r#"brightness-command "ddc-brightness" "{output}" "{change}""#);
        assert_eq!(
            config.brightness_command.unwrap(),
            ["ddc-brightness", "{output}", "{change}"]
        );
    }

    #[test]
    fn niri_style_kdl_v1_still_reads() {
        // Raw strings are written differently in KDL v1, which niri configs have used.
        assert_eq!(
            ok(r##"spawn-at-startup "sh" "-c" r#"echo "hi""#"##).spawn_at_startup,
            vec![["sh", "-c", r#"echo "hi""#].map(str::to_owned).to_vec()]
        );
    }

    #[test]
    fn one_bad_node_turns_the_whole_file_down_and_every_problem_is_listed() {
        assert_eq!(
            lines(
                "spawn-at-startup\n\
                 spawn-at-startup \"qs\" 3\n\
                 spawn-at-startup \"qs\" config=\"bar\"\n\
                 spawn-at-startup \"qs\" { child; }\n\
                 layout { gaps 16; }\n\
                 spawn-at-startup \"qs\"\n",
            ),
            [Some(1), Some(2), Some(3), Some(4), Some(5)]
        );
    }

    #[test]
    fn natural_scroll_is_off_unless_the_touchpad_block_turns_it_on() {
        assert!(!ok("").touchpad.natural_scroll);
        assert!(!ok("input { touchpad { } }").touchpad.natural_scroll);
        assert!(
            ok("input { touchpad { natural-scroll; } }")
                .touchpad
                .natural_scroll
        );
        assert!(
            ok("input { touchpad { natural-scroll #true; } }")
                .touchpad
                .natural_scroll
        );
        assert!(
            !ok("input { touchpad { natural-scroll #false; } }")
                .touchpad
                .natural_scroll
        );
    }

    #[test]
    fn scroll_factors_are_per_app_and_one_by_default() {
        let touchpad = ok(r#"
            input {
                touchpad {
                    scroll-factor 0.5 app-id="firefox"
                    scroll-factor app-id="com.mitchellh.ghostty" 2
                }
            }
            "#)
        .touchpad;
        assert_eq!(touchpad.scroll_factor(Some("firefox")), 0.5);
        assert_eq!(touchpad.scroll_factor(Some("com.mitchellh.ghostty")), 2.0);
        assert_eq!(touchpad.scroll_factor(Some("Firefox")), 1.0);
        assert_eq!(touchpad.scroll_factor(None), 1.0);
        assert_eq!(Touchpad::default().scroll_factor(Some("firefox")), 1.0);
    }

    #[test]
    fn bad_scroll_factors_are_listed_with_their_line() {
        assert_eq!(
            lines(
                "input {\n\
                 \x20   touchpad {\n\
                 \x20       scroll-factor 0.5\n\
                 \x20       scroll-factor app-id=\"a\"\n\
                 \x20       scroll-factor 0 app-id=\"b\"\n\
                 \x20       scroll-factor -1 app-id=\"c\"\n\
                 \x20       scroll-factor \"fast\" app-id=\"d\"\n\
                 \x20       scroll-factor 2 app-id=\"e\" title=\"x\"\n\
                 \x20       scroll-factor 2 app-id=\"f\"\n\
                 \x20       scroll-factor 3 app-id=\"f\"\n\
                 \x20   }\n\
                 }\n",
            ),
            [Some(3), Some(4), Some(5), Some(6), Some(7), Some(8), Some(10)]
        );
    }

    #[test]
    fn unknown_input_settings_are_listed_with_their_line() {
        assert_eq!(
            lines(
                "input {\n\
                 \x20   touchpad {\n\
                 \x20       tap\n\
                 \x20       natural-scroll \"yes\"\n\
                 \x20       natural-scroll\n\
                 \x20   }\n\
                 \x20   mouse { natural-scroll; }\n\
                 }\n\
                 input \"x\" { }\n",
            ),
            [Some(3), Some(4), Some(7), Some(9)]
        );
    }

    #[test]
    fn xkb_settings_read_as_niri_has_them() {
        let config = ok(r#"
            input {
                keyboard {
                    xkb {
                        layout "us,ru"
                        model "pc104"
                        options "grp:win_space_toggle,ctrl:nocaps"
                    }
                }
            }
            "#);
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
        assert_eq!(
            ok("input { keyboard { xkb { } } }").keyboard.xkb,
            Xkb::default()
        );
    }

    #[test]
    fn bad_xkb_settings_are_listed_with_their_line() {
        assert_eq!(
            lines(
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
            ),
            [Some(4), Some(5), Some(6), Some(9)]
        );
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
    fn a_file_that_doesnt_parse_is_turned_down() {
        let problems = parse("spawn-at-startup \"qs\"\nspawn-at-startup \"unclosed\n")
            .expect_err("the file doesn't parse");
        assert!(!problems.is_empty());
    }

    #[test]
    fn the_problems_say_which_line() {
        let problems = parse("\n\nwallpaper \"x\"\n").expect_err("there's no wallpaper option");
        assert_eq!(
            problems[0].to_string(),
            "line 3: custco doesn't know `wallpaper`"
        );
    }
}
