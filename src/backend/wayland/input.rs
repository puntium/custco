//! Input from the host's seat, handed to custco as Smithay input events.

use std::path::PathBuf;

use smithay::{
    backend::input::{
        self, AbsolutePositionEvent, Axis, AxisRelativeDirection, AxisSource, ButtonState,
        DeviceCapability, Event, GestureBeginEvent, GestureEndEvent, GesturePinchUpdateEvent,
        GestureSwipeUpdateEvent, InputBackend, InputEvent, KeyState, KeyboardKeyEvent, Keycode,
        PointerAxisEvent, PointerButtonEvent, PointerMotionAbsoluteEvent, UnusedEvent,
    },
    input::pointer::{CursorIcon, CursorImageStatus},
};
use wayland_client::{
    delegate_noop,
    globals::GlobalList,
    protocol::{
        wl_compositor::WlCompositor,
        wl_keyboard::{self, WlKeyboard},
        wl_pointer::{self, WlPointer},
        wl_seat::{self, WlSeat},
        wl_shm::WlShm,
        wl_surface::WlSurface,
    },
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
};
use wayland_cursor::CursorTheme;
use wayland_protocols::wp::{
    cursor_shape::v1::client::{
        wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
        wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
    },
    pointer_gestures::zv1::client::{
        zwp_pointer_gesture_hold_v1::{self, ZwpPointerGestureHoldV1},
        zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
        zwp_pointer_gesture_swipe_v1::{self, ZwpPointerGestureSwipeV1},
        zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
    },
};

use super::nested;
use crate::{state::State, ui::cursor::Look};

/// The `wl_seat` version to ask for. 9 is the first whose pointers say which way scrolling
/// goes. 10 would have the host repeat keys, which custco's clients do for themselves.
pub const SEAT_VERSION: u32 = 9;
/// The first `wl_pointer` version that groups its events into frames.
const POINTER_FRAME_VERSION: u32 = 5;
/// The first `wl_pointer` version with high-resolution wheel scrolling.
const VALUE120_VERSION: u32 = 8;

/// The host's seat, and what custco keeps track of between its events.
pub struct Seat {
    _seat: Option<WlSeat>,
    pointer: Option<Pointer>,
    keyboard: Option<WlKeyboard>,
    /// The keys custco has been told are down, which it's told are up again if the window loses
    /// the keyboard first.
    pressed: Vec<u32>,
    /// The time of the host's latest keyboard event, in milliseconds.
    key_time: u32,

    cursor_shapes: Option<WpCursorShapeManagerV1>,
    gestures: Option<ZwpPointerGesturesV1>,
    /// For drawing cursors from the cursor theme, when the host can't draw them by name.
    cursor_surface: WlSurface,
    shm: Option<WlShm>,
    /// The cursor themes to look in, in turn, and the look and scale they were loaded for.
    themes: Option<(Vec<CursorTheme>, Look, i32)>,
    /// Which way the host's scrolling goes relative to the fingers, horizontal then vertical,
    /// as of its latest word. `None` until the host has said, which it never does before
    /// `wl_seat` version 9.
    scroll_direction: [Option<AxisRelativeDirection>; 2],
}

struct Pointer {
    pointer: WlPointer,
    /// The serial of the latest enter, which setting the cursor needs.
    enter_serial: Option<u32>,
    /// The cursor shown on the host, and the scale it's drawn at.
    shown: Option<(Cursor, i32)>,
    cursor_shape: Option<WpCursorShapeDeviceV1>,
    frame: AxisFrame,
    swipe: Option<ZwpPointerGestureSwipeV1>,
    pinch: Option<ZwpPointerGesturePinchV1>,
    hold: Option<ZwpPointerGestureHoldV1>,
}

/// What custco wants the host to show as the cursor over its window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cursor {
    Named(CursorIcon),
    Hidden,
}

/// The scrolling in a pointer frame so far, horizontal then vertical.
#[derive(Default)]
struct AxisFrame {
    time: u32,
    source: Option<AxisSource>,
    amount: [Option<f64>; 2],
    v120: [Option<f64>; 2],
}

impl AxisFrame {
    fn is_empty(&self) -> bool {
        self.amount == [None; 2] && self.v120 == [None; 2]
    }
}

