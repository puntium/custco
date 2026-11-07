use std::cell::RefCell;

use cosmic_text::{Attrs, Buffer, Color, FontSystem, Metrics, Shaping, SwashCache};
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
    utils::{Physical, Point, Transform},
    wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData},
};

/// Height of a title bar, in logical pixels.
pub const TITLEBAR_HEIGHT: i32 = 28;

const FONT_SIZE: f32 = 14.0;
const TEXT_INSET: f32 = 10.0;
const FOCUSED_COLOR: [u8; 3] = [0x3b, 0x4a, 0x6b];
const UNFOCUSED_COLOR: [u8; 3] = [0x2c, 0x2e, 0x34];
const FOCUSED_TEXT: Color = Color::rgb(0xf2, 0xf4, 0xf8);
const UNFOCUSED_TEXT: Color = Color::rgb(0x9a, 0x9e, 0xa8);
/// A window that scrolling would move right now.
const SCROLL_MOVABLE_COLOR: [u8; 3] = [0xe0, 0x7a, 0x1f];
const SCROLL_MOVABLE_TEXT: Color = Color::rgb(0x1f, 0x16, 0x0e);

/// What a title bar shows about its window.
#[derive(Clone, Copy, PartialEq)]
pub enum Look {
    Unfocused,
    Focused,
    ScrollMovable,
}

#[derive(PartialEq)]
struct Appearance {
    title: String,
    width: i32,
    look: Look,
    buffer_scale: i32,
}

/// The last title bar drawn for a window, kept in the window's user data.
struct Cached {
    appearance: Appearance,
    buffer: MemoryRenderBuffer,
}

pub struct TitlebarPainter {
    font_system: FontSystem,
    swash_cache: SwashCache,
}

impl TitlebarPainter {
    pub fn new() -> Self {
        Self {
            font_system: FontSystem::new(),
            swash_cache: SwashCache::new(),
        }
    }

    pub fn element(
        &mut self,
        renderer: &mut GlesRenderer,
        window: &Window,
        location: Point<i32, Physical>,
        look: Look,
        scale: f64,
    ) -> Result<MemoryRenderBufferRenderElement<GlesRenderer>, GlesError> {
        let appearance = Appearance {
            title: window_title(window),
            width: window.geometry().size.w,
            look,
            buffer_scale: scale.ceil() as i32,
        };

        window
            .user_data()
            .insert_if_missing(|| RefCell::new(None::<Cached>));
        let mut cached = window
            .user_data()
            .get::<RefCell<Option<Cached>>>()
            .expect("just inserted")
            .borrow_mut();

        if cached.as_ref().map(|c| &c.appearance) != Some(&appearance) {
            let buffer = self.paint(&appearance);
            *cached = Some(Cached { appearance, buffer });
        }
        let buffer = &cached.as_ref().expect("just painted").buffer;

        MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            location.to_f64(),
            buffer,
            None,
            None,
            None,
            Kind::Unspecified,
        )
    }

    fn paint(&mut self, appearance: &Appearance) -> MemoryRenderBuffer {
        let scale = appearance.buffer_scale;
        let (width, height) = (appearance.width * scale, TITLEBAR_HEIGHT * scale);
        let (background, text_color) = match appearance.look {
            Look::Unfocused => (UNFOCUSED_COLOR, UNFOCUSED_TEXT),
            Look::Focused => (FOCUSED_COLOR, FOCUSED_TEXT),
            Look::ScrollMovable => (SCROLL_MOVABLE_COLOR, SCROLL_MOVABLE_TEXT),
        };

        // Argb8888 is stored as little-endian B, G, R, A.
        let [r, g, b] = background;
        let mut pixels = [b, g, r, 0xff].repeat((width * height) as usize);

        let font_size = FONT_SIZE * scale as f32;
        let inset = TEXT_INSET * scale as f32;
        let metrics = Metrics::new(font_size, height as f32);
        let mut text = Buffer::new(&mut self.font_system, metrics);
        text.set_size(
            &mut self.font_system,
            Some(width as f32 - 2.0 * inset),
            Some(height as f32),
        );
        text.set_text(
            &mut self.font_system,
            &appearance.title,
            Attrs::new(),
            Shaping::Advanced,
        );
        text.shape_until_scroll(&mut self.font_system, false);

        let inset = inset as i32;
        text.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            text_color,
            |x, y, w, h, color| {
                for py in y..y + h as i32 {
                    for px in x + inset..x + inset + w as i32 {
                        if (0..width - inset).contains(&px) && (0..height).contains(&py) {
                            blend(&mut pixels, ((py * width + px) * 4) as usize, color);
                        }
                    }
                }
            },
        );

        MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Argb8888,
            (width, height),
            scale,
            Transform::Normal,
            None,
        )
    }
}

fn blend(pixels: &mut [u8], offset: usize, color: Color) {
    let alpha = color.a() as u32;
    for (channel, value) in [color.b(), color.g(), color.r()].into_iter().enumerate() {
        let existing = pixels[offset + channel] as u32;
        pixels[offset + channel] = ((value as u32 * alpha + existing * (255 - alpha)) / 255) as u8;
    }
}

fn window_title(window: &Window) -> String {
    window
        .toplevel()
        .and_then(|toplevel| {
            with_states(toplevel.wl_surface(), |states| {
                let data = states.data_map.get::<XdgToplevelSurfaceData>()?;
                data.lock().ok()?.title.clone()
            })
        })
        .unwrap_or_default()
}
