use smithay::{
    desktop::Window,
    input::pointer::{
        AxisFrame, ButtonEvent, Focus, GestureHoldBeginEvent, GestureHoldEndEvent,
        GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
        GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    },
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Point, Serial},
};

use crate::{
    fullscreen,
    resize::Resize,
    squeeze::Squeeze,
    state::{State, WindowPart},
};

/// The left mouse button, from linux/input-event-codes.h.
pub const BTN_LEFT: u32 = 0x110;

enum Drag {
    Move(Squeeze),
    Resize(Resize),
}

pub struct WindowGrab {
    start_data: GrabStartData<State>,
    window: Window,
    drag: Drag,
}

impl State {
    /// Starts the drag that a press on `part` of a window's frame calls for.
    pub fn start_frame_drag(
        &mut self,
        window: Window,
        part: WindowPart,
        button: u32,
        serial: Serial,
    ) {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let start_data = GrabStartData {
            focus: None,
            button,
            location: pointer.current_location(),
        };
        match part {
            WindowPart::Surface(_) | WindowPart::CloseButton | WindowPart::Backdrop => {}
            WindowPart::Titlebar => self.start_move(window, start_data, serial),
            WindowPart::ResizeHandle(edge) => self.start_resize(window, edge, start_data, serial),
        }
    }

    pub fn start_move(&mut self, window: Window, start_data: GrabStartData<State>, serial: Serial) {
        let Some(squeeze) = self.begin_squeeze(&window) else {
            return;
        };
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let grab = WindowGrab {
            start_data,
            window,
            drag: Drag::Move(squeeze),
        };
        pointer.set_grab(self, grab, serial, Focus::Clear);
    }

    pub fn start_resize(
        &mut self,
        window: Window,
        edge: ResizeEdge,
        start_data: GrabStartData<State>,
        serial: Serial,
    ) {
        let Some(resize) = self.begin_resize(&window, edge) else {
            return;
        };
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let grab = WindowGrab {
            start_data,
            window,
            drag: Drag::Resize(resize),
        };
        pointer.set_grab(self, grab, serial, Focus::Clear);
    }
}

impl PointerGrab<State> for WindowGrab {
    fn motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // No client has pointer focus during a drag.
        handle.motion(data, None, event);

        // A window that went fullscreen mid-drag stays put.
        if fullscreen::is_fullscreen(&self.window) {
            return;
        }
        // Wherever the drag leaves the window is its new unsnapped place.
        data.forget_snap(&self.window);

        let delta = event.location - self.start_data.location;
        match &self.drag {
            Drag::Move(squeeze) => {
                let area = data.usable_area_at(event.location);
                data.squeeze_move(&self.window, squeeze, delta, area, true);
            }
            Drag::Resize(resize) => resize.update(&self.window, delta),
        }
    }

    fn relative_motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if !handle.current_pressed().contains(&self.start_data.button) {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        details: AxisFrame,
    ) {
        handle.axis(data, details);
    }

    fn frame(&mut self, data: &mut State, handle: &mut PointerInnerHandle<'_, State>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event);
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event);
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event);
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event);
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event);
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event);
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event);
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &GrabStartData<State> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut State) {
        match self.drag {
            Drag::Resize(_) => data.finish_resize(&self.window),
            Drag::Move(_) => data.end_squeeze(&self.window),
        }
    }
}
