//! Title bars. A bar is a pastel picked by the window's app, holding the title, a run of
//! slashes cut into the bar, the process name, a minimize button and a close button, and the whole
//! window sits in a black outline.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    f32::consts::SQRT_2,
};

use cosmic_text::Weight;
use smithay::{
    backend::renderer::{
        element::{
            memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
            solid::{SolidColorBuffer, SolidColorRenderElement},
            Kind,
        },
        gles::{GlesError, GlesRenderer},
    },
    desktop::Window,
    reexports::{
        wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Point, Rectangle},
    wayland::compositor::with_states,
};

use crate::{
    ui::paint::{
        app_color, baseline, buffer_element, wash_out, Canvas, Rgb, Stamp, Text, TextPainter, INK,
        ORANGE, OUTLINE,
    },
    wm::fullscreen,
    wm::geometry::{border_rects, grown},
    wm::identity::{process_name_of, toplevel_names},
    wm::layouts,
};

/// Height of a title bar, in logical pixels, including the rule along its bottom.
pub const TITLEBAR_HEIGHT: i32 = 30;
/// Width of each button at the right end of a title bar, including the rule on its left.
pub const BUTTON_WIDTH: i32 = 30;

// Sizes from here on are in logical pixels.
const PADDING: f32 = 10.0;
const TITLE_SIZE: f32 = 11.5;
const PROCESS_SIZE: f32 = 10.0;
const PROCESS_TRACKING: f32 = 0.12;
const PROCESS_OPACITY: f32 = 0.7;
const UNFOCUSED_PROCESS_OPACITY: f32 = 0.55;
/// Space between the slashes and the top and bottom of the bar.
const SLASH_INSET: f32 = 6.0;
/// Space between the slashes and the text on either side of them.
const SLASH_GAP: f32 = 10.0;
/// A slash's thickness, measured along the bar.
const SLASH_WIDTH: f32 = 3.2;
const SLASH_PITCH: f32 = 8.0;
/// How far the walls of a groove reach into it, measured up and down the bar.
const GROOVE_WALL: f32 = 1.0;
/// How far the close button's X reaches from its centre, horizontally and vertically. The
/// minimize button's line is as wide.
const CROSS_REACH: f32 = 5.0;
const PRESSED_SHADOW: f32 = 2.0;

/// What a title bar shows about its window.
#[derive(Clone, Copy, PartialEq)]
pub enum Look {
    Unfocused,
    Focused,
    ScrollMovable,
}

/// A button in a title bar.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TitleButton {
    /// Takes the window out of the current layout.
    Minimize,
    Close,
}

impl TitleButton {
    /// The buttons from left to right, which end at the right end of the bar.
    const ALL: [Self; 2] = [Self::Minimize, Self::Close];
}

/// What the pointer is doing to a title bar button.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum ButtonLook {
    #[default]
    Idle,
    Hovered,
    Pressed,
}

/// Whether custco draws `window`'s title bar, which it does only for clients that agreed to
/// leave decorations to the server. Clients that draw their own, like Chrome, get none, and
/// neither do fullscreen windows or the windows of full screen views.
pub fn has_titlebar(window: &Window) -> bool {
    let Some(toplevel) = window.toplevel() else {
        return false;
    };
    if fullscreen::is_fullscreen(window) || layouts::is_view_window(window) {
        return false;
    }
    let xdg_mode = toplevel.with_pending_state(|state| state.decoration_mode);
    xdg_mode == Some(DecorationMode::ServerSide) || kde_server_side(toplevel.wl_surface())
}

/// Height of `window`'s title bar, which is nothing when it draws its own.
pub fn height(window: &Window) -> i32 {
    if has_titlebar(window) {
        TITLEBAR_HEIGHT
    } else {
        0
    }
}

/// `window`'s frame, which is its title bar and `contents`, the place of what it draws itself.
pub fn framed(window: &Window, contents: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let bar = height(window);
    Rectangle::new(
        contents.loc - Point::from((0, bar)),
        (contents.size.w, contents.size.h + bar).into(),
    )
}

