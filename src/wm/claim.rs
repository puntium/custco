//! Who has the say on where a window is and how big it is.
//!
//! Several things place a window: the user dragging it about or pulling at its edges, a snap
//! to part of the screen, a client asking to be fullscreen. Only one of them has the say at a
//! time, and that one is the window's `Claim`, kept in its user data. Each kind of claim is
//! looked after by a module of its own, which knows what it keeps and what to do with the
//! window on its account. This is where one claim gives way to another, so that none of
//! those modules has to know what the others keep or remember to clear it away:
//!
//! - `Free`: nothing has it. It's wherever it was last put, by the cascade, the user or a
//!   layout, and `crate::wm::fit` keeps it within the room on its screen.
//! - `Snapped`: in a half or a quarter of the screen, or maximized, with the place it goes
//!   back to (`crate::wm::snap`).
//! - `Fullscreen`: covering an output, with the place and the snap it goes back to
//!   (`crate::wm::fullscreen`). Nothing else takes a window that's fullscreen: it isn't dragged,
//!   resized, snapped or fitted until it has left.
//! - `Moved`: where a drag or a two-finger scroll has taken it, squeezed against a side or
//!   not, for as long as that's what it was last (`crate::wm::squeeze`). A move makes wherever it
//!   leaves the window its unsnapped place, so there's no snap under it.
//! - `Resized`: being pulled at by an edge, with the sides opposite held still until its
//!   client has drawn at the last size asked (`crate::wm::resize`). A press on the edge of a
//!   snapped window leaves the snap `under` it, since the window hasn't gone anywhere yet,
//!   and the first movement forgets it.
//!
//! What a claim gives way to:
//!
//! - Putting the window in a place (`Claim::place`), snapped or not, ends a move or a resize.
//! - Going fullscreen (`Claim::enter_fullscreen`) sets the window's snap aside and ends a move
//!   or a resize. Leaving it (`Claim::leave_fullscreen`) hands back what was set aside.
//! - A move starting (`Claim::begin_move`) ends a resize, and one that gets anywhere
//!   (`Claim::moved`) ends everything but fullscreen.
//! - A resize starting (`Claim::begin_resize`) ends a move, and keeps a snap until it moves.
//! - Going off screen, and being fitted to the room there is, end a move or a resize
//!   (`Claim::drop_drag`), and leave a snap as it is.
//!
//! Each time a window commits, the one with the claim puts the window where it belongs at
//! whatever size it has drawn, in `State::window_committed`.
//!
//! Two things that bear on a window's place aren't claims. A layout that arranges its windows
//! (`State::is_placed_by_layout`) says where they go whenever it's arranged, and they can be
//! moved, resized and snapped in between like any other. And a window put back where it was
//! on a screen (`crate::wm::screen_memory`) is waiting to draw at the size it had there, whatever
//! has the claim on it, which is kept here beside the claim.

use std::cell::{Cell, RefCell};

use smithay::{
    desktop::Window,
    output::Output,
    utils::{Logical, Rectangle, Serial},
};

use crate::{
    state::State,
    wm::fit,
    wm::fullscreen::Fullscreen,
    wm::resize::{has_committed, Anchor},
    wm::snap::Snapped,
    wm::squeeze::Moved,
};

/// What has the say on a window's place and size.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Claim {
    #[default]
    Free,
    Snapped(Snapped),
    Fullscreen(Fullscreen),
    Moved(Moved),
    Resized {
        anchor: Anchor,
        /// The snap the window still has, until the resize first changes its size.
        under: Option<Snapped>,
    },
}

impl Claim {
    /// How the window is snapped, if it is.
    pub fn snap(&self) -> Option<Snapped> {
        match self {
            Claim::Snapped(snapped) => Some(*snapped),
            Claim::Resized { under, .. } => *under,
            Claim::Free | Claim::Fullscreen(_) | Claim::Moved(_) => None,
        }
    }

