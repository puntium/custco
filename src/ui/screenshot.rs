//! Screenshots. Print Screen dims the screens and turns the pointer into a crosshair. From
//! there, dragging marks out a region of a screen, which is saved when the button comes up,
//! and clicking a window with Win held saves that window. Escape, Print Screen again or any
//! other button calls it off.
//!
//! While a region is being dragged out, a label by the pointer says how many pixels the
//! screenshot will have, and holding Space moves the region rather than resizing it. While
//! Win is held, the window under the pointer is drawn in front of everything, so that all of
//! it shows even when other windows cover part of it. Its place in the stack doesn't change:
//! the pointer is still over whichever window really is on top there, so moving onto a window
//! that's in front of the one shown puts that one back and shows the other.
//!
//! A screenshot is drawn afresh into a texture of its own rather than read off the screen, so
//! none of the above is in it, nor is the cursor, and a window's has all of the window whatever
//! covers it. It's made into a PNG and saved in the config file's `screenshot-dir` on a
//! thread of its own, since a big one takes a while to compress. Once that's done the PNG
//! becomes the clipboard's contents as well, and a notification says where it was saved.

use std::{
    error::Error,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    os::fd::{AsRawFd, OwnedFd},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use cosmic_text::Weight;
use smithay::{
    backend::{
        allocator::Fourcc,
        input::{ButtonState, KeyState},
        renderer::{
            damage::OutputDamageTracker,
            element::{memory::MemoryRenderBuffer, solid::SolidColorRenderElement, Id, Kind},
            gles::{GlesRenderer, GlesTexture},
            Bind, Color32F, ExportMem, Offscreen,
        },
    },
    desktop::{Space, Window},
    input::keyboard::keysyms,
    output::Output,
    utils::{Buffer, Logical, Physical, Point, Rectangle, Size, Transform},
    wayland::selection::data_device::set_data_device_selection,
};

use crate::{
    backend::window_surfaces,
    backend::{is_activated, Element, BACKGROUND},
    capture::output_size,
    input::is_modifier,
    layers::{is_above_windows, Under},
    state::State,
    sys::notify,
    ui::overlay::Overlay,
    ui::paint::{self, Canvas, TextPainter, INK, OUTLINE, PAPER},
    ui::scene,
    ui::titlebar::{self, Look},
    wm::geometry::{border_rects, grown},
    wm::grabs::BTN_LEFT,
};

/// What the screens are dimmed with, outside the region being dragged out.
const DIM: [f32; 4] = [0.0, 0.0, 0.0, 0.45];
/// The line round the region being dragged out.
const BOX_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
/// How thick that line is, in logical pixels.
const BOX_WIDTH: f64 = 1.0;

// The size label's measurements, in logical pixels.
const LABEL_HEIGHT: i32 = 24;
const LABEL_PADDING: i32 = 8;
const LABEL_TEXT_SIZE: f32 = 12.0;
/// How far the label's nearest corner is from the pointer, along each axis.
const LABEL_OFFSET: i32 = 14;

/// What a screenshot is in the clipboard as.
const CLIPBOARD_TYPE: &str = "image/png";

/// What a key going down or coming up means to a screenshot being set up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    /// Print Screen, which starts setting up a screenshot, or calls it off.
    Toggle,
    Cancel,
    /// Space going down or coming up.
    Space {
        held: bool,
    },
    /// A key that means nothing to it, and that the client doesn't get either.
    Nothing,
}

/// What a key going down or coming up does while a screenshot is being set up, when the
/// keyboard is for that. Nothing reaches the client but the modifiers, which it has to keep
/// track of, and keys coming back up.
pub fn key(key_state: KeyState, keysym: u32) -> Option<Key> {
    let pressed = key_state == KeyState::Pressed;
    match keysym {
        keysyms::KEY_space => Some(Key::Space { held: pressed }),
        _ if !pressed || is_modifier(keysym) => None,
        keysyms::KEY_Escape => Some(Key::Cancel),
        keysyms::KEY_Print => Some(Key::Toggle),
        _ => Some(Key::Nothing),
    }
}

/// What a key press does as the shortcut that starts setting up a screenshot, which is Print
/// Screen. With Win already down or not, since Win and a click is one way to go on.
pub fn shortcut(keysym: u32) -> Option<Key> {
    (keysym == keysyms::KEY_Print).then_some(Key::Toggle)
}

/// A screenshot that's been taken, back from the thread that made a PNG of it.
pub struct Taken {
    png: Arc<[u8]>,
    /// The file it was saved in, or why it wasn't.
    saved: Result<PathBuf, String>,
}

