use std::time::{Duration, Instant};

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device, Event, GestureBeginEvent,
        GestureEndEvent, GesturePinchUpdateEvent as _, GestureSwipeUpdateEvent as _, InputBackend,
        InputEvent, KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
        PointerMotionEvent,
    },
    desktop::Window,
    input::{
        keyboard::{keysyms, FilterResult, ModifiersState},
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent,
            GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
            GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent,
            RelativeMotionEvent,
        },
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitorSeat,
};

use crate::{
    bar::BarPart,
    brightness,
    config::DeviceId,
    finder,
    grabs::BTN_LEFT,
    layers::Under,
    pointer_lock::Hold,
    scroll_move,
    snap::Direction,
    state::{State, WindowPart},
    super_hover::{HoverButton, Zone},
};

enum Action {
    ToggleShortcutsInhibitor,
    /// Alt+Tab, or Alt+Shift+Tab going backwards.
    SwitchWindow {
        backwards: bool,
    },
    MoveSwitchCursor(isize),
    CancelSwitch,
    /// A key that means nothing while the switcher is up or a screenshot is being set up,
    /// and shouldn't reach the client.
    Swallow,
    /// Print Screen, which starts setting up a screenshot, or calls it off.
    ToggleScreenshot,
    CancelScreenshot,
    /// Space going down or coming up while a screenshot is being set up.
    ScreenshotSpace {
        held: bool,
    },
    OpenTerminal,
    /// Win+Shift+Enter: a terminal with a layout of its own.
    OpenTerminalLayout,
    /// Win+S: the list of windows to summon.
    Summon,
    /// Win+/: the window finder.
    FindWindows,
    /// A key press while the window finder is up.
    Finder(finder::Key),
    OpenLauncher,
    Snap(Direction),
    /// Win+1 and so on.
    GoToLayout(usize),
    /// Win+Tab, or Win+Shift+Tab going backwards.
    CycleLayouts {
        backwards: bool,
    },
    /// Escape while Win+Tab is going through the layouts.
    CancelLayoutCycle,
    SwitchVt(i32),
    Quit,
    Run(&'static [&'static str]),
    Brightness(i32),
}

/// What the volume keys run, a program followed by its arguments, which go through WirePlumber.
fn volume_key_command(keysym: u32) -> Option<&'static [&'static str]> {
    Some(match keysym {
        keysyms::KEY_XF86AudioRaiseVolume => &[
            "wpctl",
            "set-volume",
            "@DEFAULT_AUDIO_SINK@",
            "0.1+",
            "-l",
            "1.0",
        ],
        keysyms::KEY_XF86AudioLowerVolume => {
            &["wpctl", "set-volume", "@DEFAULT_AUDIO_SINK@", "0.1-"]
        }
        keysyms::KEY_XF86AudioMute => &["wpctl", "set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"],
        keysyms::KEY_XF86AudioMicMute => &["wpctl", "set-mute", "@DEFAULT_AUDIO_SOURCE@", "toggle"],
        _ => return None,
    })
}

/// How far a brightness key moves the brightness, in percent.
fn brightness_key_change(keysym: u32) -> Option<i32> {
    match keysym {
        keysyms::KEY_XF86MonBrightnessUp => Some(brightness::STEP),
        keysyms::KEY_XF86MonBrightnessDown => Some(-brightness::STEP),
        _ => None,
    }
}

/// Whether `modifiers` are Win on its own, the modifier for custco's own shortcuts.
fn win_alone(modifiers: &ModifiersState) -> bool {
    modifiers.logo && !modifiers.shift && !modifiers.ctrl && !modifiers.alt
}

/// Whether `modifiers` are Win and Shift and nothing else.
fn win_shift(modifiers: &ModifiersState) -> bool {
    modifiers.logo && modifiers.shift && !modifiers.ctrl && !modifiers.alt
}

/// Whether `modifiers` are the ones that move windows.
fn moves_windows(modifiers: &ModifiersState) -> bool {
    win_alone(modifiers)
}

/// Whether this is Win+Escape, which turns the focused client's shortcuts inhibitor off and on.
fn toggles_shortcuts_inhibitor(modifiers: &ModifiersState, keysym: u32) -> bool {
    moves_windows(modifiers) && keysym == keysyms::KEY_Escape
}

/// What a key press does to the window switcher: Alt+Tab brings it up or moves it along, and
/// while it's up the other keys are for it too, so none of them reach the client.
fn switcher_action(switching: bool, modifiers: &ModifiersState, keysym: u32) -> Option<Action> {
    let tab = keysym == keysyms::KEY_Tab || keysym == keysyms::KEY_ISO_Left_Tab;
    if modifiers.alt && !modifiers.ctrl && !modifiers.logo && tab {
        return Some(Action::SwitchWindow {
            backwards: modifiers.shift,
        });
    }
    if !switching {
        return None;
    }
    Some(match keysym {
        keysyms::KEY_Escape => Action::CancelSwitch,
        keysyms::KEY_Left => Action::MoveSwitchCursor(-1),
        keysyms::KEY_Right => Action::MoveSwitchCursor(1),
        _ => Action::Swallow,
    })
}

