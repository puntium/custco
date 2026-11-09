use std::{collections::HashMap, rc::Rc, time::Duration};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                surface::render_elements_from_surface_tree,
                Kind,
            },
            gles::GlesRenderer,
        },
    },
    input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData},
    utils::{Logical, Physical, Point, Transform},
    wayland::compositor::with_states,
};
use xcursor::{
    parser::{parse_xcursor, Image},
    CursorTheme,
};

use crate::backend::Element;

const DEFAULT_SIZE: u32 = 24;
/// Tried in turn after `XCURSOR_THEME`.
const FALLBACK_THEMES: [&str; 2] = ["default", "Adwaita"];

/// The arrow to draw when there's no cursor theme to be found.
const FALLBACK_ARROW: [&str; 16] = [
    "#         ",
    "##        ",
    "#.#       ",
    "#..#      ",
    "#...#     ",
    "#....#    ",
    "#.....#   ",
    "#......#  ",
    "#.......# ",
    "#........#",
    "#.....####",
    "#..#..#   ",
    "#.# #..#  ",
    "##  #..#  ",
    "#    #..# ",
    "      ##  ",
];

struct Frame {
    buffer: MemoryRenderBuffer,
    hotspot: Point<f64, Logical>,
    delay: Duration,
}

/// The frames of one cursor, which is more than one if it's animated.
struct Icon {
    frames: Vec<Frame>,
}

impl Icon {
    fn from_images(images: &[Image], size: u32, buffer_scale: i32) -> Option<Self> {
        let nearest = images
            .iter()
            .min_by_key(|image| image.size.abs_diff(size))?
            .size;
        let frames = images
            .iter()
            .filter(|image| image.size == nearest)
            .map(|image| Frame {
                // Cursor files hold little-endian ARGB, whatever the crate calls the field.
                buffer: MemoryRenderBuffer::from_slice(
                    &image.pixels_rgba,
                    Fourcc::Argb8888,
                    (image.width as i32, image.height as i32),
                    buffer_scale,
                    Transform::Normal,
                    None,
                ),
                hotspot: Point::from((image.xhot as f64, image.yhot as f64))
                    .downscale(buffer_scale as f64),
                delay: Duration::from_millis(image.delay.into()),
            })
            .collect();
        Some(Self { frames })
    }

    fn fallback() -> Self {
        let width = FALLBACK_ARROW[0].len();
        let pixels: Vec<u8> = FALLBACK_ARROW
            .iter()
            .flat_map(|row| row.bytes())
            .flat_map(|pixel| match pixel {
                b'#' => [0x00, 0x00, 0x00, 0xff],
                b'.' => [0xff, 0xff, 0xff, 0xff],
                _ => [0x00, 0x00, 0x00, 0x00],
            })
            .collect();
        let frame = Frame {
            buffer: MemoryRenderBuffer::from_slice(
                &pixels,
                Fourcc::Argb8888,
                (width as i32, FALLBACK_ARROW.len() as i32),
                1,
                Transform::Normal,
                None,
            ),
            hotspot: (0.0, 0.0).into(),
            delay: Duration::ZERO,
        };
        Self {
            frames: vec![frame],
        }
    }

    fn frame_at(&self, time: Duration) -> &Frame {
        let total: Duration = self.frames.iter().map(|frame| frame.delay).sum();
        if total.is_zero() {
            return &self.frames[0];
        }

        let mut remaining = Duration::from_nanos((time.as_nanos() % total.as_nanos()) as u64);
        for frame in &self.frames {
            if remaining < frame.delay {
                return frame;
            }
            remaining -= frame.delay;
        }
        &self.frames[0]
    }
}

/// The cursor size, at a scale of 1, that `XCURSOR_SIZE` asks for.
pub fn size() -> u32 {
    std::env::var("XCURSOR_SIZE")
        .ok()
        .and_then(|size| size.parse().ok())
        .unwrap_or(DEFAULT_SIZE)
}

/// The cursor themes to look in, in turn.
pub fn theme_names() -> Vec<String> {
    std::env::var("XCURSOR_THEME")
        .ok()
        .into_iter()
        .chain(FALLBACK_THEMES.map(String::from))
        .collect()
}

/// Draws the pointer, for when there's no host compositor to do that, and for captures.
pub struct Cursor {
    themes: Vec<CursorTheme>,
    size: u32,
    /// Screens can differ in scale, and each wants its own size of cursor.
    icons: HashMap<(CursorIcon, i32), Rc<Icon>>,
}

impl Cursor {
    pub fn new() -> Self {
        Self {
            themes: theme_names()
                .iter()
                .map(|name| CursorTheme::load(name))
                .collect(),
            size: size(),
            icons: HashMap::new(),
        }
    }