/// A screenshot being set up, from Print Screen until it's taken or called off.
#[derive(Default)]
pub struct Screenshot {
    /// The region being dragged out, while the left button is down.
    drag: Option<Drag>,
    /// Whether Space is down, which makes dragging move the region.
    space_held: bool,
    /// The buttons that went down since Print Screen. Their presses were for the screenshot,
    /// so their releases are too.
    pressed: Vec<u32>,
}

/// A region of an output being dragged out. Both points are in global logical coordinates,
/// and can be off the output, which the region never is.
struct Drag {
    output: Output,
    /// The corner the drag started from.
    anchor: Point<f64, Logical>,
    /// The opposite corner, which is wherever the pointer is.
    pointer: Point<f64, Logical>,
}

impl Drag {
    /// The pixels of the output that the drag has marked out so far, or nothing if the output
    /// has gone.
    fn region(&self, space: &Space<Window>) -> Option<Rectangle<i32, Physical>> {
        let origin = space.output_geometry(&self.output)?.loc.to_f64();
        let size = output_size(&self.output)?;
        let scale = self.output.current_scale().fractional_scale();
        Some(pixels_between(
            self.anchor - origin,
            self.pointer - origin,
            scale,
            size,
        ))
    }
}

/// What a frame shows of a screenshot being set up.
pub struct ScreenshotView {
    /// The region dragged out so far, in the pixels of the output it's on.
    region: Option<(Output, Rectangle<i32, Physical>)>,
    /// Where the pointer is, in global logical coordinates, which the size label goes by.
    pointer: Point<f64, Logical>,
    /// The window to draw in front of everything, which is the one a click would take.
    pub raised: Option<Window>,
}

impl ScreenshotView {
    fn region_on(&self, output: &Output) -> Option<Rectangle<i32, Physical>> {
        let (on, region) = self.region.as_ref()?;
        (on == output).then_some(*region)
    }
}

/// The pixels between two points on an output `size` big at `scale`, whichever way round the
/// points are. The points are relative to the output's corner, and whatever lies between them
/// off the output is left out.
fn pixels_between(
    a: Point<f64, Logical>,
    b: Point<f64, Logical>,
    scale: f64,
    size: Size<i32, Physical>,
) -> Rectangle<i32, Physical> {
    let a: Point<i32, Physical> = a.to_physical(scale).to_i32_round();
    let b: Point<i32, Physical> = b.to_physical(scale).to_i32_round();
    let clamp = |x: i32, y: i32| (x.clamp(0, size.w), y.clamp(0, size.h));
    let (left, top) = clamp(a.x.min(b.x), a.y.min(b.y));
    let (right, bottom) = clamp(a.x.max(b.x), a.y.max(b.y));
    Rectangle::new((left, top).into(), (right - left, bottom - top).into())
}

/// The four rectangles that cover an output `size` big except for `hole`: above it, below it,
/// to its left and to its right.
fn around(
    size: Size<i32, Physical>,
    hole: Rectangle<i32, Physical>,
) -> [Rectangle<i32, Physical>; 4] {
    let (right, bottom) = (hole.loc.x + hole.size.w, hole.loc.y + hole.size.h);
    let rect = |x: i32, y: i32, w: i32, h: i32| Rectangle::new((x, y).into(), (w, h).into());
    [
        rect(0, 0, size.w, hole.loc.y),
        rect(0, bottom, size.w, size.h - bottom),
        rect(0, hole.loc.y, hole.loc.x, hole.size.h),
        rect(right, hole.loc.y, size.w - right, hole.size.h),
    ]
}

/// Where the size label goes on an output `output` big, as its top left corner: below and to
/// the right of the pointer, or on the other side of it where there's no room for that.
fn label_location(
    pointer: Point<i32, Logical>,
    label: Size<i32, Logical>,
    output: Size<i32, Logical>,
) -> Point<i32, Logical> {
    let along = |pointer: i32, label: i32, output: i32| {
        let after = pointer + LABEL_OFFSET;
        let place = if after + label <= output {
            after
        } else {
            pointer - LABEL_OFFSET - label
        };
        place.clamp(0, (output - label).max(0))
    };
    (
        along(pointer.x, label.w, output.w),
        along(pointer.y, label.h, output.h),
    )
        .into()
}

impl State {
    pub fn is_screenshotting(&self) -> bool {
        self.overlays.screenshot.is_some()
    }

    /// Does what a key means to a screenshot being set up, or to one about to be.
    pub fn screenshot_key(&mut self, key: Key) {
        match key {
            Key::Toggle => self.toggle_screenshot(),
            Key::Cancel => self.end_screenshot(),
            Key::Space { held } => self.screenshot_space(held),
            Key::Nothing => {}
        }
    }

