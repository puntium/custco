//! Pens and the tablets they draw on, through the tablet protocol, which tells a client about
//! pressure, tilt and the rest of what a pen has over a mouse.
//!
//! A tablet covers the screen the pointer is on, and the pointer goes along with the pen, so
//! the cursor shows where the pen is and whatever follows the pointer follows the pen. Putting
//! the tip down on a window focuses it, as a click does. custco's own controls, like title
//! bars and the task bar, only answer to the mouse.

use smithay::{
    backend::input::{
        Device, DeviceCapability, Event, InputBackend, ProximityState, TabletToolButtonEvent,
        TabletToolEvent, TabletToolProximityEvent, TabletToolTipEvent, TabletToolTipState,
    },
    delegate_tablet_manager,
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::tablet_manager::{TabletDescriptor, TabletSeatTrait},
};

use crate::{layers::Under, state::State};

impl State {
    /// Call when an input device is plugged in, in case it's a tablet.
    pub fn tablet_device_added(&mut self, device: &impl Device) {
        if device.has_capability(DeviceCapability::TabletTool) {
            tracing::info!(name = device.name(), "tablet added");
            self.seat
                .tablet_seat()
                .add_tablet::<Self>(&self.display_handle, &TabletDescriptor::from(device));
        }
    }

    /// Call when an input device is unplugged, in case it's a tablet.
    pub fn tablet_device_removed(&mut self, device: &impl Device) {
        if device.has_capability(DeviceCapability::TabletTool) {
            let tablet_seat = self.seat.tablet_seat();
            tablet_seat.remove_tablet(&TabletDescriptor::from(device));
            // Its pens went with it, if it was the last.
            if tablet_seat.count_tablets() == 0 {
                tablet_seat.clear_tools();
            }
        }
    }

    /// Where on the screens a pen is, from where it is on its tablet.
    fn pen_location<I: InputBackend>(
        &self,
        event: &impl TabletToolEvent<I>,
    ) -> Option<Point<f64, Logical>> {
        let output = self.output_at(self.pointer_location())?;
        let geometry = self.space.output_geometry(output)?;
        Some(event.position_transformed(geometry.size) + geometry.loc.to_f64())
    }

    pub fn on_tablet_tool_axis<I: InputBackend>(&mut self, event: I::TabletToolAxisEvent) {
        let Some(location) = self.pen_location(&event) else {
            return;
        };
        let tablet_seat = self.seat.tablet_seat();
        let tablet = tablet_seat.get_tablet(&TabletDescriptor::from(&event.device()));
        let tool = tablet_seat.get_tool(&event.tool());
        self.move_pointer(location, event.time_msec());
        let (Some(tablet), Some(tool)) = (tablet, tool) else {
            return;
        };
        if event.pressure_has_changed() {
            tool.pressure(event.pressure());
        }
        if event.distance_has_changed() {
            tool.distance(event.distance());
        }
        if event.tilt_has_changed() {
            tool.tilt(event.tilt());
        }
        if event.slider_has_changed() {
            tool.slider_position(event.slider_position());
        }
        if event.rotation_has_changed() {
            tool.rotation(event.rotation());
        }
        if event.wheel_has_changed() {
            tool.wheel(event.wheel_delta(), event.wheel_delta_discrete());
        }
        let under = self.under(location).and_then(Under::into_surface);
        tool.motion(
            location,
            under,
            &tablet,
            SERIAL_COUNTER.next_serial(),
            event.time_msec(),
        );
    }

    pub fn on_tablet_tool_proximity<I: InputBackend>(
        &mut self,
        event: I::TabletToolProximityEvent,
    ) {
        let Some(location) = self.pen_location(&event) else {
            return;
        };
        let tablet_seat = self.seat.tablet_seat();
        let dh = self.display_handle.clone();
        let tool = tablet_seat.add_tool::<Self>(self, &dh, &event.tool());
        let tablet = tablet_seat.get_tablet(&TabletDescriptor::from(&event.device()));
        self.move_pointer(location, event.time_msec());
        match event.state() {
            ProximityState::In => {
                let under = self.under(location).and_then(Under::into_surface);
                if let (Some(under), Some(tablet)) = (under, tablet) {
                    tool.proximity_in(
                        location,
                        under,
                        &tablet,
                        SERIAL_COUNTER.next_serial(),
                        event.time_msec(),
                    );
                }
            }
            ProximityState::Out => tool.proximity_out(event.time_msec()),
        }
    }

    pub fn on_tablet_tool_tip<I: InputBackend>(&mut self, event: I::TabletToolTipEvent) {
        let Some(tool) = self.seat.tablet_seat().get_tool(&event.tool()) else {
            return;
        };
        match event.tip_state() {
            TabletToolTipState::Down => {
                let serial = SERIAL_COUNTER.next_serial();
                match self.under(self.pointer_location()) {
                    Some(Under::Window(window, _)) => self.focus_window(&window, serial),
                    Some(Under::Layer(layer, _)) => self.focus_pressed_layer(&layer, serial),
                    _ => {}
                }
                tool.tip_down(serial, event.time_msec());
            }
            TabletToolTipState::Up => tool.tip_up(event.time_msec()),
        }
    }

    pub fn on_tablet_tool_button<I: InputBackend>(&mut self, event: I::TabletToolButtonEvent) {
        if let Some(tool) = self.seat.tablet_seat().get_tool(&event.tool()) {
            tool.button(
                event.button(),
                event.button_state(),
                SERIAL_COUNTER.next_serial(),
                event.time_msec(),
            );
        }
    }
}

delegate_tablet_manager!(State);