/// The part of `frame` below a title bar `titlebar` high, which is what a client sizes.
pub fn contents_of(frame: Rectangle<i32, Logical>, titlebar: i32) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (frame.loc.x, frame.loc.y + titlebar).into(),
        (frame.size.w.max(1), (frame.size.h - titlebar).max(1)).into(),
    )
}

/// Whether a surface last settled on server-side decorations through the KDE protocol, kept in
/// the surface's data.
struct KdeServerSide(Cell<bool>);

/// Records the decoration mode a surface settled on through the KDE protocol.
pub fn set_kde_server_side(surface: &WlSurface, server_side: bool) {
    with_states(surface, |states| {
        let mode = states
            .data_map
            .get_or_insert(|| KdeServerSide(Cell::new(false)));
        mode.0.set(server_side);
    });
}

fn kde_server_side(surface: &WlSurface) -> bool {
    with_states(surface, |states| {
        states
            .data_map
            .get::<KdeServerSide>()
            .is_some_and(|mode| mode.0.get())
    })
}

/// The title bar button at `pos`, if there's one there, for the window with this frame.
pub fn button_at(frame: Rectangle<i32, Logical>, pos: Point<f64, Logical>) -> Option<TitleButton> {
    let buttons = TitleButton::ALL;
    let left = frame.loc.x + frame.size.w - BUTTON_WIDTH * buttons.len() as i32;
    (0i32..).zip(buttons).find_map(|(index, button)| {
        let area = Rectangle::<i32, Logical>::new(
            (left + index * BUTTON_WIDTH, frame.loc.y).into(),
            (BUTTON_WIDTH, TITLEBAR_HEIGHT).into(),
        );
        area.to_f64().contains(pos).then_some(button)
    })
}

#[derive(PartialEq)]
struct Appearance {
    title: String,
    process: String,
    color: Rgb,
    width: i32,
    look: Look,
    /// The button the pointer is doing something to, and what. The others are idle.
    button: Option<(TitleButton, ButtonLook)>,
    buffer_scale: i32,
}

/// The last title bar drawn for a window, kept in the window's user data.
struct Cached {
    appearance: Appearance,
    buffer: MemoryRenderBuffer,
}

/// Paints title bars.
#[derive(Default)]
pub struct TitlebarPainter {
    /// One slash per bar colour and scale, drawn once and stamped all along each bar.
    slashes: HashMap<([u32; 3], i32), Stamp>,
}

impl TitlebarPainter {
    /// `window`'s title bar, filling `bar`, whose height is always the title bar's own,
    /// `alpha` opaque. `button` is the button the pointer is doing something to, and what.
    #[allow(clippy::too_many_arguments)]
    pub fn element(
        &mut self,
        renderer: &mut GlesRenderer,
        text: &mut TextPainter,
        window: &Window,
        bar: Rectangle<i32, Logical>,
        look: Look,
        button: Option<(TitleButton, ButtonLook)>,
        scale: f64,
        alpha: f32,
    ) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
        let (title, app_id) = toplevel_names(window);
        let process = process_name_of(window);
        let appearance = Appearance {
            title,
            color: app_color(app_id.as_deref().unwrap_or(&process)),
            process,
            width: bar.size.w,
            look,
            button,
            buffer_scale: scale.ceil() as i32,
        };

        let mut cached = window
            .user_data()
            .get_or_insert(|| RefCell::new(None::<Cached>))
            .borrow_mut();

        if cached.as_ref().map(|c| &c.appearance) != Some(&appearance) {
            let buffer = self.paint(text, &appearance);
            *cached = Some(Cached { appearance, buffer });
        }
        let buffer = &cached.as_ref().expect("just painted").buffer;

