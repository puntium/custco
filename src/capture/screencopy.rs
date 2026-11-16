//! wlr-screencopy, which grim, wf-recorder, Quickshell and xdg-desktop-portal-wlr use.

use std::sync::atomic::{AtomicBool, Ordering};

use smithay::{
    output::Output,
    reexports::wayland_server::{
        backend::ClientId, protocol::wl_shm, Client, DataInit, Dispatch, DisplayHandle,
        GlobalDispatch, New, Resource,
    },
    utils::{Logical, Physical, Rectangle},
};
use wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
};

use super::{region_in_output, Content, DamageKey, Owner, Pending, Reply, Target};
use crate::state::State;

const VERSION: u32 = 3;

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<State, ZwlrScreencopyManagerV1, ()>(VERSION, ());
}

/// What a frame object is to capture.
pub struct ScreencopyFrameData {
    manager: ZwlrScreencopyManagerV1,
    /// Nothing, if there was nothing to capture: the output is gone, or the region is off it.
    target: Option<(Output, Rectangle<i32, Physical>)>,
    cursor: bool,
    used: AtomicBool,
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for State {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let (frame, overlay_cursor, output, region) = match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => (frame, overlay_cursor, output, None),
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => (
                frame,
                overlay_cursor,
                output,
                Some(Rectangle::<i32, Logical>::new(
                    (x, y).into(),
                    (width, height).into(),
                )),
            ),
            zwlr_screencopy_manager_v1::Request::Destroy => return,
            _ => unreachable!("screencopy has no other requests"),
        };

        let target = state
            .lit_output(&output)
            .and_then(|output| region_in_output(&output, region).map(|region| (output, region)));
        let frame = data_init.init(
            frame,
            ScreencopyFrameData {
                manager: manager.clone(),
                target: target.clone(),
                cursor: overlay_cursor != 0,
                used: AtomicBool::new(false),
            },
        );
        let Some((_, region)) = target else {
            frame.failed();
            return;
        };

        let (width, height) = (region.size.w as u32, region.size.h as u32);
        frame.buffer(wl_shm::Format::Xrgb8888, width, height, width * 4);
        if frame.version() >= 3 {
            if let Some(format) = state.capture.screencopy_dmabuf_format() {
                frame.linux_dmabuf(format as u32, width, height);
            }
            frame.buffer_done();
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        manager: &ZwlrScreencopyManagerV1,
        _data: &(),
    ) {
        state.capture.forget_owner(&manager.id());
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ScreencopyFrameData> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        data: &ScreencopyFrameData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let (buffer, with_damage) = match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => (buffer, false),
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => (buffer, true),
            zwlr_screencopy_frame_v1::Request::Destroy => return,
            _ => unreachable!("screencopy frames have no other requests"),
        };

        if data.used.swap(true, Ordering::SeqCst) {
            frame.post_error(
                zwlr_screencopy_frame_v1::Error::AlreadyUsed,
                "this frame has already been copied",
            );
            return;
        }
        // A frame with nothing to capture was sent failed as soon as it was made.
        let Some((output, region)) = &data.target else {
            return;
        };
        if let Err(problem) = state.capture.check_buffer(&buffer, region.size) {
            frame.post_error(zwlr_screencopy_frame_v1::Error::InvalidBuffer, problem);
            return;
        }

        state.capture.queue(Pending {
            target: Target::Output(output.clone()),
            content: Content::Scene {
                region: Some(*region),
                cursor: data.cursor,
            },
            buffer,
            wait_for_damage: with_damage,
            key: DamageKey::Screencopy(data.manager.id(), output.name()),
            owner: Owner::Screencopy(data.manager.clone()),
            reply: Reply::Screencopy {
                frame: frame.clone(),
                with_damage,
            },
        });
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        frame: &ZwlrScreencopyFrameV1,
        _data: &ScreencopyFrameData,
    ) {
        state.capture.forget_frame(&frame.id());
    }
}
