//! The overlays: what custco puts up over the screen for a while, and gives some of the
//! keyboard and the pointer to while it's there. The window switcher is one, and so are the
//! layout switcher, the window finder and the screenshot being set up.
//!
//! Each overlay is in a file of its own, which says what it keeps track of, what the keys
//! and the pointer do to it and how it's painted. This file is where they're all listed, and
//! the only place that has to know which ones there are: `crate::input` asks whichever are
//! here what they make of a key or a click, `crate::backend` moves them along each frame,
//! and `crate::ui::scene` draws them and finds them under the pointer.
//!
//! A new overlay takes a file of its own, a variant of [`Overlay`] with an arm in each of the
//! matches here, a place in [`Overlay::KEY_ORDER`], and a place in `crate::ui::scene::ORDER`,
//! which says what it's in front of and what it's behind. What it keeps track of goes in
//! [`Overlays`] and what paints it in [`OverlayPainters`].
//!
//! The task bar isn't one of these: it's there for as long as the desktop is up, and takes
//! nothing from the keyboard. Nor is the list of windows to summon, which is another
//! program's window.

use std::time::Instant;

use smithay::{
    backend::{
        input::{ButtonState, KeyState},
        renderer::gles::GlesRenderer,
    },
    desktop::Window,
    input::keyboard::{Keysym, ModifiersState},
    output::Output,
    utils::{Logical, Point, Rectangle},
};

use crate::{
    backend::Element,
    input::is_modifier,
    state::State,
    ui::finder::{self, Finder, FinderPainter, FinderView},
    ui::icons::IconCache,
    ui::layout_switcher::{self, LayoutSwitcherPainter, LayoutSwitcherView},
    ui::paint::TextPainter,
    ui::scene::{self, Stratum},
    ui::screenshot::{self, Screenshot, ScreenshotPainter, ScreenshotView},
    ui::switcher::{self, Switcher, SwitcherPainter, SwitcherView},
};

/// One of the overlays, whether or not it's up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overlay {
    /// The screenshot being set up (`crate::ui::screenshot`).
    Screenshot,
    /// The window finder (`crate::ui::finder`).
    Finder,
    /// The window switcher (`crate::ui::switcher`).
    Switcher,
    /// The layout switcher (`crate::ui::layout_switcher`), which is up while `crate::wm::layouts` is
    /// going through the layouts.
    LayoutSwitcher,
}

/// What the overlays that are up are keeping track of. The layout switcher has nothing here:
/// it shows where `crate::wm::layouts` has got to in going through the layouts.
#[derive(Default)]
pub struct Overlays {
    /// The screenshot being set up, from Print Screen until it's taken or called off.
    pub screenshot: Option<Screenshot>,
    /// The window finder, while Win+/ has it up.
    pub finder: Option<Finder>,
    /// The window switcher, while Alt+Tab has it up.
    pub switcher: Option<Switcher>,
}

/// What paints the overlays.
pub struct OverlayPainters {
    screenshot: ScreenshotPainter,
    finder: FinderPainter,
    switcher: SwitcherPainter,
    layout_switcher: LayoutSwitcherPainter,
}

impl OverlayPainters {
    pub fn new() -> Self {
        Self {
            screenshot: ScreenshotPainter::new(),
            finder: FinderPainter::new(),
            switcher: SwitcherPainter::new(),
            layout_switcher: LayoutSwitcherPainter::new(),
        }
    }
}

/// What a key means to the overlay that takes it, to be done once the keyboard is free again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Screenshot(screenshot::Key),
    Finder(finder::Key),
    Switcher(switcher::Key),
    LayoutSwitcher(layout_switcher::Key),
}

impl Command {
    pub fn run(self, state: &mut State) {
        match self {
            Command::Screenshot(key) => state.screenshot_key(key),
            Command::Finder(key) => state.finder_key(key),
            Command::Switcher(key) => state.switcher_key(key),
            Command::LayoutSwitcher(key) => state.layout_switcher_key(key),
        }
    }
}

/// What an overlay says about a key that it has a say on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Claim {
    /// The key is the overlay's, and the client never hears of it.
    Take(Command),
    /// The key goes to the client, and nothing behind the overlay gets a say on it.
    LetThrough,
}