impl Seat {
    pub fn new(
        globals: &GlobalList,
        qh: &QueueHandle<State>,
        compositor: &WlCompositor,
        seat: Option<WlSeat>,
    ) -> Self {
        let cursor_shapes = globals.bind(qh, 1..=2, ()).ok();
        let shm = globals.bind(qh, 1..=1, ()).ok();
        if cursor_shapes.is_none() {
            tracing::info!("the host can't show cursors by name, so custco draws them itself");
        }
        Self {
            _seat: seat,
            pointer: None,
            keyboard: None,
            pressed: Vec::new(),
            key_time: 0,
            cursor_shapes,
            gestures: globals.bind(qh, 1..=3, ()).ok(),
            cursor_surface: compositor.create_surface(qh, ()),
            shm,
            themes: None,
            scroll_direction: [None; 2],
        }
    }

    /// Shows `image` as the cursor over custco's window, at `scale`. Clients' own cursor
    /// surfaces aren't passed on to the host, but custco's named ones are.
    pub fn show_cursor(
        &mut self,
        connection: &Connection,
        image: &CursorImageStatus,
        look: &Look,
        scale: i32,
    ) {
        let cursor = match image {
            CursorImageStatus::Named(icon) => Cursor::Named(*icon),
            CursorImageStatus::Hidden => Cursor::Hidden,
            CursorImageStatus::Surface(_) => Cursor::Named(CursorIcon::Default),
        };
        // A new look from the config means loading the themes again and drawing the cursor
        // from them.
        if self
            .themes
            .as_ref()
            .is_some_and(|(_, loaded, _)| loaded != look)
        {
            self.themes = None;
            if let Some(pointer) = &mut self.pointer {
                pointer.shown = None;
            }
        }
        let Some(pointer) = &mut self.pointer else {
            return;
        };
        let Some(serial) = pointer.enter_serial else {
            return;
        };
        if pointer.shown == Some((cursor, scale)) {
            return;
        }
        pointer.shown = Some((cursor, scale));

        let icon = match cursor {
            Cursor::Hidden => {
                pointer.pointer.set_cursor(serial, None, 0, 0);
                return;
            }
            Cursor::Named(icon) => icon,
        };
        if let Some(device) = &pointer.cursor_shape {
            device.set_shape(serial, shape(icon, device.version()));
            return;
        }

        // Without the cursor shape protocol, the cursor comes from the theme, at the window's
        // scale.
        let Some(shm) = &self.shm else {
            return;
        };
        if self
            .themes
            .as_ref()
            .is_none_or(|(_, _, loaded)| *loaded != scale)
        {
            let size = look.size * scale.max(1) as u32;
            let themes = look
                .themes
                .iter()
                .filter_map(|name| {
                    CursorTheme::load_from_name(connection, shm.clone(), name, size).ok()
                })
                .collect();
            self.themes = Some((themes, look.clone(), scale));
        }
        let Some((themes, _, _)) = &mut self.themes else {
            return;
        };
        let names: Vec<&str> = std::iter::once(icon.name())
            .chain(icon.alt_names().iter().copied())
            .chain(["default", "left_ptr"])
            .collect();
        // The first theme that has any of the names, as the session's cursors are looked up.
        let found = themes.iter_mut().find_map(|theme| {
            let name = names.iter().find(|name| theme.get_cursor(name).is_some())?;
            theme.get_cursor(name)
        });
        let Some(cursor) = found else {
            tracing::warn!(?icon, "no cursor theme has a cursor for this");
            return;
        };
        let image = &cursor[0];
        let (x, y) = image.hotspot();
        let surface = &self.cursor_surface;
        surface.set_buffer_scale(scale);
        surface.attach(Some(image), 0, 0);
        if surface.version() >= 4 {
            surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        } else {
            surface.damage(0, 0, i32::MAX, i32::MAX);
        }
        surface.commit();
        pointer
            .pointer
            .set_cursor(serial, Some(surface), x as i32 / scale, y as i32 / scale);
    }

    /// Which way scrolling on `axis` goes, from the host's latest word, or from the config when
    /// it hasn't said.
    fn scroll_direction(&self, index: usize, natural_scroll: bool) -> AxisRelativeDirection {
        self.scroll_direction[index].unwrap_or(if natural_scroll {
            AxisRelativeDirection::Inverted
        } else {
            AxisRelativeDirection::Identical
        })
    }
}