    /// Print Screen: starts setting up a screenshot, or calls off the one being set up.
    fn toggle_screenshot(&mut self) {
        if self.is_screenshotting() {
            self.end_screenshot();
            return;
        }
        self.cancel_switch();
        self.end_scroll();
        self.overlays.screenshot = Some(Screenshot::default());
        // The overlay is over whatever the pointer was on, which stops hearing from it. A menu
        // that has grabbed the pointer stays open, so it can be in the screenshot.
        let time = self.start_time.elapsed().as_millis() as u32;
        self.move_pointer(self.pointer_location(), time);
    }

    /// Puts the overlay away, whether or not a screenshot was taken.
    fn end_screenshot(&mut self) {
        let Some(shot) = self.overlays.screenshot.take() else {
            return;
        };
        // The clients never saw these go down, so they don't see them come up either.
        self.presses.swallowed.extend(shot.pressed);
        self.refresh_pointer_focus();
    }

    /// Space going down or coming up while a screenshot is being set up.
    fn screenshot_space(&mut self, held: bool) {
        if let Some(shot) = &mut self.overlays.screenshot {
            shot.space_held = held;
        }
    }

    /// Call when the pointer moves to `location`. A drag takes the region's far corner along,
    /// and with Space held the corner it started from too, which moves the region as it is.
    pub fn screenshot_pointer_moved(&mut self, location: Point<f64, Logical>) {
        let Some(shot) = &mut self.overlays.screenshot else {
            return;
        };
        if let Some(drag) = &mut shot.drag {
            if shot.space_held {
                drag.anchor += location - drag.pointer;
            }
            drag.pointer = location;
        }
    }

    /// A button going down or coming up. Returns whether that was for the screenshot, which
    /// every button is while one is being set up, except one coming up that went down before.
    pub fn screenshot_button(&mut self, button: u32, state: ButtonState) -> bool {
        let Some(shot) = &mut self.overlays.screenshot else {
            return false;
        };
        match state {
            ButtonState::Released => {
                let Some(index) = shot.pressed.iter().position(|held| *held == button) else {
                    return false;
                };
                shot.pressed.swap_remove(index);
                if button == BTN_LEFT {
                    self.finish_screenshot_drag();
                }
            }
            ButtonState::Pressed => {
                shot.pressed.push(button);
                if button == BTN_LEFT {
                    self.screenshot_press();
                } else {
                    self.end_screenshot();
                }
            }
        }
        true
    }

    /// The left button going down: with Win held it takes the window under the pointer, and
    /// otherwise it starts dragging out a region.
    fn screenshot_press(&mut self) {
        let location = self.pointer_location();
        if self.super_held() {
            // A click on anything but a window does nothing, and leaves the overlay up.
            if let Some(window) = self.screenshot_window_at(location) {
                self.shoot_window(&window);
                self.end_screenshot();
            }
            return;
        }
        let output = self.output_at(location).cloned();
        if let Some((shot, output)) = self.overlays.screenshot.as_mut().zip(output) {
            shot.drag = Some(Drag {
                output,
                anchor: location,
                pointer: location,
            });
        }
    }

    /// The left button coming up, which takes what the drag marked out. A click that marked
    /// nothing out leaves the overlay up for another go.
    fn finish_screenshot_drag(&mut self) {
        let Some(drag) = self
            .overlays
            .screenshot
            .as_mut()
            .and_then(|shot| shot.drag.take())
        else {
            return;
        };
        if let Some(region) = drag.region(&self.space).filter(|region| !region.is_empty()) {
            self.shoot_region(&drag.output, region);
            self.end_screenshot();
        }
    }

    /// Whether Win is down, with or without anything else.
    fn super_held(&self) -> bool {
        let keyboard = self.keyboard();
        keyboard.modifier_state().logo
    }

    /// The window that a screenshot of the one at `pos` would be of: the topmost whose frame
    /// is there, going by the stack as it really is. Under a panel there's none.
    fn screenshot_window_at(&self, pos: Point<f64, Logical>) -> Option<Window> {
        match self.under_behind(Overlay::Screenshot, pos) {
            Some(Under::Layer(layer, _)) if is_above_windows(&layer) => return None,
            Some(Under::Bar(_)) => return None,
            _ => {}
        }
        let holds_pos = |window: &&Window| {
            self.window_frame(window)
                .is_some_and(|frame| frame.to_f64().contains(pos))
        };
        self.space.elements().rev().find(holds_pos).cloned()
    }

