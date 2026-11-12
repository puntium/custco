//! What holding Win shows on the window under the pointer, which is what the pointer can do to
//! it from where it is. Bands along the sides and corners of the window's own area, which leave
//! its title bar clear, are where a drag or a
//! two-finger scroll resizes it, two buttons in its middle toggle whether it's always on top
//! in the current layout and take it out of the current layout, and anywhere else moves it.

use std::cell::RefCell;

use cosmic_text::Weight;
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
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
    utils::{Logical, Point, Rectangle, Transform},
};

use crate::{
    fullscreen,
    layers::Under,
    stack,
    state::{State, WindowPart},
    titlebar::{self, rgb, Canvas, Rgb, TitlebarPainter, INK, OUTLINE, TITLE_TRACKING},
};

/// How far in from each side of a window its resize bands reach, as a share of its size.
const BAND_SHARE: f64 = 0.10;
/// The least the bands reach in, on a window that 10% of is less than this.
const BAND_MIN: i32 = 100;
/// The most of a window's width or height one band takes, whatever the minimum, so that a
/// small window keeps a middle to be moved by.
const BAND_LIMIT: i32 = 3;
/// Each button's size, on a window with room for them.
const BUTTON_SIZE: (i32, i32) = (176, 40);
/// Space between one button and the next one down.
const BUTTON_GAP: i32 = 8;
/// The most the buttons take of the width and height the bands leave free in the middle, so
/// that they never touch them.
const BUTTON_SHARE: f64 = 0.8;
const BUTTON_TEXT_SIZE: f32 = 11.5;
const BUTTON_PADDING: f32 = 12.0;
/// The side of the box that's filled in while the window is always on top.
const BOX_SIZE: f32 = 12.0;
const BOX_GAP: f32 = 9.0;
const BUTTON_OFF: Rgb = rgb(0xe9e6df);
const BUTTON_ON: Rgb = rgb(0xffd84a);
/// How much darker the button is under the pointer.
const BUTTON_HOVER_SHADE: f32 = 0.88;

/// Premultiplied RGBA, the orange a title bar is while scrolling would move its window.
const BAND_COLOR: [f32; 4] = [1.0, 0.478, 0.102, 1.0];
const SIDE_OPACITY: f32 = 0.16;
/// Corners are a little stronger than sides, so that where one ends and the next starts shows.
const CORNER_OPACITY: f32 = 0.28;
/// The band the pointer is in.
const AIMED_OPACITY: f32 = 0.55;

const BANDS: [ResizeEdge; 8] = [
    ResizeEdge::TopLeft,
    ResizeEdge::Top,
    ResizeEdge::TopRight,
    ResizeEdge::Left,
    ResizeEdge::Right,
    ResizeEdge::BottomLeft,
    ResizeEdge::Bottom,
    ResizeEdge::BottomRight,
];

/// What the pointer would do to a window from where it is on it, with Win held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Move,
    Resize(ResizeEdge),
    Button(HoverButton),
}

/// A button in the middle of a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverButton {
    /// Toggles whether the window is always on top.
    OnTop,
    /// Takes the window out of the current layout.
    Remove,
}

impl HoverButton {
    /// The buttons from the top one down.
    pub const ALL: [Self; 2] = [Self::OnTop, Self::Remove];

    fn text(self) -> &'static str {
        match self {
            Self::OnTop => "ALWAYS ON TOP",
            Self::Remove => "REMOVE",
        }
    }
}

/// How thick the bands along the sides of `area` are, across then down.
fn band_thickness(area: Rectangle<i32, Logical>) -> (i32, i32) {
    let thickness = |length: i32| {
        let share = (f64::from(length) * BAND_SHARE).round() as i32;
        share.max(BAND_MIN).min(length / BAND_LIMIT)
    };
    (thickness(area.size.w), thickness(area.size.h))
}

/// Where `button` is: the buttons are one under the other in the middle of `area`, which is a
/// window without its title bar.
pub fn button_rect(area: Rectangle<i32, Logical>, button: HoverButton) -> Rectangle<i32, Logical> {
    let (bw, bh) = band_thickness(area);
    let count = HoverButton::ALL.len() as i32;
    let room = |length: i32, band: i32| (f64::from(length - 2 * band) * BUTTON_SHARE) as i32;
    let gap = BUTTON_GAP.min(room(area.size.h, bh) / (2 * count));
    let w = BUTTON_SIZE.0.min(room(area.size.w, bw));
    let h = BUTTON_SIZE
        .1
        .min((room(area.size.h, bh) - gap * (count - 1)) / count);
    let all = h * count + gap * (count - 1);
    let index = HoverButton::ALL
        .iter()
        .position(|other| *other == button)
        .unwrap_or(0) as i32;
    let top = (area.size.h - all) / 2 + index * (h + gap);
    Rectangle::new(
        area.loc + Point::from(((area.size.w - w) / 2, top)),
        (w, h).into(),
    )
}