    /// The output the window is fullscreen on, if it is.
    pub fn fullscreen_output(&self) -> Option<&Output> {
        match self {
            Claim::Fullscreen(fullscreen) => Some(&fullscreen.output),
            _ => None,
        }
    }

    /// Whether the window's place is worked out from its screen: covering it, or snapped to
    /// part of it, which a resize that hasn't moved it yet leaves it. Such a window isn't
    /// placed or fitted like one that's wherever it was put.
    pub fn has_place(&self) -> bool {
        match self {
            Claim::Fullscreen(_) | Claim::Snapped(_) => true,
            Claim::Resized { under, .. } => under.is_some(),
            Claim::Free | Claim::Moved(_) => false,
        }
    }

    /// Whether a drag is still settling where the window is: a resize that's holding its far
    /// sides, or a move that its client hasn't caught up with. Where it is meanwhile isn't
    /// somewhere it's meant to stay.
    pub fn is_in_flight(&self) -> bool {
        match self {
            Claim::Resized { .. } => true,
            Claim::Moved(moved) => moved.is_laying_out(),
            Claim::Free | Claim::Snapped(_) | Claim::Fullscreen(_) => false,
        }
    }

    /// What's left when a resize lets go: the snap it never moved the window out of, or
    /// nothing.
    fn under(under: Option<Snapped>) -> Self {
        under.map_or(Claim::Free, Claim::Snapped)
    }

    /// Puts the window in `snapped`'s place, or with none, somewhere of its own. Whatever a
    /// move or a resize had of it is over. A fullscreen window has to leave fullscreen first.
    pub fn place(&mut self, snapped: Option<Snapped>) {
        if !matches!(self, Claim::Fullscreen(_)) {
            *self = Self::under(snapped);
        }
    }

    /// Makes wherever the window is its unsnapped place, and returns the snap it had.
    pub fn forget_snap(&mut self) -> Option<Snapped> {
        match self {
            Claim::Snapped(snapped) => {
                let snapped = *snapped;
                *self = Claim::Free;
                Some(snapped)
            }
            Claim::Resized { under, .. } => under.take(),
            Claim::Free | Claim::Fullscreen(_) | Claim::Moved(_) => None,
        }
    }

    /// Makes the window fullscreen on `output`, or moves it there if it's fullscreen already.
    /// `before` is where it is, title bar left out, for it to go back to.
    pub fn enter_fullscreen(&mut self, output: Output, before: Rectangle<i32, Logical>) {
        if let Claim::Fullscreen(fullscreen) = self {
            fullscreen.output = output;
            return;
        }
        *self = Claim::Fullscreen(Fullscreen {
            output,
            before,
            set_aside: self.snap(),
        });
    }

    /// Takes the window out of fullscreen, if it's in it, and returns what it goes back to.
    /// It's free until it's put there.
    pub fn leave_fullscreen(&mut self) -> Option<Fullscreen> {
        match std::mem::take(self) {
            Claim::Fullscreen(fullscreen) => Some(fullscreen),
            other => {
                *self = other;
                None
            }
        }
    }

    /// Lets a move of the window start, which takes it from a resize. Returns whether it
    /// can, which a fullscreen window's can't. A window moved before picks up from that.
    pub fn begin_move(&mut self) -> bool {
        match self {
            Claim::Fullscreen(_) => false,
            Claim::Resized { under, .. } => {
                *self = Self::under(*under);
                true
            }
            Claim::Free | Claim::Snapped(_) | Claim::Moved(_) => true,
        }
    }

    /// Has a move take the window to where `moved` has it.
    pub fn moved(&mut self, moved: Moved) {
        if !matches!(self, Claim::Fullscreen(_)) {
            *self = Claim::Moved(moved);
        }
    }

    /// Lets a resize of the window start, holding its far sides with `anchor`, which takes
    /// it from a move. Returns whether it can, which a fullscreen window's can't.
    pub fn begin_resize(&mut self, anchor: Anchor) -> bool {
        if matches!(self, Claim::Fullscreen(_)) {
            return false;
        }
        *self = Claim::Resized {
            anchor,
            under: self.snap(),
        };
        true
    }