    /// What to show of the screenshot being set up, if one is.
    pub fn screenshot_view(&self) -> Option<ScreenshotView> {
        let shot = self.overlays.screenshot.as_ref()?;
        let pointer = self.pointer_location();
        let region = shot.drag.as_ref().and_then(|drag| {
            let region = drag.region(&self.space)?;
            Some((drag.output.clone(), region))
        });
        // Once a region is being dragged out, a click on a window is no longer on offer.
        let raised = (shot.drag.is_none() && self.super_held())
            .then(|| self.screenshot_window_at(pointer))
            .flatten();
        Some(ScreenshotView {
            region,
            pointer,
            raised,
        })
    }

    /// Saves a screenshot of `region` of `output`, which is in the output's pixels.
    fn shoot_region(&mut self, output: &Output, region: Rectangle<i32, Physical>) {
        let Some(size) = output_size(output) else {
            return;
        };
        let scale = output.current_scale().fractional_scale();
        // The screen as it is under the overlay. The overlay is still up, so nothing shows
        // that it's only showing because of where the pointer is.
        let marks = self.marks().without(Overlay::Screenshot);
        let renderer = self.backend.renderer();
        let elements = scene::elements(
            renderer,
            &self.space,
            output,
            &mut self.painters,
            &marks,
            scale,
        );
        match render(renderer, &elements, size, scale, BACKGROUND, region) {
            Ok(pixels) => self.save_screenshot(Pixels::Opaque(pixels), region.size),
            Err(error) => tracing::error!(%error, "failed to draw a screenshot of a region"),
        }
    }

    /// Saves a screenshot of `window`, with its title bar and outline, whatever covers it on
    /// screen. Anywhere the window is see-through, so is the screenshot.
    fn shoot_window(&mut self, window: &Window) {
        let scale = self
            .output_of_window(window)
            .map_or(1.0, |output| output.current_scale().fractional_scale());
        let contents = window.geometry();
        let bar = titlebar::height(window);
        // Only windows with custco's title bar have its outline, which goes round the outside.
        let edge = if bar > 0 { OUTLINE } else { 0 };
        let frame: Rectangle<i32, Logical> = Rectangle::new(
            (edge, edge).into(),
            (contents.size.w, contents.size.h + bar).into(),
        );
        let size = Size::<i32, Logical>::from((frame.size.w + 2 * edge, frame.size.h + 2 * edge));
        let size: Size<i32, Physical> = size.to_physical_precise_round(scale);
        if size.w <= 0 || size.h <= 0 {
            return;
        }

        let renderer = self.backend.renderer();
        let corner: Point<i32, Physical> =
            Point::<i32, Logical>::from((edge, edge + bar)).to_physical_precise_round(scale);
        let contents_corner: Point<i32, Physical> = contents.loc.to_physical_precise_round(scale);
        let surfaces = window_surfaces(renderer, window, corner - contents_corner, scale, 1.0);
        let mut elements: Vec<Element> = surfaces.into_iter().map(Element::from).collect();
        if bar > 0 {
            let look = if is_activated(window) {
                Look::Focused
            } else {
                Look::Unfocused
            };
            let bar = Rectangle::new(frame.loc, (frame.size.w, bar).into());
            let text = &mut self.painters.text;
            let painter = &mut self.painters.titlebar;
            match painter.element(renderer, text, window, bar, look, None, scale, 1.0) {
                Ok(element) => elements.push(element.into()),
                Err(error) => tracing::error!(?error, "failed to draw a title bar"),
            }
            let outline = titlebar::outline_elements(window, frame, scale, 1.0);
            elements.extend(outline.into_iter().map(Element::from));
        }

        let whole = Rectangle::from_size(size);
        match render(renderer, &elements, size, scale, [0.0; 4], whole) {
            Ok(pixels) => self.save_screenshot(Pixels::SeeThrough(pixels), size),
            Err(error) => tracing::error!(%error, "failed to draw a screenshot of a window"),
        }
    }

    /// Makes a PNG of a screenshot `size` big and writes it to the config file's folder,
    /// without waiting for either. `screenshot_taken` hears when it's done.
    fn save_screenshot(&self, pixels: Pixels, size: Size<i32, Physical>) {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let folder = folder(&self.config.screenshot_dir, home.as_deref());
        let taken = self.screenshots_taken.clone();
        std::thread::spawn(move || {
            let png = match encode(pixels, size) {
                Ok(png) => png,
                Err(error) => {
                    tracing::error!(%error, "failed to make a PNG of a screenshot");
                    return;
                }
            };
            let saved = save(&folder, &png)
                .map_err(|error| format!("Couldn't save it in {}: {error}", folder.display()));
            // Nobody is listening only once custco is on its way out.
            let _ = taken.send(Taken {
                png: png.into(),
                saved,
            });
        });
    }

