use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
        KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
    },
    input::{
        keyboard::{keysyms, FilterResult, ModifiersState},
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
    },
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::{
    backend::NESTED,
    grabs::BTN_LEFT,
    layers::Under,
    snap::Direction,
    state::{State, WindowPart},
};

enum Action {
    OpenTerminal,
    Snap(Direction),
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

impl State {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event } => self.on_key::<I>(event),
            InputEvent::PointerMotionAbsolute { event } => self.on_pointer_motion::<I>(event),
            InputEvent::PointerButton { event } => self.on_pointer_button::<I>(event),
            InputEvent::PointerAxis { event } => self.on_pointer_axis::<I>(event),
            _ => return,
        }
        self.idle_notifier_state.notify_activity(&self.seat);
    }

    fn on_key<I: InputBackend>(&mut self, event: I::KeyboardKeyEvent) {
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        let key_state = event.state();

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
                match arrow_direction(sym).filter(|_| moves_windows(modifiers, NESTED)) {
                    Some(direction) => FilterResult::Intercept(Action::Snap(direction)),
                    None => FilterResult::Forward,
                }
            },
        );

        match action {
            Some(Action::OpenTerminal) => self.spawn_terminal(),
            Some(Action::Snap(direction)) => self.snap_focused_window(direction),
            None => {}
        }
    }

    fn on_pointer_motion<I: InputBackend>(&mut self, event: I::PointerMotionAbsoluteEvent) {
        let Some(output) = self.space.outputs().next() else {
            return;
        };
        let Some(geometry) = self.space.output_geometry(output) else {
            return;
        };

        // The host keeps reporting motion past the window edge during a drag. Clamping keeps
        // the grabbed part of the title bar on screen.
        let pos = event.position_transformed(geometry.size) + geometry.loc.to_f64();
        let max = (geometry.loc + geometry.size).to_f64();
        let pos: Point<f64, Logical> = (
            pos.x.clamp(geometry.loc.x as f64, max.x - 1.0),
            pos.y.clamp(geometry.loc.y as f64, max.y - 1.0),
        )
            .into();

        let under = self.under(pos).and_then(Under::into_surface);
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location: pos,
                serial: SERIAL_COUNTER.next_serial(),
                time: event.time_msec(),
            },
        );
        pointer.frame(self);
    }

    fn on_pointer_button<I: InputBackend>(&mut self, event: I::PointerButtonEvent) {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let serial = SERIAL_COUNTER.next_serial();
        let button = event.button_code();
        let state = event.state();
        let mut frame_press = None;

        if state == ButtonState::Pressed && !pointer.is_grabbed() {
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
    }

    fn on_pointer_axis<I: InputBackend>(&mut self, event: I::PointerAxisEvent) {
        let source = event.source();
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
