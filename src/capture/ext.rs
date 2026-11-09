//! ext-image-copy-capture, the newer standard that replaces screencopy. A source is a whole
//! output, made with ext-output-image-capture-source, or a single window, made with
//! ext-foreign-toplevel-image-capture-source from the window's handle in the window list
//! (`crate::toplevels`). A session stays open across frames, and there's a separate cursor
//! session for clients that draw the cursor themselves.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

use smithay::{
    backend::allocator::{Fourcc, Modifier},
    desktop::{Space, Window},
    output::Output,
    reexports::wayland_server::{
        backend::ClientId, protocol::wl_buffer::WlBuffer, Client, DataInit, Dispatch,
        DisplayHandle, GlobalDispatch, New, Resource, WEnum,
    },
    utils::{Physical, Point, Size},
    wayland::foreign_toplevel_list::ForeignToplevelHandle,
};
use wayland_protocols::ext::{
    image_capture_source::v1::server::{
        ext_foreign_toplevel_image_capture_source_manager_v1::{
            self, ExtForeignToplevelImageCaptureSourceManagerV1,
        },
        ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
        ext_output_image_capture_source_manager_v1::{self, ExtOutputImageCaptureSourceManagerV1},
    },
    image_copy_capture::v1::server::{
        ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
        ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1, FailureReason},
        ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1, Options},
        ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
    },
};

use super::{Capture, Content, DamageKey, Owner, Pending, Reply, Target, SHM_FORMATS};
use crate::state::State;

/// The cursor size to tell a cursor session before the cursor has been drawn at all.
const CURSOR_SIZE_BEFORE_DRAWN: i32 = 64;

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<State, ExtOutputImageCaptureSourceManagerV1, ()>(1, ());
    dh.create_global::<State, ExtForeignToplevelImageCaptureSourceManagerV1, ()>(1, ());
    dh.create_global::<State, ExtImageCopyCaptureManagerV1, ()>(1, ());
}

/// What a source captures, or nothing if it had already gone.
pub struct SourceData(Option<Target>);

/// The frame a session has now, which is at most one.
#[derive(Default)]
pub struct SessionData {
    frame: Mutex<Option<ExtImageCopyCaptureFrameV1>>,
}

pub struct ExtFrameData {
    session: ExtImageCopyCaptureSessionV1,
    buffer: Mutex<Option<WlBuffer>>,
    captured: AtomicBool,
}

pub struct CursorSessionData {
    target: Option<Target>,
    has_session: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// What's on the target, with the cursor painted in or not.
    Scene { cursor: bool },
    /// The cursor image on its own.
    Cursor,
}

/// A capture session, as custco keeps track of it.
pub struct Session {
    pub session: ExtImageCopyCaptureSessionV1,
    pub target: Target,
    pub kind: Kind,
    /// The buffer size the client was last told.
    pub size: Size<i32, Physical>,
}

impl Session {
    pub fn send_constraints(
        &self,
        device: Option<u64>,
        dmabuf_formats: &[(Fourcc, Vec<Modifier>)],
    ) {
        self.session
            .buffer_size(self.size.w as u32, self.size.h as u32);
        for format in SHM_FORMATS {
            self.session.shm_format(format);
        }
        if let Some(device) = device.filter(|_| !dmabuf_formats.is_empty()) {
            self.session.dmabuf_device(device.to_ne_bytes().to_vec());
            for (code, modifiers) in dmabuf_formats {
                let modifiers = modifiers
                    .iter()
                    .flat_map(|modifier| u64::from(*modifier).to_ne_bytes())
                    .collect();
                self.session.dmabuf_format(*code as u32, modifiers);
            }
        }
        self.session.done();
    }
}

/// A cursor session, which says where the cursor is on the target.
pub struct CursorSession {
    session: ExtImageCopyCaptureCursorSessionV1,
    pub target: Target,
    /// Whether the client has been told the cursor is on the target.
    entered: bool,
    position: Option<Point<i32, Physical>>,
    hotspot: Option<Point<i32, Physical>>,
}

impl CursorSession {
    /// `position` is the hotspot's place on the target, if the cursor is on it.
    pub fn update(
        &mut self,
        position: Option<Point<i32, Physical>>,
        hotspot: Option<Point<i32, Physical>>,
    ) {
        let Some(position) = position else {
            if self.entered {
                self.session.leave();
                self.entered = false;
                self.position = None;
                self.hotspot = None;
            }
            return;
        };
        if !self.entered {
            self.session.enter();
            self.entered = true;
        }
        if self.position != Some(position) {
            self.session.position(position.x, position.y);
            self.position = Some(position);
        }
        if let Some(hotspot) = hotspot.filter(|hotspot| self.hotspot != Some(*hotspot)) {
            self.session.hotspot(hotspot.x, hotspot.y);
            self.hotspot = Some(hotspot);
        }
    }
}