    /// Elements for the cursor with its hotspot at `location`, front to back.
    pub fn elements(
        &mut self,
        renderer: &mut GlesRenderer,
        status: &CursorImageStatus,
        location: Point<f64, Logical>,
        scale: f64,
        time: Duration,
    ) -> Vec<Element> {
        match status {
            CursorImageStatus::Hidden => Vec::new(),
            CursorImageStatus::Named(icon) => {
                let icon = self.icon(*icon, scale.ceil() as i32);
                let frame = icon.frame_at(time);
                let position: Point<f64, Physical> = (location - frame.hotspot).to_physical(scale);

                match MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    position,
                    &frame.buffer,
                    None,
                    None,
                    None,
                    Kind::Cursor,
                ) {
                    Ok(element) => vec![element.into()],
                    Err(error) => {
                        tracing::warn!(?error, "failed to draw the cursor");
                        Vec::new()
                    }
                }
            }
            CursorImageStatus::Surface(surface) => {
                let hotspot = with_states(surface, |states| {
                    states
                        .data_map
                        .get::<CursorImageSurfaceData>()
                        .map_or_else(Point::default, |data| data.lock().unwrap().hotspot)
                });
                let position = (location - hotspot.to_f64())
                    .to_physical(scale)
                    .to_i32_round();
                render_elements_from_surface_tree(
                    renderer,
                    surface,
                    position,
                    scale,
                    1.0,
                    Kind::Cursor,
                )
            }
        }
    }

    /// Whether the cursor shown for `status` changes over time.
    pub fn is_animated(&mut self, status: &CursorImageStatus, scale: f64) -> bool {
        match status {
            CursorImageStatus::Named(icon) => {
                self.icon(*icon, scale.ceil() as i32).frames.len() > 1
            }
            _ => false,
        }
    }

    /// Where the hotspot is in the cursor image, or nothing if the cursor is hidden.
    pub fn hotspot(
        &mut self,
        status: &CursorImageStatus,
        scale: f64,
        time: Duration,
    ) -> Option<Point<f64, Logical>> {
        match status {
            CursorImageStatus::Hidden => None,
            CursorImageStatus::Named(icon) => {
                let icon = self.icon(*icon, scale.ceil() as i32);
                Some(icon.frame_at(time).hotspot)
            }
            CursorImageStatus::Surface(surface) => Some(
                with_states(surface, |states| {
                    states
                        .data_map
                        .get::<CursorImageSurfaceData>()
                        .map_or_else(Point::default, |data| data.lock().unwrap().hotspot)
                })
                .to_f64(),
            ),
        }
    }

    fn icon(&mut self, icon: CursorIcon, buffer_scale: i32) -> Rc<Icon> {
        if let Some(loaded) = self.icons.get(&(icon, buffer_scale)) {
            return loaded.clone();
        }

        // Not every theme has every cursor, and an arrow beats nothing at all.
        let loaded = self
            .load(icon, buffer_scale)
            .or_else(|| self.load(CursorIcon::Default, buffer_scale))
            .unwrap_or_else(Icon::fallback);
        let loaded = Rc::new(loaded);
        self.icons.insert((icon, buffer_scale), loaded.clone());
        loaded
    }

    fn load(&self, icon: CursorIcon, buffer_scale: i32) -> Option<Icon> {
        let names = std::iter::once(icon.name()).chain(icon.alt_names().iter().copied());
        let names: Vec<&str> = names.collect();

        self.themes.iter().find_map(|theme| {
            let path = names.iter().find_map(|name| theme.load_icon(name))?;
            let data = std::fs::read(path).ok()?;
            let size = self.size * buffer_scale as u32;
            Icon::from_images(&parse_xcursor(&data)?, size, buffer_scale)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fallback_arrow_is_rectangular() {
        let width = FALLBACK_ARROW[0].len();
        assert!(FALLBACK_ARROW.iter().all(|row| row.len() == width));
    }

    #[test]
    fn animated_cursors_loop_through_their_frames() {
        let frame = |delay| Frame {
            buffer: MemoryRenderBuffer::default(),
            hotspot: (delay as f64, 0.0).into(),
            delay: Duration::from_millis(delay),
        };
        let icon = Icon {
            frames: vec![frame(10), frame(20)],
        };
        let at = |ms| icon.frame_at(Duration::from_millis(ms)).hotspot.x;
        assert_eq!(at(0), 10.0);
        assert_eq!(at(9), 10.0);
        assert_eq!(at(10), 20.0);
        assert_eq!(at(29), 20.0);
        assert_eq!(at(30), 10.0);
    }
}