    /// Call when a resize's drag ends. `last` is the configure that ended it, which its hold
    /// on the far sides lasts until the client has drawn for. With none, the window never
    /// changed and no commit is coming, so the hold ends now.
    pub fn end_resize(&mut self, last: Option<Serial>) {
        match (self, last) {
            (Claim::Resized { anchor, .. }, Some(serial)) => anchor.wait_for(serial),
            (claim, None) => claim.drop_anchor(),
            _ => {}
        }
    }

    /// Ends a resize's hold on the window's far sides.
    pub fn drop_anchor(&mut self) {
        if let Claim::Resized { under, .. } = self {
            *self = Self::under(*under);
        }
    }

    /// Forgets what a move or a resize had of the window, for when something else is placing
    /// it or it's going off screen.
    pub fn drop_drag(&mut self) {
        self.drop_anchor();
        if matches!(self, Claim::Moved(_)) {
            *self = Claim::Free;
        }
    }
}

/// What's kept in a window's user data: its claim, and whether it's waiting to draw at the
/// size it was put back at.
#[derive(Default)]
struct Held {
    claim: RefCell<Claim>,
    /// The configure that asked for the size the window had on the screen it was put back
    /// on, until the client has drawn at it.
    restoring: Cell<Option<Serial>>,
}

fn held(window: &Window) -> &Held {
    window.user_data().get_or_insert(Held::default)
}

/// What has the say on `window`'s place and size, as it stands now.
pub fn of(window: &Window) -> Claim {
    held(window).claim.borrow().clone()
}

/// Changes what has the say on `window`'s place and size, through one of `Claim`'s
/// transitions, or lets the module that looks after the claim update what it keeps.
pub fn change<T>(window: &Window, change: impl FnOnce(&mut Claim) -> T) -> T {
    change(&mut held(window).claim.borrow_mut())
}

/// Notes that `window` has been put back where it was on a screen, with `serial` the
/// configure asking for the size it had there.
pub fn await_restore(window: &Window, serial: Option<Serial>) {
    held(window).restoring.set(serial);
}

/// Whether `window` has been put back where it was on a screen and hasn't drawn at its size
/// there yet. Until it has, the size it's drawn at says nothing about whether it fits.
pub fn is_being_restored(window: &Window) -> bool {
    let restoring = &held(window).restoring;
    let waiting = restoring
        .get()
        .is_some_and(|serial| !has_committed(window, serial));
    if !waiting {
        restoring.set(None);
    }
    waiting
}

impl State {
    /// Call after a window commits, to keep it where it belongs at whatever it has drawn.
    ///
    /// A window that has just appeared is given its place and what the window rules have
    /// for it first, which is when either is decided. Then whatever has the claim on the
    /// window puts it right for the size it has now. A fullscreen window is centred on its
    /// output, one being resized has its far sides held still, and one that's catching up
    /// with a move is laid out against where the move put it. Anything else is where it
    /// should be, and all there is to do is fit a window that isn't snapped to its screen,
    /// if it has changed size. Last, a window that's going along with a drag and drop
    /// follows the pointer, wherever the rest of this left it.
    pub fn window_committed(&mut self, window: &Window) {
        self.place_new_window(window);
        self.apply_window_rules(window);

        let resized = fit::size_change(window);
        match of(window) {
            Claim::Fullscreen(fullscreen) => self.center_fullscreen(window, &fullscreen.output),
            Claim::Resized { anchor, .. } => self.hold_far_sides(window, anchor),
            Claim::Moved(moved) if moved.is_laying_out() => self.lay_out_moved(window),
            Claim::Snapped(_) => {}
            Claim::Free | Claim::Moved(_) => {
                if let Some(change) = resized {
                    self.fit_resized(window, change);
                }
            }
        }

        self.follow_toplevel_drag(self.pointer_location());
    }
}

