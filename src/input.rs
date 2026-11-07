use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
        KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    },
    input::{
        keyboard::{keysyms, FilterResult, ModifiersState},
        pointer::{AxisFrame, ButtonEvent},
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
};

use crate::{
    grabs::BTN_LEFT,
    layers::Under,
    scroll_move,
    snap::Direction,
    state::{State, WindowPart},
};

enum Action {
    OpenTerminal,
    Snap(Direction),
    SwitchVt(i32),
    Quit,
}

/// Whether `modifiers` are the ones that move windows. The host compositor keeps Win+arrows for
/// itself, so a nested custco asks for more.
fn moves_windows(modifiers: &ModifiersState, nested: bool) -> bool {
    modifiers.logo && !modifiers.shift && modifiers.ctrl == nested && modifiers.alt == nested
}

fn arrow_direction(keysym: u32) -> Option<Direction> {
    match keysym {
        keysyms::KEY_Left => Some(Direction::Left),
        keysyms::KEY_Right => Some(Direction::Right),
        keysyms::KEY_Up => Some(Direction::Up),
        keysyms::KEY_Down => Some(Direction::Down),
        _ => None,
    }
}

/// The virtual terminal that `keysym` asks for, which is what Ctrl+Alt+F1 and so on produce.
fn switch_vt_target(keysym: u32) -> Option<i32> {
    (keysyms::KEY_XF86Switch_VT_1..=keysyms::KEY_XF86Switch_VT_12)
        .contains(&keysym)
        .then(|| (keysym - keysyms::KEY_XF86Switch_VT_1 + 1) as i32)
}

/// Keeps `pos` inside the rectangle, which is exclusive at its far edges.
fn clamp_to(pos: Point<f64, Logical>, area: Rectangle<i32, Logical>) -> Point<f64, Logical> {
    let min = area.loc.to_f64();
    let max = (area.loc + area.size).to_f64();
    (
        pos.x.clamp(min.x, max.x - 1.0),
        pos.y.clamp(min.y, max.y - 1.0),
    )
        .into()
}

