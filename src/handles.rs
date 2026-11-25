use std::{cell::RefCell, time::Instant};

use smithay::{
    backend::renderer::element::{
        solid::{SolidColorBuffer, SolidColorRenderElement},
        Kind,
    },
    desktop::Window,
    input::pointer::CursorIcon,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
    utils::{Logical, Point, Rectangle},
};

use crate::{
    fullscreen,
    layers::{is_above_windows, Under},
    resize::{touches_bottom, touches_left, touches_right, touches_top},
    state::{State, WindowPart},
};

/// Thickness of a grab target. Targets sit just outside the frame, so they never take input
/// from the client, and once one is in reach, what's drawn is exactly the area that can be
/// grabbed.
const THICKNESS: i32 = 10;
/// How far a corner target's arms reach, measured from the outer corner.
const CORNER_REACH: i32 = 40;
/// Distance from a target at which it starts to appear.
const FADE_DISTANCE: f64 = 56.0;
/// Opacity of a target the pointer has almost reached. The jump from this to fully opaque is
/// what says a click will now grab it.
const NEAR_OPACITY: f32 = 0.55;
const FADE_IN_SECONDS: f32 = 0.09;
const FADE_OUT_SECONDS: f32 = 0.18;
/// The most a single update moves targets along, in seconds of fading.
const LONGEST_STEP_SECONDS: f32 = 1.0 / 60.0;
/// How much of its full thickness a target the pointer is just reaching shows, so that it's
/// visibly still growing until it's in reach.
const NEAR_GROWTH: f32 = 0.85;
/// Premultiplied RGBA.
const COLOR: [f32; 4] = [0.36, 0.62, 1.0, 1.0];

/// Corners come first, so they win ties with the sides next to them.
const TARGETS: [ResizeEdge; 8] = [
    ResizeEdge::TopLeft,
    ResizeEdge::TopRight,
    ResizeEdge::BottomLeft,
    ResizeEdge::BottomRight,
    ResizeEdge::Top,
    ResizeEdge::Bottom,
    ResizeEdge::Left,
    ResizeEdge::Right,
];

/// The cursor that says a click will start resizing `edge`.
pub fn cursor_icon(edge: ResizeEdge) -> CursorIcon {
    match edge {
        ResizeEdge::Top => CursorIcon::NResize,
        ResizeEdge::Bottom => CursorIcon::SResize,
        ResizeEdge::Left => CursorIcon::WResize,
        ResizeEdge::Right => CursorIcon::EResize,
        ResizeEdge::TopLeft => CursorIcon::NwResize,
        ResizeEdge::TopRight => CursorIcon::NeResize,
        ResizeEdge::BottomLeft => CursorIcon::SwResize,
        ResizeEdge::BottomRight => CursorIcon::SeResize,
        _ => CursorIcon::Default,
    }
}

/// The target at `pos`, if there is one.
pub fn target_at(frame: Rectangle<i32, Logical>, pos: Point<f64, Logical>) -> Option<ResizeEdge> {
    TARGETS.into_iter().find(|&edge| {
        target_rects(frame, edge)
            .iter()
            .any(|rect| rect.to_f64().contains(pos))
    })
}

