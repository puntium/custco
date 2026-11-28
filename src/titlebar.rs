//! Title bars. A bar is a pastel picked by the window's app, holding the title, a run of
//! slashes cut into the bar, the process name, a minimize button and a close button, and the whole
//! window sits in a black outline.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    f32::consts::SQRT_2,
    sync::Arc,
};

use cosmic_text::{
    fontdb, Attrs, Buffer, Color, Family, FontSystem, LayoutGlyph, Metrics, Shaping, SwashCache,
    Weight, Wrap,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::{SolidColorBuffer, SolidColorRenderElement},
                Kind,
            },
            gles::{GlesError, GlesRenderer},
        },
    },
    desktop::Window,
    reexports::{
        wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Physical, Point, Rectangle, Size, Transform},
    wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData},
};

use crate::geometry::{border_rects, grown};
use crate::{fullscreen, layouts, reload::ConfigNotice};

/// Height of a title bar, in logical pixels, including the rule along its bottom.
pub const TITLEBAR_HEIGHT: i32 = 30;
/// Thickness of the outline around a window, and of the rules inside its title bar.
pub const OUTLINE: i32 = 2;
/// Width of each button at the right end of a title bar, including the rule on its left.
pub const BUTTON_WIDTH: i32 = 30;

const EXTRA_BOLD: &[u8] = include_bytes!(concat!(
    env!("CUSTCO_FONTS"),
    "/JetBrainsMono-ExtraBold.otf"
));
const SEMI_BOLD: &[u8] =
    include_bytes!(concat!(env!("CUSTCO_FONTS"), "/JetBrainsMono-SemiBold.otf"));
const FAMILY: &str = "JetBrains Mono";
/// Iosevka, which is narrower, for where room is short. Half an em a letter where JetBrains
/// Mono takes 0.6.
const NARROW_EXTRA_BOLD: &[u8] =
    include_bytes!(concat!(env!("CUSTCO_FONTS"), "/Iosevka-ExtraBold.ttf"));
const NARROW_FAMILY: &str = "Iosevka";

pub(crate) type Rgb = [f32; 3];

pub(crate) const fn rgb(hex: u32) -> Rgb {
    [
        ((hex >> 16) & 0xff) as f32 / 255.0,
        ((hex >> 8) & 0xff) as f32 / 255.0,
        (hex & 0xff) as f32 / 255.0,
    ]
}

pub(crate) const INK: Rgb = rgb(0x0d0d0d);
/// The off-white that custco's own panels and labels are drawn on.
pub(crate) const PAPER: Rgb = rgb(0xf4f1ea);
/// A window that scrolling would move right now.
const SCROLL_MOVABLE: Rgb = rgb(0xff7a1a);
/// The least room the size of a window being resized is given, however narrow the window.
const RESIZE_SIZE_MIN_WIDTH: i32 = 160;
/// Bar colours, picked by app. None of them is close to the scroll orange.
const PALETTE: [Rgb; 8] = [
    rgb(0xc4b5ff),
    rgb(0x9fe3c0),
    rgb(0x8fd3ff),
    rgb(0xffb8d9),
    rgb(0xf6e08a),
    rgb(0xc9e6a0),
    rgb(0xa9b8ff),
    rgb(0x8fe6dc),
];

// Sizes from here on are in logical pixels.
const PADDING: f32 = 10.0;
const TITLE_SIZE: f32 = 11.5;
/// Extra space between letters, as a fraction of the font size.
pub(crate) const TITLE_TRACKING: f32 = 0.08;
const PROCESS_SIZE: f32 = 10.0;
const PROCESS_TRACKING: f32 = 0.12;
const PROCESS_OPACITY: f32 = 0.7;
const UNFOCUSED_PROCESS_OPACITY: f32 = 0.55;
/// Height of JetBrains Mono's capitals as a fraction of the font size, for centring them.
pub(crate) const CAP_HEIGHT: f32 = 0.73;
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