/// What's at some point of an overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub overlay: Overlay,
    /// Which of the things it has in a row is there, counting along them: one of the window
    /// switcher's cells, or a card of the layout switcher's or the finder's. None of them is
    /// anywhere else on it.
    pub item: Option<usize>,
}

/// What an overlay shows in a frame.
pub enum View {
    Screenshot(ScreenshotView),
    Finder(FinderView),
    Switcher(SwitcherView),
    LayoutSwitcher(LayoutSwitcherView),
}

/// What an overlay has on a screen, front to back, in two runs: what goes in front of the
/// window it lifts (see [`View::lifted_window`]), and what goes behind that window.
#[derive(Default)]
pub struct Drawn {
    pub in_front: Vec<Element>,
    pub behind: Vec<Element>,
}

impl Overlay {
    /// The order the overlays are asked about a key in, in two runs. The first run is asked
    /// before Win+Escape gets to turn a client's shortcuts inhibitor off and on: a screenshot
    /// and the finder have the whole keyboard, and the layout switcher is up while Win is
    /// held, with Escape to call it off. The second run is asked after.
    pub const KEY_ORDER: ([Overlay; 3], [Overlay; 1]) = (
        [
            Overlay::Screenshot,
            Overlay::Finder,
            Overlay::LayoutSwitcher,
        ],
        [Overlay::Switcher],
    );

    /// The overlays from the front one back, as `crate::ui::scene::ORDER` has them.
    pub fn all() -> impl Iterator<Item = Overlay> {
        scene::ORDER
            .into_iter()
            .filter_map(|stratum| match stratum {
                Stratum::Overlay(overlay) => Some(overlay),
                _ => None,
            })
    }

    pub fn is_up(self, state: &State) -> bool {
        match self {
            Overlay::Screenshot => state.is_screenshotting(),
            Overlay::Finder => state.is_finding(),
            Overlay::Switcher => state.is_switching(),
            Overlay::LayoutSwitcher => state.is_cycling_layouts(),
        }
    }

    /// Whether it covers every screen while it's up, so that wherever the pointer is, it's on
    /// this, and nothing under it scrolls.
    pub fn covers_screens(self) -> bool {
        match self {
            Overlay::Screenshot | Overlay::Finder => true,
            Overlay::Switcher | Overlay::LayoutSwitcher => false,
        }
    }

    /// Whether what it shows changes by itself while it's up, so that it has to be drawn
    /// every frame even when nothing comes in. A screenshot being set up only changes as the
    /// pointer moves.
    pub fn moves_by_itself(self) -> bool {
        match self {
            Overlay::Finder | Overlay::Switcher | Overlay::LayoutSwitcher => true,
            Overlay::Screenshot => false,
        }
    }

    /// What it makes of a key going down or coming up, given whether it's `up`. `None` leaves
    /// the key to whatever is asked next.
    pub fn key(
        self,
        up: bool,
        key_state: KeyState,
        modifiers: &ModifiersState,
        keysym: Keysym,
    ) -> Option<Claim> {
        let pressed = key_state == KeyState::Pressed;
        let taken = |command: Option<Command>| command.map_or(Claim::LetThrough, Claim::Take);
        match self {
            // A screenshot being set up has the whole keyboard, keys coming up included.
            Overlay::Screenshot => {
                up.then(|| taken(screenshot::key(key_state, keysym.raw()).map(Command::Screenshot)))
            }
            // So does the finder, for keys going down. Clients still keep track of the
            // modifiers.
            Overlay::Finder => (up && pressed).then(|| {
                let key =
                    (!is_modifier(keysym.raw())).then(|| finder::key_pressed(modifiers, keysym));
                taken(key.map(Command::Finder))
            }),
            // The layout switcher only has the keys that move it along and call it off. The
            // rest do what they always do.
            Overlay::LayoutSwitcher => layout_switcher::key(modifiers, keysym.raw())
                .filter(|_| up && pressed)
                .map(|key| Claim::Take(Command::LayoutSwitcher(key))),
            // Alt+Tab brings the window switcher up whatever the client inhibits, and once
            // it's up every key going down is its own.
            Overlay::Switcher => switcher::key(up, modifiers, keysym.raw())
                .filter(|_| pressed)
                .map(|key| Claim::Take(Command::Switcher(key))),
        }
    }