/// Whether `keysym` is a modifier key, like Shift or Win, rather than a key that modifiers
/// modify.
fn is_modifier(keysym: u32) -> bool {
    (keysyms::KEY_Shift_L..=keysyms::KEY_Hyper_R).contains(&keysym)
        || matches!(
            keysym,
            keysyms::KEY_ISO_Level3_Shift
                | keysyms::KEY_ISO_Level5_Shift
                | keysyms::KEY_Mode_switch
                | keysyms::KEY_Num_Lock
        )
}

/// What a key going down or coming up does while a screenshot is being set up, when the
/// keyboard is for that. Nothing reaches the client but the modifiers, which it has to keep
/// track of, and keys coming back up.
fn screenshot_action(key_state: KeyState, keysym: u32) -> Option<Action> {
    let pressed = key_state == KeyState::Pressed;
    match keysym {
        keysyms::KEY_space => Some(Action::ScreenshotSpace { held: pressed }),
        _ if !pressed || is_modifier(keysym) => None,
        keysyms::KEY_Escape => Some(Action::CancelScreenshot),
        keysyms::KEY_Print => Some(Action::ToggleScreenshot),
        _ => Some(Action::Swallow),
    }
}

/// Which of the desktop and the layouts a key press asks for, which Win+1 to Win+9 and then
/// Win+0 do, counting from 0. Win+1 is the desktop, and Win+0 is the tenth, as 0 comes after
/// 9 along the keyboard.
fn layout_key(modifiers: &ModifiersState, keysym: u32) -> Option<usize> {
    if !win_alone(modifiers) {
        return None;
    }
    match keysym {
        keysyms::KEY_1..=keysyms::KEY_9 => Some((keysym - keysyms::KEY_1) as usize),
        keysyms::KEY_0 => Some(9),
        _ => None,
    }
}

/// Whether this is Win+Tab, with or without Shift, which goes through the layouts from the
/// most recently used.
fn cycles_layouts(modifiers: &ModifiersState, keysym: u32) -> bool {
    let tab = keysym == keysyms::KEY_Tab || keysym == keysyms::KEY_ISO_Left_Tab;
    modifiers.logo && !modifiers.ctrl && !modifiers.alt && tab
}

