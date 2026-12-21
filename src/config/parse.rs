//! KDL decoding for custco's config file.

use std::collections::BTreeSet;

use kdl::{KdlDocument, KdlNode};
use regex::Regex;

use super::{
    schema::{
        Accel, AppScrollFactor, Color, Config, CursorConfig, Curve, Device, DeviceId, LayoutBar,
        Movement, Pattern, Profile, Vrr, WindowRule, Xkb,
    },
    validate::{Parsed, Problem},
};

/// Turns the KDL into a config, along with each node in it that's wrong. A file that isn't KDL
/// at all gets no config.
pub(super) fn parse_document(text: &str) -> Result<(Parsed, Vec<Problem>), Vec<Problem>> {
    let mut parsed = Parsed {
        config: Config::default(),
        xkb_line: None,
        curves: Vec::new(),
        group_shortcut_lines: Vec::new(),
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

    each_node(
        document.nodes(),
        text,
        &mut problems,
        |node, _, problems| match node.name().value() {
            "spawn-at-startup" => {
                command(node).map(|command| parsed.config.spawn_at_startup.push(command))
            }
            "terminal" => command(node).map(|command| parsed.config.terminal = command),
            "desktop-terminal" => {
                command(node).map(|command| parsed.config.desktop_terminal = command)
            }
            "launcher" => command(node).map(|command| parsed.config.launcher = command),
            "brightness-command" => {
                command(node).map(|command| parsed.config.brightness_command = Some(command))
            }
            "volume-command" => {
                command(node).map(|command| parsed.config.volume_command = Some(command))
            }
            "screenshot-dir" => folder(node).map(|dir| parsed.config.screenshot_dir = dir),
            "window-margin" => margin(node).map(|margin| parsed.config.window_margin = margin),
            "vrr" => vrr(node).map(|vrr| parsed.config.vrr = vrr),
            "layout-bar" => layout_bar(node, text, &mut parsed.config.layout_bar, problems),
            "cursor" => cursor(node, text, &mut parsed.config.cursor, problems),
            "input" => input(node, text, &mut parsed, problems),
            "window-rules" => window_rules(node, text, &mut parsed.config.window_rules, problems),
            "group-shortcuts" => group_shortcuts(node, text, &mut parsed, problems),
            name => Err(format!("custco doesn't know `{name}`")),
        },
    );

    Ok((parsed, problems))
}

/// When screens run at a variable refresh rate, like `vrr "on-demand"`.
fn vrr(node: &KdlNode) -> Result<Vrr, String> {
    let written = string(node)?;
    Vrr::parse(&written)
        .ok_or_else(|| format!("`vrr` is \"off\", \"on\" or \"on-demand\", not {written:?}"))
}

/// The `input` block, whose `touchpad` and `mouse` blocks hold libinput settings as niri's do.
fn input(
    node: &KdlNode,
    text: &str,
    parsed: &mut Parsed,
    problems: &mut Vec<Problem>,
) -> Result<(), String> {
    each_node(
        children(node)?,
        text,
        problems,
        |section, _, problems| match section.name().value() {
            "keyboard" => keyboard(section, text, parsed, problems),
            "touchpad" => touchpad(section, text, parsed, problems),
            "mouse" => mouse(section, text, parsed, problems),
            "device" => device(section, text, parsed, problems),
            name => Err(format!("custco doesn't know `input {{ {name} }}`")),
        },
    );
    Ok(())
}

fn cursor(
    node: &KdlNode,
    text: &str,
    cursor: &mut CursorConfig,
    problems: &mut Vec<Problem>,
) -> Result<(), String> {
    each_node(
        children(node)?,
        text,
        problems,
        |setting, _, _| match setting.name().value() {
            "xcursor-theme" => string(setting).map(|theme| cursor.theme = Some(theme)),
            "xcursor-size" => cursor_size(setting).map(|size| cursor.size = Some(size)),
            name => Err(format!("custco doesn't know `cursor {{ {name} }}`")),
        },
    );
    Ok(())
}

/// The `layout-bar` block, which sets the colours of the desktop's task bar.
fn layout_bar(
    node: &KdlNode,
    text: &str,
    bar: &mut LayoutBar,
    problems: &mut Vec<Problem>,
) -> Result<(), String> {
    each_node(
        children(node)?,
        text,
        problems,
        |setting, _, _| match setting.name().value() {
            "background" => color(setting).map(|color| bar.background = color),
            "button" => color(setting).map(|color| bar.button = color),
            "active-button" => color(setting).map(|color| bar.active_button = color),
            name => Err(format!("custco doesn't know `layout-bar {{ {name} }}`")),
        },
    );
    Ok(())
}

/// A setting that takes a colour, like `background "#f4f1ea"`.
fn color(node: &KdlNode) -> Result<Color, String> {
    let name = node.name().value();
    let written = string(node)?;
    Color::parse(&written).ok_or_else(|| {
        format!("`{name}` takes a colour like \"#f4f1ea\" or \"#fff\", and \"{written}\" isn't one")
    })
}

fn group_name(node: &KdlNode) -> Result<String, String> {
    let name = string(node)?;
    if name.trim().is_empty() {
        return Err("a window group needs a non-empty name".to_owned());
    }
    Ok(name)
}

/// Each binding, e.g. `c "work-chrome"`, assigns one Super+letter.
fn group_shortcuts(
    node: &KdlNode,
    text: &str,
    parsed: &mut Parsed,
    problems: &mut Vec<Problem>,
) -> Result<(), String> {
    each_node(children(node)?, text, problems, |binding, line, _| {
        let name = binding.name().value();
        let letter = name
            .parse::<char>()
            .ok()
            .filter(char::is_ascii_alphabetic)
            .ok_or_else(|| format!("expected a letter A-Z in `group-shortcuts`, got `{name}`"))?
            .to_ascii_lowercase();
        let group = group_name(binding)?;
        if parsed.config.group_shortcuts.contains_key(&letter) {
            return Err(format!("Super+{letter} is bound more than once"));
        }
        parsed.config.group_shortcuts.insert(letter, group);
        parsed.group_shortcut_lines.push((line, letter));
        Ok(())
    });
    Ok(())
}

/// The `window-rules` block, which holds a `window` node for each rule.
fn window_rules(
    node: &KdlNode,
    text: &str,
    rules: &mut Vec<WindowRule>,
    problems: &mut Vec<Problem>,
) -> Result<(), String> {
    each_node(
        children(node)?,
        text,
        problems,
        |rule, _, problems| match rule.name().value() {
            "window" => window_rule(rule, text, problems).map(|rule| rules.push(rule)),
            name => Err(format!("custco doesn't know `window-rules {{ {name} }}`")),
        },
    );
    Ok(())
}

/// A rule like `window title="^Picture in picture$" app-id="^$" command="chrome" { ... }`,
/// whose block says what the windows it matches get.
fn window_rule(
    node: &KdlNode,
    text: &str,
    problems: &mut Vec<Problem>,
) -> Result<WindowRule, String> {
    let mut title = None;
    let mut app_id = None;
    let mut command = None;
    for entry in node.entries() {
        let name = entry.name().map(|name| name.value());
        let slot = match name {
            Some("title") => &mut title,
            Some("app-id") => &mut app_id,
            Some("command") => &mut command,
            _ => {
                return Err(
                    "`window` takes `title=`, and maybe `app-id=` and `command=`, each a \
                     regular expression, and then a block"
                        .to_owned(),
                )
            }
        };
        let name = name.unwrap_or_default();
        if slot.is_some() {
            return Err(format!("`window` has `{name}=` twice"));
        }
        *slot = Some(pattern(name, entry.value())?);
    }
    let title = title.ok_or(
        "`window` needs the title of the windows it's for, like \
         `title=\"^Picture in picture$\"`, or `title=\".\"` for any title",
    )?;

    let mut groups = BTreeSet::new();
    let mut always_on_top = None;
    let mut full_screen_view = None;
    let mut managed = None;
    let mut preferred_size = None;
    let mut layout_title = None;
    let mut layout_name = None;
    let mut icon = None;
    let mut minimum_width = None;
    let mut minimum_height = None;
    each_node(
        block_nodes(node),
        text,
        problems,
        |setting, _, _| match setting.name().value() {
            "group" => group_name(setting).map(|name| {
                groups.insert(name);
            }),
            "always-on-top" => flag(setting).map(|on| always_on_top = Some(on)),
            "full-screen-view" => flag(setting).map(|on| full_screen_view = Some(on)),
            "managed" => flag(setting).map(|on| managed = Some(on)),
            "preferred-size" => size(setting).map(|size| preferred_size = Some(size)),
            "layout-title" => string(setting).map(|title| layout_title = Some(title)),
            "layout-name" => string(setting).map(|name| layout_name = Some(name)),
            "icon" => icon_name(setting).map(|name| icon = Some(name)),
            "minimum-width" => margin(setting).map(|width| minimum_width = Some(width)),
            "minimum-height" => margin(setting).map(|height| minimum_height = Some(height)),
            name => Err(format!(
                "custco doesn't know `window-rules {{ window {{ {name} }} }}`"
            )),
        },
    );
    Ok(WindowRule {
        groups,
        title,
        app_id,
        command,
        always_on_top,
        full_screen_view,
        managed,
        preferred_size,
        layout_title,
        layout_name,
        icon,
        minimum_width,
        minimum_height,
    })
}

/// A setting that names an icon, like `icon "firefox"` or `icon "/home/me/fox.svg"`.
fn icon_name(node: &KdlNode) -> Result<String, String> {
    let name = string(node)?;
    if name.is_empty() {
        return Err(
            "`icon` takes the name of an icon, like `icon \"firefox\"`, or the path of a PNG \
             or SVG file"
                .to_owned(),
        );
    }
    Ok(name)
}

/// A setting that takes a width and a height in logical pixels, like
/// `preferred-size 1400 900`.
fn size(node: &KdlNode) -> Result<(i32, i32), String> {
    let name = node.name().value();
    no_block(node)?;
    let pixels = |entry: &kdl::KdlEntry| {
        let whole = entry
            .value()
            .as_integer()
            .filter(|_| entry.name().is_none());
        whole
            .and_then(|pixels| i32::try_from(pixels).ok())
            .filter(|pixels| *pixels > 0)
            .ok_or_else(|| {
                format!(
                    "`{name}` takes a width and a height in whole pixels, each more than 0, \
                     and `{entry}` isn't one"
                )
            })
    };
    match node.entries() {
        [width, height] => Ok((pixels(width)?, pixels(height)?)),
        _ => Err(format!(
            "`{name}` takes a width and a height, like `{name} 1400 900`"
        )),
    }
}

/// The regular expression given as `name="..."`.
fn pattern(name: &str, value: &kdl::KdlValue) -> Result<Pattern, String> {
    let source = value.as_string().ok_or_else(|| {
        format!("`{name}` takes a regular expression as a string, and `{value}` isn't one")
    })?;
    Regex::new(source).map(Pattern::new).map_err(|error| {
        // The error is several lines, with what's wrong on the last.
        let error = error.to_string();
        let reason = error.lines().last().unwrap_or_default();
        let reason = reason.strip_prefix("error: ").unwrap_or(reason);
        format!("`{name}` takes a regular expression, and {source:?} isn't one: {reason}")
    })
}

/// The biggest cursor size custco takes, which is already far bigger than any theme draws.
const MAX_CURSOR_SIZE: u32 = 256;

fn cursor_size(node: &KdlNode) -> Result<u32, String> {
    let name = node.name().value();
    let value = one_value(node, "number")?;
    value
        .as_integer()
        .and_then(|pixels| u32::try_from(pixels).ok())
        .filter(|pixels| (1..=MAX_CURSOR_SIZE).contains(pixels))
        .ok_or_else(|| {
            format!(
                "`{name}` takes a whole number of pixels from 1 to {MAX_CURSOR_SIZE}, and `{value}` \
                 isn't one"
            )
        })
}

fn keyboard(
    node: &KdlNode,
    text: &str,
    parsed: &mut Parsed,
    problems: &mut Vec<Problem>,
) -> Result<(), String> {
    each_node(
        children(node)?,
        text,
        problems,
        |setting, line, problems| match setting.name().value() {
            "xkb" => {
                parsed.xkb_line.get_or_insert(line);
                xkb(setting, text, &mut parsed.config.keyboard.xkb, problems)
            }
            name => Err(format!(
                "custco doesn't know `input {{ keyboard {{ {name} }} }}`"
            )),
        },
    );
    Ok(())
}

fn xkb(
    node: &KdlNode,
    text: &str,
    xkb: &mut Xkb,
    problems: &mut Vec<Problem>,
) -> Result<(), String> {
    each_node(
        children(node)?,
        text,
        problems,
        |setting, _, _| match setting.name().value() {
            "rules" => string(setting).map(|value| xkb.rules = value),
            "model" => string(setting).map(|value| xkb.model = value),
            "layout" => string(setting).map(|value| xkb.layout = value),
            "variant" => string(setting).map(|value| xkb.variant = value),
            "options" => string(setting).map(|value| xkb.options = Some(value)),
            name => Err(format!(
                "custco doesn't know `input {{ keyboard {{ xkb {{ {name} }} }} }}`"
            )),
        },
    );
    Ok(())
}

fn touchpad(
    node: &KdlNode,
    text: &str,
    parsed: &mut Parsed,
    problems: &mut Vec<Problem>,
) -> Result<(), String> {
    let mut accel = parsed.config.touchpad.accel.clone();
    let mut block = AccelBlock::default();
    each_node(
        children(node)?,
        text,
        problems,
        |setting, line, _| match setting.name().value() {
            "natural-scroll" => flag(setting).map(|on| parsed.config.touchpad.natural_scroll = on),
            "tap" => flag(setting).map(|on| parsed.config.touchpad.tap = on),
            "scroll-factor" => app_scroll_factor(setting).and_then(|factor| {
                let touchpad = &mut parsed.config.touchpad;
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
            name if name.starts_with("accel-") => {
                accel_setting(setting, line, &mut accel, &mut block, parsed)
            }
            name => Err(format!(
                "custco doesn't know `input {{ touchpad {{ {name} }} }}`"
            )),
        },
    );
    problems.extend(block.problem(&accel));
    parsed.config.touchpad.accel = accel;
    Ok(())
}

fn mouse(
    node: &KdlNode,
    text: &str,
    parsed: &mut Parsed,
    problems: &mut Vec<Problem>,
) -> Result<(), String> {
    each_node(
        children(node)?,
        text,
        problems,
        |setting, _, _| match setting.name().value() {
            "natural-scroll" => flag(setting).map(|on| parsed.config.mouse.natural_scroll = on),
            name => Err(format!(
                "custco doesn't know `input {{ mouse {{ {name} }} }}`"
            )),
        },
    );
    Ok(())
}

/// A scroll factor for one app, like `scroll-factor 0.5 app-id="firefox"`.
fn app_scroll_factor(node: &KdlNode) -> Result<AppScrollFactor, String> {
    no_block(node)?;
    let mut factor = None;
    let mut app_id = None;
    for entry in node.entries() {
        match entry.name().map(|name| name.value()) {
            None if factor.is_none() => {
                let value = entry.value();
                let written = number(value).ok_or_else(|| {
                    format!("`scroll-factor` takes a number, and `{value}` isn't one")
                })?;
                factor = Some(positive_scroll_factor(written)?);
            }
            Some("app-id") if app_id.is_none() => {
                let value = entry.value().as_string().ok_or_else(|| {
                    format!("`app-id` takes a string, and `{}` isn't one", entry.value())
                })?;
                app_id = Some(value.to_owned());
            }
            _ => return Err("`scroll-factor` takes one number and one `app-id=\"...\"`".to_owned()),
        }
    }
    match (factor, app_id) {
        (Some(factor), Some(app_id)) => Ok(AppScrollFactor { app_id, factor }),
        (None, _) => Err("`scroll-factor` needs a number, like `scroll-factor 0.5`".to_owned()),
        (_, None) => {
            Err("`scroll-factor` needs the app it's for, like `app-id=\"firefox\"`".to_owned())
        }
    }
}

fn positive_scroll_factor(factor: f64) -> Result<f64, String> {
    if factor.is_finite() && factor > 0.0 {
        Ok(factor)
    } else {
        Err(format!(
            "a scroll factor has to be more than 0, and {factor} isn't"
        ))
    }
}

/// A `device "name" { ... }` block, for one device picked out by the name libinput gives it.
fn device(
    node: &KdlNode,
    text: &str,
    parsed: &mut Parsed,
    problems: &mut Vec<Problem>,
) -> Result<(), String> {
    let usage = "`device` takes the device's name, as `custco --list-devices` lists it, maybe \
                 an `id=\"vendor:product\"` after it, and then a block";
    let mut name = None;
    let mut id = None;
    for entry in node.entries() {
        let value = entry.value();
        match entry.name().map(|property| property.value()) {
            None if name.is_none() => {
                name = Some(value.as_string().ok_or_else(|| {
                    format!("`device` takes the device's name as a string, and `{value}` isn't one")
                })?);
            }
            Some("id") if id.is_none() => {
                id = Some(value.as_string().and_then(DeviceId::parse).ok_or_else(|| {
                    format!(
                        "`id` is the vendor and product in hex, like `id=\"093a:0274\"`, and \
                         `{value}` isn't"
                    )
                })?);
            }
            _ => return Err(usage.to_owned()),
        }
    }
    let name = name.ok_or(usage)?;
    let mut accel = Accel::default();
    let mut block = AccelBlock::default();
    let mut scroll_factor = None;
    each_node(
        block_nodes(node),
        text,
        problems,
        |setting, line, _| match setting.name().value() {
            "scroll-factor" => {
                if setting.entries().iter().any(|entry| entry.name().is_some()) {
                    Err(
                        "a device's `scroll-factor` takes just a number, for all its \
                             scrolling. Factors for apps go in the `touchpad` block"
                            .to_owned(),
                    )
                } else {
                    number_setting(setting)
                        .and_then(positive_scroll_factor)
                        .map(|factor| scroll_factor = Some(factor))
                }
            }
            setting_name if setting_name.starts_with("accel-") => {
                accel_setting(setting, line, &mut accel, &mut block, parsed)
            }
            setting_name => Err(format!(
                "custco doesn't know `input {{ device {{ {setting_name} }} }}`"
            )),
        },
    );
    problems.extend(block.problem(&accel));
    parsed.config.devices.push(Device {
        name: name.to_owned(),
        id,
        accel,
        scroll_factor,
    });
    Ok(())
}

/// What's needed to check a block's acceleration settings once it's all been read.
#[derive(Default)]
struct AccelBlock {
    /// The line of `accel-profile "custom"`, if there's one.
    custom_line: Option<usize>,
}

impl AccelBlock {
    fn problem(&self, accel: &Accel) -> Option<Problem> {
        let line = self.custom_line?;
        (accel.profile == Some(Profile::Custom) && !accel.has_curves()).then(|| {
            Problem::at(
                line,
                "the custom profile needs an `accel-curve` in the same block",
            )
        })
    }
}

/// One of `accel-profile`, `accel-speed` and `accel-curve`.
fn accel_setting(
    node: &KdlNode,
    line: usize,
    accel: &mut Accel,
    block: &mut AccelBlock,
    parsed: &mut Parsed,
) -> Result<(), String> {
    match node.name().value() {
        "accel-profile" => {
            let profile = match string(node)?.as_str() {
                "flat" => Profile::Flat,
                "adaptive" => Profile::Adaptive,
                "custom" => Profile::Custom,
                other => {
                    return Err(format!(
                        "`accel-profile` is \"flat\", \"adaptive\" or \"custom\", not {other:?}"
                    ))
                }
            };
            block.custom_line = (profile == Profile::Custom).then_some(line);
            accel.profile = Some(profile);
            Ok(())
        }
        "accel-speed" => {
            let speed = number_setting(node)?;
            if !(-1.0..=1.0).contains(&speed) {
                return Err(format!("`accel-speed` goes from -1 to 1, so not {speed}"));
            }
            accel.speed = Some(speed);
            Ok(())
        }
        "accel-curve" => {
            let (kind, curve) = accel_curve(node)?;
            parsed.curves.push((line, kind, curve.clone()));
            *accel.curve_mut(kind) = Some(curve);
            Ok(())
        }
        name => Err(format!("custco doesn't know `{name}`")),
    }
}

/// A curve like `accel-curve step=0.25 0 0.05 0.15`, or `accel-curve "scroll" step=1 0 1` for a
/// kind of movement other than pointer motion.
fn accel_curve(node: &KdlNode) -> Result<(Movement, Curve), String> {
    no_block(node)?;
    let mut kind = Movement::Motion;
    let mut step = None;
    let mut points = Vec::new();
    for (index, entry) in node.entries().iter().enumerate() {
        let value = entry.value();
        match entry.name().map(|name| name.value()) {
            Some("step") => {
                step =
                    Some(number(value).ok_or_else(|| {
                        format!("`step` takes a number, and `{value}` isn't one")
                    })?);
            }
            Some(property) => {
                return Err(format!("`accel-curve` takes `step=`, not `{property}=`"))
            }
            None => match (value.as_string(), number(value)) {
                (Some(name), _) if index == 0 => {
                    kind = match name {
                        "motion" => Movement::Motion,
                        "scroll" => Movement::Scroll,
                        "fallback" => Movement::Fallback,
                        other => {
                            return Err(format!(
                                "a curve is for \"motion\", \"scroll\" or \"fallback\", not \
                                 {other:?}"
                            ))
                        }
                    }
                }
                (Some(_), _) => {
                    return Err(
                        "the kind of movement goes first in `accel-curve`, before the points"
                            .to_owned(),
                    )
                }
                (None, Some(point)) => points.push(point),
                (None, None) => {
                    return Err(format!(
                        "`accel-curve` takes numbers for its points, and `{value}` isn't one"
                    ))
                }
            },
        }
    }
    let step =
        step.ok_or("`accel-curve` needs `step=`, the input speed between one point and the next")?;
    Ok((kind, Curve { step, points }))
}

/// The nodes in a block like `input { ... }`, which takes nothing but the block.
fn children(node: &KdlNode) -> Result<&[KdlNode], String> {
    let name = node.name().value();
    if !node.entries().is_empty() {
        return Err(format!("`{name}` takes a block and nothing else"));
    }
    Ok(block_nodes(node))
}

/// The nodes in a node's block, which is none when it has no block.
fn block_nodes(node: &KdlNode) -> &[KdlNode] {
    node.children().map_or(&[], |block| block.nodes())
}

/// Reads each of a block's nodes with `read`, which gets the node, its line and the problems so
/// far, and notes down what `read` says is wrong with a node at that node's line.
fn each_node(
    nodes: &[KdlNode],
    text: &str,
    problems: &mut Vec<Problem>,
    mut read: impl FnMut(&KdlNode, usize, &mut Vec<Problem>) -> Result<(), String>,
) {
    for node in nodes {
        let line = line_of(text, node.span().offset());
        if let Err(message) = read(node, line, problems) {
            problems.push(Problem::at(line, message));
        }
    }
}

/// Turns down a block on a setting that doesn't take one.
fn no_block(node: &KdlNode) -> Result<(), String> {
    if node.children().is_some() {
        return Err(format!("`{}` doesn't take a block", node.name().value()));
    }
    Ok(())
}

/// The value of a setting that takes exactly one, `what` being the kind of value it is.
fn one_value<'a>(node: &'a KdlNode, what: &str) -> Result<&'a kdl::KdlValue, String> {
    no_block(node)?;
    match node.entries() {
        [entry] if entry.name().is_none() => Ok(entry.value()),
        _ => Err(format!(
            "`{}` takes exactly one {what}",
            node.name().value()
        )),
    }
}

/// A setting that's on when it's there, like `natural-scroll`, or set outright, like
/// `natural-scroll false`.
fn flag(node: &KdlNode) -> Result<bool, String> {
    let name = node.name().value();
    no_block(node)?;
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

/// A setting that takes one number, like `accel-speed 0.2`.
fn number_setting(node: &KdlNode) -> Result<f64, String> {
    let name = node.name().value();
    let value = one_value(node, "number")?;
    number(value).ok_or_else(|| format!("`{name}` takes a number, and `{value}` isn't one"))
}

/// A setting that takes a number of logical pixels that can be 0, like `window-margin 10` or a
/// window rule's `minimum-width 740`.
fn margin(node: &KdlNode) -> Result<i32, String> {
    let name = node.name().value();
    let value = one_value(node, "number")?;
    value
        .as_integer()
        .and_then(|pixels| i32::try_from(pixels).ok())
        .filter(|pixels| *pixels >= 0)
        .ok_or_else(|| {
            format!("`{name}` takes a whole number of pixels, 0 or more, and `{value}` isn't one")
        })
}

/// A number, whether it's written like `1` or like `1.0`.
fn number(value: &kdl::KdlValue) -> Option<f64> {
    value
        .as_float()
        .or_else(|| value.as_integer().map(|integer| integer as f64))
}

/// A setting that takes one string, like `layout "us"`.
fn string(node: &KdlNode) -> Result<String, String> {
    let name = node.name().value();
    let value = one_value(node, "string")?;
    value
        .as_string()
        .map(str::to_owned)
        .ok_or_else(|| format!("`{name}` takes a string, and `{value}` isn't one"))
}

/// A setting that takes a folder, like `screenshot-dir "~/Screenshots"`, as a full path or one
/// in the home directory. A path from wherever custco happened to be started is no use.
fn folder(node: &KdlNode) -> Result<String, String> {
    let name = node.name().value();
    let folder = string(node)?;
    if folder.starts_with('/') || folder == "~" || folder.starts_with("~/") {
        Ok(folder)
    } else {
        Err(format!(
            "`{name}` takes a full path, or one starting with `~/`, and `{folder}` is neither"
        ))
    }
}

/// A node like `spawn-at-startup "qs" "-c" "bar"`, whose arguments are a program and what to
/// pass it.
fn command(node: &KdlNode) -> Result<Vec<String>, String> {
    let name = node.name().value();
    no_block(node)?;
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
    use std::path::Path;

    use super::super::{parse, read, schema::*};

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
    fn groups_accumulate_across_rules_and_shortcuts_can_come_first() {
        let config = ok(r#"
            group-shortcuts {
                C "work"
                s "browsers"
            }
            window-rules {
                window title=".*" app-id="^google-chrome(-personal)?$" {
                    group "browsers"
                    preferred-size 1700 1418
                }
                window title=".*" app-id="^google-chrome$" {
                    group "work"
                    group "browsers"
                }
                window title="^Inbox" { group "mail"; }
            }
        "#);
        assert_eq!(config.group_shortcuts[&'c'], "work");
        assert_eq!(config.group_shortcuts[&'s'], "browsers");
        let work = config.window_properties(&names("Inbox", "google-chrome", ""));
        assert_eq!(work.preferred_size, Some((1700, 1418)));
        assert_eq!(
            work.groups.into_iter().collect::<Vec<_>>(),
            ["browsers", "mail", "work"]
        );
        let personal = config.window_properties(&names("", "google-chrome-personal", ""));
        assert_eq!(
            personal.groups.into_iter().collect::<Vec<_>>(),
            ["browsers"]
        );
        assert!(config
            .window_properties(&names("App", "chrome-xyz-Default", ""))
            .groups
            .is_empty());
    }

    #[test]
    fn invalid_group_bindings_turn_the_whole_file_down_at_the_offending_line() {
        let rules = r#"window-rules { window title="." { group "test"; }; }"#;
        for invalid in [
            r#"c "test""#,
            r#"xy "test""#,
            r#"é "test""#,
            r#""2" "test""#,
            r#"a "missing""#,
            r#"b "  ""#,
            r#"k "test" "extra""#,
            "k 1",
            "k",
        ] {
            let text = format!(
                "{rules}\ngroup-shortcuts {{ C \"test\"; }}\ngroup-shortcuts {{\n {invalid}\n}}"
            );
            assert_eq!(lines(&text), [Some(4)], "{invalid}");
        }
        assert_eq!(
            lines("window-rules {\n window title=\".\" {\n group \"\"\n }\n}"),
            [Some(3)]
        );
    }

    #[test]
    fn vrr_is_off_unless_the_file_turns_it_on() {
        assert_eq!(Config::default().vrr, Vrr::Off);
        assert_eq!(ok("terminal \"foot\"\n").vrr, Vrr::Off);
        assert_eq!(ok(r#"vrr "off""#).vrr, Vrr::Off);
        assert_eq!(ok(r#"vrr "on""#).vrr, Vrr::On);
        assert_eq!(ok(r#"vrr "on-demand""#).vrr, Vrr::OnDemand);
    }

    #[test]
    fn the_last_vrr_setting_in_the_file_is_the_one_that_counts() {
        assert_eq!(ok("vrr \"on\"\nvrr \"on-demand\"\n").vrr, Vrr::OnDemand);
        assert_eq!(ok("vrr \"on\"\nvrr \"off\"\n").vrr, Vrr::Off);
    }

    #[test]
    fn a_vrr_setting_that_isnt_one_of_the_three_turns_the_file_down() {
        for invalid in [
            r#"vrr "always""#,
            r#"vrr "On""#,
            r#"vrr "on demand""#,
            r#"vrr """#,
            "vrr #true",
            "vrr 1",
            "vrr",
            r#"vrr "on" "off""#,
            r#"vrr "on" { }"#,
            r#"vrr mode="on""#,
        ] {
            let text = format!("terminal \"foot\"\n{invalid}\n");
            assert_eq!(lines(&text), [Some(2)], "{invalid}");
        }
    }

    #[test]
    fn the_problem_with_a_vrr_setting_says_what_it_can_be() {
        let problems = parse(r#"vrr "always""#).unwrap_err();
        assert_eq!(
            problems[0].to_string(),
            r#"line 1: `vrr` is "off", "on" or "on-demand", not "always""#
        );
    }

    #[test]
    fn a_reload_picks_up_each_change_to_vrr() {
        // A reload applies the file as it parses now, so these are what it goes between.
        let before = ok("vrr \"on\"\n");
        let after = ok("vrr \"on-demand\"\n");
        assert_ne!(before.vrr, after.vrr);
        // Taking the line out goes back to off, rather than keeping what was set.
        assert_eq!(ok("").vrr, Vrr::Off);
        // A file with a bad setting is turned down whole, which leaves what's running alone.
        assert!(parse("vrr \"sometimes\"\n").is_err());
        // Everything else in the file stays as it is, so nothing else gets reapplied.
        let rest = |mut config: Config| {
            config.vrr = Vrr::Off;
            config
        };
        assert_eq!(rest(before), rest(after));
    }

    #[test]
    fn each_vrr_setting_says_when_a_screen_should_have_it_on() {
        for occupied in [false, true] {
            assert!(!Vrr::Off.wants(occupied));
            assert!(Vrr::On.wants(occupied));
            assert_eq!(Vrr::OnDemand.wants(occupied), occupied);
        }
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
    fn the_terminals_and_launcher_are_ghostty_kitty_and_fuzzel_unless_set() {
        let config = Config::default();
        assert_eq!(
            config.terminal,
            [
                "ghostty",
                "--gtk-single-instance=false",
                "--class=custco.managed"
            ]
        );
        assert_eq!(config.desktop_terminal, ["kitty"]);
        assert_eq!(config.launcher, ["fuzzel"]);

        let config = ok(r#"
            terminal "foot" "-e" "tmux"
            desktop-terminal "alacritty" "--title" "desk"
            launcher "wofi" "--show" "drun"
            "#);
        assert_eq!(config.terminal, ["foot", "-e", "tmux"]);
        assert_eq!(config.desktop_terminal, ["alacritty", "--title", "desk"]);
        assert_eq!(config.launcher, ["wofi", "--show", "drun"]);
    }

    #[test]
    fn a_bad_terminal_or_launcher_turns_the_file_down() {
        assert_eq!(
            lines("terminal\nlauncher 3\ndesktop-terminal\n"),
            [Some(1), Some(2), Some(3)]
        );
    }

    #[test]
    fn a_window_rule_can_make_a_window_a_full_screen_view() {
        let config = ok(r#"
            window-rules {
                window title="." app-id="^kagami$" { full-screen-view; }
                window title="^Settings$" app-id="^kagami$" { full-screen-view #false; }
            }
            "#);
        let is_view = |title, app_id| {
            config
                .window_properties(&names(title, app_id, ""))
                .full_screen_view
        };
        assert!(is_view("Mac", "kagami"));
        assert!(!is_view("Settings", "kagami"));
        assert!(!is_view("Mac", "google-chrome"));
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
    fn the_volume_command_is_unset_unless_given() {
        assert_eq!(Config::default().volume_command, None);
        let config = ok(r#"volume-command "set-volume" "--change={change}""#);
        assert_eq!(
            config.volume_command.unwrap(),
            ["set-volume", "--change={change}"]
        );
        assert_eq!(
            lines("volume-command\nvolume-command \"vol\" 10"),
            [Some(1), Some(2)]
        );
    }

    #[test]
    fn screenshots_go_in_the_home_directory_unless_set() {
        assert_eq!(Config::default().screenshot_dir, "~/Screenshots");
        let config = ok(r#"screenshot-dir "~/Pictures/Screenshots""#);
        assert_eq!(config.screenshot_dir, "~/Pictures/Screenshots");
        assert_eq!(
            ok(r#"screenshot-dir "/tmp/shots""#).screenshot_dir,
            "/tmp/shots"
        );
    }

    #[test]
    fn the_screenshot_folder_is_one_full_path() {
        for text in [
            "screenshot-dir",
            "screenshot-dir 3",
            r#"screenshot-dir "Screenshots""#,
            r#"screenshot-dir "~someone/Screenshots""#,
            r#"screenshot-dir "/a" "/b""#,
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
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
    fn the_cursor_block_sets_the_theme_and_size() {
        assert_eq!(ok("").cursor, CursorConfig::default());
        assert_eq!(
            ok(r#"cursor { xcursor-theme "Bibata"; xcursor-size 36; }"#).cursor,
            CursorConfig {
                theme: Some("Bibata".to_owned()),
                size: Some(36),
            }
        );
        assert_eq!(
            ok("cursor { xcursor-size 48; }").cursor,
            CursorConfig {
                theme: None,
                size: Some(48),
            }
        );
    }

    #[test]
    fn the_cursor_size_is_a_whole_number_of_pixels_above_0() {
        for text in [
            "cursor { xcursor-size 0; }",
            "cursor { xcursor-size -24; }",
            "cursor { xcursor-size 24.5; }",
            "cursor { xcursor-size \"24\"; }",
            "cursor { xcursor-size 9999; }",
            "cursor { xcursor-theme 3; }",
            "cursor { size 24; }",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn the_layout_bars_colours_are_the_defaults_unless_set() {
        assert_eq!(ok("").layout_bar, LayoutBar::default());
        let bar = ok("layout-bar {\n    background \"#101010\"\n    active-button \"#fa0\"\n}")
            .layout_bar;
        assert_eq!(bar.background, Color(0x10, 0x10, 0x10));
        assert_eq!(bar.active_button, Color(0xff, 0xaa, 0x00));
        assert_eq!(bar.button, LayoutBar::default().button);
    }

    #[test]
    fn a_layout_bar_colour_has_to_be_hex() {
        let text = "layout-bar {\n    background \"teal\"\n    button \"#12345\"\n    \
                    active-button 7\n    foot \"#fff\"\n}";
        assert_eq!(lines(text), [Some(2), Some(3), Some(4), Some(5)]);
    }

    #[test]
    fn the_window_margin_is_10_unless_set() {
        assert_eq!(ok("").window_margin, 10);
        assert_eq!(ok("window-margin 24").window_margin, 24);
        assert_eq!(ok("window-margin 0").window_margin, 0);
    }

    #[test]
    fn the_window_margin_is_a_whole_number_of_pixels_not_below_0() {
        for text in [
            "window-margin -1",
            "window-margin 1.5",
            "window-margin \"10\"",
            "window-margin",
            "window-margin 1 2",
            "window-margin 99999999999",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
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
    fn natural_scroll_is_on_for_mice_unless_the_mouse_block_turns_it_off() {
        assert!(ok("").mouse.natural_scroll);
        assert!(ok("input { mouse { } }").mouse.natural_scroll);
        assert!(
            ok("input { mouse { natural-scroll; } }")
                .mouse
                .natural_scroll
        );
        assert!(
            !ok("input { mouse { natural-scroll #false; } }")
                .mouse
                .natural_scroll
        );
        // Each block is for its own kind of device.
        let config = ok("input { touchpad { natural-scroll; }; mouse { natural-scroll #false; } }");
        assert!(config.touchpad.natural_scroll);
        assert!(!config.mouse.natural_scroll);
    }

    #[test]
    fn tapping_is_off_unless_the_touchpad_block_turns_it_on() {
        assert!(!ok("").touchpad.tap);
        assert!(!ok("input { touchpad { } }").touchpad.tap);
        assert!(ok("input { touchpad { tap; } }").touchpad.tap);
        assert!(ok("input { touchpad { tap #true; } }").touchpad.tap);
        assert!(!ok("input { touchpad { tap #false; } }").touchpad.tap);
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
            [
                Some(3),
                Some(4),
                Some(5),
                Some(6),
                Some(7),
                Some(8),
                Some(10)
            ]
        );
    }

    #[test]
    fn unknown_input_settings_are_listed_with_their_line() {
        assert_eq!(
            lines(
                "input {\n\
                 \x20   touchpad {\n\
                 \x20       dwt\n\
                 \x20       natural-scroll \"yes\"\n\
                 \x20       natural-scroll\n\
                 \x20   }\n\
                 \x20   mouse {\n\
                 \x20       natural-scroll\n\
                 \x20       tap\n\
                 \x20       natural-scroll 1\n\
                 \x20   }\n\
                 \x20   trackball { natural-scroll; }\n\
                 }\n\
                 input \"x\" { }\n",
            ),
            [Some(3), Some(4), Some(9), Some(10), Some(12), Some(14)]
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

    fn curve(step: f64, points: &[f64]) -> Option<Curve> {
        Some(Curve {
            step,
            points: points.to_vec(),
        })
    }

    #[test]
    fn acceleration_is_libinputs_default_unless_set() {
        let config = ok("input { touchpad { natural-scroll; } }");
        assert_eq!(config.touchpad.accel, Accel::default());
        assert_eq!(config.accel_for("anything", None, true), Accel::default());
        assert!(!config.sets_accel());
    }

    #[test]
    fn a_touchpad_curve_is_enough_to_use_the_custom_profile() {
        let config = ok(r#"
            input {
                touchpad {
                    accel-curve step=0.25 0 0.05 0.15 0.4
                    accel-curve "scroll" step=1 0.0 0.9
                }
            }
            "#);
        let accel = config.accel_for("PIXA3854:00 093A:0274 Touchpad", None, true);
        assert_eq!(accel.profile, Some(Profile::Custom));
        assert_eq!(accel.motion, curve(0.25, &[0.0, 0.05, 0.15, 0.4]));
        assert_eq!(accel.scroll, curve(1.0, &[0.0, 0.9]));
        assert_eq!(accel.fallback, None);
        // The touchpad block isn't for mice.
        assert_eq!(
            config.accel_for("Some Mouse", None, false),
            Accel::default()
        );
        assert!(config.sets_accel());
    }

    #[test]
    fn naming_another_profile_leaves_the_curve_in_the_file_unused() {
        let config = ok(r#"
            input {
                touchpad {
                    accel-profile "adaptive"
                    accel-speed -0.3
                    accel-curve step=0.25 0 0.05 0.15 0.4
                }
            }
            "#);
        let accel = config.accel_for("pad", None, true);
        assert_eq!(accel.profile, Some(Profile::Adaptive));
        assert_eq!(accel.speed, Some(-0.3));
    }

    #[test]
    fn a_device_block_overrides_the_touchpad_block_for_that_device() {
        let config = ok(r#"
            input {
                touchpad {
                    accel-profile "flat"
                    accel-speed 0.5
                }
                device "PIXA3854:00 093A:0274 Touchpad" {
                    accel-curve step=0.5 0 0.2 0.8
                }
                device "Logitech Mouse" {
                    accel-profile "flat"
                }
                device "Logitech Mouse" {
                    accel-speed 0.2
                }
            }
            "#);
        let pad = config.accel_for("PIXA3854:00 093A:0274 Touchpad", None, true);
        assert_eq!(pad.profile, Some(Profile::Custom));
        assert_eq!(pad.speed, Some(0.5));
        assert_eq!(pad.motion, curve(0.5, &[0.0, 0.2, 0.8]));

        let other_pad = config.accel_for("Another Touchpad", None, true);
        assert_eq!(other_pad.profile, Some(Profile::Flat));
        assert_eq!(other_pad.motion, None);

        let mouse = config.accel_for("Logitech Mouse", None, false);
        assert_eq!(mouse.profile, Some(Profile::Flat));
        assert_eq!(mouse.speed, Some(0.2));
    }

    #[test]
    fn a_device_block_with_curves_replaces_the_touchpad_blocks_curves() {
        let config = ok(r#"
            input {
                touchpad {
                    accel-curve step=1 0 1
                    accel-curve "scroll" step=1 0 1
                }
                device "pad" {
                    accel-curve step=0.5 0 0.2 0.8
                }
            }
            "#);
        let accel = config.accel_for("pad", None, true);
        assert_eq!(accel.motion, curve(0.5, &[0.0, 0.2, 0.8]));
        assert_eq!(accel.scroll, None);
    }

    #[test]
    fn a_device_block_sets_a_scroll_factor_for_that_device() {
        let config = ok(r#"
            input {
                device "Logitech Mouse" {
                    scroll-factor 0.5
                }
                device "Logitech Mouse" {
                    accel-speed 0.2
                }
                device "pad" {
                    scroll-factor 2
                    accel-profile "flat"
                }
                device "pad" {
                    scroll-factor 1.5
                }
            }
            "#);
        assert_eq!(config.device_scroll_factor("Logitech Mouse", None), 0.5);
        assert_eq!(config.device_scroll_factor("pad", None), 1.5);
        assert_eq!(config.device_scroll_factor("Another Mouse", None), 1.0);
        assert_eq!(
            config.accel_for("pad", None, true).profile,
            Some(Profile::Flat)
        );
        assert!(config.sets_device_scroll_factor());
        assert!(!Config::default().sets_device_scroll_factor());
    }

    #[test]
    fn an_id_narrows_a_device_block_to_the_device_with_that_vendor_and_product() {
        let config = ok(r#"
            input {
                device "USB Optical Mouse" {
                    scroll-factor 2
                }
                device "USB Optical Mouse" id="046D:c077" {
                    scroll-factor 0.5
                    accel-profile "flat"
                }
            }
            "#);
        let logitech = Some(DeviceId {
            vendor: 0x046d,
            product: 0xc077,
        });
        let other = Some(DeviceId {
            vendor: 0x1bcf,
            product: 0x0005,
        });
        let name = "USB Optical Mouse";
        assert_eq!(config.device_scroll_factor(name, logitech), 0.5);
        assert_eq!(config.device_scroll_factor(name, other), 2.0);
        assert_eq!(config.device_scroll_factor(name, None), 2.0);
        assert_eq!(config.device_scroll_factor("Other Mouse", logitech), 1.0);
        assert_eq!(
            config.accel_for(name, logitech, false).profile,
            Some(Profile::Flat)
        );
        assert_eq!(config.accel_for(name, other, false).profile, None);
    }

    #[test]
    fn bad_device_ids_are_listed_with_their_line() {
        assert_eq!(
            lines(
                "input {\n\
                 \x20   device \"a\" id=\"046d\" { scroll-factor 2; }\n\
                 \x20   device \"a\" id=\"046d:c07g\" { scroll-factor 2; }\n\
                 \x20   device \"a\" id=\"046d:c0777\" { scroll-factor 2; }\n\
                 \x20   device \"a\" id=1 { scroll-factor 2; }\n\
                 \x20   device \"a\" id=\"046d:c077\" id=\"046d:c077\" { scroll-factor 2; }\n\
                 \x20   device \"a\" vendor=\"046d\" { scroll-factor 2; }\n\
                 \x20   device id=\"046d:c077\" { scroll-factor 2; }\n\
                 \x20   device \"a\" id=\"046d:c077\" { scroll-factor 2; }\n\
                 }\n",
            ),
            [
                Some(2),
                Some(3),
                Some(4),
                Some(5),
                Some(6),
                Some(7),
                Some(8)
            ]
        );
    }

    #[test]
    fn bad_device_scroll_factors_are_listed_with_their_line() {
        assert_eq!(
            lines(
                "input {\n\
                 \x20   device \"pad\" {\n\
                 \x20       scroll-factor 0\n\
                 \x20       scroll-factor -1\n\
                 \x20       scroll-factor \"fast\"\n\
                 \x20       scroll-factor\n\
                 \x20       scroll-factor 1 2\n\
                 \x20       scroll-factor 2 app-id=\"firefox\"\n\
                 \x20       scroll-factor 2\n\
                 \x20   }\n\
                 }\n",
            ),
            [Some(3), Some(4), Some(5), Some(6), Some(7), Some(8)]
        );
    }

    #[test]
    fn bad_acceleration_settings_are_listed_with_their_line() {
        assert_eq!(
            lines(
                "input {\n\
                 \x20   touchpad {\n\
                 \x20       accel-profile \"fast\"\n\
                 \x20       accel-speed 2\n\
                 \x20       accel-curve 0 1\n\
                 \x20       accel-curve step=1 0 \"x\"\n\
                 \x20       accel-curve step=1 0 1 \"scroll\"\n\
                 \x20       accel-curve \"zoom\" step=1 0 1\n\
                 \x20       accel-curve step=1 speed=2 0 1\n\
                 \x20       accel-wobble 3\n\
                 \x20   }\n\
                 \x20   device { accel-speed 0; }\n\
                 \x20   device \"pad\" { natural-scroll; }\n\
                 }\n",
            ),
            [
                Some(3),
                Some(4),
                Some(5),
                Some(6),
                Some(7),
                Some(8),
                Some(9),
                Some(10),
                Some(12),
                Some(13)
            ]
        );
    }

    #[test]
    fn the_custom_profile_needs_a_curve_in_its_block() {
        assert_eq!(
            lines("input {\n    touchpad {\n        accel-profile \"custom\"\n    }\n}\n"),
            [Some(3)]
        );
    }

    fn names<'a>(title: &'a str, app_id: &'a str, command: &'a str) -> WindowNames<'a> {
        WindowNames {
            title,
            app_id,
            command,
        }
    }

    #[test]
    fn there_are_no_window_rules_unless_given() {
        let config = ok("");
        assert_eq!(config.window_rules, []);
        assert!(
            !config
                .window_properties(&names("Picture in picture", "", "chrome"))
                .always_on_top
        );
    }

    #[test]
    fn a_window_rule_matches_on_title_alone() {
        let config = ok(r#"
            window-rules {
                window title="^Picture in picture$" {
                    always-on-top
                }
            }
            "#);
        let on_top = |title| {
            config
                .window_properties(&names(title, "google-chrome", "/opt/chrome --flag"))
                .always_on_top
        };
        assert!(on_top("Picture in picture"));
        assert!(!on_top("Picture in picture - Google Chrome"));
        assert!(!on_top("Inbox"));
    }

    #[test]
    fn a_window_rule_says_what_the_layout_list_calls_a_windows_app() {
        let config = ok(r#"
            window-rules {
                window title="." app-id="^signal$" { layout-name "Signal (work)"; }
            }
            "#);
        let name = |app_id| {
            config
                .window_properties(&names("Signal", app_id, "electron"))
                .layout_name
        };
        assert_eq!(name("signal").as_deref(), Some("Signal (work)"));
        assert_eq!(name("slack"), None);

        assert_eq!(
            lines("window-rules {\n    window title=\".\" { layout-name; }\n}\n"),
            [Some(2)]
        );
    }

    #[test]
    fn a_window_rule_says_what_a_windows_icon_is() {
        let config = ok(r#"
            window-rules {
                window title="." app-id="^chrome" { icon "google-chrome"; }
                window title="." app-id="^chrome-ken$" { icon "/home/ken/chrome.png"; }
            }
            "#);
        let icon = |app_id| {
            config
                .window_properties(&names("Inbox", app_id, "chrome"))
                .icon
        };
        assert_eq!(icon("chrome-work").as_deref(), Some("google-chrome"));
        assert_eq!(icon("chrome-ken").as_deref(), Some("/home/ken/chrome.png"));
        assert_eq!(icon("firefox"), None);

        for setting in ["icon", "icon \"\"", "icon 3", "icon \"a\" \"b\""] {
            let text = format!("window-rules {{\n    window title=\".\" {{ {setting}; }}\n}}\n");
            assert_eq!(lines(&text), [Some(2)], "{setting}");
        }
    }

    #[test]
    fn a_window_rule_says_what_the_layout_list_calls_a_window() {
        let config = ok(r#"
            window-rules {
                window title="." app-id="^chrome-ken$" { layout-title "Ken: {title}"; }
                window title="." app-id="^chrome-work$" { layout-title "Work"; }
            }
            "#);
        let shown = |app_id| {
            config
                .window_properties(&names("Inbox - Google Chrome", app_id, "chrome"))
                .title_in_layout_list("Inbox - Google Chrome")
        };
        assert_eq!(shown("chrome-ken"), "Ken: Inbox - Google Chrome");
        assert_eq!(shown("chrome-work"), "Work");
        assert_eq!(shown("google-chrome"), "Inbox - Google Chrome");

        assert_eq!(
            lines("window-rules {\n    window title=\".\" { layout-title 3; }\n}\n"),
            [Some(2)]
        );
    }

    #[test]
    fn a_window_is_managed_only_when_its_app_id_or_a_rule_says_so() {
        let config = Config::default();
        let managed = |config: &Config, app_id| {
            config
                .window_properties(&names("zsh", app_id, "ghostty"))
                .managed
        };
        assert!(!managed(&config, "com.mitchellh.ghostty"));
        assert!(managed(&config, "custco.managed"));

        let config = ok(r#"
            window-rules {
                window title="." app-id="^foot$" { managed; }
                window title="." app-id="^custco\\.managed$" { managed #false; }
            }
        "#);
        assert!(managed(&config, "foot"));
        assert!(!managed(&config, "footclient"));
        assert!(!managed(&config, "custco.managed"));
    }

    #[test]
    fn a_pattern_matches_anywhere_unless_anchored() {
        let config = ok(r#"window-rules { window title="Picture" { always-on-top; }; }"#);
        assert!(
            config
                .window_properties(&names("A Picture in picture", "", ""))
                .always_on_top
        );
    }

    #[test]
    fn a_window_rule_needs_every_pattern_it_gives_to_match() {
        let config = ok(r#"
            window-rules {
                window title="^Picture in picture$" app-id="^$" command="/chrome( |$)" {
                    always-on-top
                }
            }
            "#);
        let on_top = |app_id, command| {
            config
                .window_properties(&names("Picture in picture", app_id, command))
                .always_on_top
        };
        assert!(on_top("", "/nix/store/x-google-chrome/chrome --type=x"));
        assert!(on_top("", "/usr/bin/chrome"));
        // A window with an app ID, and one from another program.
        assert!(!on_top("google-chrome", "/usr/bin/chrome"));
        assert!(!on_top("", "/usr/bin/firefox"));
        // A window whose program isn't known has an empty command.
        assert!(!on_top("", ""));
    }

    #[test]
    fn a_later_window_rule_overrides_an_earlier_one() {
        let config = ok(r#"
            window-rules {
                window title="." app-id="^mpv$" { always-on-top; }
                window title="^Playlist$" { always-on-top #false; }
                window title="^About$" { }
            }
            "#);
        let on_top = |title| {
            config
                .window_properties(&names(title, "mpv", "mpv film.mkv"))
                .always_on_top
        };
        assert!(on_top("film.mkv"));
        assert!(!on_top("Playlist"));
        // A rule that says nothing about it leaves it as it was.
        assert!(on_top("About"));
    }

    #[test]
    fn a_bad_window_rule_turns_the_file_down() {
        assert_eq!(
            lines(
                "window-rules {\n\
                 \x20   window { always-on-top; }\n\
                 \x20   window app-id=\"mpv\" { always-on-top; }\n\
                 \x20   window title=\"(\" { always-on-top; }\n\
                 \x20   window title=3 { always-on-top; }\n\
                 \x20   window \"mpv\" { always-on-top; }\n\
                 \x20   window title=\"a\" title=\"b\" { always-on-top; }\n\
                 \x20   window title=\"a\" class=\"b\" { always-on-top; }\n\
                 \x20   window title=\"a\" {\n\
                 \x20       always-on-top \"yes\"\n\
                 \x20       sticky\n\
                 \x20   }\n\
                 \x20   rule title=\"a\"\n\
                 }\n\
                 window-rules \"mpv\"\n",
            ),
            [
                Some(2),
                Some(3),
                Some(4),
                Some(5),
                Some(6),
                Some(7),
                Some(8),
                Some(10),
                Some(11),
                Some(13),
                Some(15)
            ]
        );
    }

    #[test]
    fn a_window_rule_can_give_the_size_a_window_would_like() {
        let config = ok(r#"
            window-rules {
                window title="." app-id="^firefox$" {
                    preferred-size 1600 1000
                }
                window title="^Library$" app-id="^firefox$" {
                    preferred-size 900 600
                }
            }
            "#);
        let size = |title, app_id| {
            config
                .window_properties(&names(title, app_id, ""))
                .preferred_size
        };
        assert_eq!(size("Inbox", "firefox"), Some((1600, 1000)));
        // A later rule's size replaces an earlier one's.
        assert_eq!(size("Library", "firefox"), Some((900, 600)));
        assert_eq!(size("Inbox", "mpv"), None);
    }

    #[test]
    fn a_window_rule_can_give_the_least_a_window_should_be() {
        let config = ok(r#"
            window-rules {
                window title="." app-id="^foot$" {
                    minimum-width 740
                    minimum-height 300
                }
                window title="^scratch$" app-id="^foot$" {
                    minimum-width 400
                }
            }
            "#);
        let least = |title, app_id| {
            let properties = config.window_properties(&names(title, app_id, ""));
            (properties.minimum_width, properties.minimum_height)
        };
        assert_eq!(least("zsh", "foot"), (Some(740), Some(300)));
        // A later rule replaces only what it gives.
        assert_eq!(least("scratch", "foot"), (Some(400), Some(300)));
        assert_eq!(least("zsh", "mpv"), (None, None));

        assert_eq!(
            lines(
                "window-rules {\n    window title=\".\" {\n        minimum-width -1\n        \
                 minimum-height 300 200\n        minimum-width \"wide\"\n    }\n}\n"
            ),
            [Some(3), Some(4), Some(5)]
        );
    }

    #[test]
    fn a_bad_preferred_size_turns_the_file_down() {
        assert_eq!(
            lines(
                "window-rules {\n\
                 \x20   window title=\"a\" {\n\
                 \x20       preferred-size 1400\n\
                 \x20       preferred-size 1400 0\n\
                 \x20       preferred-size 1400.5 900\n\
                 \x20       preferred-size \"big\" 900\n\
                 \x20       preferred-size width=1400 900\n\
                 \x20       preferred-size 1400 900 { }\n\
                 \x20       preferred-size 1400 900\n\
                 \x20   }\n\
                 }\n",
            ),
            [Some(3), Some(4), Some(5), Some(6), Some(7), Some(8)]
        );
    }

    #[test]
    fn a_bad_pattern_says_what_is_wrong_with_it_on_one_line() {
        let problems = parse(r#"window-rules { window title="(" { always-on-top; }; }"#)
            .expect_err("the pattern doesn't parse");
        assert_eq!(
            problems[0].to_string(),
            "line 1: `title` takes a regular expression, and \"(\" isn't one: unclosed group"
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