    /// What a key press does to it as one of custco's shortcuts, the ones a client can
    /// inhibit: this is the key that brings it up. Alt+Tab isn't one of these, since nothing
    /// inhibits it, so the window switcher has it in [`Overlay::key`].
    pub fn shortcut(self, modifiers: &ModifiersState, keysym: Keysym) -> Option<Command> {
        match self {
            Overlay::Screenshot => screenshot::shortcut(keysym.raw()).map(Command::Screenshot),
            Overlay::Finder => finder::shortcut(modifiers, keysym.raw()).map(Command::Finder),
            Overlay::LayoutSwitcher => {
                layout_switcher::shortcut(modifiers, keysym.raw()).map(Command::LayoutSwitcher)
            }
            Overlay::Switcher => None,
        }
    }

    /// Call after every key, with the modifiers that are down now. The switchers are up for
    /// as long as their modifier is held, and settle on what they've got to when it's let go.
    /// The key itself has gone to the client like any other, so it never sees the modifier
    /// stuck down.
    pub fn modifiers_changed(self, state: &mut State, modifiers: &ModifiersState) {
        match self {
            Overlay::Switcher if state.is_switching() && !modifiers.alt => state.finish_switch(),
            Overlay::LayoutSwitcher if state.is_cycling_layouts() && !modifiers.logo => {
                state.finish_layout_cycle()
            }
            Overlay::Screenshot | Overlay::Finder | Overlay::Switcher | Overlay::LayoutSwitcher => {
            }
        }
    }

    /// The part of it at `pos`, if it's up and it's there.
    pub fn hit(self, state: &State, pos: Point<f64, Logical>) -> Option<Hit> {
        let item = match self {
            Overlay::Screenshot => state.is_screenshotting().then_some(None),
            Overlay::Finder => state.is_finding().then(|| state.finder_under(pos)),
            Overlay::Switcher => state.switcher_under(pos).map(switcher::StripPart::cell),
            Overlay::LayoutSwitcher => state
                .layout_switcher_under(pos)
                .map(layout_switcher::Part::card),
        };
        item.map(|item| Hit {
            overlay: self,
            item,
        })
    }

    /// Call when the user moves the pointer to `location`.
    pub fn pointer_moved(self, state: &mut State, location: Point<f64, Logical>) {
        match self {
            Overlay::Screenshot => state.screenshot_pointer_moved(location),
            Overlay::Finder => state.finder_pointer_moved(location),
            Overlay::Switcher => state.switcher_pointer_moved(location),
            Overlay::LayoutSwitcher => {}
        }
    }

    /// A button going down or coming up, before anything else hears of it, even something
    /// that has grabbed the pointer. Returns whether the overlay kept it to itself. Only a
    /// screenshot being set up keeps any: a menu that's open stays open under it, to be in
    /// the screenshot. The others get their clicks through [`Overlay::click`].
    pub fn button(self, state: &mut State, button: u32, button_state: ButtonState) -> bool {
        match self {
            Overlay::Screenshot => state.screenshot_button(button, button_state),
            Overlay::Finder | Overlay::Switcher | Overlay::LayoutSwitcher => false,
        }
    }

    /// A click of the left button on it, at the part [`Overlay::hit`] gave.
    pub fn click(self, state: &mut State, item: Option<usize>) {
        match self {
            Overlay::Finder => state.click_finder(item),
            Overlay::Switcher => state.click_switcher(item),
            Overlay::LayoutSwitcher => state.click_layout_switcher(item),
            // Its buttons never get this far.
            Overlay::Screenshot => {}
        }
    }

    /// A button going down somewhere that isn't on it. A click anywhere but on the window
    /// switcher picks a window itself, so the switcher has nothing left to do. What was
    /// clicked is in the layout it's showing, which stays.
    pub fn pressed_elsewhere(self, state: &mut State) {
        match self {
            Overlay::Switcher => state.leave_switch(),
            Overlay::Screenshot | Overlay::Finder | Overlay::LayoutSwitcher => {}
        }
    }