    /// Call when a screenshot's PNG is ready: puts it in the clipboard, and pops up a
    /// notification saying where it was saved. One that couldn't be saved is in the clipboard
    /// all the same.
    pub fn screenshot_taken(&mut self, taken: Taken) {
        set_data_device_selection(
            &self.display_handle,
            &self.seat,
            vec![CLIPBOARD_TYPE.to_owned()],
            taken.png,
        );
        match taken.saved {
            Ok(path) => {
                tracing::info!(path = %path.display(), "saved a screenshot");
                notify::send_with_image(
                    "Screenshot saved",
                    format!("{}\nIt's in the clipboard too.", path.display()),
                    Some(path),
                );
            }
            Err(problem) => {
                tracing::error!(problem, "failed to save a screenshot");
                notify::send(
                    "Screenshot not saved",
                    format!("{problem}\nIt's in the clipboard."),
                );
            }
        }
    }
}

/// Writes `bytes`, the clipboard's contents while they're a screenshot, to `fd` for a client
/// that asked for them. This is from another thread, since a client can take as long as it
/// likes to read them.
pub fn send_clipboard(fd: OwnedFd, bytes: Arc<[u8]>) {
    std::thread::spawn(move || {
        // A pipe that doesn't block would turn the rest down once it's full.
        // SAFETY: `fd` is an open file descriptor, and these calls only change its flags.
        unsafe {
            let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
            if flags >= 0 {
                libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK);
            }
        }
        // A client that stops reading part way through isn't a problem.
        if let Err(error) = File::from(fd).write_all(&bytes) {
            tracing::debug!(%error, "a client didn't read all of a screenshot from the clipboard");
        }
    });
}

/// Draws `elements`, which go front to back, over `background` on a surface `size` big, and
/// returns `region` of it as rows of RGBA from the top, with the colours multiplied by the
/// alpha.
fn render(
    renderer: &mut GlesRenderer,
    elements: &[Element],
    size: Size<i32, Physical>,
    scale: f64,
    background: [f32; 4],
    region: Rectangle<i32, Physical>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut texture: GlesTexture =
        renderer.create_buffer(Fourcc::Abgr8888, (size.w, size.h).into())?;
    let mut target = renderer.bind(&mut texture)?;
    OutputDamageTracker::new(size, scale, Transform::Normal).render_output(
        renderer,
        &mut target,
        0,
        elements,
        background,
    )?;
    let region: Rectangle<i32, Buffer> = Rectangle::new(
        (region.loc.x, region.loc.y).into(),
        (region.size.w, region.size.h).into(),
    );
    let mapping = renderer.copy_framebuffer(&target, region, Fourcc::Abgr8888)?;
    drop(target);
    Ok(renderer.map_texture(&mapping)?.to_vec())
}

/// A screenshot's pixels, as rows of RGBA from the top with the colours multiplied by the
/// alpha.
enum Pixels {
    /// Of a screen, which has something everywhere.
    Opaque(Vec<u8>),
    /// Of a window, which can have nothing in places.
    SeeThrough(Vec<u8>),
}

/// The folder the config file's `screenshot-dir` means, with `~` as `home`.
fn folder(dir: &str, home: Option<&Path>) -> PathBuf {
    let in_home = dir
        .strip_prefix('~')
        .filter(|rest| rest.is_empty() || rest.starts_with('/'));
    match (in_home, home) {
        (Some(rest), Some(home)) => home.join(rest.trim_start_matches('/')),
        _ => PathBuf::from(dir),
    }
}

/// Writes a screenshot's PNG to a new file in `folder`, making the folder if it isn't there,
/// and returns the file's path.
fn save(folder: &Path, png: &[u8]) -> std::io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    let (path, mut file) = new_file(folder, &timestamp())?;
    file.write_all(png)?;
    Ok(path)
}

/// Makes a PNG of a screenshot `size` big.
fn encode(pixels: Pixels, size: Size<i32, Physical>) -> Result<Vec<u8>, png::EncodingError> {
    let (color, data) = match pixels {
        // The alpha has nothing to say, so it's left out.
        Pixels::Opaque(pixels) => (png::ColorType::Rgb, without_alpha(&pixels)),
        Pixels::SeeThrough(mut pixels) => {
            unmultiply_alpha(&mut pixels);
            (png::ColorType::Rgba, pixels)
        }
    };
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, size.w as u32, size.h as u32);
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&data)?;
    writer.finish()?;
    Ok(png)
}