/// The cursor shape that shows `icon`.
fn shape(icon: CursorIcon, version: u32) -> Shape {
    match icon {
        CursorIcon::Default => Shape::Default,
        CursorIcon::ContextMenu => Shape::ContextMenu,
        CursorIcon::Help => Shape::Help,
        CursorIcon::Pointer => Shape::Pointer,
        CursorIcon::Progress => Shape::Progress,
        CursorIcon::Wait => Shape::Wait,
        CursorIcon::Cell => Shape::Cell,
        CursorIcon::Crosshair => Shape::Crosshair,
        CursorIcon::Text => Shape::Text,
        CursorIcon::VerticalText => Shape::VerticalText,
        CursorIcon::Alias => Shape::Alias,
        CursorIcon::Copy => Shape::Copy,
        CursorIcon::Move => Shape::Move,
        CursorIcon::NoDrop => Shape::NoDrop,
        CursorIcon::NotAllowed => Shape::NotAllowed,
        CursorIcon::Grab => Shape::Grab,
        CursorIcon::Grabbing => Shape::Grabbing,
        CursorIcon::EResize => Shape::EResize,
        CursorIcon::NResize => Shape::NResize,
        CursorIcon::NeResize => Shape::NeResize,
        CursorIcon::NwResize => Shape::NwResize,
        CursorIcon::SResize => Shape::SResize,
        CursorIcon::SeResize => Shape::SeResize,
        CursorIcon::SwResize => Shape::SwResize,
        CursorIcon::WResize => Shape::WResize,
        CursorIcon::EwResize => Shape::EwResize,
        CursorIcon::NsResize => Shape::NsResize,
        CursorIcon::NeswResize => Shape::NeswResize,
        CursorIcon::NwseResize => Shape::NwseResize,
        CursorIcon::ColResize => Shape::ColResize,
        CursorIcon::RowResize => Shape::RowResize,
        CursorIcon::AllScroll => Shape::AllScroll,
        CursorIcon::ZoomIn => Shape::ZoomIn,
        CursorIcon::ZoomOut => Shape::ZoomOut,
        // Version 2 shapes.
        CursorIcon::DndAsk if version >= 2 => Shape::DndAsk,
        CursorIcon::AllResize if version >= 2 => Shape::AllResize,
        CursorIcon::AllResize => Shape::Move,
        _ => Shape::Default,
    }
}

/// Smithay's names for the input that comes from the host.
#[derive(Debug)]
pub struct HostInput;

/// The host's seat, as the one device everything comes from. The host doesn't say which of its
/// devices an event came from.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct HostDevice;

impl input::Device for HostDevice {
    fn id(&self) -> String {
        "host".into()
    }

    fn name(&self) -> String {
        "the host's seat".into()
    }

    fn has_capability(&self, capability: DeviceCapability) -> bool {
        matches!(
            capability,
            DeviceCapability::Keyboard | DeviceCapability::Pointer | DeviceCapability::Gesture
        )
    }

    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }

    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

impl InputBackend for HostInput {
    type Device = HostDevice;
    type KeyboardKeyEvent = KeyEvent;
    type PointerAxisEvent = AxisEvent;
    type PointerButtonEvent = ButtonEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = MotionEvent;
    type GestureSwipeBeginEvent = GestureBegin;
    type GestureSwipeUpdateEvent = GestureUpdate;
    type GestureSwipeEndEvent = GestureEnd;
    type GesturePinchBeginEvent = GestureBegin;
    type GesturePinchUpdateEvent = GestureUpdate;
    type GesturePinchEndEvent = GestureEnd;
    type GestureHoldBeginEvent = GestureBegin;
    type GestureHoldEndEvent = GestureEnd;
    type TouchDownEvent = UnusedEvent;
    type TouchUpEvent = UnusedEvent;
    type TouchMotionEvent = UnusedEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}

/// Gives an event type the host's timestamp, in milliseconds, as its time.
macro_rules! host_event {
    ($($event:ty),*) => {$(
        impl Event<HostInput> for $event {
            fn time(&self) -> u64 {
                u64::from(self.time) * 1000
            }

            fn device(&self) -> HostDevice {
                HostDevice
            }
        }
    )*};
}