#[cfg(test)]
mod tests {
    use smithay::{
        output::{PhysicalProperties, Subpixel},
        reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
        utils::SERIAL_COUNTER,
    };

    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn output(name: &str) -> Output {
        Output::new(
            name.to_owned(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "custco".into(),
                model: "test".into(),
            },
        )
    }

    fn maximized() -> Snapped {
        Snapped::maximized_from(rect(100, 100, 400, 300))
    }

    fn anchor() -> Anchor {
        Anchor::new(ResizeEdge::TopLeft, (500, 400).into())
    }

    fn moved(laying_out: bool) -> Moved {
        Moved::resting_at(rect(0, 100, 200, 400), laying_out)
    }

    fn resized(under: Option<Snapped>) -> Claim {
        Claim::Resized {
            anchor: anchor(),
            under,
        }
    }

    fn fullscreen() -> Claim {
        let mut claim = Claim::Snapped(maximized());
        claim.enter_fullscreen(output("a"), rect(10, 50, 980, 640));
        claim
    }

    /// Every kind of claim a window can be under.
    fn every_claim() -> Vec<Claim> {
        vec![
            Claim::Free,
            Claim::Snapped(maximized()),
            fullscreen(),
            Claim::Moved(moved(true)),
            Claim::Moved(moved(false)),
            resized(None),
            resized(Some(maximized())),
        ]
    }

    #[test]
    fn placing_a_window_ends_a_move_or_a_resize() {
        for mut claim in [Claim::Moved(moved(true)), resized(Some(maximized()))] {
            claim.place(None);
            assert_eq!(claim, Claim::Free);
        }
        let mut claim = resized(None);
        claim.place(Some(maximized()));
        assert_eq!(claim, Claim::Snapped(maximized()));
    }

    #[test]
    fn only_leaving_fullscreen_ends_it() {
        let before = fullscreen();
        let mut claim = before.clone();
        claim.place(None);
        claim.moved(moved(true));
        claim.drop_drag();
        claim.end_resize(None);
        assert_eq!(claim.forget_snap(), None);
        assert!(!claim.begin_move());
        assert!(!claim.begin_resize(anchor()));
        assert_eq!(claim, before);

        let back = claim.leave_fullscreen().expect("it was fullscreen");
        assert_eq!(back.set_aside, Some(maximized()));
        assert_eq!(back.before, rect(10, 50, 980, 640));
        assert_eq!(claim, Claim::Free);
    }

    #[test]
    fn going_fullscreen_sets_the_snap_aside_and_ends_a_drag() {
        for claim in every_claim() {
            let snap = claim.snap();
            let was_fullscreen = claim.fullscreen_output().is_some();
            let mut claim = claim;
            claim.enter_fullscreen(output("b"), rect(0, 0, 10, 10));
            let Claim::Fullscreen(fullscreen) = claim else {
                panic!("it went fullscreen");
            };
            assert_eq!(fullscreen.output.name(), "b");
            if was_fullscreen {
                // Moving to another output keeps what there is to go back to.
                assert_eq!(fullscreen.before, rect(10, 50, 980, 640));
                assert_eq!(fullscreen.set_aside, Some(maximized()));
            } else {
                assert_eq!(fullscreen.before, rect(0, 0, 10, 10));
                assert_eq!(fullscreen.set_aside, snap);
            }
        }
    }

    #[test]
    fn leaving_fullscreen_is_only_for_fullscreen_windows() {
        for mut claim in every_claim() {
            let before = claim.clone();
            if claim.fullscreen_output().is_none() {
                assert_eq!(claim.leave_fullscreen(), None);
                assert_eq!(claim, before);
            }
        }
    }