        buffer_element(renderer, buffer, bar.loc, scale, Some(alpha))
    }

    fn paint(&mut self, text: &mut TextPainter, appearance: &Appearance) -> MemoryRenderBuffer {
        let scale = appearance.buffer_scale;
        let s = scale as f32;
        let (width, height) = (appearance.width * scale, TITLEBAR_HEIGHT * scale);
        // The bar proper, above the rule along its bottom.
        let bar_height = height - OUTLINE * scale;
        let color = match appearance.look {
            Look::ScrollMovable => ORANGE,
            Look::Focused | Look::Unfocused => appearance.color,
        };
        let tones = Tones::of(color);

        let mut canvas = Canvas::new(width, height, color);
        canvas.fill(0, bar_height, width, height, INK);

        let buttons = TitleButton::ALL;
        let buttons_left = width - BUTTON_WIDTH * scale * buttons.len() as i32;
        for (index, button) in (0i32..).zip(buttons) {
            let left = buttons_left + index * BUTTON_WIDTH * scale;
            canvas.fill(left, 0, left + OUTLINE * scale, bar_height, INK);
            let look = match appearance.button {
                Some((pointed_at, look)) if pointed_at == button => look,
                _ => ButtonLook::Idle,
            };
            paint_button(
                &mut canvas,
                button,
                look,
                (left + OUTLINE * scale, left + BUTTON_WIDTH * scale),
                bar_height,
                color,
                &tones,
                s,
            );
        }

        // The process name goes at the right, the title at the left, and the slashes take
        // whatever room is left between them. The process name gives way first.
        let (padding, gap) = (PADDING * s, SLASH_GAP * s);
        let text_right = buttons_left as f32 - padding;
        let mut process = text.shape(
            &appearance.process.to_uppercase(),
            Weight::SEMIBOLD,
            PROCESS_SIZE * s,
            PROCESS_TRACKING,
        );
        if text_right - process.width() - 2.0 * gap - padding < 3.0 * TITLE_SIZE * s {
            process = Text::default();
        }
        let process_left = text_right - process.width();
        let slashes_right = if process.is_empty() {
            buttons_left as f32 - gap
        } else {
            process_left - gap
        };

        let title = text.shape_to_fit(
            &appearance.title.to_uppercase(),
            TITLE_SIZE * s,
            slashes_right - gap - padding,
        );
        let slashes_left = padding + title.width() + gap;

        let baseline = |size: f32| baseline(0, bar_height, size, s);
        text.draw_text(&mut canvas, &title, padding, baseline(TITLE_SIZE), 1.0);
        let process_opacity = match appearance.look {
            Look::Unfocused => UNFOCUSED_PROCESS_OPACITY,
            Look::Focused | Look::ScrollMovable => PROCESS_OPACITY,
        };
        text.draw_text(
            &mut canvas,
            &process,
            process_left,
            baseline(PROCESS_SIZE),
            process_opacity,
        );

        let top = SLASH_INSET as i32 * scale;
        let slash_height = (bar_height - 2 * top) as f32;
        let slash_width = SLASH_WIDTH * s;
        let slash = self
            .slashes
            .entry((color.map(f32::to_bits), scale))
            .or_insert_with(|| {
                // Leaning right, from its bottom-left corner at the origin.
                let inside = |x: f32, y: f32| {
                    let edge = slash_height - y;
                    (0.0..=slash_height).contains(&y) && (edge..=edge + slash_width).contains(&x)
                };
                let bounds = [0.0, 0.0, slash_height + slash_width, slash_height];
                engraved(bounds, GROOVE_WALL * s, &tones, inside)
            });
        for left in slash_positions(
            slashes_left,
            slashes_right,
            slash_height,
            slash_width,
            SLASH_PITCH * s,
        ) {
            canvas.stamp(slash, left as i32, top);
        }

        if appearance.look == Look::Unfocused {
            canvas.map(wash_out);
        }

        canvas.into_buffer(scale)
    }
}

/// Where whole slashes fit between `left` and `right`, as each one's left end. Slashes are
/// `height` tall and lean at 45°, so each spans `height + width` along the bar. The run is
/// centred in the room, and a slash that wouldn't fit whole isn't drawn at all. Slashes start on
/// whole pixels, so that one drawing of a slash serves for all of them.
fn slash_positions(
    left: f32,
    right: f32,
    height: f32,
    width: f32,
    pitch: f32,
) -> impl Iterator<Item = f32> {
    let (room, span) = (right - left, height + width);
    let count = if room < span {
        0
    } else {
        ((room - span) / pitch) as usize + 1
    };
    let used = span + count.saturating_sub(1) as f32 * pitch;
    let centred = (left + (room - used) / 2.0).round();
    let (first, last) = (left.ceil(), (right - used).floor());
    let start = if first <= last {
        centred.clamp(first, last)
    } else {
        centred
    };
    (0..count).map(move |i| start + i as f32 * pitch)
}

