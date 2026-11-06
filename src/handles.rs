use std::{cell::RefCell, time::Instant};

use smithay::{
    backend::renderer::element::{
        solid::{SolidColorBuffer, SolidColorRenderElement},
        Kind,
    },
    desktop::Window,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
    utils::{Logical, Point, Rectangle},
};

use crate::{
    layers::{is_above_windows, Under},
    resize::{touches_bottom, touches_left, touches_right, touches_top},
    state::{State, WindowPart},
};

/// Thickness of a grab target. Targets sit just outside the frame, so they never take input
/// from the client, and what's drawn is exactly the area that can be grabbed.
const THICKNESS: i32 = 8;
/// How far a corner target's arms reach, measured from the outer corner.
const CORNER_REACH: i32 = 40;
/// Distance from a target at which it starts to appear.
const FADE_DISTANCE: f64 = 56.0;
/// Opacity of a target the pointer has almost reached. The jump from this to fully opaque is
/// what says a click will now grab it.
const NEAR_OPACITY: f32 = 0.55;
const FADE_IN_SECONDS: f32 = 0.09;
const FADE_OUT_SECONDS: f32 = 0.18;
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

/// The target closest to `pos`, and how far away it is.
fn nearest_target(
    frame: Rectangle<i32, Logical>,
    pos: Point<f64, Logical>,
) -> Option<(ResizeEdge, f64)> {
    TARGETS
        .into_iter()
        .flat_map(|edge| target_rects(frame, edge).map(|rect| (edge, rect)))
        .filter(|(_, rect)| !rect.is_empty())
        .map(|(edge, rect)| (edge, distance(rect, pos)))
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
}

fn distance(rect: Rectangle<i32, Logical>, pos: Point<f64, Logical>) -> f64 {
    let rect = rect.to_f64();
    let dx = pos.x - pos.x.clamp(rect.loc.x, rect.loc.x + rect.size.w);
    let dy = pos.y - pos.y.clamp(rect.loc.y, rect.loc.y + rect.size.h);
    dx.hypot(dy)
}

/// What the user is aiming at, and how strongly to show it.
struct Aim {
    window: Window,
    edge: ResizeEdge,
    opacity: f32,
}

struct Handle {
    opacity: f32,
    buffers: [SolidColorBuffer; 2],
}

impl Default for Handle {
    fn default() -> Self {
        Self {
            opacity: 0.0,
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
    /// Moves every target's opacity towards what the pointer calls for.
    pub fn update_resize_handles(&mut self) {
        let now = Instant::now();
        let elapsed = (now - self.handles_updated).as_secs_f32();
        self.handles_updated = now;

        let aim = self.resize_aim();
        for window in self.space.elements() {
            for (handle, edge) in handles_of(window).borrow_mut().iter_mut().zip(TARGETS) {
                let goal = aim
                    .as_ref()
                    .filter(|aim| aim.window == *window && aim.edge == edge)
                    .map_or(0.0, |aim| aim.opacity);
                handle.opacity += (goal - handle.opacity)
                    .clamp(-elapsed / FADE_OUT_SECONDS, elapsed / FADE_IN_SECONDS);
            }
        }
    }

    /// Only one target is ever aimed at, so there's never a question of which one a drag will
    /// take. It's found from scratch each frame because windows also move under a still pointer.
    fn resize_aim(&self) -> Option<Aim> {
        if let Some((window, edge)) = &self.active_resize {
            return Some(Aim {
                window: window.clone(),
                edge: *edge,
                opacity: 1.0,
            });
        }

        // A button held on a client or a window being moved has nothing to do with resizing.
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if pointer.is_grabbed() {
            return None;
        }
        let pos = pointer.current_location();

        // Asking the same question as a click means full opacity can't promise a grab that a
        // click wouldn't make.
        match self.under(pos) {
            Some(Under::Window(window, WindowPart::ResizeHandle(edge))) => {
                return Some(Aim {
                    window,
                    edge,
                    opacity: 1.0,
                });
            }
            // A panel over the windows takes the click, so no target is in reach.
            Some(Under::Layer(layer, _)) if is_above_windows(&layer) => return None,
            _ => {}
        }

        // A target hidden behind a window can't win: that window's own targets surround it, so
        // one of them is always at least as close, and ties go to the window on top.
        let mut best: Option<(Window, ResizeEdge, f64)> = None;
        for window in self.space.elements().rev() {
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

        best.map(|(window, edge, distance)| Aim {
            window,
            edge,
            opacity: NEAR_OPACITY * (1.0 - (distance / FADE_DISTANCE) as f32),
        })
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
        let rects = target_rects(frame, edge);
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
        assert_eq!(target_at(frame(), point(300.0, 91.5)), None);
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