/// The area of a target: the two arms of a corner, or one bar and an empty rectangle for a side.
fn target_rects(frame: Rectangle<i32, Logical>, edge: ResizeEdge) -> [Rectangle<i32, Logical>; 2] {
    let (left, top) = (frame.loc.x - THICKNESS, frame.loc.y - THICKNESS);
    let (right, bottom) = (
        frame.loc.x + frame.size.w + THICKNESS,
        frame.loc.y + frame.size.h + THICKNESS,
    );
    // Small windows share their sides evenly between the two corners.
    let reach_x = CORNER_REACH.min((right - left) / 2);
    let reach_y = CORNER_REACH.min((bottom - top) / 2);
    let rect = |x, y, w, h| Rectangle::new((x, y).into(), (w, h).into());

    let is_left = touches_left(edge);
    let is_top = touches_top(edge);
    let is_corner = (is_left || touches_right(edge)) && (is_top || touches_bottom(edge));

    if is_corner {
        let arm_x = if is_left { left } else { right - reach_x };
        let bar_x = if is_left { left } else { right - THICKNESS };
        let arm_y = if is_top { top } else { bottom - THICKNESS };
        let bar_y = if is_top {
            top + THICKNESS
        } else {
            bottom - reach_y
        };
        [
            rect(arm_x, arm_y, reach_x, THICKNESS),
            rect(bar_x, bar_y, THICKNESS, reach_y - THICKNESS),
        ]
    } else if is_top || touches_bottom(edge) {
        let y = if is_top { top } else { bottom - THICKNESS };
        let width = right - left - 2 * reach_x;
        [
            rect(left + reach_x, y, width, THICKNESS),
            Rectangle::default(),
        ]
    } else {
        let x = if is_left { left } else { right - THICKNESS };
        let height = bottom - top - 2 * reach_y;
        [
            rect(x, top + reach_y, THICKNESS, height),
            Rectangle::default(),
        ]
    }
}

/// The part of a target that's drawn, `growth` of the way to all of it. Every bar keeps its
/// length and thickens outwards from the frame, away from the window's center, which keeps a
/// corner's two arms meeting cleanly at every thickness.
fn drawn_rects(
    frame: Rectangle<i32, Logical>,
    edge: ResizeEdge,
    growth: f32,
) -> [Rectangle<i32, Logical>; 2] {
    let thickness = (THICKNESS as f32 * growth.clamp(0.0, 1.0)).round() as i32;
    let reach = Rectangle::new(
        frame.loc - Point::from((thickness, thickness)),
        (frame.size.w + 2 * thickness, frame.size.h + 2 * thickness).into(),
    );
    target_rects(frame, edge).map(|rect| rect.intersection(reach).unwrap_or_default())
}

/// The targets that share an end with `edge`: a side's two corners, or a corner's two sides.
fn neighbors(edge: ResizeEdge) -> [ResizeEdge; 2] {
    use ResizeEdge::*;
    match edge {
        Top => [TopLeft, TopRight],
        Bottom => [BottomLeft, BottomRight],
        Left => [TopLeft, BottomLeft],
        Right => [TopRight, BottomRight],
        TopLeft => [Top, Left],
        TopRight => [Top, Right],
        BottomLeft => [Bottom, Left],
        _ => [Bottom, Right],
    }
}

/// The target closest to `pos`, and how far away it is.
fn nearest_target(
    frame: Rectangle<i32, Logical>,
    pos: Point<f64, Logical>,
) -> Option<(ResizeEdge, f64)> {
    TARGETS
        .into_iter()
        .filter_map(|edge| Some((edge, target_distance(frame, edge, pos)?)))
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
}

/// How far `pos` is from a target, unless the window is too small to have that target.
fn target_distance(
    frame: Rectangle<i32, Logical>,
    edge: ResizeEdge,
    pos: Point<f64, Logical>,
) -> Option<f64> {
    target_rects(frame, edge)
        .into_iter()
        .filter(|rect| !rect.is_empty())
        .map(|rect| distance(rect, pos))
        .min_by(f64::total_cmp)
}

/// From 0 at the edge of the fade distance to 1 right next to the target.
fn closeness(distance: f64) -> f32 {
    (1.0 - distance / FADE_DISTANCE).max(0.0) as f32
}

fn distance(rect: Rectangle<i32, Logical>, pos: Point<f64, Logical>) -> f64 {
    let rect = rect.to_f64();
    let dx = pos.x - pos.x.clamp(rect.loc.x, rect.loc.x + rect.size.w);
    let dy = pos.y - pos.y.clamp(rect.loc.y, rect.loc.y + rect.size.h);
    dx.hypot(dy)
}