host_event!(
    KeyEvent,
    MotionEvent,
    ButtonEvent,
    AxisEvent,
    GestureBegin,
    GestureUpdate,
    GestureEnd
);

pub struct KeyEvent {
    time: u32,
    /// The Linux key code, which is the xkb key code less 8.
    key: u32,
    state: KeyState,
    /// How many keys are down now.
    count: u32,
}

impl KeyboardKeyEvent<HostInput> for KeyEvent {
    fn key_code(&self) -> Keycode {
        (self.key + 8).into()
    }

    fn state(&self) -> KeyState {
        self.state
    }

    fn count(&self) -> u32 {
        self.count
    }
}

/// The pointer moving over custco's window, to a place given as a fraction of its size.
pub struct MotionEvent {
    time: u32,
    x: f64,
    y: f64,
    /// The window's size, in the host's logical pixels.
    width: f64,
    height: f64,
}

impl PointerMotionAbsoluteEvent<HostInput> for MotionEvent {}

impl AbsolutePositionEvent<HostInput> for MotionEvent {
    fn x(&self) -> f64 {
        self.x
    }

    fn y(&self) -> f64 {
        self.y
    }

    fn x_transformed(&self, width: i32) -> f64 {
        self.x / self.width * f64::from(width)
    }

    fn y_transformed(&self, height: i32) -> f64 {
        self.y / self.height * f64::from(height)
    }
}

pub struct ButtonEvent {
    time: u32,
    button: u32,
    state: ButtonState,
}

impl PointerButtonEvent<HostInput> for ButtonEvent {
    fn button_code(&self) -> u32 {
        self.button
    }

    fn state(&self) -> ButtonState {
        self.state
    }
}

/// One pointer frame's scrolling, horizontal then vertical.
pub struct AxisEvent {
    time: u32,
    source: AxisSource,
    amount: [Option<f64>; 2],
    v120: [Option<f64>; 2],
    direction: [AxisRelativeDirection; 2],
}

impl PointerAxisEvent<HostInput> for AxisEvent {
    fn amount(&self, axis: Axis) -> Option<f64> {
        self.amount[axis_index(axis)]
    }

    fn amount_v120(&self, axis: Axis) -> Option<f64> {
        self.v120[axis_index(axis)]
    }

    fn source(&self) -> AxisSource {
        self.source
    }

    fn relative_direction(&self, axis: Axis) -> AxisRelativeDirection {
        self.direction[axis_index(axis)]
    }
}

fn axis_index(axis: Axis) -> usize {
    match axis {
        Axis::Horizontal => 0,
        Axis::Vertical => 1,
    }
}

pub struct GestureBegin {
    time: u32,
    fingers: u32,
}

impl GestureBeginEvent<HostInput> for GestureBegin {
    fn fingers(&self) -> u32 {
        self.fingers
    }
}

impl input::GestureSwipeBeginEvent<HostInput> for GestureBegin {}
impl input::GesturePinchBeginEvent<HostInput> for GestureBegin {}
impl input::GestureHoldBeginEvent<HostInput> for GestureBegin {}

pub struct GestureUpdate {
    time: u32,
    dx: f64,
    dy: f64,
    /// Pinches only.
    scale: f64,
    rotation: f64,
}

impl GestureSwipeUpdateEvent<HostInput> for GestureUpdate {
    fn delta_x(&self) -> f64 {
        self.dx
    }

    fn delta_y(&self) -> f64 {
        self.dy
    }
}

impl GesturePinchUpdateEvent<HostInput> for GestureUpdate {
    fn delta_x(&self) -> f64 {
        self.dx
    }

    fn delta_y(&self) -> f64 {
        self.dy
    }

    fn scale(&self) -> f64 {
        self.scale
    }

    fn rotation(&self) -> f64 {
        self.rotation
    }
}

pub struct GestureEnd {
    time: u32,
    cancelled: bool,
}

impl GestureEndEvent<HostInput> for GestureEnd {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
}

impl input::GestureSwipeEndEvent<HostInput> for GestureEnd {}
impl input::GesturePinchEndEvent<HostInput> for GestureEnd {}
impl input::GestureHoldEndEvent<HostInput> for GestureEnd {}

