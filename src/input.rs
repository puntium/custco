use std::{
    collections::{BTreeMap, HashSet},
    time::{Duration, Instant},
};

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device, Event, GestureBeginEvent,
        GestureEndEvent, GesturePinchUpdateEvent as _, GestureSwipeUpdateEvent as _, InputBackend,
        InputEvent, KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
        PointerMotionEvent,
    },
    desktop::Window,
    input::{
        keyboard::{keysyms, FilterResult, Keycode, Keysym, ModifiersState},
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
    config::DeviceId,
    layers::Under,
    protocols::pointer_lock::Hold,
    state::{BarPress, State, WindowPart},
    sys::brightness,
    ui::bar::BarPart,
    ui::overlay::{Claim, Command, Overlay},
    ui::super_hover::{HoverButton, Zone},
    ui::switcher,
    ui::titlebar::TitleButton,
    wm::grabs::BTN_LEFT,
    wm::scroll_move,
    wm::snap::Direction,
};

/// What a key press that custco keeps from the client does.
#[derive(Debug, PartialEq)]
enum Action {
    ToggleShortcutsInhibitor,
    /// What the key means to the overlay that took it (`crate::ui::overlay`).
    Overlay(Command),
    OpenTerminal,
    /// Win+Shift+Enter: a terminal with a layout of its own.
    OpenTerminalLayout,
    OpenLauncher,
    Snap(Direction),
    /// Win+1 and so on.
    GoToLayout(usize),
    SwitchVt(i32),
    Quit,
    Volume(VolumeKey),
    Brightness(i32),
}

/// What a volume key asks for and how to do it through WirePlumber without a configured command.
#[derive(Debug, PartialEq)]
struct VolumeKey {
    change: &'static str,
    default_command: &'static [&'static str],
}

impl VolumeKey {
    fn fill_in(&self, template: &[String]) -> Vec<String> {
        template
            .iter()
            .map(|argument| argument.replace("{change}", self.change))
            .collect()
    }
}