    /// Call each frame, whether or not it's up. The window switcher has windows to fade back
    /// in after it's gone.
    pub fn tick(self, state: &mut State, now: Instant) {
        match self {
            Overlay::Finder => state.finder_tick(now),
            Overlay::Switcher => state.switcher_tick(now),
            Overlay::Screenshot | Overlay::LayoutSwitcher => {}
        }
    }

    /// What it shows in a frame drawn at `now`, if it's up.
    pub fn view(self, state: &State, now: Instant) -> Option<View> {
        match self {
            Overlay::Screenshot => state.screenshot_view().map(View::Screenshot),
            Overlay::Finder => state.finder_view().map(View::Finder),
            Overlay::Switcher => state.switcher_view().map(View::Switcher),
            Overlay::LayoutSwitcher => state.layout_switcher_view(now).map(View::LayoutSwitcher),
        }
    }

    /// Call when a frame is drawn without it, to let go of what was painted for it that's
    /// worth letting go of.
    pub fn put_away(self, painters: &mut OverlayPainters) {
        match self {
            Overlay::Finder => painters.finder.put_away(),
            Overlay::LayoutSwitcher => painters.layout_switcher.put_away(),
            Overlay::Screenshot | Overlay::Switcher => {}
        }
    }
}

impl View {
    pub fn overlay(&self) -> Overlay {
        match self {
            View::Screenshot(_) => Overlay::Screenshot,
            View::Finder(_) => Overlay::Finder,
            View::Switcher(_) => Overlay::Switcher,
            View::LayoutSwitcher(_) => Overlay::LayoutSwitcher,
        }
    }

    /// The window that's drawn on top of the other windows while the overlay is up, without
    /// its place in the stack changing: the one the window switcher has chosen, so that it
    /// shows whole among the others, which are see-through.
    pub fn top_window(&self) -> Option<&Window> {
        match self {
            View::Switcher(view) => view.chosen(),
            View::Screenshot(_) | View::Finder(_) | View::LayoutSwitcher(_) => None,
        }
    }

    /// The window that's drawn in front of everything, between the two runs of what the
    /// overlay itself has on the screen, and left out from among the other windows: the one
    /// a click would take a screenshot of, which shows whole over the dimming.
    pub fn lifted_window(&self) -> Option<&Window> {
        match self {
            View::Screenshot(view) => view.raised.as_ref(),
            View::Finder(_) | View::Switcher(_) | View::LayoutSwitcher(_) => None,
        }
    }

    /// What the overlay has on `output`, whose place among the screens is `geometry`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        renderer: &mut GlesRenderer,
        painters: &mut OverlayPainters,
        text: &mut TextPainter,
        icons: &mut IconCache,
        output: &Output,
        geometry: Option<Rectangle<i32, Logical>>,
        scale: f64,
    ) -> Drawn {
        let mut drawn = Drawn::default();
        match self {
            // What marks out the region, then the window being shown whole, then the dimming.
            View::Screenshot(view) => {
                if let Some(geometry) = geometry {
                    let painter = &mut painters.screenshot;
                    drawn.in_front =
                        painter.box_elements(renderer, text, view, output, geometry, scale);
                    drawn.behind = painter.dim_elements(view, output);
                }
            }
            // Its cards on the screen it's on, and the dimming behind them on every screen.
            View::Finder(view) => {
                if view.output == *output {
                    drawn.in_front = painters.finder.elements(renderer, text, icons, view, scale);
                }
                if let Some(geometry) = geometry {
                    let size = geometry.size.to_physical_precise_round(scale);
                    drawn.in_front.push(painters.finder.dim_element(size));
                }
            }
            View::Switcher(view) => {
                if let Some(geometry) = geometry {
                    let painter = &mut painters.switcher;
                    match painter.element(renderer, text, icons, view, geometry.size, scale) {
                        Ok(element) => drawn.in_front.push(element.into()),
                        Err(error) => tracing::error!(?error, "failed to draw the window switcher"),
                    }
                }
            }
            View::LayoutSwitcher(view) => match geometry {
                Some(geometry) => {
                    let painter = &mut painters.layout_switcher;
                    drawn.in_front =
                        painter.elements(renderer, text, icons, view, geometry.size, scale);
                }
                None => painters.layout_switcher.put_away(),
            },
        }
        drawn
    }
}

