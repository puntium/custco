//! What holding Win shows on the window under the pointer, which is what the pointer can do to
//! it from where it is. Two buttons in its middle toggle whether it's always on top in the
//! current layout and take it out of the current layout, and anywhere else moves it. The
//! window's size shows over the buttons.

use std::cell::RefCell;

use cosmic_text::Weight;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                Kind,
            },
            gles::{GlesError, GlesRenderer},
        },
    },
    desktop::Window,
    utils::{Logical, Point, Rectangle, Transform},
};

use crate::{
    fullscreen,
    layers::Under,
    stack,
    state::{State, WindowPart},
    titlebar::{self, rgb, Canvas, Rgb, TitlebarPainter, INK, OUTLINE, TITLE_TRACKING},
};

/// Each button's size, on a window with room for them.
const BUTTON_SIZE: (i32, i32) = (176, 40);
/// Space between one button and the next one down.
const BUTTON_GAP: i32 = 8;
/// The most the buttons take of a window's width and height, so that a small window keeps
/// somewhere around them to be moved by.
const BUTTON_SHARE: f64 = 0.5;
/// Space between the window's size and the top button.
const SIZE_GAP: i32 = 16;
const BUTTON_TEXT_SIZE: f32 = 11.5;
const BUTTON_PADDING: f32 = 12.0;
/// The side of the box that's filled in while the window is always on top.
const BOX_SIZE: f32 = 12.0;
const BOX_GAP: f32 = 9.0;
const BUTTON_OFF: Rgb = rgb(0xe9e6df);
const BUTTON_ON: Rgb = rgb(0xffd84a);
/// How much darker the button is under the pointer.
const BUTTON_HOVER_SHADE: f32 = 0.88;

/// What the pointer would do to a window from where it is on it, with Win held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Move,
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

/// Where `button` is: the buttons are one under the other in the middle of `area`, which is a
/// window without its title bar.
pub fn button_rect(area: Rectangle<i32, Logical>, button: HoverButton) -> Rectangle<i32, Logical> {
    let count = HoverButton::ALL.len() as i32;
    let room = |length: i32| (f64::from(length) * BUTTON_SHARE) as i32;
    let gap = BUTTON_GAP.min(room(area.size.h) / (2 * count));
    let w = BUTTON_SIZE.0.min(room(area.size.w));
    let h = BUTTON_SIZE
        .1
        .min((room(area.size.h) - gap * (count - 1)) / count);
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

/// Where the window's size goes, as the middle of its bottom edge: over the buttons.
pub fn size_place(area: Rectangle<i32, Logical>) -> Point<i32, Logical> {
    let top = button_rect(area, HoverButton::ALL[0]);
    (area.loc.x + area.size.w / 2, top.loc.y - SIZE_GAP).into()
}

/// The zone that `pos` is in of `frame`, which is a window without its title bar. A point off
/// it, as one on the title bar is, or on one of the window's menus can be, moves the window.
pub fn zone_at(frame: Rectangle<i32, Logical>, pos: Point<f64, Logical>) -> Zone {
    let on = |button: &HoverButton| button_rect(frame, *button).to_f64().contains(pos);
    HoverButton::ALL
        .into_iter()
        .find(on)
        .map_or(Zone::Move, Zone::Button)
}

impl State {
    /// The window that's showing its buttons, and the zone the pointer is in: the window under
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
    fn the_sides_and_corners_move_the_window_like_the_rest_of_it() {
        assert_eq!(zone(101.0, 500.0), Zone::Move);
        assert_eq!(zone(700.0, 999.0), Zone::Move);
        assert_eq!(zone(101.0, 101.0), Zone::Move);
    }

    #[test]
    fn the_buttons_fit_a_small_window_without_touching() {
        let small = Rectangle::new((0, 0).into(), (120, 60).into());
        let [top, bottom] = HoverButton::ALL.map(|button| button_rect(small, button));
        assert!(!top.overlaps(bottom));
        assert!(small.contains_rect(top) && small.contains_rect(bottom));
        assert!(top.size.w < small.size.w && top.size.h + bottom.size.h < small.size.h);
    }
}
