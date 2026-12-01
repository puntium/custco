//! Rectangle arithmetic that several parts of custco do the same way.

use smithay::utils::{Logical, Point, Rectangle, Size};

/// `rect` with `by` more on every side.
pub fn grown<Kind>(rect: Rectangle<i32, Kind>, by: i32) -> Rectangle<i32, Kind> {
    Rectangle::new(
        rect.loc - Point::from((by, by)),
        rect.size + Size::from((2 * by, 2 * by)),
    )
}

/// The four sides of a border `width` thick round the inside of `area`: the top, the bottom,
/// the left and the right.
pub fn border_rects<Kind>(area: Rectangle<i32, Kind>, width: i32) -> [Rectangle<i32, Kind>; 4] {
    let Rectangle { loc, size } = area;
    let side_height = (size.h - 2 * width).max(0);
    let at =
        |x: i32, y: i32, w: i32, h: i32| Rectangle::new(loc + Point::from((x, y)), (w, h).into());
    [
        at(0, 0, size.w, width),
        at(0, size.h - width, size.w, width),
        at(0, width, width, side_height),
        at(size.w - width, width, width, side_height),
    ]
}

/// How much of `a` and `b` is the same place, in square pixels.
pub fn overlap_area(a: Rectangle<i32, Logical>, b: Rectangle<i32, Logical>) -> i32 {
    a.intersection(b)
        .map_or(0, |shared| shared.size.w * shared.size.h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_border_covers_each_edge_once() {
        let around: Rectangle<i32, Logical> = Rectangle::new((20, 10).into(), (100, 50).into());
        let rects = border_rects(around, 3);
        let area: i32 = rects.iter().map(|rect| rect.size.w * rect.size.h).sum();
        assert_eq!(area, 100 * 50 - 94 * 44);
        for (i, a) in rects.iter().enumerate() {
            assert!(around.contains_rect(*a), "{a:?} is outside {around:?}");
            for b in &rects[i + 1..] {
                assert!(!a.overlaps(*b), "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn a_border_round_a_grown_rectangle_sits_just_outside_it() {
        let inner: Rectangle<i32, Logical> = Rectangle::new((20, 10).into(), (100, 50).into());
        let [top, bottom, left, right] = border_rects(grown(inner, 3), 3);
        assert_eq!(top, Rectangle::new((17, 7).into(), (106, 3).into()));
        assert_eq!(bottom, Rectangle::new((17, 60).into(), (106, 3).into()));
        assert_eq!(left, Rectangle::new((17, 10).into(), (3, 50).into()));
        assert_eq!(right, Rectangle::new((120, 10).into(), (3, 50).into()));
    }
}