/// Makes a file in `folder` named after `time`, which no other screenshot has: two taken in
/// the same second get different names.
fn new_file(folder: &Path, time: &str) -> std::io::Result<(PathBuf, File)> {
    let mut count = 1;
    loop {
        let path = folder.join(file_name(time, count));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists && count < 1000 => count += 1,
            Err(error) => return Err(error),
        }
    }
}

/// The name of the `count`th screenshot taken at `time`, counting from 1.
fn file_name(time: &str, count: u32) -> String {
    if count == 1 {
        format!("Screenshot from {time}.png")
    } else {
        format!("Screenshot from {time} ({count}).png")
    }
}

/// The local date and time, the way it goes in a file name.
fn timestamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let now = now as libc::time_t;
    // SAFETY: `tm` is plain numbers and a pointer nothing here reads, so all zeroes is one,
    // and `localtime_r` only writes to the `tm` it's given.
    let time = unsafe {
        let mut time: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut time);
        time
    };
    format!(
        "{:04}-{:02}-{:02} {:02}-{:02}-{:02}",
        time.tm_year + 1900,
        time.tm_mon + 1,
        time.tm_mday,
        time.tm_hour,
        time.tm_min,
        time.tm_sec
    )
}

/// RGBA pixels as RGB.
fn without_alpha(pixels: &[u8]) -> Vec<u8> {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|[r, g, b, _]| [*r, *g, *b])
        .collect()
}

/// Turns RGBA pixels whose colours were multiplied by their alpha into ones whose colours
/// weren't, which is how PNG has them.
fn unmultiply_alpha(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 || alpha == 255 {
            continue;
        }
        for channel in &mut pixel[..3] {
            *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
        }
    }
}

/// The size label as last painted.
struct Label {
    text: String,
    buffer_scale: i32,
    size: Size<i32, Logical>,
    buffer: MemoryRenderBuffer,
}

/// Draws the overlay that's up while a screenshot is being set up.
pub struct ScreenshotPainter {
    /// The dimming, in the four pieces that go round the region.
    dim: [Id; 4],
    /// The four sides of the line round the region.
    outline: [Id; 4],
    label: Option<Label>,
}

impl ScreenshotPainter {
    pub fn new() -> Self {
        Self {
            dim: std::array::from_fn(|_| Id::new()),
            outline: std::array::from_fn(|_| Id::new()),
            label: None,
        }
    }

    /// What marks out the region on `output`, front to back: the label saying how many pixels
    /// it has, by the pointer, and the line round it. `geometry` is the output's place among
    /// the others.
    pub fn box_elements(
        &mut self,
        renderer: &mut GlesRenderer,
        text: &mut TextPainter,
        view: &ScreenshotView,
        output: &Output,
        geometry: Rectangle<i32, Logical>,
        scale: f64,
    ) -> Vec<Element> {
        let Some(region) = view.region_on(output) else {
            return Vec::new();
        };
        let mut elements = Vec::new();

        let wanted = format!("{} × {}", region.size.w, region.size.h);
        let buffer_scale = scale.ceil() as i32;
        let label = match &mut self.label {
            Some(label) if label.text == wanted && label.buffer_scale == buffer_scale => label,
            label => label.insert(paint_label(text, wanted, buffer_scale)),
        };
        let pointer = (view.pointer - geometry.loc.to_f64()).to_i32_round();
        let location = label_location(pointer, label.size, geometry.size);
        match paint::buffer_element(renderer, &label.buffer, location, scale, None) {
            Ok(element) => elements.push(element.into()),
            Err(error) => tracing::error!(?error, "failed to draw the screenshot's size"),
        }

        // The line goes just outside the region, so what's inside it is all in the screenshot.
        if !region.is_empty() {
            let width = (BOX_WIDTH * scale).round().max(1.0) as i32;
            let sides = border_rects(grown(region, width), width);
            let sides = sides.into_iter().zip(&self.outline);
            elements.extend(sides.map(|(side, id)| solid(id, side, BOX_COLOR)));
        }
        elements
    }

    /// What dims `output`, all of it but the region being dragged out.
    pub fn dim_elements(&self, view: &ScreenshotView, output: &Output) -> Vec<Element> {
        let Some(size) = output_size(output) else {
            return Vec::new();
        };
        let hole = view.region_on(output).unwrap_or_default();
        around(size, hole)
            .into_iter()
            .zip(&self.dim)
            .filter(|(piece, _)| !piece.is_empty())
            .map(|(piece, id)| solid(id, piece, DIM))
            .collect()
    }
}

fn solid(id: &Id, area: Rectangle<i32, Physical>, color: [f32; 4]) -> Element {
    SolidColorRenderElement::new(
        id.clone(),
        area,
        0,
        Color32F::from(color),
        Kind::Unspecified,
    )
    .into()
}