/// The area of the band for `edge`, which is a side between its corners, or a corner.
fn band_rect(frame: Rectangle<i32, Logical>, edge: ResizeEdge) -> Rectangle<i32, Logical> {
    use ResizeEdge::*;
    let (bw, bh) = band_thickness(frame);
    let (w, h) = (frame.size.w, frame.size.h);
    let (x, width) = match edge {
        TopLeft | Left | BottomLeft => (0, bw),
        TopRight | Right | BottomRight => (w - bw, bw),
        _ => (bw, w - 2 * bw),
    };
    let (y, height) = match edge {
        TopLeft | Top | TopRight => (0, bh),
        BottomLeft | Bottom | BottomRight => (h - bh, bh),
        _ => (bh, h - 2 * bh),
    };
    Rectangle::new(frame.loc + Point::from((x, y)), (width, height).into())
}

/// The zone that `pos` is in of `frame`, which is a window without its title bar. A point off
/// it, as one on the title bar is, or on one of the window's menus can be, moves the window.
pub fn zone_at(frame: Rectangle<i32, Logical>, pos: Point<f64, Logical>) -> Zone {
    let on = |button: &HoverButton| button_rect(frame, *button).to_f64().contains(pos);
    if let Some(button) = HoverButton::ALL.into_iter().find(on) {
        return Zone::Button(button);
    }
    BANDS
        .into_iter()
        .find(|&edge| band_rect(frame, edge).to_f64().contains(pos))
        .map_or(Zone::Move, Zone::Resize)
}

impl State {
    /// The window that's showing its zones, and the one the pointer is in: the window under
    /// the pointer while Win is held, unless something has hold of the pointer or of a window
    /// already.
    pub fn super_hover(&self) -> Option<(Window, Zone)> {
        if !self.win_held() || self.scroll_has_window() {
            return None;
        }
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if pointer.is_grabbed() {
            return None;
        }
        let pos = pointer.current_location();
        let Some(Under::Window(window, part)) = self.under(pos) else {
            return None;
        };
        // The resize targets around a window work as ever, and a fullscreen window stays as
        // it is.
        let on_window = matches!(
            part,
            WindowPart::Surface(_) | WindowPart::Titlebar | WindowPart::Button(_)
        );
        if !on_window || fullscreen::is_fullscreen(&window) {
            return None;
        }
        let area = self.zones_area(&window)?;
        Some((window, zone_at(area, pos)))
    }

    /// The part of `window` its zones are laid out over, which is all of it but its title bar.
    pub fn zones_area(&self, window: &Window) -> Option<Rectangle<i32, Logical>> {
        let location = self.space.element_location(window)?;
        Some(Rectangle::new(location, window.geometry().size))
    }
}

/// The bands' buffers, kept in the window's user data.
type Bands = RefCell<[SolidColorBuffer; BANDS.len()]>;

/// Render elements for the bands of `window`, whose frame is `frame`, with the one for `aimed`
/// standing out.
pub fn band_elements(
    window: &Window,
    frame: Rectangle<i32, Logical>,
    aimed: Zone,
    scale: f64,
) -> Vec<SolidColorRenderElement> {
    window.user_data().insert_if_missing(|| -> Bands {
        RefCell::new(std::array::from_fn(|_| {
            SolidColorBuffer::new((0, 0), BAND_COLOR)
        }))
    });
    let mut buffers = window
        .user_data()
        .get::<Bands>()
        .expect("just inserted")
        .borrow_mut();

    let mut elements = Vec::new();
    for (buffer, edge) in buffers.iter_mut().zip(BANDS) {
        let rect = band_rect(frame, edge);
        if rect.is_empty() {
            continue;
        }
        let is_side = matches!(
            edge,
            ResizeEdge::Top | ResizeEdge::Bottom | ResizeEdge::Left | ResizeEdge::Right
        );
        let opacity = if aimed == Zone::Resize(edge) {
            AIMED_OPACITY
        } else if is_side {
            SIDE_OPACITY
        } else {
            CORNER_OPACITY
        };
        buffer.resize(rect.size);
        elements.push(SolidColorRenderElement::from_buffer(
            buffer,
            rect.loc.to_physical_precise_round(scale),
            scale,
            opacity,
            Kind::Unspecified,
        ));
    }
    elements
}