/// What the user is aiming at, and how strongly to show it and the targets beside it.
struct Aim {
    window: Window,
    edge: ResizeEdge,
    /// Whether a click would grab it.
    in_reach: bool,
    closeness: f32,
    /// How close the targets beside it are, so that sliding along a side towards a corner
    /// brings the corner in gradually rather than swapping one target for the other.
    neighbors: [(ResizeEdge, f32); 2],
}

impl Aim {
    /// How opaque and how grown `edge` of the aimed-at window should be.
    fn goal(&self, edge: ResizeEdge) -> (f32, f32) {
        let near = |closeness| (NEAR_OPACITY * closeness, NEAR_GROWTH * closeness);
        if edge == self.edge {
            if self.in_reach {
                (1.0, 1.0)
            } else {
                near(self.closeness)
            }
        } else {
            let neighbor = self
                .neighbors
                .iter()
                .find(|(neighbor, _)| *neighbor == edge);
            near(neighbor.map_or(0.0, |(_, closeness)| *closeness))
        }
    }
}

struct Handle {
    opacity: f32,
    growth: f32,
    buffers: [SolidColorBuffer; 2],
}

impl Default for Handle {
    fn default() -> Self {
        Self {
            opacity: 0.0,
            growth: 0.0,
            buffers: std::array::from_fn(|_| SolidColorBuffer::new((0, 0), COLOR)),
        }
    }
}

type WindowHandles = RefCell<[Handle; TARGETS.len()]>;

fn handles_of(window: &Window) -> &WindowHandles {
    window.user_data().insert_if_missing(WindowHandles::default);
    window
        .user_data()
        .get::<WindowHandles>()
        .expect("just inserted")
}

impl State {
    /// Moves every target's opacity and size towards what the pointer calls for, and notes
    /// which edge, if any, a click would start resizing.
    pub fn update_resize_handles(&mut self) {
        let now = Instant::now();
        // Nothing is drawn while nothing changes, so the last update can be long ago. Steps
        // are kept to about a frame's worth, so that targets still fade in after a pause.
        let elapsed = (now - self.handles_updated)
            .as_secs_f32()
            .min(LONGEST_STEP_SECONDS);
        self.handles_updated = now;
        let mut moving = false;
        let mut step = |value: &mut f32, goal: f32| {
            *value += (goal - *value).clamp(-elapsed / FADE_OUT_SECONDS, elapsed / FADE_IN_SECONDS);
            moving |= *value != goal;
        };

        let aim = self.resize_aim();
        for window in self.space.elements() {
            for (handle, edge) in handles_of(window).borrow_mut().iter_mut().zip(TARGETS) {
                let (opacity, growth) = aim
                    .as_ref()
                    .filter(|aim| aim.window == *window)
                    .map_or((0.0, 0.0), |aim| aim.goal(edge));
                step(&mut handle.opacity, opacity);
                step(&mut handle.growth, growth);
            }
        }

        self.resize_edge_in_reach = aim.filter(|aim| aim.in_reach).map(|aim| aim.edge);
        self.handles_moving = moving;
    }