/// Passes on something the host's seat did, and has a frame drawn in case it shows.
fn deliver(state: &mut State, event: InputEvent<HostInput>) {
    state.process_input_event(event);
    state.queue_redraw();
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        else {
            return;
        };
        let nested = nested(state);
        let has_pointer = capabilities.contains(wl_seat::Capability::Pointer);
        let has_keyboard = capabilities.contains(wl_seat::Capability::Keyboard);
        let input = &mut nested.seat;

        if has_pointer && input.pointer.is_none() {
            let pointer = seat.get_pointer(qh, ());
            let cursor_shape = input
                .cursor_shapes
                .as_ref()
                .map(|manager| manager.get_pointer(&pointer, qh, ()));
            let gestures = input.gestures.as_ref();
            let hold = gestures
                .filter(|gestures| gestures.version() >= 3)
                .map(|gestures| gestures.get_hold_gesture(&pointer, qh, ()));
            input.pointer = Some(Pointer {
                swipe: gestures.map(|gestures| gestures.get_swipe_gesture(&pointer, qh, ())),
                pinch: gestures.map(|gestures| gestures.get_pinch_gesture(&pointer, qh, ())),
                hold,
                pointer,
                enter_serial: None,
                shown: None,
                cursor_shape,
                frame: AxisFrame::default(),
            });
        } else if !has_pointer {
            if let Some(pointer) = input.pointer.take() {
                release_pointer(pointer);
            }
        }

        if has_keyboard && input.keyboard.is_none() {
            input.keyboard = Some(seat.get_keyboard(qh, ()));
        } else if !has_keyboard {
            if let Some(keyboard) = input.keyboard.take() {
                if keyboard.version() >= 3 {
                    keyboard.release();
                }
                release_keys(state);
            }
        }
    }
}

