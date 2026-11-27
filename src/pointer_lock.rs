//! Pointer constraints: a client locking the pointer where it is, or keeping it inside one of
//! its surfaces. A locked pointer stays put and the client goes by how far the mouse moves
//! instead (the relative-pointer protocol), which is how games and remote desktops such as
//! Moonlight take the mouse over, and how a web page does with the Pointer Lock API.
//!
//! A client can ask whenever it likes, and what it asks for only takes hold while the pointer
//! is over the surface and the surface's window has the keyboard. The ways out are the ways
//! of giving another window the keyboard, which all work whatever the pointer is doing, and
//! holding Win, which makes the pointer custco's own for as long as it's down.
//!
//! Nested, the host only says where the pointer is, not how far the mouse moved, so there's
//! nothing to go on while the pointer stands still. Constraints never take hold there, and
//! clients carry on as if they'd never asked.

use smithay::{
    delegate_pointer_constraints, delegate_relative_pointer,
    input::pointer::PointerHandle,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point},
    wayland::{
        compositor::{get_parent, RegionAttributes},
        pointer_constraints::{
            with_pointer_constraint, PointerConstraint, PointerConstraintsHandler,
        },
    },
};

use crate::{
    layers::Under,
    state::{State, SurfaceHit},
};

/// What a client has done to the pointer.
pub enum Hold {
    Free,
    /// It stays where it is.
    Locked,
    /// It stays on the surface, whose origin this is, and within the region if there is one.
    Confined(SurfaceHit, Option<RegionAttributes>),
}

fn root_of(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    root
}

impl State {
    /// The client surface the pointer is over and has as its focus, with its origin.
    fn pointed_surface(&self) -> Option<SurfaceHit> {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let focus = pointer.current_focus()?;
        self.under(pointer.current_location())
            .and_then(Under::into_surface)
            .filter(|(surface, _)| *surface == focus)
    }

    /// Whether clients get to constrain the pointer right now. A drag keeps it to itself, and
    /// so does Win.
    fn constraints_apply(&self) -> bool {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        self.backend.is_session() && !pointer.is_grabbed() && !self.win_held()
    }

    /// What holds the pointer at the moment.
    pub fn pointer_hold(&self) -> Hold {
        if !self.constraints_apply() {
            return Hold::Free;
        }
        let Some(hit) = self.pointed_surface() else {
            return Hold::Free;
        };
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        with_pointer_constraint(&hit.0, &pointer, |constraint| match constraint {
            Some(constraint) if constraint.is_active() => match &*constraint {
                PointerConstraint::Locked(_) => Hold::Locked,
                PointerConstraint::Confined(confined) => {
                    Hold::Confined(hit.clone(), confined.region().cloned())
                }
            },
            _ => Hold::Free,
        })
    }

    /// Where a confined pointer ends up heading from `current` to `target`: as far as it can
    /// get along each axis without leaving the surface or the region.
    pub fn confine_pointer(
        &self,
        (surface, origin): &SurfaceHit,
        region: Option<&RegionAttributes>,
        current: Point<f64, Logical>,
        target: Point<f64, Logical>,
    ) -> Point<f64, Logical> {
        let allowed = |pos: Point<f64, Logical>| {
            let on_surface = self
                .under(pos)
                .and_then(Under::into_surface)
                .is_some_and(|(under, _)| under == *surface);
            on_surface
                && region.is_none_or(|region| region.contains((pos - *origin).to_i32_floor()))
        };
        [
            target,
            Point::from((target.x, current.y)),
            Point::from((current.x, target.y)),
        ]
        .into_iter()
        .find(|pos| allowed(*pos))
        .unwrap_or(current)
    }

    /// Lets the constraint on the surface under the pointer take hold, if there's one waiting
    /// and the surface's window has the keyboard. Call when the pointer has moved, and when a
    /// client asks for a constraint.
    pub fn activate_pointer_constraint(&mut self) {
        if !self.constraints_apply() {
            return;
        }
        let Some((surface, origin)) = self.pointed_surface() else {
            return;
        };
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        let focused = keyboard.current_focus().map(|focus| root_of(&focus));
        if focused != Some(root_of(&surface)) {
            return;
        }
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let position = (pointer.current_location() - origin).to_i32_floor();
        with_pointer_constraint(&surface, &pointer, |constraint| {
            let Some(constraint) = constraint.filter(|constraint| !constraint.is_active()) else {
                return;
            };
            if constraint
                .region()
                .is_none_or(|region| region.contains(position))
            {
                constraint.activate();
            }
        });
    }

    /// Frees the pointer from whatever the surface it's over has done to it, for when the
    /// keyboard goes to another window, and when Win takes the pointer over. This asks the
    /// pointer what it's over, so it must never be called from inside one of Smithay's
    /// callbacks for the pointer or the keyboard, which hold their locks.
    pub fn release_pointer_constraint(&mut self) {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let Some(surface) = pointer.current_focus() else {
            return;
        };
        with_pointer_constraint(&surface, &pointer, |constraint| {
            if let Some(constraint) = constraint.filter(|constraint| constraint.is_active()) {
                constraint.deactivate();
            }
        });
    }

    /// Frees the pointer if the keyboard has changed hands since the last call. Call from the
    /// event loop, between events, where neither the keyboard nor the pointer is locked.
    pub fn settle_pointer_constraint(&mut self) {
        if std::mem::take(&mut self.pointer_release_owed) {
            self.release_pointer_constraint();
        }
    }
}

impl PointerConstraintsHandler for State {
    fn new_constraint(&mut self, _surface: &WlSurface, _pointer: &PointerHandle<Self>) {
        self.activate_pointer_constraint();
    }

    /// Where a client that has the pointer locked would like it to be when it lets go, which
    /// is where it has been drawing a cursor of its own.
    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        let active = with_pointer_constraint(surface, pointer, |constraint| {
            constraint.is_some_and(|constraint| constraint.is_active())
        });
        let origin = self
            .pointed_surface()
            .filter(|(pointed, _)| pointed == surface)
            .map(|(_, origin)| origin);
        if let Some(origin) = origin.filter(|_| active) {
            pointer.set_location(origin + location);
            self.queue_redraw();
        }
    }
}

delegate_pointer_constraints!(State);
delegate_relative_pointer!(State);