    /// Only one target is ever aimed at, so there's never a question of which one a drag will
    /// take; its neighbors only ever show as much as a target that's not in reach. It's found
    /// from scratch each frame because windows also move under a still pointer.
    fn resize_aim(&self) -> Option<Aim> {
        if let Some((window, edge)) = &self.active_resize {
            return Some(Aim {
                window: window.clone(),
                edge: *edge,
                in_reach: true,
                closeness: 1.0,
                neighbors: neighbors(*edge).map(|neighbor| (neighbor, 0.0)),
            });
        }

        // A button held on a client or a window being moved has nothing to do with resizing.
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if pointer.is_grabbed() {
            return None;
        }
        let pos = pointer.current_location();

        let aim = |window: Window, edge, in_reach, closeness| {
            let frame = self.window_frame(&window);
            let neighbors = neighbors(edge).map(|neighbor| {
                let distance = frame.and_then(|frame| target_distance(frame, neighbor, pos));
                (neighbor, distance.map_or(0.0, self::closeness))
            });
            Aim {
                window,
                edge,
                in_reach,
                closeness,
                neighbors,
            }
        };

        // Asking the same question as a click means full opacity can't promise a grab that a
        // click wouldn't make.
        match self.under(pos) {
            Some(Under::Window(window, WindowPart::ResizeHandle(edge))) => {
                return Some(aim(window, edge, true, 1.0));
            }
            // A panel over the windows takes the click, so no target is in reach.
            Some(Under::Layer(layer, _)) if is_above_windows(&layer) => return None,
            // So do the two switchers, the bar, the window finder and the screenshot overlay.
            Some(
                Under::Switcher(_)
                | Under::LayoutSwitcher(_)
                | Under::Bar(_)
                | Under::Finder(_)
                | Under::Screenshot,
            ) => return None,
            _ => {}
        }

        // A target hidden behind a window can't win: that window's own targets surround it, so
        // one of them is always at least as close, and ties go to the window on top.
        let mut best: Option<(Window, ResizeEdge, f64)> = None;
        for window in self.space.elements().rev() {
            // A fullscreen window has no targets, and covers whatever's under it.
            if let Some(output) = fullscreen::output_of(window) {
                let covers = self
                    .space
                    .output_geometry(&output)
                    .is_some_and(|geometry| geometry.to_f64().contains(pos));
                if covers {
                    break;
                }
                continue;
            }
            let Some(frame) = self.window_frame(window) else {
                continue;
            };
            if let Some((edge, distance)) = nearest_target(frame, pos) {
                let closest_so_far = best.as_ref().map_or(FADE_DISTANCE, |best| best.2);
                if distance < closest_so_far {
                    best = Some((window.clone(), edge, distance));
                }
            }
            // Nothing below this window is reachable from where the pointer is.
            if frame.to_f64().contains(pos) {
                break;
            }
        }

        best.map(|(window, edge, distance)| aim(window, edge, false, closeness(distance)))
    }
}