impl Capture {
    fn add_session(
        &mut self,
        space: &Space<Window>,
        session: ExtImageCopyCaptureSessionV1,
        target: Target,
        kind: Kind,
    ) {
        let size = match kind {
            Kind::Scene { .. } => target.buffer_size(space),
            Kind::Cursor => Some(self.cursor_size.unwrap_or(Size::from((
                CURSOR_SIZE_BEFORE_DRAWN,
                CURSOR_SIZE_BEFORE_DRAWN,
            )))),
        };
        let Some(size) = size else {
            session.stopped();
            return;
        };
        let session = Session {
            session,
            target,
            kind,
            size,
        };
        session.send_constraints(self.dmabuf_device, &self.dmabuf_formats);
        self.sessions.push(session);
    }

    fn remove_session(&mut self, session: &ExtImageCopyCaptureSessionV1) {
        self.sessions.retain(|kept| kept.session != *session);
        self.forget_owner(&session.id());
    }

    fn capture(
        &mut self,
        frame: &ExtImageCopyCaptureFrameV1,
        data: &ExtFrameData,
        buffer: WlBuffer,
    ) {
        let Some(session) = self
            .sessions
            .iter()
            .find(|session| session.session == data.session)
        else {
            frame.failed(FailureReason::Stopped);
            return;
        };
        if self.check_buffer(&buffer, session.size).is_err() {
            frame.failed(FailureReason::BufferConstraints);
            return;
        }

        let content = match session.kind {
            // If the target changes size before the capture is served, the buffer no longer
            // fits all of it and the capture fails, for the client to try again with one that
            // does.
            Kind::Scene { cursor } => Content::Scene {
                region: None,
                cursor,
            },
            Kind::Cursor => Content::Cursor,
        };
        let pending = Pending {
            target: session.target.clone(),
            content,
            buffer,
            // A new session's first capture always has damage, because there's nothing
            // to compare it with, so this never holds that one up.
            wait_for_damage: true,
            key: DamageKey::Ext(session.session.id()),
            owner: Owner::Ext(session.session.clone()),
            reply: Reply::Ext(frame.clone()),
        };
        self.queue(pending);
    }
}

impl GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, ()> for State {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtOutputImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _manager: &ExtOutputImageCaptureSourceManagerV1,
        request: ext_output_image_capture_source_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_output_image_capture_source_manager_v1::Request::CreateSource {
                source,
                output,
            } => {
                let target = Output::from_resource(&output).map(Target::Output);
                data_init.init(source, SourceData(target));
            }
            ext_output_image_capture_source_manager_v1::Request::Destroy => {}
            _ => unreachable!("the output source manager has no other requests"),
        }
    }
}

impl GlobalDispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for State {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtForeignToplevelImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        _manager: &ExtForeignToplevelImageCaptureSourceManagerV1,
        request: ext_foreign_toplevel_image_capture_source_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_foreign_toplevel_image_capture_source_manager_v1::Request::CreateSource {
                source,
                toplevel_handle,
            } => {
                // A handle outlives its window, so there may be no window to find.
                let target = ForeignToplevelHandle::from_resource(&toplevel_handle)
                    .and_then(|handle| state.window_for_handle(&handle))
                    .map(Target::Window);
                data_init.init(source, SourceData(target));
            }
            ext_foreign_toplevel_image_capture_source_manager_v1::Request::Destroy => {}
            _ => unreachable!("the window source manager has no other requests"),
        }
    }
}

impl Dispatch<ExtImageCaptureSourceV1, SourceData> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _source: &ExtImageCaptureSourceV1,
        request: ext_image_capture_source_v1::Request,
        _data: &SourceData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_capture_source_v1::Request::Destroy => {}
            _ => unreachable!("sources have no other requests"),
        }
    }
}