/// Everything a button is painted from, to tell when it needs painting again.
#[derive(Clone, PartialEq)]
struct ButtonLook {
    button: HoverButton,
    size: (i32, i32),
    /// Whether the window is always on top, which only that button shows.
    on: bool,
    hovered: bool,
    buffer_scale: i32,
}

/// The buttons as last painted, in the order of [`HoverButton::ALL`].
type PaintedButtons = RefCell<[Option<(ButtonLook, MemoryRenderBuffer)>; 2]>;

/// One of the buttons of `window`, whose frame is `frame`, painted again only if it has to
/// look different.
pub fn button_element(
    renderer: &mut GlesRenderer,
    text: &mut TitlebarPainter,
    window: &Window,
    frame: Rectangle<i32, Logical>,
    button: HoverButton,
    hovered: bool,
    scale: f64,
) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
    let rect = button_rect(frame, button);
    let look = ButtonLook {
        button,
        size: (rect.size.w, rect.size.h),
        on: button == HoverButton::OnTop && stack::is_always_on_top(window),
        hovered,
        buffer_scale: scale.ceil() as i32,
    };

    window
        .user_data()
        .insert_if_missing(PaintedButtons::default);
    let mut all = window
        .user_data()
        .get::<PaintedButtons>()
        .expect("just inserted")
        .borrow_mut();
    let index = HoverButton::ALL
        .iter()
        .position(|other| *other == button)
        .unwrap_or(0);
    let painted = &mut all[index];
    if painted.as_ref().map(|(painted, _)| painted) != Some(&look) {
        let buffer = paint_button(text, &look);
        *painted = Some((look, buffer));
    }
    let (_, buffer) = painted.as_ref().expect("just painted");

    MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        rect.loc.to_physical_precise_round::<_, i32>(scale).to_f64(),
        buffer,
        None,
        None,
        None,
        Kind::Unspecified,
    )
}

