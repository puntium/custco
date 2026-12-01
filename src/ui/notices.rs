//! What custco has to say for the moment, each as a line of text on a slab of colour outlined
//! in black: the prompt to press again to quit, how the config file fared, and the size of a
//! window that's being resized or has Win held over it.

use smithay::{
    backend::renderer::{
        element::memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
        gles::{GlesError, GlesRenderer},
    },
    utils::{Logical, Point, Rectangle, Size},
};

use crate::{
    config::reload::ConfigNotice,
    ui::paint::{baseline, buffer_element, rgb, Canvas, Rgb, TextPainter, INK, ORANGE, OUTLINE},
};

/// The least room the size of a window being resized is given, however narrow the window.
const RESIZE_SIZE_MIN_WIDTH: i32 = 160;
/// What the prompt to confirm quitting says.
const QUIT_PROMPT: &str = "PRESS CTRL+ALT+BACKSPACE AGAIN TO QUIT";
const SLAB_TEXT_SIZE: f32 = 14.0;
const SLAB_HEIGHT: i32 = 44;
const SLAB_PADDING: f32 = 20.0;
/// Space between the config notice and the top and sides of the screen, or of any panel there.
const NOTICE_MARGIN: i32 = 16;
/// The config file was turned down.
const CONFIG_PROBLEMS: Rgb = rgb(0xff8f8f);

/// Paints the notices, and keeps each as it was last painted.
#[derive(Default)]
pub struct NoticePainter {
    quit_prompt: Option<Slab>,
    config_notice: Option<Slab>,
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

impl NoticePainter {
    /// The prompt to confirm quitting, in the middle of an output `size` big.
    pub fn quit_prompt_element(
        &mut self,
        renderer: &mut GlesRenderer,
        text: &mut TextPainter,
        size: Size<i32, Logical>,
        scale: f64,
    ) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
        let look = SlabLook {
            text: QUIT_PROMPT.to_owned(),
            color: ORANGE,
            buffer_scale: scale.ceil() as i32,
            max_width: size.w,
        };
        let (prompt_size, buffer) = self.slab(text, SlabSlot::QuitPrompt, look);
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
        text: &mut TextPainter,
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
        let (notice_size, buffer) = self.slab(text, SlabSlot::ConfigNotice, look);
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
        text: &mut TextPainter,
        frame: Rectangle<i32, Logical>,
        above: Option<Point<i32, Logical>>,
        scale: f64,
    ) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
        let look = SlabLook {
            text: format!("{} × {}", frame.size.w, frame.size.h),
            color: ORANGE,
            buffer_scale: scale.ceil() as i32,
            max_width: frame.size.w.max(RESIZE_SIZE_MIN_WIDTH),
        };
        let (size, buffer) = self.slab(text, SlabSlot::ResizeSize, look);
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
    fn slab(
        &mut self,
        text: &mut TextPainter,
        slot: SlabSlot,
        look: SlabLook,
    ) -> (Size<i32, Logical>, MemoryRenderBuffer) {
        let cached = match slot {
            SlabSlot::QuitPrompt => &mut self.quit_prompt,
            SlabSlot::ConfigNotice => &mut self.config_notice,
            SlabSlot::ResizeSize => &mut self.resize_size,
        };
        if let Some(slab) = cached.as_ref().filter(|slab| slab.look == look) {
            return (slab.size, slab.buffer.clone());
        }
        let (size, buffer) = paint_slab(text, &look);
        *cached = Some(Slab {
            look,
            size,
            buffer: buffer.clone(),
        });
        (size, buffer)
    }
}

/// One line of text on a slab of colour outlined in black.
fn paint_slab(text: &mut TextPainter, look: &SlabLook) -> (Size<i32, Logical>, MemoryRenderBuffer) {
    let scale = look.buffer_scale;
    let s = scale as f32;
    let padding = SLAB_PADDING * s;
    let room = look.max_width as f32 * s - 2.0 * padding;
    let line_of_text = text.shape_to_fit(&look.text, SLAB_TEXT_SIZE * s, room);
    // Whole logical pixels wide, so the buffer's scale divides it.
    let logical_width = ((line_of_text.width() + 2.0 * padding) / s).ceil() as i32;
    let (width, height) = (logical_width * scale, SLAB_HEIGHT * scale);

    let mut canvas = Canvas::new(width, height, look.color);
    let line = OUTLINE * scale;
    canvas.fill(0, 0, width, line, INK);
    canvas.fill(0, height - line, width, height, INK);
    canvas.fill(0, 0, line, height, INK);
    canvas.fill(width - line, 0, width, height, INK);
    let left = (width as f32 - line_of_text.width()) / 2.0;
    let y = baseline(0, height, SLAB_TEXT_SIZE, s);
    text.draw_text(&mut canvas, &line_of_text, left, y, 1.0);

    let buffer = canvas.into_buffer(scale);
    ((logical_width, SLAB_HEIGHT).into(), buffer)
}
