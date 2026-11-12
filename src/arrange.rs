//! Where a layout's windows go, which is worked out for them rather than left to the user.
//!
//! A layout has its primary window, the windows summoned in beside it, and the terminals that
//! were opened in it. The primary and each summoned window get a column of their own, and the
//! terminals share one more, stacked down it. Each window has a size it would like, and when
//! the columns fit side by side at those sizes that's what they get, as a group in the middle
//! of the room. When they don't, or one is too tall for the room, the room is too small for
//! them, and they fill it: every column the room's full height, sharing its width in
//! proportion to what they wanted. For a window on its own that's being maximized.
//!
//! Everything here is a frame, title bar included.

use smithay::utils::{Logical, Rectangle, Size};

/// Where everything goes.
#[derive(Debug, PartialEq)]
pub struct Arranged {
    /// The primary window, then the summoned ones, as they were given.
    pub mains: Vec<Rectangle<i32, Logical>>,
    /// The terminals, as they were given, from the top down.
    pub subs: Vec<Rectangle<i32, Logical>>,
}

/// Arranges windows that would like to be `mains` and `subs` big in `room`, `gap` apart.
pub fn arrange(
    room: Rectangle<i32, Logical>,
    gap: i32,
    mains: &[Size<i32, Logical>],
    subs: &[Size<i32, Logical>],
) -> Arranged {
    let sub_width = subs.iter().map(|size| size.w).max();
    let wanted: Vec<i32> = mains
        .iter()
        .map(|size| size.w)
        .chain(sub_width)
        .map(|width| width.max(1))
        .collect();
    if wanted.is_empty() || room.size.is_empty() {
        return Arranged {
            mains: vec![room; mains.len()],
            subs: vec![room; subs.len()],
        };
    }
    let columns = wanted.len() as i32;
    let gaps = gap * (columns - 1);
    let total: i32 = wanted.iter().sum();
    let tight = total + gaps > room.size.w || mains.iter().any(|size| size.h > room.size.h);

    // Each column's left edge and width.
    let mut spans = Vec::with_capacity(wanted.len());
    if tight {
        let room_for_columns = (room.size.w - gaps).max(columns);
        let mut x = room.loc.x;
        let mut left = room_for_columns;
        let mut left_wanted = total;
        for width in &wanted {
            // The last column takes what rounding left over.
            let share = (i64::from(left) * i64::from(*width) / i64::from(left_wanted)) as i32;
            spans.push((x, share.max(1)));
            x += share + gap;
            left -= share;
            left_wanted -= width;
        }
    } else {
        let mut x = room.loc.x + (room.size.w - total - gaps) / 2;
        for width in &wanted {
            spans.push((x, *width));
            x += width + gap;
        }
    }

    let column = |(x, width): (i32, i32), height: i32| {
        let height = if tight {
            room.size.h
        } else {
            height.min(room.size.h)
        };
        let y = room.loc.y + (room.size.h - height) / 2;
        Rectangle::new((x, y).into(), (width, height).into())
    };
    let main_rects = mains
        .iter()
        .zip(&spans)
        .map(|(size, span)| column(*span, size.h))
        .collect();

    let mut sub_rects = Vec::with_capacity(subs.len());
    if let Some(&(x, width)) = spans.get(mains.len()) {
        let count = subs.len() as i32;
        let share = ((room.size.h - gap * (count - 1)) / count).max(1);
        let heights: Vec<i32> = subs
            .iter()
            .map(|size| if tight { share } else { size.h.min(share) })
            .collect();
        let stack: i32 = heights.iter().sum::<i32>() + gap * (count - 1);
        let mut y = room.loc.y + ((room.size.h - stack) / 2).max(0);
        for height in heights {
            sub_rects.push(Rectangle::new((x, y).into(), (width, height).into()));
            y += height + gap;
        }
    }

    Arranged {
        mains: main_rects,
        subs: sub_rects,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn size(w: i32, h: i32) -> Size<i32, Logical> {
        (w, h).into()
    }

    #[test]
    fn a_window_on_its_own_goes_in_the_middle_at_the_size_it_wants() {
        let arranged = arrange(rect(0, 0, 3000, 1600), 10, &[size(1400, 900)], &[]);
        assert_eq!(arranged.mains, [rect(800, 350, 1400, 900)]);
        assert!(arranged.subs.is_empty());
    }

    #[test]
    fn a_window_too_big_for_the_room_fills_it() {
        let room = rect(10, 40, 1260, 700);
        let too_wide = arrange(room, 10, &[size(1400, 600)], &[]);
        assert_eq!(too_wide.mains, [room]);
        let too_tall = arrange(room, 10, &[size(1000, 900)], &[]);
        assert_eq!(too_tall.mains, [room]);
    }

    #[test]
    fn a_terminal_goes_beside_the_primary_window_with_both_in_the_middle() {
        let arranged = arrange(
            rect(0, 0, 3000, 1600),
            10,
            &[size(1400, 900)],
            &[size(700, 500)],
        );
        // 1400 + 10 + 700 wide, which leaves 445 either side.
        assert_eq!(arranged.mains, [rect(445, 350, 1400, 900)]);
        assert_eq!(arranged.subs, [rect(1855, 550, 700, 500)]);
    }

    #[test]
    fn windows_that_dont_fit_side_by_side_share_the_whole_room() {
        let arranged = arrange(
            rect(0, 0, 1610, 900),
            10,
            &[size(1400, 800)],
            &[size(600, 500)],
        );
        // 1600 between them, 7 parts to 3.
        assert_eq!(arranged.mains, [rect(0, 0, 1120, 900)]);
        assert_eq!(arranged.subs, [rect(1130, 0, 480, 900)]);
    }

    #[test]
    fn terminals_stack_in_one_column() {
        let arranged = arrange(
            rect(0, 0, 3000, 1010),
            10,
            &[size(1400, 900)],
            &[size(700, 600), size(700, 600)],
        );
        // Two don't fit at 600 high, so each has half of what there is.
        assert_eq!(arranged.subs[0], rect(1855, 0, 700, 500));
        assert_eq!(arranged.subs[1], rect(1855, 510, 700, 500));
    }

    #[test]
    fn a_summoned_window_gets_a_column_of_its_own() {
        let arranged = arrange(
            rect(0, 0, 3000, 1600),
            10,
            &[size(1400, 900), size(1000, 800)],
            &[],
        );
        assert_eq!(
            arranged.mains,
            [rect(295, 350, 1400, 900), rect(1705, 400, 1000, 800)]
        );
    }

    #[test]
    fn shared_columns_use_every_pixel_of_the_width() {
        let room = rect(0, 0, 1000, 600);
        let arranged = arrange(
            room,
            7,
            &[size(900, 500), size(900, 500), size(900, 500)],
            &[],
        );
        let last = arranged.mains[2];
        assert_eq!(last.loc.x + last.size.w, 1000);
    }
}