/// Paints `button` between `left` and `right`, from the top of the bar down to `bottom`.
#[allow(clippy::too_many_arguments)]
fn paint_button(
    canvas: &mut Canvas,
    button: TitleButton,
    look: ButtonLook,
    (left, right): (i32, i32),
    bottom: i32,
    bar: Rgb,
    tones: &Tones,
    s: f32,
) {
    let center = ((left + right) as f32 / 2.0, bottom as f32 / 2.0);
    let reach = CROSS_REACH * s;
    // The strokes are as thick as the slashes.
    let half_width = SLASH_WIDTH * s / (2.0 * SQRT_2);
    let inside = |x: f32, y: f32| {
        let (dx, dy) = (x - center.0, y - center.1);
        match button {
            // An X.
            TitleButton::Close => {
                let (along, across) = ((dx + dy) / SQRT_2, (dx - dy) / SQRT_2);
                let length = reach * SQRT_2;
                (across.abs() <= half_width && along.abs() <= length)
                    || (along.abs() <= half_width && across.abs() <= length)
            }
            // A line along where the X's feet are.
            TitleButton::Minimize => {
                dx.abs() <= reach && (dy - (reach - half_width)).abs() <= half_width
            }
        }
    };
    let margin = reach + half_width * 2.0;
    let bounds = [
        center.0 - margin,
        center.1 - margin,
        center.0 + margin,
        center.1 + margin,
    ];
    let wall = GROOVE_WALL * s;

    match look {
        ButtonLook::Idle => canvas.stamp(&engraved(bounds, wall, tones, inside), 0, 0),
        ButtonLook::Hovered => {
            canvas.fill(left, 0, right, bottom, INK);
            canvas.paint(bounds, inside, |_, _| bar);
        }
        ButtonLook::Pressed => {
            canvas.fill(left, 0, right, bottom, tones.floor);
            let shadow = (PRESSED_SHADOW * s) as i32;
            canvas.fill(left, 0, right, shadow, tones.shadow);
            canvas.fill(left, 0, left + shadow, bottom, tones.shadow);
            canvas.stamp(
                &engraved(bounds, wall, &Tones::of(tones.floor), inside),
                0,
                0,
            );
        }
    }
}

/// Darker and lighter shades of a bar's colour, for a groove cut into it, lit from above.
struct Tones {
    floor: Rgb,
    /// The upper wall, facing away from the light.
    shadow: Rgb,
    /// The lower wall, facing the light.
    light: Rgb,
}

impl Tones {
    fn of(bar: Rgb) -> Self {
        let [hue, saturation, lightness] = to_hsl(bar);
        let deeper = (saturation * 1.25).min(1.0);
        Self {
            floor: from_hsl(hue, deeper, lightness * 0.84),
            shadow: from_hsl(hue, deeper, lightness * 0.52),
            light: from_hsl(hue, saturation, lightness + (1.0 - lightness) * 0.6),
        }
    }
}