/// What the prompt to confirm quitting says.
const QUIT_PROMPT: &str = "PRESS CTRL+ALT+BACKSPACE AGAIN TO QUIT";
const SLAB_TEXT_SIZE: f32 = 14.0;
const SLAB_HEIGHT: i32 = 44;
const SLAB_PADDING: f32 = 20.0;
/// Space between the config notice and the top and sides of the screen, or of any panel there.
const NOTICE_MARGIN: i32 = 16;
/// The config file was turned down.
const CONFIG_PROBLEMS: Rgb = rgb(0xff8f8f);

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

pub struct TitlebarPainter {
    font_system: FontSystem,
    swash_cache: SwashCache,
    /// Text already laid out, since a window being resized or squeezed repaints its title bar
    /// every frame without its title changing.
    shaped: HashMap<ShapeKey, Text>,
    /// One slash per bar colour and scale, drawn once and stamped all along each bar.
    slashes: HashMap<([u32; 3], i32), Stamp>,
    /// The quit prompt, as last painted.
    quit_prompt: Option<Slab>,
    /// The notice about the config file, as last painted.
    config_notice: Option<Slab>,
    /// The size of the window being resized, as last painted.
    resize_size: Option<Slab>,
}

/// A line of text on a slab of colour outlined in black, like the quit prompt.
struct Slab {
    look: SlabLook,
    size: Size<i32, Logical>,
    buffer: MemoryRenderBuffer,
}

/// Everything a slab is painted from, to tell when it needs painting again.
#[derive(Clone, PartialEq)]
struct SlabLook {
    text: String,
    color: Rgb,
    buffer_scale: i32,
    /// The widest it can be, in logical pixels. Text that doesn't fit is cut short.
    max_width: i32,
}

/// Which slab is meant.
#[derive(Clone, Copy)]
enum SlabSlot {
    QuitPrompt,
    ConfigNotice,
    ResizeSize,
}

/// Text, whether it's in the narrow font, weight, size and tracking.
type ShapeKey = (String, bool, u16, u32, u32);

/// How many laid out strings to keep before starting over.
const SHAPED_LIMIT: usize = 64;

impl TitlebarPainter {
    pub fn new() -> Self {
        let fonts = [EXTRA_BOLD, SEMI_BOLD, NARROW_EXTRA_BOLD]
            .map(|data| fontdb::Source::Binary(Arc::new(data)));
        Self {
            font_system: FontSystem::new_with_fonts(fonts),
            swash_cache: SwashCache::new(),
            shaped: HashMap::new(),
            slashes: HashMap::new(),
            quit_prompt: None,
            config_notice: None,
            resize_size: None,
        }
    }

    /// `window`'s title bar, filling `bar`, whose height is always the title bar's own,
    /// `alpha` opaque. `button` is the button the pointer is doing something to, and what.
    #[allow(clippy::too_many_arguments)]
    pub fn element(
        &mut self,
        renderer: &mut GlesRenderer,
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
            let buffer = self.paint(&appearance);
            *cached = Some(Cached { appearance, buffer });
        }
        let buffer = &cached.as_ref().expect("just painted").buffer;