impl State {
    /// Whether an overlay that covers every screen is up.
    pub fn overlay_covers_screens(&self) -> bool {
        Overlay::all().any(|overlay| overlay.covers_screens() && overlay.is_up(self))
    }

    /// Whether an overlay is up that changes what it shows by itself.
    pub fn overlays_moving(&self) -> bool {
        Overlay::all().any(|overlay| overlay.moves_by_itself() && overlay.is_up(self))
    }

    /// Call when the user moves the pointer to `location`, for the overlays to follow it.
    pub fn overlays_pointer_moved(&mut self, location: Point<f64, Logical>) {
        for overlay in Overlay::all() {
            overlay.pointer_moved(self, location);
        }
    }

    /// Call after every key, for the overlays that a modifier holds up.
    pub fn overlays_modifiers_changed(&mut self, modifiers: &ModifiersState) {
        for overlay in Overlay::all() {
            overlay.modifiers_changed(self, modifiers);
        }
    }

    /// A button going down or coming up. Returns whether an overlay kept it to itself, as
    /// [`Overlay::button`] has it.
    pub fn overlays_button(&mut self, button: u32, button_state: ButtonState) -> bool {
        Overlay::all().any(|overlay| overlay.button(self, button, button_state))
    }

    /// A button going down on `on`, or on something that's no overlay: tells every other
    /// overlay that it went down elsewhere.
    pub fn overlays_pressed_past(&mut self, on: Option<Overlay>) {
        for overlay in Overlay::all().filter(|overlay| Some(*overlay) != on) {
            overlay.pressed_elsewhere(self);
        }
    }

    /// Call each frame, to move the overlays along.
    pub fn tick_overlays(&mut self, now: Instant) {
        for overlay in Overlay::all() {
            overlay.tick(self, now);
        }
    }