/// Render elements for whichever of a window's targets are showing.
pub fn elements(
    window: &Window,
    frame: Rectangle<i32, Logical>,
    scale: f64,
) -> Vec<SolidColorRenderElement> {
    let mut elements = Vec::new();

    for (handle, edge) in handles_of(window).borrow_mut().iter_mut().zip(TARGETS) {
        if handle.opacity <= 0.0 {
            continue;
        }
        let rects = drawn_rects(frame, edge, handle.growth);
        for (buffer, rect) in handle.buffers.iter_mut().zip(rects) {
            if rect.is_empty() {
                continue;
            }
            buffer.resize(rect.size);
            elements.push(SolidColorRenderElement::from_buffer(
                buffer,
                rect.loc.to_physical_precise_round(scale),
                scale,
                handle.opacity,
                Kind::Unspecified,
            ));
        }
    }

    elements
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Rectangle<i32, Logical> {
        Rectangle::new((100, 100).into(), (400, 300).into())
    }

    fn point(x: f64, y: f64) -> Point<f64, Logical> {
        (x, y).into()
    }

    #[test]
    fn the_frame_itself_is_never_a_target() {
        assert_eq!(target_at(frame(), point(100.0, 100.0)), None);
        assert_eq!(target_at(frame(), point(499.5, 399.5)), None);
    }

    #[test]
    fn targets_surround_the_frame() {
        let cases = [
            (point(95.0, 95.0), ResizeEdge::TopLeft),
            (point(505.0, 95.0), ResizeEdge::TopRight),
            (point(95.0, 405.0), ResizeEdge::BottomLeft),
            (point(505.0, 405.0), ResizeEdge::BottomRight),
            (point(300.0, 95.0), ResizeEdge::Top),
            (point(300.0, 405.0), ResizeEdge::Bottom),
            (point(95.0, 250.0), ResizeEdge::Left),
            (point(505.0, 250.0), ResizeEdge::Right),
        ];
        for (pos, edge) in cases {
            assert_eq!(target_at(frame(), pos), Some(edge));
        }
    }

    #[test]
    fn corners_reach_along_both_sides() {
        assert_eq!(
            target_at(frame(), point(125.0, 95.0)),
            Some(ResizeEdge::TopLeft)
        );
        assert_eq!(
            target_at(frame(), point(95.0, 125.0)),
            Some(ResizeEdge::TopLeft)
        );
    }

    #[test]
    fn targets_end_just_outside_the_band() {
        assert_eq!(target_at(frame(), point(300.0, 89.5)), None);
    }

    #[test]
    fn targets_never_overlap_on_a_tiny_window() {
        let tiny = Rectangle::new((100, 100).into(), (10, 10).into());
        let rects: Vec<_> = TARGETS
            .into_iter()
            .flat_map(|edge| target_rects(tiny, edge))
            .filter(|rect| !rect.is_empty())
            .collect();
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                assert!(!a.overlaps(*b), "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn fully_grown_targets_are_the_grab_area() {
        for edge in TARGETS {
            assert_eq!(drawn_rects(frame(), edge, 1.0), target_rects(frame(), edge));
        }
    }

    #[test]
    fn targets_thicken_away_from_the_frame() {
        let [top, _] = drawn_rects(frame(), ResizeEdge::Top, 0.5);
        let [full_top, _] = target_rects(frame(), ResizeEdge::Top);
        assert_eq!(top.size.h, THICKNESS / 2);
        assert_eq!(top.loc.y + top.size.h, frame().loc.y);
        assert_eq!(top.size.w, full_top.size.w);

        let [right, _] = drawn_rects(frame(), ResizeEdge::Right, 0.5);
        assert_eq!(right.loc.x, frame().loc.x + frame().size.w);
        assert_eq!(right.size.w, THICKNESS / 2);
    }

    #[test]
    fn corners_stay_joined_as_they_thicken() {
        let [arm, bar] = drawn_rects(frame(), ResizeEdge::BottomRight, 0.5);
        let corner_x = frame().loc.x + frame().size.w;
        let corner_y = frame().loc.y + frame().size.h;
        assert_eq!(arm.loc.y, corner_y);
        assert_eq!(arm.loc.x + arm.size.w, corner_x + THICKNESS / 2);
        assert_eq!(bar.loc.x, corner_x);
        assert_eq!(bar.loc.y + bar.size.h, corner_y);
    }

    #[test]
    fn ungrown_targets_draw_nothing() {
        for edge in TARGETS {
            assert!(drawn_rects(frame(), edge, 0.0)
                .iter()
                .all(|rect| rect.is_empty()));
        }
    }

    #[test]
    fn every_target_neighbors_its_neighbors() {
        for edge in TARGETS {
            for neighbor in neighbors(edge) {
                assert!(
                    neighbors(neighbor).contains(&edge),
                    "{edge:?} and {neighbor:?}"
                );
            }
        }
    }

    #[test]
    fn a_corner_is_close_from_the_end_of_its_side() {
        // The right side's bar ends 40px above the bottom right corner of the band.
        let near_end = point(505.0, 368.0);
        assert_eq!(target_at(frame(), near_end), Some(ResizeEdge::Right));
        let distance = target_distance(frame(), ResizeEdge::BottomRight, near_end).unwrap();
        assert!(closeness(distance) > 0.9);
    }

    #[test]
    fn nearest_target_works_from_inside_the_window() {
        let nearest = nearest_target(frame(), point(480.0, 250.0));
        assert_eq!(nearest, Some((ResizeEdge::Right, 20.0)));
    }

    #[test]
    fn nearest_target_prefers_the_corner_near_one() {
        let (edge, _) = nearest_target(frame(), point(490.0, 390.0)).unwrap();
        assert_eq!(edge, ResizeEdge::BottomRight);
    }
}