impl GlobalDispatch<ExtImageCopyCaptureManagerV1, ()> for State {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtImageCopyCaptureManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ExtImageCopyCaptureManagerV1,
        request: ext_image_copy_capture_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_manager_v1::Request::CreateSession {
                session,
                source,
                options,
            } => {
                let options = match options {
                    WEnum::Value(options) => options,
                    WEnum::Unknown(bits) => {
                        manager.post_error(
                            ext_image_copy_capture_manager_v1::Error::InvalidOption,
                            format!("unknown options {bits:#x}"),
                        );
                        return;
                    }
                };
                let session = data_init.init(session, SessionData::default());
                let target = source.data::<SourceData>().and_then(|data| data.0.clone());
                match target {
                    Some(target) => {
                        let kind = Kind::Scene {
                            cursor: options.contains(Options::PaintCursors),
                        };
                        state
                            .capture
                            .add_session(&state.space, session, target, kind);
                    }
                    None => session.stopped(),
                }
            }
            ext_image_copy_capture_manager_v1::Request::CreatePointerCursorSession {
                session,
                source,
                pointer: _,
            } => {
                let target = source.data::<SourceData>().and_then(|data| data.0.clone());
                let session = data_init.init(
                    session,
                    CursorSessionData {
                        target: target.clone(),
                        has_session: AtomicBool::new(false),
                    },
                );
                if let Some(target) = target {
                    state.capture.cursor_sessions.push(CursorSession {
                        session,
                        target,
                        entered: false,
                        position: None,
                        hotspot: None,
                    });
                }
            }
            ext_image_copy_capture_manager_v1::Request::Destroy => {}
            _ => unreachable!("the capture manager has no other requests"),
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, CursorSessionData> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        cursor_session: &ExtImageCopyCaptureCursorSessionV1,
        request: ext_image_copy_capture_cursor_session_v1::Request,
        data: &CursorSessionData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_cursor_session_v1::Request::GetCaptureSession { session } => {
                if data.has_session.swap(true, Ordering::SeqCst) {
                    cursor_session.post_error(
                        ext_image_copy_capture_cursor_session_v1::Error::DuplicateSession,
                        "this cursor session already has a capture session",
                    );
                    return;
                }
                let session = data_init.init(session, SessionData::default());
                match &data.target {
                    Some(target) => state.capture.add_session(
                        &state.space,
                        session,
                        target.clone(),
                        Kind::Cursor,
                    ),
                    None => session.stopped(),
                }
            }
            ext_image_copy_capture_cursor_session_v1::Request::Destroy => {}
            _ => unreachable!("cursor sessions have no other requests"),
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        cursor_session: &ExtImageCopyCaptureCursorSessionV1,
        _data: &CursorSessionData,
    ) {
        state
            .capture
            .cursor_sessions
            .retain(|kept| kept.session != *cursor_session);
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, SessionData> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        session: &ExtImageCopyCaptureSessionV1,
        request: ext_image_copy_capture_session_v1::Request,
        data: &SessionData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_session_v1::Request::CreateFrame { frame } => {
                // The protocol gives a session one frame at a time, and makes asking for another
                // before destroying the last an error. xdg-desktop-portal-wlr does it anyway:
                // when its PipeWire stream pauses and starts again while a capture is waiting,
                // it asks for a new frame and forgets the old one without ever destroying it. An
                // error would end its connection, and every screen share with it, so the old
                // frame's capture is dropped instead. It's dropped without a word, because
                // xdg-desktop-portal-wlr would take an event on the old frame for one on the new.
                let mut current = data.frame.lock().unwrap();
                if let Some(abandoned) = current.take() {
                    state.capture.forget_frame(&abandoned.id());
                }
                let frame = data_init.init(
                    frame,
                    ExtFrameData {
                        session: session.clone(),
                        buffer: Mutex::new(None),
                        captured: AtomicBool::new(false),
                    },
                );
                *current = Some(frame);
            }
            ext_image_copy_capture_session_v1::Request::Destroy => {}
            _ => unreachable!("sessions have no other requests"),
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        session: &ExtImageCopyCaptureSessionV1,
        _data: &SessionData,
    ) {
        state.capture.remove_session(session);
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ExtFrameData> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        frame: &ExtImageCopyCaptureFrameV1,
        request: ext_image_copy_capture_frame_v1::Request,
        data: &ExtFrameData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let already_captured = || {
            frame.post_error(
                ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                "this frame has already been captured",
            );
        };
        match request {
            ext_image_copy_capture_frame_v1::Request::AttachBuffer { buffer } => {
                if data.captured.load(Ordering::SeqCst) {
                    return already_captured();
                }
                *data.buffer.lock().unwrap() = Some(buffer);
            }
            ext_image_copy_capture_frame_v1::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if data.captured.load(Ordering::SeqCst) {
                    return already_captured();
                }
                // Every capture copies the whole buffer, so the client's damage only needs
                // checking.
                if x < 0 || y < 0 || width <= 0 || height <= 0 {
                    frame.post_error(
                        ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage,
                        "buffer damage must be inside the buffer and not empty",
                    );
                }
            }
            ext_image_copy_capture_frame_v1::Request::Capture => {
                if data.captured.swap(true, Ordering::SeqCst) {
                    return already_captured();
                }
                let Some(buffer) = data.buffer.lock().unwrap().clone() else {
                    frame.post_error(
                        ext_image_copy_capture_frame_v1::Error::NoBuffer,
                        "capture was sent without a buffer attached",
                    );
                    return;
                };
                state.capture.capture(frame, data, buffer);
            }
            ext_image_copy_capture_frame_v1::Request::Destroy => {}
            _ => unreachable!("frames have no other requests"),
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        frame: &ExtImageCopyCaptureFrameV1,
        _data: &ExtFrameData,
    ) {
        state.capture.forget_frame(&frame.id());
    }
}