    /// What the overlays that are up show in a frame drawn at `now`.
    pub fn overlay_views(&self, now: Instant) -> Vec<View> {
        Overlay::all()
            .filter_map(|overlay| overlay.view(self, now))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use smithay::input::keyboard::keysyms;

    use super::*;

    fn modifiers(logo: bool, alt: bool) -> ModifiersState {
        ModifiersState {
            logo,
            alt,
            ..Default::default()
        }
    }

    fn key(overlay: Overlay, up: bool, key_state: KeyState, keysym: u32) -> Option<Claim> {
        overlay.key(up, key_state, &modifiers(false, false), Keysym::new(keysym))
    }

    #[test]
    fn every_overlay_has_a_place_in_the_scene_and_a_turn_at_the_keys() {
        let (first, second) = Overlay::KEY_ORDER;
        let asked: Vec<Overlay> = first.into_iter().chain(second).collect();
        let drawn: Vec<Overlay> = Overlay::all().collect();
        assert_eq!(asked.len(), drawn.len());
        for overlay in &drawn {
            assert_eq!(asked.iter().filter(|other| *other == overlay).count(), 1);
            assert_eq!(drawn.iter().filter(|other| *other == overlay).count(), 1);
        }
    }

    #[test]
    fn an_overlay_that_isnt_up_leaves_the_keys_alone() {
        for overlay in Overlay::all() {
            assert_eq!(key(overlay, false, KeyState::Pressed, keysyms::KEY_a), None);
            assert_eq!(
                key(overlay, false, KeyState::Released, keysyms::KEY_a),
                None
            );
        }
    }

    #[test]
    fn a_screenshot_has_the_whole_keyboard_and_lets_only_modifiers_and_releases_through() {
        let shot = |key_state, keysym| key(Overlay::Screenshot, true, key_state, keysym);
        assert_eq!(
            shot(KeyState::Pressed, keysyms::KEY_a),
            Some(Claim::Take(Command::Screenshot(screenshot::Key::Nothing)))
        );
        assert_eq!(
            shot(KeyState::Released, keysyms::KEY_space),
            Some(Claim::Take(Command::Screenshot(screenshot::Key::Space {
                held: false
            })))
        );
        assert_eq!(
            shot(KeyState::Pressed, keysyms::KEY_Super_L),
            Some(Claim::LetThrough)
        );
        assert_eq!(
            shot(KeyState::Released, keysyms::KEY_a),
            Some(Claim::LetThrough)
        );
    }

    #[test]
    fn the_finder_has_every_key_going_down_but_the_modifiers() {
        let finder = |key_state, keysym| key(Overlay::Finder, true, key_state, keysym);
        assert_eq!(
            finder(KeyState::Pressed, keysyms::KEY_a),
            Some(Claim::Take(Command::Finder(finder::Key::Type('a'))))
        );
        assert_eq!(
            finder(KeyState::Pressed, keysyms::KEY_F5),
            Some(Claim::Take(Command::Finder(finder::Key::Nothing)))
        );
        assert_eq!(
            finder(KeyState::Pressed, keysyms::KEY_Shift_L),
            Some(Claim::LetThrough)
        );
        // Keys coming up are left to whatever is asked next, which lets them through.
        assert_eq!(finder(KeyState::Released, keysyms::KEY_a), None);
    }

    #[test]
    fn the_layout_switcher_has_only_its_own_keys() {
        let cycling = |key_state, keysym| key(Overlay::LayoutSwitcher, true, key_state, keysym);
        assert_eq!(
            cycling(KeyState::Pressed, keysyms::KEY_Escape),
            Some(Claim::Take(Command::LayoutSwitcher(
                layout_switcher::Key::Cancel
            )))
        );
        assert_eq!(cycling(KeyState::Pressed, keysyms::KEY_1), None);
        assert_eq!(cycling(KeyState::Released, keysyms::KEY_Escape), None);
    }

    #[test]
    fn alt_tab_is_the_window_switchers_whether_or_not_its_up() {
        let alt = modifiers(false, true);
        let tab = Keysym::new(keysyms::KEY_Tab);
        let switch = Claim::Take(Command::Switcher(switcher::Key::Switch {
            backwards: false,
        }));
        for up in [false, true] {
            let claim = Overlay::Switcher.key(up, KeyState::Pressed, &alt, tab);
            assert_eq!(claim, Some(switch));
        }
        // Once it's up, so is every other key going down.
        assert_eq!(
            key(Overlay::Switcher, true, KeyState::Pressed, keysyms::KEY_a),
            Some(Claim::Take(Command::Switcher(switcher::Key::Nothing)))
        );
        assert_eq!(
            key(Overlay::Switcher, true, KeyState::Released, keysyms::KEY_a),
            None
        );
    }

    #[test]
    fn the_keys_that_bring_overlays_up_are_shortcuts_but_for_alt_tab() {
        let shortcut = |overlay: Overlay, modifiers: &ModifiersState, keysym| {
            overlay.shortcut(modifiers, Keysym::new(keysym))
        };
        let (none, win, alt) = (
            modifiers(false, false),
            modifiers(true, false),
            modifiers(false, true),
        );
        assert_eq!(
            shortcut(Overlay::Screenshot, &none, keysyms::KEY_Print),
            Some(Command::Screenshot(screenshot::Key::Toggle))
        );
        assert_eq!(
            shortcut(Overlay::Finder, &win, keysyms::KEY_slash),
            Some(Command::Finder(finder::Key::Open))
        );
        assert_eq!(
            shortcut(Overlay::LayoutSwitcher, &win, keysyms::KEY_Tab),
            Some(Command::LayoutSwitcher(layout_switcher::Key::Cycle {
                backwards: false
            }))
        );
        assert_eq!(shortcut(Overlay::Switcher, &alt, keysyms::KEY_Tab), None);
        assert_eq!(shortcut(Overlay::Finder, &none, keysyms::KEY_slash), None);
    }

    #[test]
    fn only_the_overlays_that_cover_the_screens_take_everything_under_the_pointer() {
        let covering: Vec<Overlay> = Overlay::all().filter(|o| o.covers_screens()).collect();
        assert_eq!(covering, [Overlay::Screenshot, Overlay::Finder]);
    }
}