        buffer_element(renderer, buffer, bar.loc, scale, Some(alpha))
    }

    /// The prompt to confirm quitting, in the middle of an output `size` big.
    pub fn quit_prompt_element(
        &mut self,
        renderer: &mut GlesRenderer,
        size: Size<i32, Logical>,
        scale: f64,
    ) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
        let look = SlabLook {
            text: QUIT_PROMPT.to_owned(),
            color: SCROLL_MOVABLE,
            buffer_scale: scale.ceil() as i32,
            max_width: size.w,
        };
        let (prompt_size, buffer) = self.slab(SlabSlot::QuitPrompt, look);
        let location = Point::<i32, Logical>::from((
            (size.w - prompt_size.w) / 2,
            (size.h - prompt_size.h) / 2,
        ));
        buffer_element(renderer, &buffer, location, scale, None)
    }

    /// The notice that the config file was turned down, at the top middle of `area`, which is
    /// the part of the output that panels leave free.
    pub fn config_notice_element(
        &mut self,
        renderer: &mut GlesRenderer,
        notice: &ConfigNotice,
        area: Rectangle<i32, Logical>,
        scale: f64,
    ) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
        let look = SlabLook {
            text: notice.text(),
            color: CONFIG_PROBLEMS,
            buffer_scale: scale.ceil() as i32,
            max_width: area.size.w - 2 * NOTICE_MARGIN,
        };
        let (notice_size, buffer) = self.slab(SlabSlot::ConfigNotice, look);
        let location = area.loc
            + Point::<i32, Logical>::from(((area.size.w - notice_size.w) / 2, NOTICE_MARGIN));
        buffer_element(renderer, &buffer, location, scale, None)
    }

    /// How big a window is, for while it's being resized or Win is held over it. It's the size
    /// of its `frame`, which is its area with its title bar, in logical pixels, which is what a
    /// window rule's `preferred-size` takes. It sits with the middle of its bottom edge at
    /// `above`, or without one, in the middle of the frame.
    pub fn window_size_element(
        &mut self,
        renderer: &mut GlesRenderer,
        frame: Rectangle<i32, Logical>,
        above: Option<Point<i32, Logical>>,
        scale: f64,
    ) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
        let look = SlabLook {
            text: format!("{} × {}", frame.size.w, frame.size.h),
            color: SCROLL_MOVABLE,
            buffer_scale: scale.ceil() as i32,
            max_width: frame.size.w.max(RESIZE_SIZE_MIN_WIDTH),
        };
        let (size, buffer) = self.slab(SlabSlot::ResizeSize, look);
        let location = match above {
            Some(above) => above - Point::from((size.w / 2, size.h)),
            None => {
                frame.loc
                    + Point::<i32, Logical>::from((
                        (frame.size.w - size.w) / 2,
                        (frame.size.h - size.h) / 2,
                    ))
            }
        };
        buffer_element(renderer, &buffer, location, scale, None)
    }

    /// The slab in `slot`, painted again only if it has to look different.
    fn slab(&mut self, slot: SlabSlot, look: SlabLook) -> (Size<i32, Logical>, MemoryRenderBuffer) {
        let cached = match slot {
            SlabSlot::QuitPrompt => &self.quit_prompt,
            SlabSlot::ConfigNotice => &self.config_notice,
            SlabSlot::ResizeSize => &self.resize_size,
        };
        if let Some(slab) = cached.as_ref().filter(|slab| slab.look == look) {
            return (slab.size, slab.buffer.clone());
        }
        let (size, buffer) = self.paint_slab(&look);
        let cached = match slot {
            SlabSlot::QuitPrompt => &mut self.quit_prompt,
            SlabSlot::ConfigNotice => &mut self.config_notice,
            SlabSlot::ResizeSize => &mut self.resize_size,
        };
        *cached = Some(Slab {
            look,
            size,
            buffer: buffer.clone(),
        });
        (size, buffer)
    }

    /// One line of text on a slab of colour outlined in black.
    fn paint_slab(&mut self, look: &SlabLook) -> (Size<i32, Logical>, MemoryRenderBuffer) {
        let scale = look.buffer_scale;
        let s = scale as f32;
        let padding = SLAB_PADDING * s;
        let room = look.max_width as f32 * s - 2.0 * padding;
        let text = self.shape_to_fit(&look.text, SLAB_TEXT_SIZE * s, room);
        // Whole logical pixels wide, so the buffer's scale divides it.
        let logical_width = ((text.width() + 2.0 * padding) / s).ceil() as i32;
        let (width, height) = (logical_width * scale, SLAB_HEIGHT * scale);

        let mut canvas = Canvas::new(width, height, look.color);
        let line = OUTLINE * scale;
        canvas.fill(0, 0, width, line, INK);
        canvas.fill(0, height - line, width, height, INK);
        canvas.fill(0, 0, line, height, INK);
        canvas.fill(width - line, 0, width, height, INK);
        let left = (width as f32 - text.width()) / 2.0;
        let y = baseline(0, height, SLAB_TEXT_SIZE, s);
        self.draw_text(&mut canvas, &text, left, y, 1.0);

        let buffer = canvas.into_buffer(scale);
        ((logical_width, SLAB_HEIGHT).into(), buffer)
    }

    fn paint(&mut self, appearance: &Appearance) -> MemoryRenderBuffer {
        let scale = appearance.buffer_scale;
        let s = scale as f32;
        let (width, height) = (appearance.width * scale, TITLEBAR_HEIGHT * scale);
        // The bar proper, above the rule along its bottom.
        let bar_height = height - OUTLINE * scale;
        let color = match appearance.look {
            Look::ScrollMovable => SCROLL_MOVABLE,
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
        let mut process = self.shape(
            &appearance.process.to_uppercase(),
            Weight::SEMIBOLD,
            PROCESS_SIZE * s,
            PROCESS_TRACKING,
        );
        if text_right - process.width() - 2.0 * gap - padding < 3.0 * TITLE_SIZE * s {
            process = Text::default();
        }
        let process_left = text_right - process.width();
        let slashes_right = if process.glyphs.is_empty() {
            buttons_left as f32 - gap
        } else {
            process_left - gap
        };

        let title = self.shape_to_fit(
            &appearance.title.to_uppercase(),
            TITLE_SIZE * s,
            slashes_right - gap - padding,
        );
        let slashes_left = padding + title.width() + gap;

        let baseline = |size: f32| baseline(0, bar_height, size, s);
        self.draw_text(&mut canvas, &title, padding, baseline(TITLE_SIZE), 1.0);
        let process_opacity = match appearance.look {
            Look::Unfocused => UNFOCUSED_PROCESS_OPACITY,
            Look::Focused | Look::ScrollMovable => PROCESS_OPACITY,
        };
        self.draw_text(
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
                Stamp::engraved(bounds, GROOVE_WALL * s, &tones, inside)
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

    /// Lays `text` out on one line, `size` pixels high, with `tracking` (a fraction of the size)
    /// between letters.
    pub(crate) fn shape(&mut self, text: &str, weight: Weight, size: f32, tracking: f32) -> Text {
        self.shape_in(false, text, weight, size, tracking)
    }

    /// The same in the narrow font, which only comes extra bold.
    pub(crate) fn shape_narrow(&mut self, text: &str, size: f32, tracking: f32) -> Text {
        self.shape_in(true, text, Weight::EXTRA_BOLD, size, tracking)
    }

    /// `text` the way titles are set, extra bold with their tracking, and cut short with an
    /// ellipsis if it's wider than `room`.
    pub(crate) fn shape_to_fit(&mut self, text: &str, size: f32, room: f32) -> Text {
        self.shape_in_to_fit(false, text, size, room)
    }

    /// The same in the narrow font.
    pub(crate) fn shape_narrow_to_fit(&mut self, text: &str, size: f32, room: f32) -> Text {
        self.shape_in_to_fit(true, text, size, room)
    }

    fn shape_in_to_fit(&mut self, narrow: bool, text: &str, size: f32, room: f32) -> Text {
        let ellipsis = self.shape_in(narrow, "…", Weight::EXTRA_BOLD, size, TITLE_TRACKING);
        self.shape_in(narrow, text, Weight::EXTRA_BOLD, size, TITLE_TRACKING)
            .fit(room, &ellipsis)
    }

    fn shape_in(
        &mut self,
        narrow: bool,
        text: &str,
        weight: Weight,
        size: f32,
        tracking: f32,
    ) -> Text {
        let key = (
            text.to_string(),
            narrow,
            weight.0,
            size.to_bits(),
            tracking.to_bits(),
        );
        if let Some(shaped) = self.shaped.get(&key) {
            return shaped.clone();
        }
        if self.shaped.len() >= SHAPED_LIMIT {
            self.shaped.clear();
        }
        let shaped = self.shape_uncached(narrow, text, weight, size, tracking);
        self.shaped.insert(key, shaped.clone());
        shaped
    }

    fn shape_uncached(
        &mut self,
        narrow: bool,
        text: &str,
        weight: Weight,
        size: f32,
        tracking: f32,
    ) -> Text {
        let font_system = &mut self.font_system;
        let mut buffer = Buffer::new(font_system, Metrics::new(size, size));
        buffer.set_wrap(font_system, Wrap::None);
        buffer.set_size(font_system, None, None);
        let family = if narrow { NARROW_FAMILY } else { FAMILY };
        let attrs = Attrs::new().family(Family::Name(family)).weight(weight);
        let text = text.replace(['\n', '\r'], " ");
        buffer.set_text(font_system, &text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(font_system, false);
        let glyphs = buffer
            .layout_runs()
            .next()
            .map(|run| run.glyphs.to_vec())
            .unwrap_or_default();
        Text {
            glyphs,
            tracking: size * tracking,
        }
    }

    pub(crate) fn draw_text(
        &mut self,
        canvas: &mut Canvas,
        text: &Text,
        x: f32,
        baseline: f32,
        opacity: f32,
    ) {
        self.draw_text_in(canvas, text, x, baseline, INK, opacity);
    }

    /// Draws `text` in `color` rather than ink.
    pub(crate) fn draw_text_in(
        &mut self,
        canvas: &mut Canvas,
        text: &Text,
        x: f32,
        baseline: f32,
        color: Rgb,
        opacity: f32,
    ) {
        for (i, glyph) in text.glyphs.iter().enumerate() {
            let physical = glyph.physical((x + i as f32 * text.tracking, baseline), 1.0);
            self.swash_cache.with_pixels(
                &mut self.font_system,
                physical.cache_key,
                Color::rgb(0, 0, 0),
                |gx, gy, coverage| {
                    let alpha = coverage.a() as f32 / 255.0 * opacity;
                    canvas.blend(physical.x + gx, physical.y + gy, color, alpha);
                },
            );
        }
    }
}

/// `buffer` as something to draw with its top left corner at `location`, on an output at
/// `scale`.
pub(crate) fn buffer_element(
    renderer: &mut GlesRenderer,
    buffer: &MemoryRenderBuffer,
    location: Point<i32, Logical>,
    scale: f64,
    alpha: Option<f32>,
) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
    let corner = location.to_physical_precise_round::<_, i32>(scale).to_f64();
    buffer_element_at(renderer, buffer, corner, alpha)
}

/// The same, for a corner that's already in the output's pixels.
pub(crate) fn buffer_element_at(
    renderer: &mut GlesRenderer,
    buffer: &MemoryRenderBuffer,
    corner: Point<f64, Physical>,
    alpha: Option<f32>,
) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
    MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        corner,
        buffer,
        alpha,
        None,
        None,
        Kind::Unspecified,
    )
}