    #[test]
    fn a_move_takes_over_from_a_resize_and_leaves_the_rest() {
        let mut claim = resized(None);
        assert!(claim.begin_move());
        assert_eq!(claim, Claim::Free);

        // The snap lasts until the move gets somewhere.
        let mut claim = resized(Some(maximized()));
        assert!(claim.begin_move());
        assert_eq!(claim, Claim::Snapped(maximized()));
        claim.moved(moved(true));
        assert_eq!(claim, Claim::Moved(moved(true)));

        // A window moved before is still as that move left it, to pick up from.
        let mut claim = Claim::Moved(moved(false));
        assert!(claim.begin_move());
        assert_eq!(claim, Claim::Moved(moved(false)));
    }

    #[test]
    fn a_resize_takes_over_from_a_move_and_keeps_a_snap_until_it_moves() {
        let mut claim = Claim::Moved(moved(false));
        assert!(claim.begin_resize(anchor()));
        assert_eq!(claim, resized(None));

        let mut claim = Claim::Snapped(maximized());
        assert!(claim.begin_resize(anchor()));
        assert_eq!(claim, resized(Some(maximized())));
        assert_eq!(claim.snap(), Some(maximized()));
        assert_eq!(claim.forget_snap(), Some(maximized()));
        assert_eq!(claim, resized(None));
    }

    #[test]
    fn a_resize_that_changed_nothing_leaves_the_window_as_it_was() {
        let mut claim = resized(Some(maximized()));
        claim.end_resize(None);
        assert_eq!(claim, Claim::Snapped(maximized()));

        let mut claim = resized(None);
        claim.end_resize(None);
        assert_eq!(claim, Claim::Free);
    }

    #[test]
    fn a_resize_holds_on_until_its_last_size_is_drawn() {
        let serial = SERIAL_COUNTER.next_serial();
        let mut claim = resized(None);
        claim.end_resize(Some(serial));
        let mut waiting = anchor();
        waiting.wait_for(serial);
        let held = Claim::Resized {
            anchor: waiting,
            under: None,
        };
        assert_eq!(claim, held);
        claim.drop_anchor();
        assert_eq!(claim, Claim::Free);
    }

    #[test]
    fn the_end_of_a_resize_means_nothing_to_anything_else() {
        let serial = SERIAL_COUNTER.next_serial();
        for claim in every_claim() {
            if matches!(claim, Claim::Resized { .. }) {
                continue;
            }
            for last in [None, Some(serial)] {
                let mut ended = claim.clone();
                ended.end_resize(last);
                assert_eq!(ended, claim);
            }
        }
    }

    #[test]
    fn forgetting_a_snap_leaves_the_window_free_where_it_is() {
        let mut claim = Claim::Snapped(maximized());
        assert_eq!(claim.forget_snap(), Some(maximized()));
        assert_eq!(claim, Claim::Free);

        for mut claim in [Claim::Free, Claim::Moved(moved(true)), resized(None)] {
            let before = claim.clone();
            assert_eq!(claim.forget_snap(), None);
            assert_eq!(claim, before);
        }
    }

    #[test]
    fn dropping_a_drag_keeps_a_snap() {
        let dropped = |mut claim: Claim| {
            claim.drop_drag();
            claim
        };
        assert_eq!(dropped(Claim::Moved(moved(true))), Claim::Free);
        assert_eq!(dropped(resized(None)), Claim::Free);
        assert_eq!(
            dropped(resized(Some(maximized()))),
            Claim::Snapped(maximized())
        );
        assert_eq!(
            dropped(Claim::Snapped(maximized())),
            Claim::Snapped(maximized())
        );
        assert_eq!(dropped(Claim::Free), Claim::Free);
    }

    #[test]
    fn a_window_has_a_place_when_its_snapped_or_fullscreen() {
        let with_place: Vec<bool> = every_claim().iter().map(Claim::has_place).collect();
        assert_eq!(with_place, [false, true, true, false, false, false, true]);
    }

    #[test]
    fn a_window_is_in_flight_while_a_drag_is_settling() {
        let in_flight: Vec<bool> = every_claim().iter().map(Claim::is_in_flight).collect();
        assert_eq!(in_flight, [false, false, false, true, false, true, true]);
    }
}
