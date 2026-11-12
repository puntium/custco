//! What holding Win shows on the window under the pointer, which is what the pointer can do to
//! it from where it is. Bands along the sides and corners of the window's own area, which leave
//! its title bar clear, are where a drag or a
//! two-finger scroll resizes it, a button in its middle toggles whether it's always on top in
//! the current layout, and anywhere else moves it.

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
/// The button's size, on a window with room for it.
const BUTTON_SIZE: (i32, i32) = (176, 40);
/// The most the button takes of the width and height the bands leave free in the middle, so
/// that it never touches them.
const BUTTON_SHARE: f64 = 0.8;
const BUTTON_TEXT: &str = "ALWAYS ON TOP";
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
    /// The button that toggles whether the window is always on top.
    OnTopButton,
}

/// How thick the bands along the sides of `area` are, across then down.
fn band_thickness(area: Rectangle<i32, Logical>) -> (i32, i32) {
    let thickness = |length: i32| {
        let share = (f64::from(length) * BAND_SHARE).round() as i32;
        share.max(BAND_MIN).min(length / BAND_LIMIT)
    };
    (thickness(area.size.w), thickness(area.size.h))
}

/// Where the button is, in the middle of `area`, which is a window without its title bar.
pub fn button_rect(area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let (bw, bh) = band_thickness(area);
    let fit = |wanted: i32, room: i32| wanted.min((f64::from(room) * BUTTON_SHARE) as i32);
    let (w, h) = (
        fit(BUTTON_SIZE.0, area.size.w - 2 * bw),
        fit(BUTTON_SIZE.1, area.size.h - 2 * bh),
    );
    Rectangle::new(
        area.loc + Point::from(((area.size.w - w) / 2, (area.size.h - h) / 2)),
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
    if button_rect(frame).to_f64().contains(pos) {
        return Zone::OnTopButton;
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
            WindowPart::Surface(_) | WindowPart::Titlebar | WindowPart::CloseButton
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

/// Everything the button is painted from, to tell when it needs painting again.
#[derive(Clone, PartialEq)]
struct ButtonLook {
    size: (i32, i32),
    on: bool,
    hovered: bool,
    buffer_scale: i32,
}

type PaintedButton = RefCell<Option<(ButtonLook, MemoryRenderBuffer)>>;

/// The button of `window`, whose frame is `frame`, painted again only if it has to look
/// different.
pub fn button_element(
    renderer: &mut GlesRenderer,
    text: &mut TitlebarPainter,
    window: &Window,
    frame: Rectangle<i32, Logical>,
    hovered: bool,
    scale: f64,
) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
    let rect = button_rect(frame);
    let look = ButtonLook {
        size: (rect.size.w, rect.size.h),
        on: stack::is_always_on_top(window),
        hovered,
        buffer_scale: scale.ceil() as i32,
    };

    window.user_data().insert_if_missing(PaintedButton::default);
    let mut painted = window
        .user_data()
        .get::<PaintedButton>()
        .expect("just inserted")
        .borrow_mut();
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

/// A slab outlined in black, with a box that's filled in while the window is always on top,
/// and what the button is for beside it.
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
            BUTTON_TEXT,
            Weight::EXTRA_BOLD,
            BUTTON_TEXT_SIZE * s,
            TITLE_TRACKING,
        )
        .fit(room, &ellipsis);

    // The box and the label, centred together.
    let content = box_size as f32 + BOX_GAP * s + label.width();
    let left = ((width as f32 - content) / 2.0).round() as i32;
    let top = (height - box_size) / 2;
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
    fn the_button_is_in_the_middle() {
        assert_eq!(zone(700.0, 550.0), Zone::OnTopButton);
        let button = button_rect(frame());
        assert_eq!(button.size, BUTTON_SIZE.into());
        assert_eq!(button.loc.x - 100, 1300 - (button.loc.x + button.size.w));
        assert_eq!(button.loc.y - 100, 1000 - (button.loc.y + button.size.h));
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
    fn the_button_stays_clear_of_the_bands_on_a_small_window() {
        let small = Rectangle::new((0, 0).into(), (120, 60).into());
        let button = button_rect(small);
        for edge in BANDS {
            assert!(!button.overlaps(band_rect(small, edge)), "{edge:?}");
        }
    }
}