/// A slab outlined in black, with what the button is for and a mark beside it: a box that's
/// filled in while the window is always on top, or a minus sign for removing the window from the layout.
fn paint_button(text: &mut TitlebarPainter, look: &ButtonLook) -> MemoryRenderBuffer {
    let scale = look.buffer_scale;
    let s = scale as f32;
    let (width, height) = (look.size.0 * scale, look.size.1 * scale);

    let fill = if look.on { BUTTON_ON } else { BUTTON_OFF };
    let fill = if look.hovered {
        fill.map(|c| c * BUTTON_HOVER_SHADE)
    } else {
        fill
    };
    let line = OUTLINE * scale;
    let mut canvas = Canvas::new(width, height, INK);
    canvas.fill(line, line, width - line, height - line, fill);

    let box_size = (BOX_SIZE * s) as i32;
    let padding = BUTTON_PADDING * s;
    let ellipsis = text.shape(
        "…",
        Weight::EXTRA_BOLD,
        BUTTON_TEXT_SIZE * s,
        TITLE_TRACKING,
    );
    let room = width as f32 - 2.0 * padding - box_size as f32 - BOX_GAP * s;
    let label = text
        .shape(
            look.button.text(),
            Weight::EXTRA_BOLD,
            BUTTON_TEXT_SIZE * s,
            TITLE_TRACKING,
        )
        .fit(room, &ellipsis);

    // The box and the label, centred together.
    let content = box_size as f32 + BOX_GAP * s + label.width();
    let left = ((width as f32 - content) / 2.0).round() as i32;
    let top = (height - box_size) / 2;
    match look.button {
        HoverButton::OnTop => {
            canvas.fill(left, top, left + box_size, top + box_size, INK);
            if !look.on {
                canvas.fill(
                    left + line,
                    top + line,
                    left + box_size - line,
                    top + box_size - line,
                    fill,
                );
            }
        }
        // A minus sign across the middle of where the box would be.
        HoverButton::Remove => {
            let above = top + (box_size - line) / 2;
            canvas.fill(left, above, left + box_size, above + line, INK);
        }
    }
    let baseline = (height as f32 + titlebar::CAP_HEIGHT * BUTTON_TEXT_SIZE * s) / 2.0;
    let x = left as f32 + box_size as f32 + BOX_GAP * s;
    text.draw_text(&mut canvas, &label, x, baseline, 1.0);

    MemoryRenderBuffer::from_slice(
        &canvas.into_argb(),
        Fourcc::Argb8888,
        (width, height),
        scale,
        Transform::Normal,
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Rectangle<i32, Logical> {
        Rectangle::new((100, 100).into(), (1200, 900).into())
    }

    fn zone(x: f64, y: f64) -> Zone {
        zone_at(frame(), (x, y).into())
    }

    #[test]
    fn the_sides_resize_from_ten_percent_in() {
        // 10% of 1200 across is 120. Down, 10% of 900 is under the minimum of 100.
        assert_eq!(zone(219.0, 500.0), Zone::Resize(ResizeEdge::Left));
        assert_eq!(zone(221.0, 400.0), Zone::Move);
        assert_eq!(zone(1181.0, 500.0), Zone::Resize(ResizeEdge::Right));
        assert_eq!(zone(1179.0, 400.0), Zone::Move);
        assert_eq!(zone(700.0, 199.0), Zone::Resize(ResizeEdge::Top));
        assert_eq!(zone(700.0, 201.0), Zone::Move);
        assert_eq!(zone(700.0, 901.0), Zone::Resize(ResizeEdge::Bottom));
        assert_eq!(zone(700.0, 899.0), Zone::Move);
    }

    #[test]
    fn bands_are_at_least_the_minimum_thick_where_theres_room() {
        let thickness = |w, h| band_thickness(Rectangle::new((0, 0).into(), (w, h).into()));
        assert_eq!(thickness(400, 300), (100, 100));
        assert_eq!(thickness(2000, 1500), (200, 150));
        // A band never takes more than a third of a small window.
        assert_eq!(thickness(150, 90), (50, 30));
    }

    #[test]
    fn where_two_sides_bands_meet_is_a_corner() {
        assert_eq!(zone(110.0, 110.0), Zone::Resize(ResizeEdge::TopLeft));
        assert_eq!(zone(1290.0, 110.0), Zone::Resize(ResizeEdge::TopRight));
        assert_eq!(zone(110.0, 990.0), Zone::Resize(ResizeEdge::BottomLeft));
        assert_eq!(zone(1290.0, 990.0), Zone::Resize(ResizeEdge::BottomRight));
    }

    #[test]
    fn the_buttons_are_in_the_middle_one_under_the_other() {
        assert_eq!(zone(700.0, 530.0), Zone::Button(HoverButton::OnTop));
        assert_eq!(zone(700.0, 570.0), Zone::Button(HoverButton::Remove));
        // Between them is neither.
        assert_eq!(zone(700.0, 550.0), Zone::Move);
        let top = button_rect(frame(), HoverButton::OnTop);
        let bottom = button_rect(frame(), HoverButton::Remove);
        assert_eq!(top.size, BUTTON_SIZE.into());
        assert_eq!(bottom.size, BUTTON_SIZE.into());
        assert_eq!(top.loc.x, bottom.loc.x);
        assert_eq!(top.loc.x - 100, 1300 - (top.loc.x + top.size.w));
        assert_eq!(bottom.loc.y, top.loc.y + top.size.h + BUTTON_GAP);
        assert_eq!(top.loc.y - 100, 1000 - (bottom.loc.y + bottom.size.h));
    }

    #[test]
    fn a_point_off_the_area_moves_the_window() {
        // Above it is where the title bar is.
        assert_eq!(zone(700.0, 85.0), Zone::Move);
        assert_eq!(zone(50.0, 500.0), Zone::Move);
        assert_eq!(zone(700.0, 1050.0), Zone::Move);
    }

    #[test]
    fn the_bands_tile_the_rim_without_overlapping() {
        for size in [(400, 300), (97, 51), (10, 10)] {
            let frame = Rectangle::new((0, 0).into(), size.into());
            let rects = BANDS.map(|edge| band_rect(frame, edge));
            for (i, a) in rects.iter().enumerate() {
                assert!(frame.contains_rect(*a), "{a:?} in {frame:?}");
                for b in &rects[i + 1..] {
                    assert!(!a.overlaps(*b), "{a:?} overlaps {b:?}");
                }
            }
        }
    }

    #[test]
    fn the_buttons_stay_clear_of_the_bands_and_each_other_on_a_small_window() {
        let small = Rectangle::new((0, 0).into(), (120, 60).into());
        let [top, bottom] = HoverButton::ALL.map(|button| button_rect(small, button));
        assert!(!top.overlaps(bottom));
        for edge in BANDS {
            assert!(!top.overlaps(band_rect(small, edge)), "{edge:?}");
            assert!(!bottom.overlaps(band_rect(small, edge)), "{edge:?}");
        }
    }
}