impl State {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event } => self.on_key::<I>(event),
            InputEvent::PointerMotion { event } => self.on_pointer_motion::<I>(event),
            InputEvent::PointerMotionAbsolute { event } => {
                self.on_pointer_motion_absolute::<I>(event)
            }
            InputEvent::PointerButton { event } => self.on_pointer_button::<I>(event),
            InputEvent::PointerAxis { event } => self.on_pointer_axis::<I>(event),
            _ => return,
        }
        self.idle_notifier_state.notify_activity(&self.seat);
    }

    fn on_key<I: InputBackend>(&mut self, event: I::KeyboardKeyEvent) {
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        let key_state = event.state();
        let nested = self.backend.is_nested();

        let action = keyboard.input(
            self,
            event.key_code(),
            key_state,
            SERIAL_COUNTER.next_serial(),
            event.time_msec(),
            |_, modifiers, keysym| {
                if key_state != KeyState::Pressed {
                    return FilterResult::Forward;
                }
                let sym = keysym.modified_sym().raw();
                if modifiers.alt && sym == keysyms::KEY_Return {
                    return FilterResult::Intercept(Action::OpenTerminal);
                }
                if modifiers.ctrl && modifiers.alt && sym == keysyms::KEY_BackSpace {
                    return FilterResult::Intercept(Action::Quit);
                }
                if let Some(vt) = switch_vt_target(sym).filter(|_| !nested) {
                    return FilterResult::Intercept(Action::SwitchVt(vt));
                }
                match arrow_direction(sym).filter(|_| moves_windows(modifiers, nested)) {
                    Some(direction) => FilterResult::Intercept(Action::Snap(direction)),
                    None => FilterResult::Forward,
                }
            },
        );

        match action {
            Some(Action::OpenTerminal) => self.spawn_terminal(),
            Some(Action::Snap(direction)) => self.snap_focused_window(direction),
            Some(Action::SwitchVt(vt)) => self.backend.change_vt(vt),
            Some(Action::Quit) => self.loop_signal.stop(),
            None => {}
        }
    }

    fn on_pointer_motion<I: InputBackend>(&mut self, event: I::PointerMotionEvent) {
        self.end_scroll();
        let current = self.pointer_location();
        if let Some(target) = self.constrain_pointer(current, current + event.delta()) {
            self.move_pointer(target, event.time_msec());
        }
    }

    /// Where the pointer ends up heading from `current` to `target`. It can cross to another
    /// output, but stops at any edge with nothing beyond.
    pub fn constrain_pointer(
        &self,
        current: Point<f64, Logical>,
        target: Point<f64, Logical>,
    ) -> Option<Point<f64, Logical>> {
        let geometry = |pos| {
            let output = self.output_at(pos)?;
            self.space.output_geometry(output)
        };
        match geometry(target) {
            Some(area) if area.to_f64().contains(target) => Some(target),
            Some(_) => Some(geometry(current).map_or(target, |area| clamp_to(target, area))),
            None => None,
        }
    }

    fn on_pointer_motion_absolute<I: InputBackend>(
        &mut self,
        event: I::PointerMotionAbsoluteEvent,
    ) {
        self.end_scroll();
        let Some(output) = self.space.outputs().next() else {
            return;
        };
        let Some(geometry) = self.space.output_geometry(output) else {
            return;
        };

        // The host keeps reporting motion past the window edge during a drag. Clamping keeps
        // the grabbed part of the title bar on screen.
        let pos = event.position_transformed(geometry.size) + geometry.loc.to_f64();
        self.move_pointer(clamp_to(pos, geometry), event.time_msec());
    }

    fn on_pointer_button<I: InputBackend>(&mut self, event: I::PointerButtonEvent) {
        self.end_scroll();
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let serial = SERIAL_COUNTER.next_serial();
        let button = event.button_code();
        let state = event.state();
        let mut frame_press = None;
        let was_grabbed = pointer.is_grabbed();

        if state == ButtonState::Pressed && !was_grabbed {
            match self.under(pointer.current_location()) {
                Some(Under::Window(window, part)) => {
                    self.focus_window(&window, serial);
                    if button == BTN_LEFT && !matches!(part, WindowPart::Surface(_)) {
                        frame_press = Some((window, part));
                    }
                }
                Some(Under::Layer(layer, _)) => self.focus_pressed_layer(&layer, serial),
                None => self.focus_outside_windows(None, serial),
            }
        }

        pointer.button(
            self,
            &ButtonEvent {
                button,
                state,
                serial,
                time: event.time_msec(),
            },
        );
        pointer.frame(self);

        if let Some((window, part)) = frame_press {
            self.start_frame_drag(window, part, button, serial);
        }

        // A grab gives focus back to what was under the pointer before the last motion, but a
        // drag has since moved things around.
        if was_grabbed && !pointer.is_grabbed() {
            self.move_pointer(pointer.current_location(), event.time_msec());
        }
    }

    fn on_pointer_axis<I: InputBackend>(&mut self, event: I::PointerAxisEvent) {
        let source = event.source();
        if scroll_move::moves_windows(source) {
            let amounts = [Axis::Horizontal, Axis::Vertical].map(|axis| event.amount(axis));
            let amounts = amounts.map(|amount| amount.unwrap_or(0.0));
            if self.scroll_move(amounts, event.time_msec()) {
                return;
            }
        }

        let mut frame = AxisFrame::new(event.time_msec()).source(source);

        for axis in [Axis::Horizontal, Axis::Vertical] {
            let discrete = event.amount_v120(axis);
            let amount = event
                .amount(axis)
                .unwrap_or_else(|| discrete.unwrap_or(0.0) * 15.0 / 120.0);

            if amount != 0.0 {
                frame = frame.value(axis, amount);
                if let Some(discrete) = discrete {
                    frame = frame.v120(axis, discrete as i32);
                }
            }
            if source == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                frame = frame.stop(axis);
            }
        }

        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        pointer.axis(self, frame);
        pointer.frame(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modifiers(logo: bool, ctrl: bool, shift: bool, alt: bool) -> ModifiersState {
        ModifiersState {
            logo,
            ctrl,
            shift,
            alt,
            ..Default::default()
        }
    }

    #[test]
    fn function_key_keysyms_pick_their_virtual_terminal() {
        assert_eq!(switch_vt_target(keysyms::KEY_XF86Switch_VT_1), Some(1));
        assert_eq!(switch_vt_target(keysyms::KEY_XF86Switch_VT_12), Some(12));
        assert_eq!(switch_vt_target(keysyms::KEY_F1), None);
    }

    #[test]
    fn clamping_stops_inside_the_far_edges() {
        let area = Rectangle::new((100, 0).into(), (50, 20).into());
        let pos = clamp_to((500.0, -5.0).into(), area);
        assert_eq!((pos.x, pos.y), (149.0, 0.0));
    }

    #[test]
    fn nested_windows_move_with_ctrl_alt_win() {
        assert!(moves_windows(&modifiers(true, true, false, true), true));
        assert!(!moves_windows(&modifiers(true, false, false, false), true));
        assert!(!moves_windows(&modifiers(true, true, false, false), true));
        assert!(!moves_windows(&modifiers(false, true, false, true), true));
        assert!(!moves_windows(&modifiers(true, true, true, true), true));
    }

    #[test]
    fn windows_move_with_win_alone_otherwise() {
        assert!(moves_windows(&modifiers(true, false, false, false), false));
        assert!(!moves_windows(&modifiers(true, true, false, true), false));
    }
}