/// A slab with `text` on it, outlined in black like custco's other notices.
fn paint_label(painter: &mut TextPainter, text: String, buffer_scale: i32) -> Label {
    let s = buffer_scale as f32;
    let shaped = painter.shape(&text, Weight::EXTRA_BOLD, LABEL_TEXT_SIZE * s, 0.0);
    let padding = LABEL_PADDING as f32 * s;
    // Whole logical pixels wide, so the buffer's scale divides it.
    let logical_width = ((shaped.width() + 2.0 * padding) / s).ceil() as i32;
    let (width, height) = (logical_width * buffer_scale, LABEL_HEIGHT * buffer_scale);

    let mut canvas = Canvas::new(width, height, PAPER);
    let line = OUTLINE * buffer_scale;
    canvas.fill(0, 0, width, line, INK);
    canvas.fill(0, height - line, width, height, INK);
    canvas.fill(0, 0, line, height, INK);
    canvas.fill(width - line, 0, width, height, INK);
    let left = (width as f32 - shaped.width()) / 2.0;
    let baseline = paint::baseline(0, height, LABEL_TEXT_SIZE, s);
    painter.draw_text(&mut canvas, &shaped, left, baseline, 1.0);

    Label {
        text,
        buffer_scale,
        size: (logical_width, LABEL_HEIGHT).into(),
        buffer: canvas.into_buffer(buffer_scale),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Physical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn while_a_screenshot_is_set_up_the_keyboard_belongs_to_it() {
        let (down, up) = (KeyState::Pressed, KeyState::Released);
        assert_eq!(key(down, keysyms::KEY_Escape), Some(Key::Cancel));
        assert_eq!(key(down, keysyms::KEY_Print), Some(Key::Toggle));
        assert_eq!(key(down, keysyms::KEY_a), Some(Key::Nothing));
        // Space is followed both ways, to know whether it's held.
        assert_eq!(
            key(down, keysyms::KEY_space),
            Some(Key::Space { held: true })
        );
        assert_eq!(
            key(up, keysyms::KEY_space),
            Some(Key::Space { held: false })
        );
        // Clients keep track of the modifiers, and of keys coming back up.
        assert_eq!(key(down, keysyms::KEY_Super_L), None);
        assert_eq!(key(down, keysyms::KEY_Shift_R), None);
        assert_eq!(key(up, keysyms::KEY_a), None);
        assert_eq!(key(up, keysyms::KEY_Escape), None);
    }

    #[test]
    fn print_screen_starts_a_screenshot_and_nothing_else_does() {
        assert_eq!(shortcut(keysyms::KEY_Print), Some(Key::Toggle));
        assert_eq!(shortcut(keysyms::KEY_Escape), None);
    }

    #[test]
    fn a_region_is_the_same_whichever_way_its_dragged() {
        let size = Size::from((1000, 800));
        let (a, b) = (Point::from((100.0, 50.0)), Point::from((300.5, 200.0)));
        assert_eq!(pixels_between(a, b, 1.0, size), rect(100, 50, 201, 150));
        assert_eq!(pixels_between(b, a, 1.0, size), rect(100, 50, 201, 150));
        // Up and to the right.
        let (a, b) = (Point::from((100.0, 200.0)), Point::from((300.0, 50.0)));
        assert_eq!(pixels_between(a, b, 1.0, size), rect(100, 50, 200, 150));
    }

    #[test]
    fn a_region_is_in_the_screens_pixels() {
        let size = Size::from((2000, 1600));
        let (a, b) = (Point::from((100.0, 50.0)), Point::from((300.0, 200.0)));
        assert_eq!(pixels_between(a, b, 2.0, size), rect(200, 100, 400, 300));
        // On a 2x screen the pointer can stop on any pixel.
        let b = Point::from((300.5, 200.0));
        assert_eq!(pixels_between(a, b, 2.0, size), rect(200, 100, 401, 300));
    }

    #[test]
    fn a_region_stops_at_the_edges_of_its_screen() {
        let size = Size::from((1000, 800));
        let (a, b) = (Point::from((900.0, 700.0)), Point::from((1200.0, 900.0)));
        assert_eq!(pixels_between(a, b, 1.0, size), rect(900, 700, 100, 100));
        // Moved right off it with Space, there's nothing left.
        let (a, b) = (Point::from((-300.0, 10.0)), Point::from((-100.0, 90.0)));
        assert!(pixels_between(a, b, 1.0, size).is_empty());
    }

    #[test]
    fn a_click_without_a_drag_marks_nothing_out() {
        let here = Point::from((400.0, 300.0));
        assert!(pixels_between(here, here, 1.0, (1000, 800).into()).is_empty());
    }

    #[test]
    fn the_dimming_covers_everything_but_the_region() {
        let size = Size::from((1000, 800));
        let hole = rect(100, 50, 200, 150);
        let pieces = around(size, hole);
        let area: i32 = pieces.iter().map(|piece| piece.size.w * piece.size.h).sum();
        assert_eq!(area, 1000 * 800 - 200 * 150);
        for (i, a) in pieces.iter().enumerate() {
            assert!(!a.overlaps(hole), "{a:?} is over the region");
            for b in &pieces[i + 1..] {
                assert!(!a.overlaps(*b), "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn with_no_region_the_dimming_covers_the_whole_screen() {
        let size = Size::from((1000, 800));
        let pieces = around(size, Rectangle::default());
        let whole: Vec<_> = pieces.iter().filter(|piece| !piece.is_empty()).collect();
        assert_eq!(whole, [&rect(0, 0, 1000, 800)]);
    }

    #[test]
    fn the_label_goes_below_and_right_of_the_pointer_where_theres_room() {
        let (label, output) = (Size::from((90, 24)), Size::from((1000, 800)));
        let at = |x, y| label_location((x, y).into(), label, output);
        assert_eq!(at(500, 400), (514, 414).into());
        // Near the right and bottom edges it goes to the other side of the pointer.
        assert_eq!(at(950, 400), (846, 414).into());
        assert_eq!(at(500, 790), (514, 752).into());
        // A pointer that's gone on to another screen leaves it at the edge.
        assert_eq!(at(1400, -50), (910, 0).into());
    }

    #[test]
    fn the_folder_can_be_in_the_home_directory() {
        let home = Some(Path::new("/home/someone"));
        let in_home = Path::new("/home/someone/Screenshots");
        assert_eq!(folder("~/Screenshots", home), in_home);
        assert_eq!(folder("~", home), Path::new("/home/someone"));
        assert_eq!(folder("/tmp/shots", home), Path::new("/tmp/shots"));
        // Only a `~` on its own stands for the home directory.
        assert_eq!(folder("~other/shots", home), Path::new("~other/shots"));
    }

    #[test]
    fn screenshots_in_the_same_second_get_different_names() {
        let time = "2026-11-11 15-04-05";
        assert_eq!(
            file_name(time, 1),
            "Screenshot from 2026-11-11 15-04-05.png"
        );
        assert_eq!(
            file_name(time, 2),
            "Screenshot from 2026-11-11 15-04-05 (2).png"
        );
    }

    #[test]
    fn the_timestamp_is_a_date_and_a_time() {
        let stamp = timestamp();
        let shape: String = stamp
            .chars()
            .map(|c| if c.is_ascii_digit() { '0' } else { c })
            .collect();
        assert_eq!(shape, "0000-00-00 00-00-00");
    }

    #[test]
    fn a_screenshot_becomes_a_png_of_its_size() {
        let size = Size::from((2, 1));
        let opaque = encode(Pixels::Opaque(vec![255, 0, 0, 255, 0, 255, 0, 255]), size).unwrap();
        let mut reader = png::Decoder::new(opaque.as_slice()).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((info.width, info.height), (2, 1));
        assert_eq!(info.color_type, png::ColorType::Rgb);
        assert_eq!(pixels[..info.buffer_size()], [255, 0, 0, 0, 255, 0]);

        let see_through = encode(Pixels::SeeThrough(vec![0; 8]), size).unwrap();
        let reader = png::Decoder::new(see_through.as_slice())
            .read_info()
            .unwrap();
        assert_eq!(reader.info().color_type, png::ColorType::Rgba);
    }

    #[test]
    fn opaque_screenshots_drop_the_alpha() {
        assert_eq!(
            without_alpha(&[1, 2, 3, 255, 4, 5, 6, 255]),
            [1, 2, 3, 4, 5, 6]
        );
    }

    #[test]
    fn see_through_pixels_get_their_colours_back() {
        // Half see-through white, fully see-through, and opaque.
        let mut pixels = [128, 128, 128, 128, 0, 0, 0, 0, 10, 20, 30, 255];
        unmultiply_alpha(&mut pixels);
        assert_eq!(pixels, [255, 255, 255, 128, 0, 0, 0, 0, 10, 20, 30, 255]);
        // Colours never come out above full.
        let mut pixels = [200, 0, 0, 100];
        unmultiply_alpha(&mut pixels);
        assert_eq!(pixels, [255, 0, 0, 100]);
    }
}