fn release_pointer(pointer: Pointer) {
    if let Some(device) = pointer.cursor_shape {
        device.destroy();
    }
    if let Some(swipe) = pointer.swipe {
        swipe.destroy();
    }
    if let Some(pinch) = pointer.pinch {
        pinch.destroy();
    }
    if let Some(hold) = pointer.hold {
        hold.destroy();
    }
    if pointer.pointer.version() >= 3 {
        pointer.pointer.release();
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        wl_pointer: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        connection: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let natural_scroll = NaturalScroll {
            touchpad: state.config.touchpad.natural_scroll,
            mouse: state.config.mouse.natural_scroll,
        };
        let nested = nested(state);
        let size = nested.size.to_f64();
        let input = &mut nested.seat;
        let Some(pointer) = &mut input.pointer else {
            return;
        };
        let motion = |time, x, y| InputEvent::PointerMotionAbsolute {
            event: MotionEvent {
                time,
                x,
                y,
                width: size.w,
                height: size.h,
            },
        };

        let event = match event {
            wl_pointer::Event::Enter {
                serial,
                surface_x,
                surface_y,
                ..
            } => {
                pointer.enter_serial = Some(serial);
                // Entering forgets the cursor, so it has to be set again.
                pointer.shown = None;
                let cursor = state.cursor_image();
                let look = state.painters.cursor.look().clone();
                let nested = super::nested(state);
                let scale = nested.scale.integer();
                nested.seat.show_cursor(connection, &cursor, &look, scale);
                // Entering carries no time, so the motion goes with the latest key's.
                let time = nested.seat.key_time;
                motion(time, surface_x, surface_y)
            }
            wl_pointer::Event::Leave { .. } => {
                pointer.enter_serial = None;
                return;
            }
            wl_pointer::Event::Motion {
                time,
                surface_x,
                surface_y,
            } => motion(time, surface_x, surface_y),
            wl_pointer::Event::Button {
                time,
                button,
                state: WEnum::Value(button_state),
                ..
            } => InputEvent::PointerButton {
                event: ButtonEvent {
                    time,
                    button,
                    state: match button_state {
                        wl_pointer::ButtonState::Pressed => ButtonState::Pressed,
                        _ => ButtonState::Released,
                    },
                },
            },
            wl_pointer::Event::Axis {
                time,
                axis: WEnum::Value(axis),
                value,
            } => {
                let Some(index) = host_axis_index(axis) else {
                    return;
                };
                pointer.frame.time = time;
                *pointer.frame.amount[index].get_or_insert(0.0) += value;
                if wl_pointer.version() >= POINTER_FRAME_VERSION {
                    return;
                }
                // Without frames, every axis event is one on its own.
                let Some(event) = take_axis_frame(input, natural_scroll) else {
                    return;
                };
                event
            }
            wl_pointer::Event::AxisSource {
                axis_source: WEnum::Value(source),
            } => {
                pointer.frame.source = Some(match source {
                    wl_pointer::AxisSource::Wheel => AxisSource::Wheel,
                    wl_pointer::AxisSource::Finger => AxisSource::Finger,
                    wl_pointer::AxisSource::WheelTilt => AxisSource::WheelTilt,
                    _ => AxisSource::Continuous,
                });
                return;
            }
            // The fingers lifted. Smithay's way of saying so is an amount of zero.
            wl_pointer::Event::AxisStop {
                time,
                axis: WEnum::Value(axis),
            } => {
                if let Some(index) = host_axis_index(axis) {
                    pointer.frame.time = time;
                    pointer.frame.amount[index].get_or_insert(0.0);
                }
                return;
            }
            wl_pointer::Event::AxisDiscrete {
                axis: WEnum::Value(axis),
                discrete,
            } if wl_pointer.version() < VALUE120_VERSION => {
                if let Some(index) = host_axis_index(axis) {
                    *pointer.frame.v120[index].get_or_insert(0.0) += f64::from(discrete * 120);
                }
                return;
            }
            wl_pointer::Event::AxisValue120 {
                axis: WEnum::Value(axis),
                value120,
            } => {
                if let Some(index) = host_axis_index(axis) {
                    *pointer.frame.v120[index].get_or_insert(0.0) += f64::from(value120);
                }
                return;
            }
            wl_pointer::Event::AxisRelativeDirection {
                axis: WEnum::Value(axis),
                direction: WEnum::Value(direction),
            } => {
                let Some(index) = host_axis_index(axis) else {
                    return;
                };
                let direction = match direction {
                    wl_pointer::AxisRelativeDirection::Inverted => AxisRelativeDirection::Inverted,
                    _ => AxisRelativeDirection::Identical,
                };
                if input.scroll_direction[index] != Some(direction) {
                    let axis = ["horizontal", "vertical"][index];
                    let way = match direction {
                        AxisRelativeDirection::Identical => "along with",
                        AxisRelativeDirection::Inverted => "against",
                    };
                    tracing::info!("the host's {axis} scrolling goes {way} the fingers");
                }
                input.scroll_direction[index] = Some(direction);
                return;
            }
            wl_pointer::Event::Frame => {
                let Some(event) = take_axis_frame(input, natural_scroll) else {
                    return;
                };
                event
            }
            _ => return,
        };
        deliver(state, event);
    }
}

/// The config's natural scrolling settings, which stand in for the host's word on which way
/// its scrolling goes until it gives one.
#[derive(Clone, Copy)]
struct NaturalScroll {
    touchpad: bool,
    mouse: bool,
}

/// The scrolling gathered up from the pointer's latest frame, if there was any.
fn take_axis_frame(
    seat: &mut Seat,
    natural_scroll: NaturalScroll,
) -> Option<InputEvent<HostInput>> {
    let pointer = seat.pointer.as_mut()?;
    let frame = std::mem::take(&mut pointer.frame);
    if frame.is_empty() {
        return None;
    }
    // Hosts that don't say where scrolling comes from are guessed at by what they send.
    let source = frame.source.unwrap_or(if frame.v120 != [None; 2] {
        AxisSource::Wheel
    } else {
        AxisSource::Continuous
    });
    let natural_scroll = match source {
        AxisSource::Wheel | AxisSource::WheelTilt => natural_scroll.mouse,
        AxisSource::Finger | AxisSource::Continuous => natural_scroll.touchpad,
    };
    Some(InputEvent::PointerAxis {
        event: AxisEvent {
            time: frame.time,
            source,
            amount: frame.amount,
            v120: frame.v120,
            direction: [0, 1].map(|index| seat.scroll_direction(index, natural_scroll)),
        },
    })
}

fn host_axis_index(axis: wl_pointer::Axis) -> Option<usize> {
    match axis {
        wl_pointer::Axis::HorizontalScroll => Some(0),
        wl_pointer::Axis::VerticalScroll => Some(1),
        _ => None,
    }
}