/// What a key press does to the layout switcher while Win+Tab has it up: Tab and the arrows
/// move it along, and Escape calls it off. Other keys do what they always do.
fn layout_cycle_action(cycling: bool, modifiers: &ModifiersState, keysym: u32) -> Option<Action> {
    if !cycling {
        return None;
    }
    if cycles_layouts(modifiers, keysym) {
        return Some(Action::CycleLayouts {
            backwards: modifiers.shift,
        });
    }
    match keysym {
        keysyms::KEY_Escape => Some(Action::CancelLayoutCycle),
        keysyms::KEY_Left => Some(Action::CycleLayouts { backwards: true }),
        keysyms::KEY_Right => Some(Action::CycleLayouts { backwards: false }),
        _ => None,
    }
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

/// How long the quit prompt waits for Ctrl+Alt+Backspace to be pressed again.
const QUIT_CONFIRM_TIME: Duration = Duration::from_secs(5);

/// Whether a quit asked for at `requested` is still waiting to be confirmed at `now`.
fn quit_pending(requested: Option<Instant>, now: Instant) -> bool {
    requested.is_some_and(|requested| now.saturating_duration_since(requested) < QUIT_CONFIRM_TIME)
}

/// How soon a second press on a title bar has to follow the first to make a double click.
const DOUBLE_CLICK_TIME_MS: u32 = 400;
/// How far the pointer can stray between the presses of a double click.
const DOUBLE_CLICK_DISTANCE: f64 = 6.0;

/// A press on a window's title bar.
pub struct TitlebarPress {
    window: Window,
    time: u32,
    location: Point<f64, Logical>,
}

/// Whether a press at `time` and `location` follows one at `first_time` and `first_location`
/// closely enough to make a double click with it. Event times are milliseconds that wrap.
fn is_double_click(
    first_time: u32,
    first_location: Point<f64, Logical>,
    time: u32,
    location: Point<f64, Logical>,
) -> bool {
    let offset = location - first_location;
    time.wrapping_sub(first_time) <= DOUBLE_CLICK_TIME_MS
        && offset.x.hypot(offset.y) <= DOUBLE_CLICK_DISTANCE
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
    /// Quits straight away when nested. As the root compositor, quitting ends the session, so
    /// the first press only shows a prompt, and a second one while it shows quits.
    fn request_quit(&mut self) {
        let now = Instant::now();
        if !self.backend.is_session() || quit_pending(self.quit_requested, now) {
            self.loop_signal.stop();
        } else {
            tracing::info!("asking to press Ctrl+Alt+Backspace again to quit");
            self.quit_requested = Some(now);
        }
    }

    /// Notes a left press on `window`'s title bar, and returns whether it's the second of a
    /// double click.
    fn titlebar_double_clicked(&mut self, window: &Window, time: u32) -> bool {
        let location = self.pointer_location();
        let double = self.titlebar_press.take().is_some_and(|first| {
            first.window == *window && is_double_click(first.time, first.location, time, location)
        });
        // A third press starts over, rather than making another double click with the second.
        if !double {
            self.titlebar_press = Some(TitlebarPress {
                window: window.clone(),
                time,
                location,
            });
        }
        double
    }

    /// Whether the prompt to confirm quitting is up.
    pub fn quit_prompt_showing(&mut self) -> bool {
        let showing = quit_pending(self.quit_requested, Instant::now());
        if !showing {
            self.quit_requested = None;
        }
        showing
    }

    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event } => self.on_key::<I>(event),
            InputEvent::PointerMotion { event } => self.on_pointer_motion::<I>(event),
            InputEvent::PointerMotionAbsolute { event } => {
                self.on_pointer_motion_absolute::<I>(event)
            }
            InputEvent::PointerButton { event } => self.on_pointer_button::<I>(event),
            InputEvent::PointerAxis { event } => self.on_pointer_axis::<I>(event),
            InputEvent::GestureSwipeBegin { event } => self.send_gesture(|pointer, state| {
                let event = GestureSwipeBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time_msec(),
                    fingers: event.fingers(),
                };
                pointer.gesture_swipe_begin(state, &event)
            }),
            InputEvent::GestureSwipeUpdate { event } => self.send_gesture(|pointer, state| {
                let event = GestureSwipeUpdateEvent {
                    time: event.time_msec(),
                    delta: event.delta(),
                };
                pointer.gesture_swipe_update(state, &event)
            }),
            InputEvent::GestureSwipeEnd { event } => self.send_gesture(|pointer, state| {
                let event = GestureSwipeEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time_msec(),
                    cancelled: event.cancelled(),
                };
                pointer.gesture_swipe_end(state, &event)
            }),
            InputEvent::GesturePinchBegin { event } => self.send_gesture(|pointer, state| {
                let event = GesturePinchBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time_msec(),
                    fingers: event.fingers(),
                };
                pointer.gesture_pinch_begin(state, &event)
            }),
            InputEvent::GesturePinchUpdate { event } => self.send_gesture(|pointer, state| {
                let event = GesturePinchUpdateEvent {
                    time: event.time_msec(),
                    delta: event.delta(),
                    scale: event.scale(),
                    rotation: event.rotation(),
                };
                pointer.gesture_pinch_update(state, &event)
            }),
            InputEvent::GesturePinchEnd { event } => self.send_gesture(|pointer, state| {
                let event = GesturePinchEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time_msec(),
                    cancelled: event.cancelled(),
                };
                pointer.gesture_pinch_end(state, &event)
            }),
            // Fingers resting on the touchpad. Apps take this as the cue to stop kinetic
            // scrolling, which is how a fling gets caught by putting two fingers back down.
            InputEvent::GestureHoldBegin { event } => self.send_gesture(|pointer, state| {
                let event = GestureHoldBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time_msec(),
                    fingers: event.fingers(),
                };
                pointer.gesture_hold_begin(state, &event)
            }),
            InputEvent::GestureHoldEnd { event } => self.send_gesture(|pointer, state| {
                let event = GestureHoldEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: event.time_msec(),
                    cancelled: event.cancelled(),
                };
                pointer.gesture_hold_end(state, &event)
            }),
            InputEvent::TabletToolAxis { event } => self.on_tablet_tool_axis::<I>(event),
            InputEvent::TabletToolProximity { event } => self.on_tablet_tool_proximity::<I>(event),
            InputEvent::TabletToolTip { event } => self.on_tablet_tool_tip::<I>(event),
            InputEvent::TabletToolButton { event } => self.on_tablet_tool_button::<I>(event),
            InputEvent::DeviceAdded { device } => return self.tablet_device_added(&device),
            InputEvent::DeviceRemoved { device } => return self.tablet_device_removed(&device),
            _ => return,
        }
        self.idle_notifier_state.notify_activity(&self.seat);
    }

    /// Passes touchpad gestures on to the client under the pointer, through the pointer-gestures
    /// protocol.
    fn send_gesture(
        &mut self,
        send: impl FnOnce(&smithay::input::pointer::PointerHandle<Self>, &mut Self),
    ) {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        send(&pointer, self);
    }

    /// Whether Win is held on its own, and custco's shortcuts aren't inhibited, so Win and the
    /// pointer together are for custco rather than the client.
    pub fn win_held(&self) -> bool {
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        let inhibited = keyboard
            .current_focus()
            .and_then(|surface| self.seat.keyboard_shortcuts_inhibitor_for_surface(&surface))
            .is_some_and(|inhibitor| inhibitor.is_active());
        !inhibited && moves_windows(&keyboard.modifier_state())
    }

    fn on_key<I: InputBackend>(&mut self, event: I::KeyboardKeyEvent) {
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        let key_state = event.state();
        // A client that inhibits shortcuts gets them while it has focus, except Win+Escape, the
        // switchers, and Win and a number that has something else to bring up.
        let inhibitor = keyboard
            .current_focus()
            .and_then(|surface| self.seat.keyboard_shortcuts_inhibitor_for_surface(&surface));
        let inhibited = inhibitor.as_ref().is_some_and(|i| i.is_active());
        let switching = self.is_switching();
        let screenshotting = self.is_screenshotting();
        let cycling = self.is_cycling_layouts();
        let finding = self.is_finding();

        let action = keyboard.input(
            self,
            event.key_code(),
            key_state,
            SERIAL_COUNTER.next_serial(),
            event.time_msec(),
            |state, modifiers, keysym| {
                let sym = keysym.modified_sym().raw();
                // Like Win+Escape, this works whatever the client inhibits.
                if screenshotting {
                    return match screenshot_action(key_state, sym) {
                        Some(action) => FilterResult::Intercept(action),
                        None => FilterResult::Forward,
                    };
                }
                if key_state != KeyState::Pressed {
                    return FilterResult::Forward;
                }
                // While the window finder is up the keyboard is its own, whatever the client
                // inhibits. Clients still keep track of the modifiers.
                if finding {
                    if is_modifier(sym) {
                        return FilterResult::Forward;
                    }
                    let key = finder::key_pressed(modifiers, keysym.modified_sym());
                    return FilterResult::Intercept(Action::Finder(key));
                }
                // So does the layout switcher once it's up, since each layout it goes through
                // focuses a window, which may be one that inhibits. Its Escape comes before
                // Win+Escape's other meaning.
                if let Some(action) = layout_cycle_action(cycling, modifiers, sym) {
                    return FilterResult::Intercept(action);
                }
                if inhibitor.is_some() && toggles_shortcuts_inhibitor(modifiers, sym) {
                    return FilterResult::Intercept(Action::ToggleShortcutsInhibitor);
                }
                // Like Win+Escape, the switcher works whatever the client inhibits.
                if let Some(action) = switcher_action(switching, modifiers, sym) {
                    return FilterResult::Intercept(action);
                }
                if inhibited {
                    // Win and a number still work, as the way out of a full screen view whose
                    // client inhibits, like kagami while it has the keyboard grabbed. The
                    // client gets the key when the number has nothing else to bring up.
                    return match layout_key(modifiers, sym) {
                        Some(layout) if state.goes_elsewhere(layout) => {
                            FilterResult::Intercept(Action::GoToLayout(layout))
                        }
                        _ => FilterResult::Forward,
                    };
                }
                if win_alone(modifiers) && sym == keysyms::KEY_Return {
                    return FilterResult::Intercept(Action::OpenTerminal);
                }
                if win_shift(modifiers) && sym == keysyms::KEY_Return {
                    return FilterResult::Intercept(Action::OpenTerminalLayout);
                }
                if win_alone(modifiers) && sym == keysyms::KEY_s {
                    return FilterResult::Intercept(Action::Summon);
                }
                if win_alone(modifiers) && sym == keysyms::KEY_slash {
                    return FilterResult::Intercept(Action::FindWindows);
                }
                if win_alone(modifiers) && sym == keysyms::KEY_space {
                    return FilterResult::Intercept(Action::OpenLauncher);
                }
                // With Win already down or not, since Win and a click is one way to go on.
                if sym == keysyms::KEY_Print {
                    return FilterResult::Intercept(Action::ToggleScreenshot);
                }
                if modifiers.ctrl && modifiers.alt && sym == keysyms::KEY_BackSpace {
                    return FilterResult::Intercept(Action::Quit);
                }
                if let Some(command) = volume_key_command(sym) {
                    return FilterResult::Intercept(Action::Run(command));
                }
                if let Some(change) = brightness_key_change(sym) {
                    return FilterResult::Intercept(Action::Brightness(change));
                }
                if let Some(vt) = switch_vt_target(sym) {
                    return FilterResult::Intercept(Action::SwitchVt(vt));
                }
                if let Some(layout) = layout_key(modifiers, sym) {
                    return FilterResult::Intercept(Action::GoToLayout(layout));
                }
                if cycles_layouts(modifiers, sym) {
                    return FilterResult::Intercept(Action::CycleLayouts {
                        backwards: modifiers.shift,
                    });
                }
                match arrow_direction(sym).filter(|_| moves_windows(modifiers)) {
                    Some(direction) => FilterResult::Intercept(Action::Snap(direction)),
                    None => FilterResult::Forward,
                }
            },
        );

        match action {
            Some(Action::ToggleShortcutsInhibitor) => {
                if let Some(inhibitor) = inhibitor {
                    if inhibitor.is_active() {
                        inhibitor.inactivate();
                    } else {
                        inhibitor.activate();
                    }
                }
            }
            Some(Action::SwitchWindow { backwards }) => self.switch_window(backwards),
            Some(Action::MoveSwitchCursor(by)) => self.move_switch_cursor(by),
            Some(Action::CancelSwitch) => self.cancel_switch(),
            Some(Action::Swallow) => {}
            Some(Action::ToggleScreenshot) => self.toggle_screenshot(),
            Some(Action::CancelScreenshot) => self.end_screenshot(),
            Some(Action::ScreenshotSpace { held }) => self.screenshot_space(held),
            Some(Action::OpenTerminal) => self.spawn_terminal(),
            Some(Action::OpenTerminalLayout) => self.spawn_terminal_layout(),
            Some(Action::Summon) => self.open_summon_picker(),
            Some(Action::FindWindows) => self.open_window_finder(),
            Some(Action::Finder(key)) => self.finder_key(key),
            Some(Action::OpenLauncher) => self.spawn_launcher(),
            Some(Action::Snap(direction)) => self.snap_focused_window(direction),
            Some(Action::GoToLayout(number)) => self.go_to_numbered(number),
            Some(Action::CycleLayouts { backwards }) => self.cycle_layouts(backwards),
            Some(Action::CancelLayoutCycle) => self.cancel_layout_cycle(),
            Some(Action::SwitchVt(vt)) => self.backend.change_vt(vt),
            Some(Action::Quit) => self.request_quit(),
            Some(Action::Run(argv)) => {
                let mut command = std::process::Command::new(argv[0]);
                command.args(&argv[1..]);
                self.spawn(command);
            }
            Some(Action::Brightness(change)) => self.change_brightness(change),
            None => {}
        }

        // Letting go of Alt settles on the window under the switcher's cursor. The release
        // itself goes through to the client like any other, so it never sees Alt stuck down.
        if self.is_switching() && !keyboard.modifier_state().alt {
            self.finish_switch();
        }
        // Letting go of Win settles on the layout that Win+Tab got to.
        if self.is_cycling_layouts() && !keyboard.modifier_state().logo {
            self.finish_layout_cycle();
        }
    }

    fn on_pointer_motion<I: InputBackend>(&mut self, event: I::PointerMotionEvent) {
        self.end_scroll();
        let current = self.pointer_location();
        let pointer = self.seat.get_pointer().expect("seat has a pointer");

        // With Win held the pointer is custco's, whatever a client has done to it.
        if self.win_held() {
            self.release_pointer_constraint();
        }
        // How far the mouse moved goes to the client under the pointer whether or not the
        // pointer gets to move with it.
        let under = self.under(current).and_then(Under::into_surface);
        let relative = RelativeMotionEvent {
            delta: event.delta(),
            delta_unaccel: event.delta_unaccel(),
            utime: event.time(),
        };
        pointer.relative_motion(self, under, &relative);

        let target = current + event.delta();
        let target = match self.pointer_hold() {
            Hold::Free => self.constrain_pointer(current, target),
            Hold::Locked => None,
            Hold::Confined(hit, region) => {
                Some(self.confine_pointer(&hit, region.as_ref(), current, target))
            }
        };
        let Some(target) = target else {
            pointer.frame(self);
            return;
        };
        self.move_pointer(target, event.time_msec());
        self.switcher_pointer_moved(target);
        self.finder_pointer_moved(target);
        self.bar_pointer_moved(target);
        self.screenshot_pointer_moved(target);
        self.activate_pointer_constraint();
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
        let pos = clamp_to(pos, geometry);
        self.move_pointer(pos, event.time_msec());
        self.switcher_pointer_moved(pos);
        self.finder_pointer_moved(pos);
        self.bar_pointer_moved(pos);
        self.screenshot_pointer_moved(pos);
    }

    fn on_pointer_button<I: InputBackend>(&mut self, event: I::PointerButtonEvent) {
        self.end_scroll();
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let serial = SERIAL_COUNTER.next_serial();
        let button = event.button_code();
        let state = event.state();
        let mut frame_press = None;
        let was_grabbed = pointer.is_grabbed();

        // While a screenshot is being set up, the buttons are for that.
        if self.screenshot_button(button, state) {
            return;
        }

        // The client never saw this button go down, so it doesn't see it come up either.
        if state == ButtonState::Released {
            if let Some(index) = self.swallowed_buttons.iter().position(|b| *b == button) {
                self.swallowed_buttons.swap_remove(index);
                if button == BTN_LEFT {
                    self.release_bar_press();
                }
                return;
            }
        }

        if state == ButtonState::Pressed && !was_grabbed {
            let under = self.under(pointer.current_location());
            // A click anywhere but on the switcher picks a window itself, so the switcher has
            // nothing left to do. What was clicked is in the layout it's showing, which stays.
            if !matches!(under, Some(Under::Switcher(_))) {
                self.leave_switch();
            }
            match under {
                // A click on the switcher's strip is the switcher's, and goes no further.
                Some(Under::Switcher(part)) => {
                    if button == BTN_LEFT {
                        self.click_switcher(part);
                    }
                    self.swallowed_buttons.push(button);
                    return;
                }
                // So is a click on the layout switcher.
                Some(Under::LayoutSwitcher(part)) => {
                    if button == BTN_LEFT {
                        self.click_layout_switcher(part);
                    }
                    self.swallowed_buttons.push(button);
                    return;
                }
                // While the window finder is up, every click is its own.
                Some(Under::Finder(card)) => {
                    if button == BTN_LEFT {
                        self.click_finder(card);
                    }
                    self.swallowed_buttons.push(button);
                    return;
                }
                // So is a press on the task bar. What it does waits for the button to come
                // back up, since it may be the start of dragging a window's button along it.
                Some(Under::Bar(part)) => {
                    if let (BTN_LEFT, BarPart::Entry(index)) = (button, part) {
                        self.press_bar_entry(index);
                    }
                    self.swallowed_buttons.push(button);
                    return;
                }
                Some(Under::Window(window, part)) => {
                    // With Win held, the left button is for the zone of the window it's in.
                    let zone = self
                        .super_hover()
                        .filter(|(hovered, _)| button == BTN_LEFT && *hovered == window)
                        .map(|(_, zone)| zone);
                    self.focus_window(&window, serial);
                    match (zone, part) {
                        (Some(Zone::Button(pressed)), _) => {
                            match pressed {
                                HoverButton::OnTop => self.toggle_always_on_top(&window),
                                HoverButton::Remove => self.minimize_or_dismiss(&window),
                            }
                            self.swallowed_buttons.push(button);
                            return;
                        }
                        // A drag starts before the press goes on, so the client under the
                        // pointer never gets it.
                        (Some(Zone::Move), _) => {
                            self.start_frame_drag(window, WindowPart::Titlebar, button, serial);
                        }
                        (None, WindowPart::Surface(_)) => {}
                        _ if button != BTN_LEFT => {}
                        (None, WindowPart::Button(pressed)) => {
                            self.button_pressed = Some((window, pressed))
                        }
                        (None, part) => frame_press = Some((window, part)),
                    }
                }
                Some(Under::Layer(layer, _)) => self.focus_pressed_layer(&layer, serial),
                // Its buttons never get this far.
                Some(Under::Screenshot) => {}
                None => self.focus_outside_windows(None, serial),
            }
        }

        // A click on the shell lets an app that it sets off bring its window to the front.
        match state {
            // The press goes to whatever has the pointer's focus, which a grab can make
            // something other than what's under the pointer.
            ButtonState::Pressed => {
                let on_shell = pointer
                    .current_focus()
                    .is_some_and(|surface| self.is_shell_surface(&surface));
                self.shell_click.press(button, on_shell);
            }
            ButtonState::Released => {
                if self.shell_click.release(button, Instant::now()) {
                    tracing::debug!("the shell was clicked, which allows one activation");
                }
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

        if state == ButtonState::Released && button == BTN_LEFT {
            self.release_title_button();
        }

        if let Some((window, part)) = frame_press {
            let on_titlebar = matches!(part, WindowPart::Titlebar);
            if on_titlebar && self.titlebar_double_clicked(&window, event.time_msec()) {
                self.toggle_maximize(&window);
            } else {
                self.start_frame_drag(window, part, button, serial);
            }
        }

        // A grab gives focus back to what was under the pointer before the last motion, but a
        // drag has since moved things around.
        if was_grabbed && !pointer.is_grabbed() {
            self.move_pointer(pointer.current_location(), event.time_msec());
        }
    }

    fn on_pointer_axis<I: InputBackend>(&mut self, event: I::PointerAxisEvent) {
        // Nothing scrolls under the screenshot overlay or the window finder, and no window
        // moves.
        if self.is_screenshotting() || self.is_finding() {
            return;
        }
        let source = event.source();
        let directions =
            [Axis::Horizontal, Axis::Vertical].map(|axis| event.relative_direction(axis));
        if scroll_move::moves_windows(source) {
            let amounts = [Axis::Horizontal, Axis::Vertical].map(|axis| event.amount(axis));
            let amounts = amounts.map(|amount| amount.unwrap_or(0.0));
            if self.scroll_move(amounts, directions, event.time_msec()) {
                return;
            }
        }

        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        // A device can have a factor of its own. Nested, every event comes from the host's
        // seat as a whole, so there's no telling the host's devices apart.
        let device_factor = if self.backend.is_session() {
            let device = event.device();
            // Smithay gives the product first.
            let id = device
                .usb_id()
                .map(|(product, vendor)| DeviceId { vendor, product });
            self.config.device_scroll_factor(&device.name(), id)
        } else {
            1.0
        };
        // Apps disagree about how far a given amount of two-finger scrolling should go, so the
        // config can even them out per app.
        let app_factor = match source {
            AxisSource::Finger => pointer
                .current_focus()
                .map(|surface| {
                    let app_id = self.app_id_for_surface(&surface);
                    self.config.touchpad.scroll_factor(app_id.as_deref())
                })
                .unwrap_or(1.0),
            _ => 1.0,
        };
        let factor = device_factor * app_factor;

        let mut frame = AxisFrame::new(event.time_msec()).source(source);

        for (axis, direction) in [Axis::Horizontal, Axis::Vertical]
            .into_iter()
            .zip(directions)
        {
            frame = frame.relative_direction(axis, direction);
            let discrete = event.amount_v120(axis);
            let amount = event
                .amount(axis)
                .unwrap_or_else(|| discrete.unwrap_or(0.0) * 15.0 / 120.0);

            if amount != 0.0 {
                frame = frame.value(axis, amount * factor);
                // Clients that go by a wheel's clicks read v120 rather than the amount, so it
                // takes the factor too.
                if let Some(discrete) = discrete {
                    frame = frame.v120(axis, (discrete * device_factor).round() as i32);
                }
            }
            if source == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                frame = frame.stop(axis);
            }
        }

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
    fn volume_and_brightness_keys_are_caught() {
        let raise = volume_key_command(keysyms::KEY_XF86AudioRaiseVolume).unwrap();
        assert_eq!(raise[..2], ["wpctl", "set-volume"]);
        assert_eq!(volume_key_command(keysyms::KEY_a), None);
        assert_eq!(
            brightness_key_change(keysyms::KEY_XF86MonBrightnessDown),
            Some(-brightness::STEP)
        );
        assert_eq!(brightness_key_change(keysyms::KEY_a), None);
    }

    #[test]
    fn double_clicks_are_quick_and_in_one_place() {
        let here = Point::from((100.0, 10.0));
        assert!(is_double_click(1000, here, 1300, here));
        assert!(is_double_click(1000, here, 1300, (103.0, 12.0).into()));
        assert!(!is_double_click(1000, here, 1500, here));
        assert!(!is_double_click(1000, here, 1300, (120.0, 10.0).into()));
        // The clock wrapping between the presses.
        assert!(is_double_click(u32::MAX - 100, here, 100, here));
    }

    #[test]
    fn clamping_stops_inside_the_far_edges() {
        let area = Rectangle::new((100, 0).into(), (50, 20).into());
        let pos = clamp_to((500.0, -5.0).into(), area);
        assert_eq!((pos.x, pos.y), (149.0, 0.0));
    }

    #[test]
    fn windows_move_with_win_alone() {
        assert!(moves_windows(&modifiers(true, false, false, false)));
        assert!(!moves_windows(&modifiers(true, true, false, true)));
        assert!(!moves_windows(&modifiers(true, true, false, false)));
        assert!(!moves_windows(&modifiers(true, false, true, false)));
        assert!(!moves_windows(&modifiers(false, false, false, false)));
    }

    #[test]
    fn quitting_waits_for_a_second_press_within_the_time() {
        let start = Instant::now();
        assert!(!quit_pending(None, start));
        assert!(quit_pending(Some(start), start + Duration::from_secs(4)));
        assert!(!quit_pending(Some(start), start + QUIT_CONFIRM_TIME));
    }

    #[test]
    fn alt_tab_switches_windows_and_shift_goes_backwards() {
        let alt = modifiers(false, false, false, true);
        assert!(matches!(
            switcher_action(false, &alt, keysyms::KEY_Tab),
            Some(Action::SwitchWindow { backwards: false })
        ));
        let alt_shift = modifiers(false, false, true, true);
        assert!(matches!(
            switcher_action(true, &alt_shift, keysyms::KEY_ISO_Left_Tab),
            Some(Action::SwitchWindow { backwards: true })
        ));
        let ctrl_alt = modifiers(false, true, false, true);
        assert!(switcher_action(false, &ctrl_alt, keysyms::KEY_Tab).is_none());
        assert!(switcher_action(false, &alt, keysyms::KEY_a).is_none());
    }

    #[test]
    fn while_switching_the_keyboard_belongs_to_the_switcher() {
        let alt = modifiers(false, false, false, true);
        assert!(matches!(
            switcher_action(true, &alt, keysyms::KEY_Escape),
            Some(Action::CancelSwitch)
        ));
        assert!(matches!(
            switcher_action(true, &alt, keysyms::KEY_Right),
            Some(Action::MoveSwitchCursor(1))
        ));
        assert!(matches!(
            switcher_action(true, &alt, keysyms::KEY_a),
            Some(Action::Swallow)
        ));
        assert!(switcher_action(false, &alt, keysyms::KEY_Escape).is_none());
    }

    #[test]
    fn while_a_screenshot_is_set_up_the_keyboard_belongs_to_it() {
        let (down, up) = (KeyState::Pressed, KeyState::Released);
        assert!(matches!(
            screenshot_action(down, keysyms::KEY_Escape),
            Some(Action::CancelScreenshot)
        ));
        assert!(matches!(
            screenshot_action(down, keysyms::KEY_Print),
            Some(Action::ToggleScreenshot)
        ));
        assert!(matches!(
            screenshot_action(down, keysyms::KEY_a),
            Some(Action::Swallow)
        ));
        // Space is followed both ways, to know whether it's held.
        assert!(matches!(
            screenshot_action(down, keysyms::KEY_space),
            Some(Action::ScreenshotSpace { held: true })
        ));
        assert!(matches!(
            screenshot_action(up, keysyms::KEY_space),
            Some(Action::ScreenshotSpace { held: false })
        ));
        // Clients keep track of the modifiers, and of keys coming back up.
        assert!(screenshot_action(down, keysyms::KEY_Super_L).is_none());
        assert!(screenshot_action(down, keysyms::KEY_Shift_R).is_none());
        assert!(screenshot_action(up, keysyms::KEY_a).is_none());
        assert!(screenshot_action(up, keysyms::KEY_Escape).is_none());
    }

    #[test]
    fn win_and_a_digit_pick_a_layout() {
        let win = modifiers(true, false, false, false);
        assert_eq!(layout_key(&win, keysyms::KEY_1), Some(0));
        assert_eq!(layout_key(&win, keysyms::KEY_9), Some(8));
        assert_eq!(layout_key(&win, keysyms::KEY_0), Some(9));
        assert_eq!(layout_key(&win, keysyms::KEY_a), None);
        let none = modifiers(false, false, false, false);
        assert_eq!(layout_key(&none, keysyms::KEY_1), None);
        let win_shift = modifiers(true, false, true, false);
        assert_eq!(layout_key(&win_shift, keysyms::KEY_1), None);
        assert_eq!(layout_key(&none, keysyms::KEY_0), None);
    }

    #[test]
    fn win_tab_goes_through_the_layouts_and_alt_tab_doesnt() {
        let win = modifiers(true, false, false, false);
        assert!(cycles_layouts(&win, keysyms::KEY_Tab));
        let win_shift = modifiers(true, false, true, false);
        assert!(cycles_layouts(&win_shift, keysyms::KEY_ISO_Left_Tab));
        let alt = modifiers(false, false, false, true);
        assert!(!cycles_layouts(&alt, keysyms::KEY_Tab));
        assert!(!cycles_layouts(&win, keysyms::KEY_a));
    }

    #[test]
    fn while_layouts_are_cycling_the_arrows_and_escape_are_the_switchers() {
        let win = modifiers(true, false, false, false);
        assert!(matches!(
            layout_cycle_action(true, &win, keysyms::KEY_Tab),
            Some(Action::CycleLayouts { backwards: false })
        ));
        let win_shift = modifiers(true, false, true, false);
        assert!(matches!(
            layout_cycle_action(true, &win_shift, keysyms::KEY_ISO_Left_Tab),
            Some(Action::CycleLayouts { backwards: true })
        ));
        assert!(matches!(
            layout_cycle_action(true, &win, keysyms::KEY_Left),
            Some(Action::CycleLayouts { backwards: true })
        ));
        assert!(matches!(
            layout_cycle_action(true, &win, keysyms::KEY_Right),
            Some(Action::CycleLayouts { backwards: false })
        ));
        assert!(matches!(
            layout_cycle_action(true, &win, keysyms::KEY_Escape),
            Some(Action::CancelLayoutCycle)
        ));
        // Other keys keep their meaning, and so do these when nothing is cycling.
        assert!(layout_cycle_action(true, &win, keysyms::KEY_1).is_none());
        assert!(layout_cycle_action(false, &win, keysyms::KEY_Left).is_none());
        assert!(layout_cycle_action(false, &win, keysyms::KEY_Escape).is_none());
    }

    #[test]
    fn win_escape_toggles_the_shortcuts_inhibitor() {
        let win = modifiers(true, false, false, false);
        assert!(toggles_shortcuts_inhibitor(&win, keysyms::KEY_Escape));
        assert!(!toggles_shortcuts_inhibitor(&win, keysyms::KEY_Return));
        let ctrl_win = modifiers(true, true, false, false);
        assert!(!toggles_shortcuts_inhibitor(&ctrl_win, keysyms::KEY_Escape));
        let none = modifiers(false, false, false, false);
        assert!(!toggles_shortcuts_inhibitor(&none, keysyms::KEY_Escape));
    }
}