fn volume_key(keysym: u32) -> Option<VolumeKey> {
    Some(match keysym {
        keysyms::KEY_XF86AudioRaiseVolume => VolumeKey {
            change: "+10",
            default_command: &[
                "wpctl",
                "set-volume",
                "@DEFAULT_AUDIO_SINK@",
                "0.1+",
                "-l",
                "1.0",
            ],
        },
        keysyms::KEY_XF86AudioLowerVolume => VolumeKey {
            change: "-10",
            default_command: &["wpctl", "set-volume", "@DEFAULT_AUDIO_SINK@", "0.1-"],
        },
        keysyms::KEY_XF86AudioMute => VolumeKey {
            change: "mute",
            default_command: &["wpctl", "set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"],
        },
        keysyms::KEY_XF86AudioMicMute => VolumeKey {
            change: "mic-mute",
            default_command: &["wpctl", "set-mute", "@DEFAULT_AUDIO_SOURCE@", "toggle"],
        },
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
pub(crate) fn win_alone(modifiers: &ModifiersState) -> bool {
    modifiers.logo && !modifiers.shift && !modifiers.ctrl && !modifiers.alt
}

/// Whether `modifiers` are Win and Shift and nothing else.
fn win_shift(modifiers: &ModifiersState) -> bool {
    modifiers.logo && modifiers.shift && !modifiers.ctrl && !modifiers.alt
}

/// Whether this is Win+Escape, which turns the focused client's shortcuts inhibitor off and on.
fn toggles_shortcuts_inhibitor(modifiers: &ModifiersState, keysym: u32) -> bool {
    win_alone(modifiers) && keysym == keysyms::KEY_Escape
}

/// Whether `keysym` is a modifier key, like Shift or Win, rather than a key that modifiers
/// modify.
pub(crate) fn is_modifier(keysym: u32) -> bool {
    (keysyms::KEY_Shift_L..=keysyms::KEY_Hyper_R).contains(&keysym)
        || matches!(
            keysym,
            keysyms::KEY_ISO_Level3_Shift
                | keysyms::KEY_ISO_Level5_Shift
                | keysyms::KEY_Mode_switch
                | keysyms::KEY_Num_Lock
        )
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

/// Whether the client that has the keyboard inhibits custco's shortcuts.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Inhibitor {
    /// It has no inhibitor.
    None,
    /// It has one, which Win+Escape has turned off for now.
    Off,
    On,
}

/// An active group keeps its letter even if the config changes during a preview.
struct GroupKeys<'a> {
    bindings: &'a BTreeMap<char, String>,
    active: Option<char>,
}

fn group_letter(modifiers: &ModifiersState, sym: u32) -> Option<char> {
    if !modifiers.logo || modifiers.alt || modifiers.ctrl {
        return None;
    }
    let letter = char::from_u32(sym)?;
    letter
        .is_ascii_alphabetic()
        .then(|| letter.to_ascii_lowercase())
}

/// What a key going down or coming up does, if custco keeps it from the client. `None` is a
/// key that goes to the client. `is_up` says which overlays are up, and `goes_elsewhere`
/// whether Win and a number would bring up something other than what's up.
///
/// The key goes to the first of these that has a use for it:
/// - the overlays in the first run of `Overlay::KEY_ORDER`, which have their keys whatever
///   the client inhibits, a screenshot being set up even keys coming back up;
/// - the active group's letter and Escape, or Win+Escape to toggle the client's inhibitor;
/// - the overlays in the second run, which the client can't inhibit either;
/// - for a client that's inhibiting, Win and a number that has something else to bring up,
///   as the way out of a full screen view whose client inhibits, like kagami while it has the
///   keyboard grabbed. That client gets every other key;
/// - custco's shortcuts.
fn route_key(
    key_state: KeyState,
    modifiers: &ModifiersState,
    keysym: Keysym,
    is_up: impl Fn(Overlay) -> bool,
    inhibitor: Inhibitor,
    goes_elsewhere: impl Fn(usize) -> bool,
    groups: GroupKeys<'_>,
) -> Option<Action> {
    let sym = keysym.raw();
    let ask = |overlay: Overlay| overlay.key(is_up(overlay), key_state, modifiers, keysym);
    let kept = |claim: Claim| match claim {
        Claim::Take(command) => Some(Action::Overlay(command)),
        Claim::LetThrough => None,
    };
    let (first, second) = Overlay::KEY_ORDER;

    if let Some(claim) = first.into_iter().find_map(ask) {
        return kept(claim);
    }
    if key_state != KeyState::Pressed {
        return None;
    }
    let letter = group_letter(modifiers, sym);
    let group = |letter| {
        Action::Overlay(Command::Switcher(switcher::Key::Group {
            letter,
            backwards: modifiers.shift,
        }))
    };
    // The switcher owns Escape and its initiating letter until Super comes up.
    if let Some(active) = groups.active {
        if letter == Some(active) && inhibitor != Inhibitor::On {
            return Some(group(active));
        }
    } else if inhibitor != Inhibitor::None && toggles_shortcuts_inhibitor(modifiers, sym) {
        return Some(Action::ToggleShortcutsInhibitor);
    }
    if let Some(claim) = second.into_iter().find_map(ask) {
        return kept(claim);
    }
    if inhibitor == Inhibitor::On {
        let layout = layout_key(modifiers, sym).filter(|layout| goes_elsewhere(*layout));
        return layout.map(Action::GoToLayout);
    }
    if let Some(letter) = letter.filter(|c| groups.bindings.contains_key(c)) {
        // Only one switcher can own the release of Super.
        if !is_up(Overlay::LayoutSwitcher) {
            return Some(group(letter));
        }
    }
    shortcut(modifiers, keysym)
}

/// What a key press does as one of custco's own shortcuts, the ones a client can inhibit.
fn shortcut(modifiers: &ModifiersState, keysym: Keysym) -> Option<Action> {
    let sym = keysym.raw();
    if win_alone(modifiers) && sym == keysyms::KEY_Return {
        return Some(Action::OpenTerminal);
    }
    if win_shift(modifiers) && sym == keysyms::KEY_Return {
        return Some(Action::OpenTerminalLayout);
    }
    if win_alone(modifiers) && sym == keysyms::KEY_space {
        return Some(Action::OpenLauncher);
    }
    // The keys that bring the overlays up.
    if let Some(command) = Overlay::all().find_map(|overlay| overlay.shortcut(modifiers, keysym)) {
        return Some(Action::Overlay(command));
    }
    if modifiers.ctrl && modifiers.alt && sym == keysyms::KEY_BackSpace {
        return Some(Action::Quit);
    }
    if let Some(key) = volume_key(sym) {
        return Some(Action::Volume(key));
    }
    if let Some(change) = brightness_key_change(sym) {
        return Some(Action::Brightness(change));
    }
    if let Some(vt) = switch_vt_target(sym) {
        return Some(Action::SwitchVt(vt));
    }
    if let Some(layout) = layout_key(modifiers, sym) {
        return Some(Action::GoToLayout(layout));
    }
    let direction = arrow_direction(sym).filter(|_| win_alone(modifiers));
    direction.map(Action::Snap)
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

/// Presses custco is tracking until the key or button comes back up.
#[derive(Default)]
pub struct Presses {
    /// Direct jumps can change keyboard focus before the shortcut key comes back up.
    group_keys: HashSet<Keycode>,
    /// The title bar button the left button went down on, and its window, until it comes back
    /// up.
    pub title_button: Option<(Window, TitleButton)>,
    /// The last press on a title bar, which a second one soon after makes a double click.
    pub titlebar: Option<TitlebarPress>,
    /// The buttons whose presses custco kept from the clients, and whose releases it has to
    /// keep from them too.
    pub swallowed: Vec<u32>,
    /// The press on a window's button in the task bar that's still down.
    pub bar: Option<BarPress>,
}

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
        let double = self.presses.titlebar.take().is_some_and(|first| {
            first.window == *window && is_double_click(first.time, first.location, time, location)
        });
        // A third press starts over, rather than making another double click with the second.
        if !double {
            self.presses.titlebar = Some(TitlebarPress {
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
        self.protocols
            .idle_notifier_state
            .notify_activity(&self.seat);
    }

    /// Passes touchpad gestures on to the client under the pointer, through the pointer-gestures
    /// protocol.
    fn send_gesture(
        &mut self,
        send: impl FnOnce(&smithay::input::pointer::PointerHandle<Self>, &mut Self),
    ) {
        let pointer = self.pointer();
        send(&pointer, self);
    }

    /// Whether Win is held on its own, and custco's shortcuts aren't inhibited, so Win and the
    /// pointer together are for custco rather than the client.
    pub fn win_held(&self) -> bool {
        let keyboard = self.keyboard();
        let inhibited = keyboard
            .current_focus()
            .and_then(|surface| self.seat.keyboard_shortcuts_inhibitor_for_surface(&surface))
            .is_some_and(|inhibitor| inhibitor.is_active());
        !inhibited && win_alone(&keyboard.modifier_state())
    }

    fn on_key<I: InputBackend>(&mut self, event: I::KeyboardKeyEvent) {
        let keyboard = self.keyboard();
        let key_state = event.state();
        let code = event.key_code();
        let inhibitor = keyboard
            .current_focus()
            .and_then(|surface| self.seat.keyboard_shortcuts_inhibitor_for_surface(&surface));
        let inhibiting = match &inhibitor {
            None => Inhibitor::None,
            Some(inhibitor) if inhibitor.is_active() => Inhibitor::On,
            Some(_) => Inhibitor::Off,
        };

        let action = keyboard.input(
            self,
            code,
            key_state,
            SERIAL_COUNTER.next_serial(),
            event.time_msec(),
            |state, modifiers, keysym| {
                if key_state == KeyState::Released && state.presses.group_keys.remove(&code) {
                    return FilterResult::Intercept(None);
                }
                let action = route_key(
                    key_state,
                    modifiers,
                    keysym.modified_sym(),
                    |overlay| overlay.is_up(state),
                    inhibiting,
                    |layout| state.goes_elsewhere(layout),
                    GroupKeys {
                        bindings: &state.config.group_shortcuts,
                        active: state.switching_group(),
                    },
                );
                if matches!(
                    action,
                    Some(Action::Overlay(Command::Switcher(
                        switcher::Key::Group { .. }
                    )))
                ) {
                    state.presses.group_keys.insert(code);
                }
                match action {
                    Some(action) => FilterResult::Intercept(Some(action)),
                    None => FilterResult::Forward,
                }
            },
        );

        match action.flatten() {
            Some(Action::ToggleShortcutsInhibitor) => {
                if let Some(inhibitor) = inhibitor {
                    if inhibitor.is_active() {
                        inhibitor.inactivate();
                    } else {
                        inhibitor.activate();
                    }
                }
            }
            Some(Action::Overlay(command)) => command.run(self),
            Some(Action::OpenTerminal) => self.spawn_terminal(),
            Some(Action::OpenTerminalLayout) => self.spawn_terminal_layout(),
            Some(Action::OpenLauncher) => self.spawn_launcher(),
            Some(Action::Snap(direction)) => self.snap_focused_window(direction),
            Some(Action::GoToLayout(number)) => self.go_to_numbered(number),
            Some(Action::SwitchVt(vt)) => self.backend.change_vt(vt),
            Some(Action::Quit) => self.request_quit(),
            Some(Action::Volume(key)) => {
                if let Some(template) = &self.config.volume_command {
                    self.spawn_argv(&key.fill_in(template));
                } else {
                    self.spawn_argv(key.default_command);
                }
            }
            Some(Action::Brightness(change)) => self.change_brightness(change),
            None => {}
        }

        // An overlay that's up for as long as a modifier is held settles when it's let go.
        self.overlays_modifiers_changed(&keyboard.modifier_state());
    }

    /// Call when the user moves the pointer to `location`, for what's custco's own to follow
    /// it: the overlays, and a press on the task bar that may be dragging a button along it.
    fn pointer_moved_to(&mut self, location: Point<f64, Logical>) {
        self.overlays_pointer_moved(location);
        self.bar_pointer_moved(location);
    }

    fn on_pointer_motion<I: InputBackend>(&mut self, event: I::PointerMotionEvent) {
        self.end_scroll();
        let current = self.pointer_location();
        let pointer = self.pointer();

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
        self.pointer_moved_to(target);
        self.activate_pointer_constraint();
    }

    /// Where the pointer ends up heading from `current` to `target`. It can cross to another
    /// output, but stops at any edge with nothing beyond.
    pub fn constrain_pointer(
        &self,
        current: Point<f64, Logical>,
        target: Point<f64, Logical>,
    ) -> Option<Point<f64, Logical>> {
        let geometry = |pos| self.output_geometry_at(pos);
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
        self.pointer_moved_to(pos);
    }

    fn on_pointer_button<I: InputBackend>(&mut self, event: I::PointerButtonEvent) {
        self.end_scroll();
        let pointer = self.pointer();
        let serial = SERIAL_COUNTER.next_serial();
        let button = event.button_code();
        let state = event.state();
        let mut frame_press = None;
        let was_grabbed = pointer.is_grabbed();

        // An overlay that keeps the buttons to itself gets them before anything else, as a
        // screenshot being set up does.
        if self.overlays_button(button, state) {
            return;
        }

        // The client never saw this button go down, so it doesn't see it come up either.
        if state == ButtonState::Released {
            if let Some(index) = self.presses.swallowed.iter().position(|b| *b == button) {
                self.presses.swallowed.swap_remove(index);
                if button == BTN_LEFT {
                    self.release_bar_press();
                }
                return;
            }
        }

        if state == ButtonState::Pressed && !was_grabbed {
            let under = self.under(pointer.current_location());
            // The overlays that the press isn't on hear that it went down elsewhere.
            let on_overlay = match &under {
                Some(Under::Overlay(hit)) => Some(hit.overlay),
                _ => None,
            };
            let switching_group = self.switching_group().is_some();
            self.overlays_pressed_past(on_overlay);
            match under {
                // A click on an overlay is the overlay's, and goes no further.
                Some(Under::Overlay(hit)) => {
                    if button == BTN_LEFT {
                        hit.overlay.click(self, hit.item);
                    }
                    self.presses.swallowed.push(button);
                    return;
                }
                // So is a press on the task bar. What it does waits for the button to come
                // back up, since it may be the start of dragging a window's button along it.
                Some(Under::Bar(part)) => {
                    if let (BTN_LEFT, BarPart::Entry(index)) = (button, part) {
                        self.press_bar_entry(index);
                    }
                    self.presses.swallowed.push(button);
                    return;
                }
                Some(Under::Window(window, part)) => {
                    // With Win held, the left button is for the zone of the window it's in.
                    let zone = self
                        .super_hover()
                        .filter(|(hovered, _)| {
                            !switching_group && button == BTN_LEFT && *hovered == window
                        })
                        .map(|(_, zone)| zone);
                    self.focus_window(&window, serial);
                    match (zone, part) {
                        (Some(Zone::Button(pressed)), _) => {
                            match pressed {
                                HoverButton::OnTop => self.toggle_always_on_top(&window),
                                HoverButton::Remove => self.minimize(&window),
                            }
                            self.presses.swallowed.push(button);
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
                            self.presses.title_button = Some((window, pressed))
                        }
                        (None, part) => frame_press = Some((window, part)),
                    }
                }
                Some(Under::Layer(layer, _)) => self.focus_pressed_layer(&layer, serial),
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
        // Nothing scrolls under an overlay that covers the screens, and no window moves.
        if self.overlay_covers_screens() {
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

        let pointer = self.pointer();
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
    fn volume_keys_pass_the_requested_change_to_the_command() {
        let template = ["set-volume", "--change={change}", "one argument"].map(str::to_owned);
        for (sym, change) in [
            (keysyms::KEY_XF86AudioRaiseVolume, "--change=+10"),
            (keysyms::KEY_XF86AudioLowerVolume, "--change=-10"),
            (keysyms::KEY_XF86AudioMute, "--change=mute"),
            (keysyms::KEY_XF86AudioMicMute, "--change=mic-mute"),
        ] {
            let Some(Action::Volume(key)) = route(&[], Inhibitor::None, DOWN, &none(), sym) else {
                panic!("missed volume key {sym}");
            };
            assert_eq!(
                key.fill_in(&template),
                ["set-volume", change, "one argument"]
            );
            assert_eq!(route(&[], Inhibitor::On, DOWN, &none(), sym), None);
            assert_eq!(route(&[], Inhibitor::None, UP, &none(), sym), None);
        }
        assert_eq!(volume_key(keysyms::KEY_a), None);
    }

    #[test]
    fn volume_keys_default_to_wpctl() {
        let raise = volume_key(keysyms::KEY_XF86AudioRaiseVolume).unwrap();
        assert_eq!(
            raise.default_command,
            [
                "wpctl",
                "set-volume",
                "@DEFAULT_AUDIO_SINK@",
                "0.1+",
                "-l",
                "1.0"
            ]
        );
        let mic = volume_key(keysyms::KEY_XF86AudioMicMute).unwrap();
        assert_eq!(
            mic.default_command,
            ["wpctl", "set-mute", "@DEFAULT_AUDIO_SOURCE@", "toggle"]
        );
    }

    #[test]
    fn brightness_keys_are_caught() {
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
    fn win_alone_is_win_and_nothing_else() {
        assert!(win_alone(&modifiers(true, false, false, false)));
        assert!(!win_alone(&modifiers(true, true, false, true)));
        assert!(!win_alone(&modifiers(true, true, false, false)));
        assert!(!win_alone(&modifiers(true, false, true, false)));
        assert!(!win_alone(&modifiers(false, false, false, false)));
    }

    #[test]
    fn quitting_waits_for_a_second_press_within_the_time() {
        let start = Instant::now();
        assert!(!quit_pending(None, start));
        assert!(quit_pending(Some(start), start + Duration::from_secs(4)));
        assert!(!quit_pending(Some(start), start + QUIT_CONFIRM_TIME));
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
    fn win_escape_toggles_the_shortcuts_inhibitor() {
        let win = modifiers(true, false, false, false);
        assert!(toggles_shortcuts_inhibitor(&win, keysyms::KEY_Escape));
        assert!(!toggles_shortcuts_inhibitor(&win, keysyms::KEY_Return));
        let ctrl_win = modifiers(true, true, false, false);
        assert!(!toggles_shortcuts_inhibitor(&ctrl_win, keysyms::KEY_Escape));
        let none = modifiers(false, false, false, false);
        assert!(!toggles_shortcuts_inhibitor(&none, keysyms::KEY_Escape));
    }

    use crate::{ui::finder, ui::layout_switcher, ui::screenshot};

    const DOWN: KeyState = KeyState::Pressed;
    const UP: KeyState = KeyState::Released;

    /// What a key does with these overlays up, for a client that has `inhibitor`, when no
    /// number has anything else to bring up.
    fn route(
        up: &[Overlay],
        inhibitor: Inhibitor,
        key_state: KeyState,
        modifiers: &ModifiersState,
        keysym: u32,
    ) -> Option<Action> {
        route_key(
            key_state,
            modifiers,
            Keysym::new(keysym),
            |overlay| up.contains(&overlay),
            inhibitor,
            |_| false,
            GroupKeys {
                bindings: &BTreeMap::new(),
                active: None,
            },
        )
    }

    fn none() -> ModifiersState {
        modifiers(false, false, false, false)
    }

    fn win() -> ModifiersState {
        modifiers(true, false, false, false)
    }

    fn alt() -> ModifiersState {
        modifiers(false, false, false, true)
    }

    #[test]
    fn group_shortcuts_use_only_configured_letters_and_respect_inhibition() {
        let bindings = BTreeMap::from([('c', "work".to_owned()), ('s', "slack".to_owned())]);
        let press = |inhibitor, mods: &ModifiersState, sym, up: Option<Overlay>| {
            route_key(
                DOWN,
                mods,
                Keysym::new(sym),
                |o| Some(o) == up,
                inhibitor,
                |_| false,
                GroupKeys {
                    bindings: &bindings,
                    active: None,
                },
            )
        };
        let group = |letter, backwards| {
            Some(Action::Overlay(Command::Switcher(switcher::Key::Group {
                letter,
                backwards,
            })))
        };
        use Inhibitor::{Off, On};
        assert_eq!(press(On, &win(), keysyms::KEY_c, None), None);
        assert_eq!(press(Off, &win(), keysyms::KEY_c, None), group('c', false));
        assert_eq!(press(Off, &win(), keysyms::KEY_C, None), group('c', false));
        assert_eq!(press(Off, &win(), keysyms::KEY_s, None), group('s', false));
        assert_eq!(route(&[], Off, DOWN, &win(), keysyms::KEY_s), None);
        assert_eq!(press(Off, &win(), keysyms::KEY_d, None), None);
        assert_eq!(press(Off, &none(), keysyms::KEY_c, None), None);
        assert_eq!(
            press(
                Off,
                &modifiers(true, true, false, false),
                keysyms::KEY_c,
                None
            ),
            None
        );
        assert_eq!(
            press(
                Off,
                &modifiers(true, false, false, true),
                keysyms::KEY_c,
                None
            ),
            None
        );
        let shift = modifiers(true, false, true, false);
        assert_eq!(press(Off, &shift, keysyms::KEY_C, None), group('c', true));
        assert_eq!(
            press(Off, &win(), keysyms::KEY_c, Some(Overlay::LayoutSwitcher)),
            None
        );
        for overlay in [Overlay::Finder, Overlay::Switcher, Overlay::Screenshot] {
            assert_eq!(
                press(Off, &win(), keysyms::KEY_c, Some(overlay)),
                route(&[overlay], Off, DOWN, &win(), keysyms::KEY_c)
            );
        }
    }

    #[test]
    fn cycling_keeps_its_original_letter_across_reload_and_owns_escape() {
        let keys = BTreeMap::from([('k', "new".to_owned())]);
        let press = |state, sym| {
            route_key(
                state,
                &win(),
                Keysym::new(sym),
                |o| o == Overlay::Switcher,
                Inhibitor::Off,
                |_| false,
                GroupKeys {
                    bindings: &keys,
                    active: Some('c'),
                },
            )
        };
        let switch = |key| Some(Action::Overlay(Command::Switcher(key)));
        assert_eq!(
            press(DOWN, keysyms::KEY_c),
            switch(switcher::Key::Group {
                letter: 'c',
                backwards: false
            })
        );
        assert_eq!(press(DOWN, keysyms::KEY_k), switch(switcher::Key::Nothing));
        assert_eq!(
            press(DOWN, keysyms::KEY_Tab),
            switch(switcher::Key::Nothing)
        );
        assert_eq!(
            press(DOWN, keysyms::KEY_Escape),
            switch(switcher::Key::Cancel)
        );
        assert_eq!(press(UP, keysyms::KEY_Super_L), None);
    }

    #[test]
    fn a_screenshot_being_set_up_has_every_key_before_anything_else() {
        let up = [Overlay::Screenshot, Overlay::Switcher];
        let nothing = Some(Action::Overlay(Command::Screenshot(
            screenshot::Key::Nothing,
        )));
        for inhibitor in [Inhibitor::None, Inhibitor::On] {
            let route =
                |modifiers: &ModifiersState, keysym| route(&up, inhibitor, DOWN, modifiers, keysym);
            assert_eq!(route(&alt(), keysyms::KEY_Tab), nothing);
            assert_eq!(route(&win(), keysyms::KEY_Return), nothing);
            // Escape calls it off, with Win held or not.
            let cancel = Some(Action::Overlay(Command::Screenshot(
                screenshot::Key::Cancel,
            )));
            assert_eq!(route(&none(), keysyms::KEY_Escape), cancel);
            assert_eq!(route(&win(), keysyms::KEY_Escape), cancel);
            // Clients keep track of the modifiers.
            assert_eq!(route(&win(), keysyms::KEY_Super_L), None);
        }
        // Keys coming back up go to the client, but for Space, which it follows both ways.
        assert_eq!(
            route(&up, Inhibitor::None, UP, &none(), keysyms::KEY_a),
            None
        );
        assert_eq!(
            route(&up, Inhibitor::None, UP, &none(), keysyms::KEY_space),
            Some(Action::Overlay(Command::Screenshot(
                screenshot::Key::Space { held: false }
            )))
        );
    }

    #[test]
    fn the_finder_has_every_key_press_before_the_switchers_and_the_shortcuts() {
        let up = [Overlay::Finder, Overlay::LayoutSwitcher, Overlay::Switcher];
        let finder = |key| Some(Action::Overlay(Command::Finder(key)));
        for inhibitor in [Inhibitor::None, Inhibitor::On] {
            let route =
                |modifiers: &ModifiersState, keysym| route(&up, inhibitor, DOWN, modifiers, keysym);
            assert_eq!(
                route(&none(), keysyms::KEY_Escape),
                finder(finder::Key::Close)
            );
            assert_eq!(
                route(&none(), keysyms::KEY_Print),
                finder(finder::Key::Nothing)
            );
            assert_eq!(
                route(&alt(), keysyms::KEY_Tab),
                finder(finder::Key::Step(1))
            );
            assert_eq!(
                route(&win(), keysyms::KEY_Escape),
                finder(finder::Key::Close)
            );
            assert_eq!(route(&none(), keysyms::KEY_Shift_L), None);
        }
        // Keys coming back up go to the client.
        let finding = [Overlay::Finder];
        assert_eq!(
            route(&finding, Inhibitor::None, UP, &none(), keysyms::KEY_a),
            None
        );
    }

    #[test]
    fn the_layout_switchers_escape_comes_before_the_inhibitors() {
        let cancel = Some(Action::Overlay(Command::LayoutSwitcher(
            layout_switcher::Key::Cancel,
        )));
        let cycling = [Overlay::LayoutSwitcher];
        for inhibitor in [Inhibitor::Off, Inhibitor::On] {
            assert_eq!(
                route(&cycling, inhibitor, DOWN, &win(), keysyms::KEY_Escape),
                cancel
            );
            // With nothing cycling, Win+Escape is the inhibitor's.
            assert_eq!(
                route(&[], inhibitor, DOWN, &win(), keysyms::KEY_Escape),
                Some(Action::ToggleShortcutsInhibitor)
            );
        }
        // A client that inhibits nothing gets Win+Escape.
        assert_eq!(
            route(&[], Inhibitor::None, DOWN, &win(), keysyms::KEY_Escape),
            None
        );
        // The keys the layout switcher has no use for do what they always do.
        assert_eq!(
            route(&cycling, Inhibitor::None, DOWN, &win(), keysyms::KEY_Return),
            Some(Action::OpenTerminal)
        );
        assert_eq!(
            route(&cycling, Inhibitor::None, UP, &win(), keysyms::KEY_Escape),
            None
        );
    }

    #[test]
    fn the_inhibitors_escape_comes_before_the_window_switchers() {
        let switching = [Overlay::Switcher];
        assert_eq!(
            route(&switching, Inhibitor::On, DOWN, &win(), keysyms::KEY_Escape),
            Some(Action::ToggleShortcutsInhibitor)
        );
        let switcher = |key| Some(Action::Overlay(Command::Switcher(key)));
        assert_eq!(
            route(&switching, Inhibitor::On, DOWN, &alt(), keysyms::KEY_Escape),
            switcher(switcher::Key::Cancel)
        );
        // While it's up, the window switcher has every other key going down too, shortcuts
        // included, and none coming up.
        assert_eq!(
            route(
                &switching,
                Inhibitor::None,
                DOWN,
                &win(),
                keysyms::KEY_Return
            ),
            switcher(switcher::Key::Nothing)
        );
        assert_eq!(
            route(&switching, Inhibitor::None, UP, &alt(), keysyms::KEY_Tab),
            None
        );
    }

    #[test]
    fn a_client_that_inhibits_gets_the_shortcuts_but_not_alt_tab_or_a_way_out() {
        let route = |inhibitor, modifiers: &ModifiersState, keysym| {
            route(&[], inhibitor, DOWN, modifiers, keysym)
        };
        assert_eq!(route(Inhibitor::On, &win(), keysyms::KEY_Return), None);
        assert_eq!(route(Inhibitor::On, &win(), keysyms::KEY_Tab), None);
        assert_eq!(route(Inhibitor::On, &win(), keysyms::KEY_slash), None);
        assert_eq!(route(Inhibitor::On, &none(), keysyms::KEY_Print), None);
        assert_eq!(
            route(Inhibitor::On, &alt(), keysyms::KEY_Tab),
            Some(Action::Overlay(Command::Switcher(switcher::Key::Switch {
                backwards: false
            })))
        );
        // One whose inhibitor is turned off gets none of them.
        assert_eq!(
            route(Inhibitor::Off, &win(), keysyms::KEY_Return),
            Some(Action::OpenTerminal)
        );

        // Win and a number is the way out, when the number has something else to bring up.
        let numbered = |goes_elsewhere: bool| {
            route_key(
                DOWN,
                &win(),
                Keysym::new(keysyms::KEY_2),
                |_| false,
                Inhibitor::On,
                |layout| goes_elsewhere && layout == 1,
                GroupKeys {
                    bindings: &BTreeMap::new(),
                    active: None,
                },
            )
        };
        assert_eq!(numbered(true), Some(Action::GoToLayout(1)));
        assert_eq!(numbered(false), None);
    }

    #[test]
    fn the_keys_that_bring_overlays_up_are_among_the_shortcuts() {
        let route = |modifiers: &ModifiersState, keysym| {
            route(&[], Inhibitor::None, DOWN, modifiers, keysym)
        };
        assert_eq!(
            route(&none(), keysyms::KEY_Print),
            Some(Action::Overlay(Command::Screenshot(
                screenshot::Key::Toggle
            )))
        );
        assert_eq!(
            route(&win(), keysyms::KEY_slash),
            Some(Action::Overlay(Command::Finder(finder::Key::Open)))
        );
        assert_eq!(
            route(&win(), keysyms::KEY_Tab),
            Some(Action::Overlay(Command::LayoutSwitcher(
                layout_switcher::Key::Cycle { backwards: false }
            )))
        );
        assert_eq!(
            route(&win(), keysyms::KEY_Left),
            Some(Action::Snap(Direction::Left))
        );
        assert_eq!(route(&win(), keysyms::KEY_1), Some(Action::GoToLayout(0)));
        assert_eq!(route(&none(), keysyms::KEY_a), None);
        // Nothing but a screenshot being set up has a use for a key coming back up.
        assert_eq!(
            self::route(&[], Inhibitor::None, UP, &win(), keysyms::KEY_Return),
            None
        );
    }
}