/// Where the baseline of text `size` high goes for its capitals to sit in the middle between
/// `top` and `bottom`. `s` is the canvas's scale.
pub(crate) fn baseline(top: i32, bottom: i32, size: f32, s: f32) -> f32 {
    (top + bottom) as f32 / 2.0 + CAP_HEIGHT * size * s / 2.0
}

/// A line of laid out glyphs, spread apart by `tracking` pixels.
#[derive(Default, Clone)]
pub(crate) struct Text {
    glyphs: Vec<LayoutGlyph>,
    tracking: f32,
}

impl Text {
    pub(crate) fn width(&self) -> f32 {
        self.width_of(self.glyphs.len())
    }

    /// Width of the first `n` glyphs.
    fn width_of(&self, n: usize) -> f32 {
        match n.checked_sub(1).map(|last| &self.glyphs[last]) {
            Some(last) => last.x + last.w + (n - 1) as f32 * self.tracking,
            None => 0.0,
        }
    }

    /// Cuts the text down to `max` pixels wide, ending it with `ellipsis` if anything had to go.
    fn fit(mut self, max: f32, ellipsis: &Text) -> Text {
        if self.width() <= max {
            return self;
        }
        let kept = (0..self.glyphs.len()).rev().find(|&n| {
            let room = if n == 0 { 0.0 } else { self.tracking };
            self.width_of(n) + room + ellipsis.width() <= max
        });
        let Some(kept) = kept else {
            return Text::default();
        };
        self.glyphs.truncate(kept);
        // Each glyph is drawn `tracking` further right than the one before, so the ellipsis
        // only has to start where the kept glyphs end without it.
        let end = self.glyphs.last().map_or(0.0, |last| last.x + last.w);
        self.glyphs
            .extend(ellipsis.glyphs.iter().cloned().map(|mut glyph| {
                glyph.x += end;
                glyph
            }));
        self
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
        ButtonLook::Idle => canvas.engrave(bounds, wall, tones, inside),
        ButtonLook::Hovered => {
            canvas.fill(left, 0, right, bottom, INK);
            canvas.paint(bounds, inside, |_, _| bar);
        }
        ButtonLook::Pressed => {
            canvas.fill(left, 0, right, bottom, tones.floor);
            let shadow = (PRESSED_SHADOW * s) as i32;
            canvas.fill(left, 0, right, shadow, tones.shadow);
            canvas.fill(left, 0, left + shadow, bottom, tones.shadow);
            canvas.engrave(bounds, wall, &Tones::of(tones.floor), inside);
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

/// An unfocused window's bar: mostly desaturated, and a little darker.
pub(crate) fn wash_out([r, g, b]: Rgb) -> Rgb {
    const SATURATION: f32 = 0.25;
    const BRIGHTNESS: f32 = 0.85;
    // The luminance weights CSS's saturate() uses.
    let (wr, wg, wb) = (0.213, 0.715, 0.072);
    let luma = wr * r + wg * g + wb * b;
    [r, g, b].map(|c| (luma + SATURATION * (c - luma)) * BRIGHTNESS)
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

/// The pixels of a title bar, or another slab, while it's being painted.
pub(crate) struct Canvas {
    width: i32,
    height: i32,
    pixels: Vec<Rgb>,
}

impl Canvas {
    pub(crate) fn new(width: i32, height: i32, color: Rgb) -> Self {
        Self {
            width,
            height,
            pixels: vec![color; (width.max(0) * height.max(0)) as usize],
        }
    }

    pub(crate) fn fill(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: Rgb) {
        for y in y0.max(0)..y1.min(self.height) {
            for x in x0.max(0)..x1.min(self.width) {
                self.pixels[(y * self.width + x) as usize] = color;
            }
        }
    }

    pub(crate) fn blend(&mut self, x: i32, y: i32, color: Rgb, alpha: f32) {
        if !(0..self.width).contains(&x) || !(0..self.height).contains(&y) {
            return;
        }
        let pixel = &mut self.pixels[(y * self.width + x) as usize];
        for (existing, new) in pixel.iter_mut().zip(color) {
            *existing += (new - *existing) * alpha;
        }
    }

    /// Paints the part of `bounds` (left, top, right, bottom) where `inside` holds, in
    /// whatever colour `color_at` gives for each spot.
    fn paint(
        &mut self,
        bounds: [f32; 4],
        inside: impl Fn(f32, f32) -> bool,
        color_at: impl Fn(f32, f32) -> Rgb,
    ) {
        rasterize(bounds, inside, color_at, |x, y, color, alpha| {
            self.blend(x, y, color, alpha)
        });
    }

    /// Cuts the shape where `inside` holds into the surface. See [`Stamp::engraved`].
    fn engrave(
        &mut self,
        bounds: [f32; 4],
        wall: f32,
        tones: &Tones,
        inside: impl Fn(f32, f32) -> bool,
    ) {
        self.stamp(&Stamp::engraved(bounds, wall, tones, inside), 0, 0);
    }

    fn stamp(&mut self, stamp: &Stamp, dx: i32, dy: i32) {
        for &(x, y, color, alpha) in &stamp.0 {
            self.blend(x + dx, y + dy, color, alpha);
        }
    }

    fn map(&mut self, f: impl Fn(Rgb) -> Rgb) {
        self.pixels.iter_mut().for_each(|pixel| *pixel = f(*pixel));
    }

    /// The pixels as a buffer to draw at `scale`. It's Argb8888, which is stored as
    /// little-endian B, G, R, A.
    pub(crate) fn into_buffer(self, scale: i32) -> MemoryRenderBuffer {
        let byte = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
        let pixels: Vec<u8> = self
            .pixels
            .into_iter()
            .flat_map(|[r, g, b]| [byte(b), byte(g), byte(r), 0xff])
            .collect();
        MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Argb8888,
            (self.width, self.height),
            scale,
            Transform::Normal,
            None,
        )
    }
}

/// Samples per pixel along each axis, for antialiasing shapes.
const SAMPLES: usize = 4;

/// Hands `put` each pixel in `bounds` (left, top, right, bottom) that the shape where `inside`
/// holds covers, with the average of the colours `color_at` gives across it, and how much of
/// the pixel the shape covers.
fn rasterize(
    [left, top, right, bottom]: [f32; 4],
    inside: impl Fn(f32, f32) -> bool,
    color_at: impl Fn(f32, f32) -> Rgb,
    mut put: impl FnMut(i32, i32, Rgb, f32),
) {
    let n = SAMPLES;
    for y in top.floor() as i32..bottom.ceil() as i32 {
        for x in left.floor() as i32..right.ceil() as i32 {
            let mut sum = [0.0; 3];
            let mut hits = 0;
            for i in 0..n * n {
                let sx = x as f32 + ((i % n) as f32 + 0.5) / n as f32;
                let sy = y as f32 + ((i / n) as f32 + 0.5) / n as f32;
                if inside(sx, sy) {
                    let color = color_at(sx, sy);
                    sum.iter_mut().zip(color).for_each(|(s, c)| *s += c);
                    hits += 1;
                }
            }
            if hits > 0 {
                let average = sum.map(|s| s / hits as f32);
                put(x, y, average, hits as f32 / (n * n) as f32);
            }
        }
    }
}

/// A shape drawn once, as the pixels it covers with their colours and coverage, to be stamped
/// onto canvases at whole-pixel offsets.
struct Stamp(Vec<(i32, i32, Rgb, f32)>);

impl Stamp {
    /// The shape where `inside` holds, cut into the surface as a groove lit from above: its
    /// upper wall in shadow and its lower wall catching the light, both `wall` pixels deep.
    fn engraved(
        bounds: [f32; 4],
        wall: f32,
        tones: &Tones,
        inside: impl Fn(f32, f32) -> bool,
    ) -> Self {
        let mut pixels = Vec::new();
        let color_at = |x, y| {
            if !inside(x, y + wall) {
                tones.light
            } else if !inside(x, y - wall) {
                tones.shadow
            } else {
                tones.floor
            }
        };
        rasterize(bounds, &inside, color_at, |x, y, color, alpha| {
            pixels.push((x, y, color, alpha))
        });
        Self(pixels)
    }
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

/// A bar colour for an app, the same one every time.
pub(crate) fn app_color(app: &str) -> Rgb {
    // FNV-1a, which unlike the standard library's hasher is the same from run to run.
    let hash = app.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ byte as u64).wrapping_mul(0x0100_0000_01b3)
    });
    PALETTE[(hash % PALETTE.len() as u64) as usize]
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

    #[test]
    fn an_app_keeps_its_colour() {
        assert_eq!(
            app_color("com.mitchellh.ghostty"),
            app_color("com.mitchellh.ghostty")
        );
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
        for color in PALETTE.into_iter().chain([INK, SCROLL_MOVABLE]) {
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