impl Dispatch<WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // custco keeps its own keymap and key repeat settings, so only the keys matter.
        match event {
            wl_keyboard::Event::Key {
                time,
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                let input = &mut nested(state).seat;
                input.key_time = time;
                let key_state = match key_state {
                    wl_keyboard::KeyState::Pressed => {
                        if input.pressed.contains(&key) {
                            return;
                        }
                        input.pressed.push(key);
                        KeyState::Pressed
                    }
                    wl_keyboard::KeyState::Released => {
                        // A key that was already down when the window got the keyboard.
                        let Some(index) = input.pressed.iter().position(|down| *down == key) else {
                            return;
                        };
                        input.pressed.remove(index);
                        KeyState::Released
                    }
                    _ => return,
                };
                let count = input.pressed.len() as u32;
                let event = KeyEvent {
                    time,
                    key,
                    state: key_state,
                    count,
                };
                deliver(state, InputEvent::Keyboard { event });
            }
            // Keys held when the keyboard leaves are let go of, rather than left stuck down
            // until they're pressed again.
            wl_keyboard::Event::Leave { .. } => release_keys(state),
            _ => {}
        }
    }
}

/// Lets go of every key custco was told is down.
fn release_keys(state: &mut State) {
    let input = &mut nested(state).seat;
    let time = input.key_time;
    let keys = std::mem::take(&mut input.pressed);
    for (index, key) in keys.iter().enumerate().rev() {
        let event = KeyEvent {
            time,
            key: *key,
            state: KeyState::Released,
            count: index as u32,
        };
        deliver(state, InputEvent::Keyboard { event });
    }
}

impl Dispatch<ZwpPointerGestureSwipeV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGestureSwipeV1,
        event: zwp_pointer_gesture_swipe_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_pointer_gesture_swipe_v1::Event as Swipe;
        let event = match event {
            Swipe::Begin { time, fingers, .. } => InputEvent::<HostInput>::GestureSwipeBegin {
                event: GestureBegin { time, fingers },
            },
            Swipe::Update { time, dx, dy } => InputEvent::GestureSwipeUpdate {
                event: GestureUpdate {
                    time,
                    dx,
                    dy,
                    scale: 1.0,
                    rotation: 0.0,
                },
            },
            Swipe::End {
                time, cancelled, ..
            } => InputEvent::GestureSwipeEnd {
                event: GestureEnd {
                    time,
                    cancelled: cancelled != 0,
                },
            },
            _ => return,
        };
        deliver(state, event);
    }
}

impl Dispatch<ZwpPointerGesturePinchV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGesturePinchV1,
        event: zwp_pointer_gesture_pinch_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_pointer_gesture_pinch_v1::Event as Pinch;
        let event = match event {
            Pinch::Begin { time, fingers, .. } => InputEvent::<HostInput>::GesturePinchBegin {
                event: GestureBegin { time, fingers },
            },
            Pinch::Update {
                time,
                dx,
                dy,
                scale,
                rotation,
            } => InputEvent::GesturePinchUpdate {
                event: GestureUpdate {
                    time,
                    dx,
                    dy,
                    scale,
                    rotation,
                },
            },
            Pinch::End {
                time, cancelled, ..
            } => InputEvent::GesturePinchEnd {
                event: GestureEnd {
                    time,
                    cancelled: cancelled != 0,
                },
            },
            _ => return,
        };
        deliver(state, event);
    }
}

impl Dispatch<ZwpPointerGestureHoldV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwpPointerGestureHoldV1,
        event: zwp_pointer_gesture_hold_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwp_pointer_gesture_hold_v1::Event as Hold;
        let event = match event {
            Hold::Begin { time, fingers, .. } => InputEvent::<HostInput>::GestureHoldBegin {
                event: GestureBegin { time, fingers },
            },
            Hold::End {
                time, cancelled, ..
            } => InputEvent::GestureHoldEnd {
                event: GestureEnd {
                    time,
                    cancelled: cancelled != 0,
                },
            },
            _ => return,
        };
        deliver(state, event);
    }
}

delegate_noop!(State: ignore WlShm);
delegate_noop!(State: WpCursorShapeManagerV1);
delegate_noop!(State: WpCursorShapeDeviceV1);
delegate_noop!(State: ZwpPointerGesturesV1);