fn to_hsl([r, g, b]: Rgb) -> [f32; 3] {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let lightness = (max + min) / 2.0;
    let delta = max - min;
    if delta == 0.0 {
        return [0.0, 0.0, lightness];
    }
    let saturation = delta / (1.0 - (2.0 * lightness - 1.0).abs());
    let hue = if max == r {
        ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    [hue * 60.0, saturation, lightness]
}

fn from_hsl(hue: f32, saturation: f32, lightness: f32) -> Rgb {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let h = hue / 60.0;
    let x = chroma * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
    let [r, g, b] = match h as u32 {
        0 => [chroma, x, 0.0],
        1 => [x, chroma, 0.0],
        2 => [0.0, chroma, x],
        3 => [0.0, x, chroma],
        4 => [x, 0.0, chroma],
        _ => [chroma, 0.0, x],
    };
    let m = lightness - chroma / 2.0;
    [r + m, g + m, b + m]
}

/// The shape where `inside` holds, cut into the surface as a groove lit from above: its upper
/// wall in shadow and its lower wall catching the light, both `wall` pixels deep.
fn engraved(
    bounds: [f32; 4],
    wall: f32,
    tones: &Tones,
    inside: impl Fn(f32, f32) -> bool,
) -> Stamp {
    let color_at = |x, y| {
        if !inside(x, y + wall) {
            tones.light
        } else if !inside(x, y - wall) {
            tones.shadow
        } else {
            tones.floor
        }
    };
    Stamp::of(bounds, &inside, color_at)
}

/// The black outline around a window's frame, kept in the window's user data.
type Outline = RefCell<[SolidColorBuffer; 4]>;

/// Render elements for the outline just outside `frame`, `alpha` opaque.
pub fn outline_elements(
    window: &Window,
    frame: Rectangle<i32, Logical>,
    scale: f64,
    alpha: f32,
) -> Vec<SolidColorRenderElement> {
    let [r, g, b] = INK;
    let mut buffers = window
        .user_data()
        .get_or_insert(|| -> Outline {
            RefCell::new(std::array::from_fn(|_| {
                SolidColorBuffer::new((0, 0), [r, g, b, 1.0])
            }))
        })
        .borrow_mut();

    let sides = border_rects(grown(frame, OUTLINE), OUTLINE);
    buffers
        .iter_mut()
        .zip(sides)
        .map(|(buffer, side)| {
            buffer.resize(side.size);
            SolidColorRenderElement::from_buffer(
                buffer,
                side.loc.to_physical_precise_round(scale),
                scale,
                alpha,
                Kind::Unspecified,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::paint::{rgb, PALETTE};

    #[test]
    fn slashes_are_whole_and_inside_their_room() {
        let (left, right, height, width, pitch) = (40.0, 173.0, 16.0, 3.2, 8.0);
        let positions: Vec<f32> = slash_positions(left, right, height, width, pitch).collect();
        assert_eq!(positions.len(), 15);
        let first = positions[0];
        let last_end = positions[positions.len() - 1] + height + width;
        assert!(first >= left && last_end <= right);
        // Centred, give or take the rounding to whole pixels.
        assert!(((first - left) - (right - last_end)).abs() <= 1.0);
        assert!(positions.iter().all(|x| x.fract() == 0.0));
    }

    #[test]
    fn no_slash_is_drawn_without_room_for_a_whole_one() {
        assert_eq!(slash_positions(0.0, 19.0, 16.0, 3.2, 8.0).count(), 0);
        assert_eq!(slash_positions(0.0, 19.2, 16.0, 3.2, 8.0).count(), 1);
        assert_eq!(slash_positions(10.0, 5.0, 16.0, 3.2, 8.0).count(), 0);
    }

    #[test]
    fn groove_tones_keep_the_bar_hue() {
        let mint = rgb(0x9fe3c0);
        let tones = Tones::of(mint);
        let hue = to_hsl(mint)[0];
        for tone in [tones.floor, tones.shadow, tones.light] {
            assert!((to_hsl(tone)[0] - hue).abs() < 0.5);
        }
        assert!(to_hsl(tones.shadow)[2] < to_hsl(tones.floor)[2]);
        assert!(to_hsl(tones.floor)[2] < to_hsl(mint)[2]);
        assert!(to_hsl(tones.light)[2] > to_hsl(mint)[2]);
    }

    #[test]
    fn hsl_round_trips() {
        for color in PALETTE.into_iter().chain([INK, ORANGE]) {
            let [h, s, l] = to_hsl(color);
            let back = from_hsl(h, s, l);
            for (a, b) in color.iter().zip(back) {
                assert!((a - b).abs() < 1e-4, "{color:?} came back as {back:?}");
            }
        }
    }

    #[test]
    fn the_buttons_are_the_right_end_of_the_title_bar() {
        let frame = Rectangle::new((100, 50).into(), (400, 300).into());
        let at = |x, y| button_at(frame, (x, y).into());
        assert_eq!(at(499.0, 51.0), Some(TitleButton::Close));
        assert_eq!(at(470.0, 79.0), Some(TitleButton::Close));
        assert_eq!(at(469.0, 60.0), Some(TitleButton::Minimize));
        assert_eq!(at(440.0, 51.0), Some(TitleButton::Minimize));
        assert_eq!(at(439.0, 60.0), None);
        assert_eq!(at(480.0, 80.0), None);
    }
}
