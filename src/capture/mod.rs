//! Screen capture, for screenshot tools, recorders and screen sharing.
//!
//! Two protocols ask for captures: wlr-screencopy (`screencopy`) and ext-image-copy-capture
//! (`ext`). Both end up here as a `Pending` copy into a buffer the client gave. Pending copies
//! are served right after the output they're for has been drawn, from the same elements the
//! screen just got, so a capture always matches what was just shown. Each one is rendered into
//! an offscreen texture kept per capturing client, whose damage tracker says what changed since
//! that client's last capture, and then copied from there into the client's buffer.
//!
//! Any client can capture. A screen that's being captured gets a red border round its edge,
//! which is left out of the captures themselves.

mod ext;
mod screencopy;

use std::{
    collections::HashMap,
    error::Error,
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::{Buffer as _, Fourcc, Modifier},
        egl::EGLDevice,
        renderer::{
            damage::OutputDamageTracker,
            element::{solid::SolidColorRenderElement, Element as _, Id, Kind},
            gles::{GlesRenderer, GlesTexture},
            Bind, Color32F, ExportMem, Frame, Offscreen, Renderer,
        },
    },
    input::pointer::CursorImageStatus,
    output::Output,
    reexports::wayland_server::{
        backend::ObjectId,
        protocol::{wl_buffer::WlBuffer, wl_shm},
        DisplayHandle, Resource,
    },
    utils::{Buffer, Clock, Logical, Monotonic, Physical, Point, Rectangle, Size, Transform},
    wayland::{
        dmabuf::get_dmabuf,
        shm::{with_buffer_contents, with_buffer_contents_mut},
    },
};
use wayland_protocols::ext::image_copy_capture::v1::server::{
    ext_image_copy_capture_frame_v1::{ExtImageCopyCaptureFrameV1, FailureReason},
    ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
};
use wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{Flags, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use crate::{
    backend::{Element, BACKGROUND},
    cursor::Cursor,
};

/// How long the border stays up after the last captured frame. A screenshot is a single
/// frame, so without this it would never be seen.
const BORDER_LINGER: Duration = Duration::from_secs(2);
/// How thick the border is, in logical pixels.
const BORDER_WIDTH: i32 = 3;
const BORDER_COLOR: [f32; 4] = [0.9, 0.12, 0.12, 1.0];

/// The shm formats captures can be copied into. Every frame is opaque, so the two are the same
/// bytes.
const SHM_FORMATS: [wl_shm::Format; 2] = [wl_shm::Format::Xrgb8888, wl_shm::Format::Argb8888];
/// The dmabuf formats captures can be rendered into, if the renderer can render to them.
const DMABUF_FORMATS: [Fourcc; 2] = [Fourcc::Xrgb8888, Fourcc::Argb8888];

/// Everything to do with captures in progress.
pub struct Capture {
    pending: Vec<Pending>,
    /// What each capturing client has been sent so far, to work out what changed since.
    damage: HashMap<DamageKey, DamageState>,
    /// When a frame was last copied from each output, by output name.
    last_copied: HashMap<String, Instant>,
    /// The four sides of the border, top, bottom, left and right.
    border: [Id; 4],
    /// The device dmabufs have to be allocated on, as a `dev_t`.
    dmabuf_device: Option<u64>,
    /// The dmabuf formats captures can be rendered into, with their modifiers.
    dmabuf_formats: Vec<(Fourcc, Vec<Modifier>)>,
    /// ext-image-copy-capture sessions, which outlive any one frame.
    sessions: Vec<ext::Session>,
    cursor_sessions: Vec<ext::CursorSession>,
    /// The size of the cursor image as last drawn, for cursor sessions to start with.
    cursor_size: Option<Size<i32, Physical>>,
}

/// A copy a client asked for that hasn't happened yet.
struct Pending {
    output: Output,
    content: Content,
    buffer: WlBuffer,
    /// Whether to wait until something has changed since the client's last capture, rather
    /// than copying on the next frame whatever happens.
    wait_for_damage: bool,
    key: DamageKey,
    owner: Owner,
    reply: Reply,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Content {
    /// What's on the output, or a part of it, in the output's buffer pixels. The buffer is the
    /// way the output's own framebuffer is, before its transform, and the client applies the
    /// transform, as screencopy and ext-image-copy-capture both expect.
    Screen {
        region: Rectangle<i32, Physical>,
        cursor: bool,
    },
    /// The cursor image on its own.
    Cursor,
}

/// Whose captures share damage: a screencopy manager's on one output, or an ext session's.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum DamageKey {
    Screencopy(ObjectId, String),
    Ext(ObjectId),
}

/// The object a capture's damage belongs to, which may be destroyed before the capture is
/// served.
enum Owner {
    Screencopy(ZwlrScreencopyManagerV1),
    Ext(ExtImageCopyCaptureSessionV1),
}

impl Owner {
    fn is_alive(&self) -> bool {
        match self {
            Self::Screencopy(manager) => manager.is_alive(),
            Self::Ext(session) => session.is_alive(),
        }
    }
}

/// The frame object to say how a copy went on.
enum Reply {
    Screencopy {
        frame: ZwlrScreencopyFrameV1,
        with_damage: bool,
    },
    Ext(ExtImageCopyCaptureFrameV1),
}

impl Reply {
    fn id(&self) -> ObjectId {
        match self {
            Self::Screencopy { frame, .. } => frame.id(),
            Self::Ext(frame) => frame.id(),
        }
    }

    fn fail(&self, reason: FailureReason) {
        match self {
            Self::Screencopy { frame, .. } => frame.failed(),
            Self::Ext(frame) => {
                frame.failed(reason);
                finish_ext(frame);
            }
        }
    }

    /// `damage` is in the buffer's pixels, and `transform` is the one the buffer needs to show
    /// what was on screen the right way round.
    fn ready(&self, damage: &[Rectangle<i32, Physical>], transform: Transform, time: Duration) {
        let seconds = time.as_secs();
        let (hi, lo, nanos) = ((seconds >> 32) as u32, seconds as u32, time.subsec_nanos());
        match self {
            Self::Screencopy { frame, with_damage } => {
                frame.flags(Flags::empty());
                if *with_damage {
                    for rect in damage {
                        frame.damage(
                            rect.loc.x as u32,
                            rect.loc.y as u32,
                            rect.size.w as u32,
                            rect.size.h as u32,
                        );
                    }
                }
                frame.ready(hi, lo, nanos);
            }
            Self::Ext(frame) => {
                frame.transform(transform.into());
                for rect in damage {
                    frame.damage(rect.loc.x, rect.loc.y, rect.size.w, rect.size.h);
                }
                frame.presentation_time(hi, lo, nanos);
                frame.ready();
                finish_ext(frame);
            }
        }
    }
}

fn finish_ext(frame: &ExtImageCopyCaptureFrameV1) {
    if let Some(data) = frame.data::<ext::ExtFrameData>() {
        data.finish();
    }
}

/// An offscreen copy of what a client last captured, and the damage tracker that goes with it.
struct DamageState {
    tracker: OutputDamageTracker,
    texture: Option<GlesTexture>,
    /// In buffer pixels.
    size: Size<i32, Physical>,
    scale: f64,
    transform: Transform,
}

impl DamageState {
    fn new(size: Size<i32, Physical>, scale: f64, transform: Transform) -> Self {
        Self {
            tracker: OutputDamageTracker::new(size, scale, transform),
            texture: None,
            size,
            scale,
            transform,
        }
    }

    /// Renders `elements` over what was rendered last time, on `background`, and returns what
    /// changed, in buffer pixels.
    fn render(
        &mut self,
        renderer: &mut GlesRenderer,
        elements: &[&Element],
        background: [f32; 4],
    ) -> Result<Vec<Rectangle<i32, Physical>>, Box<dyn Error>> {
        // Age 1 means the texture holds the last frame, which is what the tracker remembers.
        let age = usize::from(self.texture.is_some());
        let texture = match &mut self.texture {
            Some(texture) => texture,
            None => self.texture.insert(
                renderer.create_buffer(Fourcc::Abgr8888, (self.size.w, self.size.h).into())?,
            ),
        };
        let mut target = renderer.bind(texture)?;
        let result =
            self.tracker
                .render_output(renderer, &mut target, age, elements, background)?;
        // The tracker's damage is the way round the screen is.
        let damage = result.damage.cloned().unwrap_or_default();
        Ok(damage
            .into_iter()
            .map(|rect| to_buffer(rect, self.size, self.transform))
            .collect())
    }
}

/// The cursor, drawn for captures that ask for it.
#[derive(Default)]
pub struct CursorShot {
    /// The cursor where it is on the output, or nothing if it's elsewhere or hidden.
    at_pointer: Vec<Element>,
    /// The cursor image on its own, with its top left corner at the origin.
    image: Option<CursorImage>,
    /// Where the hotspot is on the output, in the output's buffer pixels, if it's on it.
    position: Option<Point<i32, Physical>>,
}

struct CursorImage {
    elements: Vec<Element>,
    size: Size<i32, Physical>,
    hotspot: Point<i32, Physical>,
}

impl CursorShot {
    /// `pointer` is in global logical coordinates, and `output` is the output's place among
    /// them.
    pub fn new(
        cursor: &mut Cursor,
        renderer: &mut GlesRenderer,
        status: &CursorImageStatus,
        pointer: Point<f64, Logical>,
        output: Rectangle<i32, Logical>,
        scale: f64,
        time: Duration,
    ) -> Self {
        let Some(hotspot) = cursor.hotspot(status, scale, time) else {
            return Self::default();
        };
        let elements = cursor.elements(renderer, status, hotspot, scale, time);
        let extent = elements
            .iter()
            .map(|element| element.geometry(scale.into()))
            .reduce(|a, b| a.merge(b));
        let image = extent.map(|extent| CursorImage {
            elements,
            size: Size::from((
                (extent.loc.x + extent.size.w).max(1),
                (extent.loc.y + extent.size.h).max(1),
            )),
            hotspot: hotspot.to_physical(scale).to_i32_round(),
        });

        let on_output = output.to_f64().contains(pointer);
        let relative = pointer - output.loc.to_f64();
        Self {
            at_pointer: if on_output {
                cursor.elements(renderer, status, relative, scale, time)
            } else {
                Vec::new()
            },
            position: on_output.then(|| relative.to_physical(scale).to_i32_round()),
            image,
        }
    }
}

impl Capture {
    pub fn new(dh: &DisplayHandle, renderer: &GlesRenderer) -> Self {
        screencopy::init(dh);
        ext::init(dh);

        let render_formats = renderer.egl_context().dmabuf_render_formats();
        let dmabuf_formats = DMABUF_FORMATS
            .into_iter()
            .map(|code| {
                let modifiers = render_formats
                    .iter()
                    .filter(|format| format.code == code)
                    .map(|format| format.modifier)
                    .collect::<Vec<_>>();
                (code, modifiers)
            })
            .filter(|(_, modifiers)| !modifiers.is_empty())
            .collect();
        let dmabuf_device = EGLDevice::device_for_display(renderer.egl_context().display())
            .ok()
            .and_then(|device| device.try_get_render_node().ok().flatten())
            .map(|node| node.dev_id());

        Self {
            pending: Vec::new(),
            damage: HashMap::new(),
            last_copied: HashMap::new(),
            border: [Id::new(), Id::new(), Id::new(), Id::new()],
            dmabuf_device,
            dmabuf_formats,
            sessions: Vec::new(),
            cursor_sessions: Vec::new(),
            cursor_size: None,
        }
    }

    /// Whether `output` is being captured, or was in the last couple of seconds.
    pub fn is_capturing(&self, output: &Output, now: Instant) -> bool {
        self.pending.iter().any(|pending| pending.output == *output)
            || self
                .last_copied
                .get(&output.name())
                .is_some_and(|when| now.duration_since(*when) < BORDER_LINGER)
    }

    /// The border round an output that's being captured, front to back. It goes on the screen
    /// but not into captures.
    pub fn border_elements(&self, output: &Output, scale: f64, now: Instant) -> Vec<Element> {
        let Some(size) = output_size(output) else {
            return Vec::new();
        };
        if !self.is_capturing(output, now) {
            return Vec::new();
        }
        let width = (f64::from(BORDER_WIDTH) * scale).round().max(1.0) as i32;
        border_rects(size, width)
            .into_iter()
            .zip(&self.border)
            .map(|(rect, id)| {
                SolidColorRenderElement::new(
                    id.clone(),
                    rect,
                    0,
                    Color32F::from(BORDER_COLOR),
                    Kind::Unspecified,
                )
                .into()
            })
            .collect()
    }

    /// Whether any capture of `output` needs the cursor drawn.
    pub fn wants_cursor(&self, output: &Output) -> bool {
        self.pending.iter().any(|pending| {
            pending.output == *output
                && matches!(
                    pending.content,
                    Content::Cursor | Content::Screen { cursor: true, .. }
                )
        }) || self
            .cursor_sessions
            .iter()
            .any(|session| session.output == *output)
    }

    /// Whether there's anything to do for `output` after drawing it.
    pub fn has_work(&self, output: &Output) -> bool {
        self.pending.iter().any(|pending| pending.output == *output)
            || self
                .cursor_sessions
                .iter()
                .any(|session| session.output == *output)
    }

    /// Call before drawing, to let go of captures of outputs that have gone away and to tell
    /// sessions about outputs that have changed size.
    pub fn refresh(&mut self, outputs: &[Output]) {
        let gone = |output: &Output| !outputs.contains(output);
        for pending in self.pending.iter().filter(|pending| gone(&pending.output)) {
            pending.reply.fail(FailureReason::Stopped);
        }
        self.pending.retain(|pending| !gone(&pending.output));

        let mut stopped = Vec::new();
        for session in &mut self.sessions {
            if gone(&session.output) {
                session.session.stopped();
                stopped.push(session.session.id());
            } else if session.kind != ext::Kind::Cursor {
                if let Some(size) = output_buffer_size(&session.output) {
                    if size != session.size {
                        session.size = size;
                        session.send_constraints(self.dmabuf_device, &self.dmabuf_formats);
                    }
                }
            }
        }
        self.sessions
            .retain(|session| !stopped.contains(&session.session.id()));
        self.cursor_sessions
            .retain(|session| !gone(&session.output));
    }

    /// Serves the pending captures of `output`, which has just been drawn from `scene` (leaving
    /// out the border and cursor).
    pub fn serve(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
        scene: &[Element],
        cursor: &CursorShot,
    ) {
        let time = Duration::from(Clock::<Monotonic>::new().now());
        if let Some(image) = &cursor.image {
            self.cursor_size = Some(image.size);
        }
        self.update_cursor_sessions(output, cursor);

        let mut copied = false;
        let pending = std::mem::take(&mut self.pending);
        for request in pending {
            if request.output != *output {
                self.pending.push(request);
                continue;
            }
            match self.copy(renderer, &request, scene, cursor) {
                Outcome::Wait => self.pending.push(request),
                Outcome::Copied(damage, transform) => {
                    request.reply.ready(&damage, transform, time);
                    copied = true;
                }
                Outcome::Failed(reason) => request.reply.fail(reason),
            }
        }
        if copied {
            self.last_copied.insert(output.name(), Instant::now());
        }
    }

    fn copy(
        &mut self,
        renderer: &mut GlesRenderer,
        request: &Pending,
        scene: &[Element],
        cursor: &CursorShot,
    ) -> Outcome {
        let output = &request.output;
        let scale = output.current_scale().fractional_scale();
        let (elements, size, region, transform): (Vec<&Element>, _, _, _) = match request.content {
            Content::Screen {
                region,
                cursor: paint_cursor,
            } => {
                let Some(size) = output_buffer_size(output) else {
                    return Outcome::Failed(FailureReason::Stopped);
                };
                let Some(region) = region.intersection(Rectangle::from_size(size)) else {
                    return Outcome::Failed(FailureReason::BufferConstraints);
                };
                let elements = if paint_cursor {
                    cursor.at_pointer.iter().chain(scene).collect()
                } else {
                    scene.iter().collect()
                };
                (elements, size, region, output.current_transform())
            }
            Content::Cursor => {
                // The session is paused while the cursor is elsewhere.
                let Some(image) = cursor.image.as_ref().filter(|_| cursor.position.is_some())
                else {
                    return Outcome::Wait;
                };
                let region = Rectangle::from_size(image.size);
                let elements = image.elements.iter().collect();
                (elements, image.size, region, Transform::Normal)
            }
        };
        if buffer_size(&request.buffer) != Some(region.size) {
            return Outcome::Failed(FailureReason::BufferConstraints);
        }

        // A capture whose client has let go of the session or manager still gets copied, but
        // there's no later capture to remember its damage for.
        let mut orphan;
        let state = if request.owner.is_alive() {
            self.damage
                .entry(request.key.clone())
                .or_insert_with(|| DamageState::new(size, scale, transform))
        } else {
            orphan = DamageState::new(size, scale, transform);
            &mut orphan
        };
        if state.size != size || state.scale != scale || state.transform != transform {
            *state = DamageState::new(size, scale, transform);
        }

        // The screen is opaque, but the cursor image is see-through round the cursor.
        let background = match request.content {
            Content::Screen { .. } => BACKGROUND,
            Content::Cursor => [0.0; 4],
        };
        let damage = match state.render(renderer, &elements, background) {
            Ok(damage) => damage,
            Err(error) => {
                tracing::warn!(%error, "failed to render a capture");
                state.texture = None;
                return Outcome::Failed(FailureReason::Unknown);
            }
        };
        let damage = clip_damage(&damage, region);
        if damage.is_empty() && request.wait_for_damage {
            return Outcome::Wait;
        }

        let texture = state.texture.as_ref().expect("rendering made the texture");
        if let Err(error) = copy_into(renderer, texture, region, &request.buffer) {
            tracing::warn!(%error, "failed to copy a capture into the client's buffer");
            // What the client has is unknown now, so the next capture starts afresh.
            state.texture = None;
            return Outcome::Failed(FailureReason::Unknown);
        }
        Outcome::Copied(damage, transform)
    }

    fn queue(&mut self, pending: Pending) {
        self.pending.push(pending);
    }

    /// Drops a frame object's capture, when the client destroys it before it's served.
    fn forget_frame(&mut self, frame: &ObjectId) {
        self.pending.retain(|pending| pending.reply.id() != *frame);
    }

    /// Drops the damage kept for a screencopy manager or ext session that's been destroyed.
    fn forget_owner(&mut self, owner: &ObjectId) {
        self.damage.retain(|key, _| match key {
            DamageKey::Screencopy(manager, _) => manager != owner,
            DamageKey::Ext(session) => session != owner,
        });
    }

    /// Whether `buffer` is one captures of `size` can go into, and if not, why not.
    fn check_buffer(&self, buffer: &WlBuffer, size: Size<i32, Physical>) -> Result<(), String> {
        if let Ok(dmabuf) = get_dmabuf(buffer) {
            let format = dmabuf.format().code;
            if !self.dmabuf_formats.iter().any(|(code, _)| *code == format) {
                return Err(format!("dmabuf format {format:?} isn't supported"));
            }
            let found = dmabuf.size();
            if (found.w, found.h) != (size.w, size.h) {
                return Err(format!(
                    "the dmabuf is {}x{}, not {}x{}",
                    found.w, found.h, size.w, size.h
                ));
            }
            return Ok(());
        }

        let checked = with_buffer_contents(buffer, |_, len, data| {
            if !SHM_FORMATS.contains(&data.format) {
                return Err(format!("shm format {:?} isn't supported", data.format));
            }
            if (data.width, data.height) != (size.w, size.h) {
                return Err(format!(
                    "the buffer is {}x{}, not {}x{}",
                    data.width, data.height, size.w, size.h
                ));
            }
            if data.stride < size.w * 4 {
                return Err(format!("stride {} is too small", data.stride));
            }
            let end = data.offset as usize + data.stride as usize * data.height as usize;
            if end > len {
                return Err("the buffer runs past the end of its pool".into());
            }
            Ok(())
        });
        checked.map_err(|_| "the buffer is neither shm nor dmabuf".to_string())?
    }

    /// The dmabuf format to offer screencopy clients, which only get one.
    fn screencopy_dmabuf_format(&self) -> Option<Fourcc> {
        self.dmabuf_formats.first().map(|(code, _)| *code)
    }

    /// Tells cursor sessions on `output` where the cursor is, and cursor capture sessions what
    /// size of buffer the cursor image needs now.
    fn update_cursor_sessions(&mut self, output: &Output, cursor: &CursorShot) {
        let position = cursor.position.filter(|_| cursor.image.is_some());
        for session in self
            .cursor_sessions
            .iter_mut()
            .filter(|session| session.output == *output)
        {
            session.update(position, cursor.image.as_ref().map(|image| image.hotspot));
        }

        let Some(image) = &cursor.image else {
            return;
        };
        for session in self
            .sessions
            .iter_mut()
            .filter(|session| session.kind == ext::Kind::Cursor && session.output == *output)
        {
            if session.size != image.size {
                session.size = image.size;
                session.send_constraints(self.dmabuf_device, &self.dmabuf_formats);
            }
        }
    }
}

enum Outcome {
    /// Nothing has changed since the client's last capture, so it waits for something to.
    Wait,
    /// Copied, with what changed since the client's last capture and the transform the buffer
    /// needs.
    Copied(Vec<Rectangle<i32, Physical>>, Transform),
    Failed(FailureReason),
}

/// The size of `output` the way round the screen is.
fn output_size(output: &Output) -> Option<Size<i32, Physical>> {
    let mode = output.current_mode()?;
    Some(output.current_transform().transform_size(mode.size))
}

/// The size of `output`'s buffer, which is the size of a capture of all of it.
fn output_buffer_size(output: &Output) -> Option<Size<i32, Physical>> {
    output.current_mode().map(|mode| mode.size)
}

/// Turns `rect`, the way round the screen is, into a buffer of `size` with `transform`.
fn to_buffer(
    rect: Rectangle<i32, Physical>,
    size: Size<i32, Physical>,
    transform: Transform,
) -> Rectangle<i32, Physical> {
    let render = transform.invert();
    render.transform_rect_in(rect, &render.transform_size(size))
}

fn buffer_size(buffer: &WlBuffer) -> Option<Size<i32, Physical>> {
    if let Ok(dmabuf) = get_dmabuf(buffer) {
        let size = dmabuf.size();
        return Some((size.w, size.h).into());
    }
    with_buffer_contents(buffer, |_, _, data| (data.width, data.height).into()).ok()
}

/// Takes the damage, in output pixels, that falls inside `region`, relative to the region.
fn clip_damage(
    damage: &[Rectangle<i32, Physical>],
    region: Rectangle<i32, Physical>,
) -> Vec<Rectangle<i32, Physical>> {
    damage
        .iter()
        .filter_map(|rect| rect.intersection(region))
        .map(|rect| Rectangle::new(rect.loc - region.loc, rect.size))
        .collect()
}

/// The four sides of a border `width` thick round the inside of `size`.
fn border_rects(size: Size<i32, Physical>, width: i32) -> [Rectangle<i32, Physical>; 4] {
    let side_height = (size.h - 2 * width).max(0);
    [
        Rectangle::new((0, 0).into(), (size.w, width).into()),
        Rectangle::new((0, size.h - width).into(), (size.w, width).into()),
        Rectangle::new((0, width).into(), (width, side_height).into()),
        Rectangle::new((size.w - width, width).into(), (width, side_height).into()),
    ]
}

/// Copies `region` of `texture` into the client's buffer.
fn copy_into(
    renderer: &mut GlesRenderer,
    texture: &GlesTexture,
    region: Rectangle<i32, Physical>,
    buffer: &WlBuffer,
) -> Result<(), Box<dyn Error>> {
    if let Ok(dmabuf) = get_dmabuf(buffer) {
        let mut dmabuf = dmabuf.clone();
        let mut target = renderer.bind(&mut dmabuf)?;
        let dst = Rectangle::from_size(region.size);
        let mut frame = renderer.render(&mut target, region.size, Transform::Normal)?;
        let src: Rectangle<f64, Buffer> = Rectangle::new(
            (f64::from(region.loc.x), f64::from(region.loc.y)).into(),
            (f64::from(region.size.w), f64::from(region.size.h)).into(),
        );
        Frame::render_texture_from_to(
            &mut frame,
            texture,
            src,
            dst,
            &[dst],
            // Opaque, so it's a straight copy rather than blended over what was there.
            &[dst],
            Transform::Normal,
            1.0,
        )?;
        let sync = frame.finish()?;
        // The client reads the buffer as soon as it hears the copy is done.
        sync.wait()?;
        return Ok(());
    }

    let region_in_buffer: Rectangle<i32, Buffer> = Rectangle::new(
        (region.loc.x, region.loc.y).into(),
        (region.size.w, region.size.h).into(),
    );
    let mut texture = texture.clone();
    let target = renderer.bind(&mut texture)?;
    // Reading back as BGRA is an extension, so RGBA with the bytes swapped is the fallback.
    let (mapping, swap) =
        match renderer.copy_framebuffer(&target, region_in_buffer, Fourcc::Xrgb8888) {
            Ok(mapping) => (mapping, false),
            Err(_) => (
                renderer.copy_framebuffer(&target, region_in_buffer, Fourcc::Xbgr8888)?,
                true,
            ),
        };
    drop(target);
    let pixels = renderer.map_texture(&mapping)?;
    let row = region.size.w as usize * 4;

    with_buffer_contents_mut(buffer, |ptr, len, data| {
        // Safety: the pool is `len` bytes long, and nothing else touches it during the copy.
        let pool = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
        copy_rows(
            pixels,
            row,
            &mut pool[data.offset as usize..],
            data.stride as usize,
            region.size.h as usize,
            swap,
        );
    })?;
    Ok(())
}

/// Copies `rows` tightly packed rows of `row` bytes from `from` into `to`, `stride` bytes
/// apart, swapping red and blue if `swap` is set.
fn copy_rows(from: &[u8], row: usize, to: &mut [u8], stride: usize, rows: usize, swap: bool) {
    for (source, destination) in from.chunks_exact(row).zip(to.chunks_mut(stride)).take(rows) {
        let destination = &mut destination[..row];
        destination.copy_from_slice(source);
        if swap {
            for pixel in destination.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
        }
    }
}

/// Turns a capture region in logical coordinates into the output's buffer pixels, clipped to
/// the output, or `None` if nothing is left of it.
fn region_in_output(
    output: &Output,
    region: Option<Rectangle<i32, Logical>>,
) -> Option<Rectangle<i32, Physical>> {
    let size = output_buffer_size(output)?;
    let Some(region) = region else {
        return Some(Rectangle::from_size(size));
    };
    let upright = output_size(output)?;
    let scale = output.current_scale().fractional_scale();
    let region = region
        .to_f64()
        .to_physical(scale)
        .to_i32_round()
        .intersection(Rectangle::from_size(upright))
        .filter(|region| !region.is_empty())?;
    Some(to_buffer(region, size, output.current_transform()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_is_clipped_to_the_region_and_made_relative_to_it() {
        let region = Rectangle::new((100, 100).into(), (200, 200).into());
        let damage = [
            Rectangle::new((0, 0).into(), (50, 50).into()),
            Rectangle::new((250, 150).into(), (100, 20).into()),
        ];
        assert_eq!(
            clip_damage(&damage, region),
            vec![Rectangle::new((150, 50).into(), (50, 20).into())]
        );
    }

    #[test]
    fn the_border_covers_each_edge_once() {
        let rects = border_rects((100, 50).into(), 3);
        let area: i32 = rects.iter().map(|rect| rect.size.w * rect.size.h).sum();
        assert_eq!(area, 100 * 50 - 94 * 44);
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                assert!(!a.overlaps(*b), "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn a_flipped_output_puts_the_top_of_the_screen_at_the_bottom_of_the_buffer() {
        let size = (100, 50).into();
        let top_strip = Rectangle::new((0, 0).into(), (100, 10).into());
        assert_eq!(
            to_buffer(top_strip, size, Transform::Flipped180),
            Rectangle::new((0, 40).into(), (100, 10).into())
        );
        assert_eq!(to_buffer(top_strip, size, Transform::Normal), top_strip);
    }

    #[test]
    fn a_rotated_output_turns_rects_into_its_buffer() {
        // A 50x100 buffer shown turned a quarter, as 100x50 on screen.
        let size = (50, 100).into();
        let rect = Rectangle::new((0, 0).into(), (100, 10).into());
        let turned = to_buffer(rect, size, Transform::_90);
        assert_eq!(turned.size, (10, 100).into());
        assert!(Rectangle::from_size(size).contains_rect(turned));
    }

    #[test]
    fn rows_land_a_stride_apart() {
        let from = [1, 2, 3, 4, 5, 6, 7, 8];
        let mut to = [0; 12];
        copy_rows(&from, 4, &mut to, 6, 2, false);
        assert_eq!(to, [1, 2, 3, 4, 0, 0, 5, 6, 7, 8, 0, 0]);
    }

    #[test]
    fn swapped_rows_trade_red_and_blue() {
        let from = [1, 2, 3, 4];
        let mut to = [0; 4];
        copy_rows(&from, 4, &mut to, 4, 1, true);
        assert_eq!(to, [3, 2, 1, 4]);
    }
}
