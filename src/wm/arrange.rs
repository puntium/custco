//! Where a layout's windows go, which is worked out for them rather than left to the user.
//!
//! A layout has its primary window, the windows beside it, which are the ones summoned in and
//! the tabs pulled out of its windows, and the terminals that were opened in it. The primary
//! and each window beside it get a column of their own, and the terminals go after them,
//! stacked down one more column while they fit down it at the heights
//! they'd like. When they don't, and the room is wide enough, they spread over as many columns
//! as it takes, so a wide screen has its terminals side by side rather than squashed into a
//! stack. Each window has a size it would like, and when the columns fit side by side at those
//! sizes that's what they get, as a group in the middle of the room.
//!
//! When the room is too small for that, it's too small one way at a time. Columns that don't
//! fit across the room fill its width, sharing it in proportion to what they wanted, and keep
//! the heights they'd like. A window too tall for the room gets the room's full height, and
//! keeps its width. So a window on its own is only maximized when it's both too wide and too
//! tall, and otherwise keeps the size it would like the way that fits.
//!
//! A window can also have a least size it should be, for one that's painful any smaller, like a
//! terminal under 80 columns. Sharing the room out keeps every window to its least where the
//! room has that much to give, taking the difference from the windows with some to spare. Where
//! it hasn't, the leasts can't be kept, and the room is shared as if there were none.
//!
//! Everything here is a frame, title bar included.

use smithay::utils::{Logical, Rectangle, Size};

/// What a window asks of the layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wanted {
    /// The size it would like.
    pub size: Size<i32, Logical>,
    /// The least it should be given, each way, with 0 for no least.
    pub least: Size<i32, Logical>,
}

impl Wanted {
    /// The size it would like, which is never under its least.
    fn size(&self) -> Size<i32, Logical> {
        (self.size.w.max(self.least.w), self.size.h.max(self.least.h)).into()
    }
}

/// Where everything goes.
#[derive(Debug, PartialEq)]
pub struct Arranged {
    /// The primary window, then the ones beside it, as they were given.
    pub mains: Vec<Rectangle<i32, Logical>>,
    /// The terminals, as they were given, from the top down.
    pub subs: Vec<Rectangle<i32, Logical>>,
}

/// Shares `room` out in proportion to `weights`, with no share under its entry in `leasts`
/// when the room has that much: a share that would be is raised to its least, and the others
/// share what that leaves. The last share takes what rounding left over, and none is under 1.
fn share(room: i32, weights: &[i32], leasts: &[i32]) -> Vec<i32> {
    let count = weights.len();
    let room = room.max(count as i32);
    let fits = leasts.iter().map(|least| i64::from(*least)).sum::<i64>() <= i64::from(room);
    // The ones held at their least, which only grows.
    let mut held = vec![false; count];
    loop {
        let sum = |values: &[i32], of_held: bool| -> i64 {
            let picked = values
                .iter()
                .zip(&held)
                .filter(|(_, held)| **held == of_held);
            picked.map(|(value, _)| i64::from(*value)).sum()
        };
        let free = i64::from(room) - sum(leasts, true);
        let free_weight = sum(weights, false);
        let short: Vec<usize> = (0..count)
            .filter(|&i| {
                fits && !held[i]
                    && free * i64::from(weights[i]) / free_weight.max(1) < i64::from(leasts[i])
            })
            .collect();
        if !short.is_empty() {
            for i in short {
                held[i] = true;
            }
            continue;
        }

        let mut shares = Vec::with_capacity(count);
        let (mut left, mut left_weight) = (free, free_weight);
        for i in 0..count {
            if held[i] {
                shares.push(leasts[i].max(1));
            } else {
                let part = left * i64::from(weights[i]) / left_weight.max(1);
                shares.push((part as i32).max(1));
                left -= part;
                left_weight -= i64::from(weights[i]);
            }
        }
        // With every one held there's nobody to take what's over but the last.
        if free_weight == 0 {
            if let Some(last) = shares.last_mut() {
                *last += free as i32;
            }
        }
        return shares;
    }
}

/// How many of `subs` go in each of their columns, from the left. It's the fewest columns
/// that let every terminal have the height it would like, out of those that fit across `room`
/// beside the mains, which are `mains_width` wide between them without their gaps. When no
/// number of columns that fits does that, it's the most that fit, and there's always one.
fn sub_columns(
    room: Size<i32, Logical>,
    gap: i32,
    main_count: usize,
    mains_width: i32,
    subs: &[Wanted],
) -> Vec<usize> {
    let mut best = Vec::new();
    for columns in 1..=subs.len() {
        // As even as they go, with the ones over in the columns on the left.
        let counts: Vec<usize> = (0..columns)
            .map(|i| subs.len() / columns + usize::from(i < subs.len() % columns))
            .collect();
        let mut rest = subs;
        let (mut width, mut fits_down) = (mains_width, true);
        for count in &counts {
            let (column, after) = rest.split_at(*count);
            rest = after;
            width += column.iter().map(|sub| sub.size().w).max().unwrap_or(0);
            let stack: i32 = column.iter().map(|sub| sub.size().h).sum();
            fits_down &= stack + gap * (*count as i32 - 1) <= room.h;
        }
        let gaps = gap * (main_count + columns - 1) as i32;
        if columns > 1 && width + gaps > room.w {
            break;
        }
        best = counts;
        if fits_down {
            break;
        }
    }
    best
}

/// Arranges windows that ask for `mains` and `subs` in `room`, `gap` apart.
pub fn arrange(
    room: Rectangle<i32, Logical>,
    gap: i32,
    mains: &[Wanted],
    subs: &[Wanted],
) -> Arranged {
    if (mains.is_empty() && subs.is_empty()) || room.size.is_empty() {
        return Arranged {
            mains: vec![room; mains.len()],
            subs: vec![room; subs.len()],
        };
    }
    let mains_width = mains.iter().map(|main| main.size().w.max(1)).sum();
    // The terminals, a column at a time.
    let mut sub_columns_of = Vec::new();
    let mut rest = subs;
    for count in sub_columns(room.size, gap, mains.len(), mains_width, subs) {
        let (column, after) = rest.split_at(count);
        sub_columns_of.push(column);
        rest = after;
    }

    // A column is as wide as the widest thing in it would like.
    let wanted: Vec<i32> = mains
        .iter()
        .map(|main| main.size().w)
        .chain(
            sub_columns_of
                .iter()
                .map(|column| column.iter().map(|sub| sub.size().w).max().unwrap_or(0)),
        )
        .map(|width| width.max(1))
        .collect();
    let columns = wanted.len() as i32;
    let gaps = gap * (columns - 1);
    let total: i32 = wanted.iter().sum();
    let too_wide = total + gaps > room.size.w;

    // Each column's left edge and width.
    let mut spans = Vec::with_capacity(wanted.len());
    if too_wide {
        // A column is no narrower than the least of anything in it.
        let leasts: Vec<i32> = mains
            .iter()
            .map(|main| main.least.w)
            .chain(
                sub_columns_of
                    .iter()
                    .map(|column| column.iter().map(|sub| sub.least.w).max().unwrap_or(0)),
            )
            .collect();
        let mut x = room.loc.x;
        for width in share(room.size.w - gaps, &wanted, &leasts) {
            spans.push((x, width));
            x += width + gap;
        }
    } else {
        let mut x = room.loc.x + (room.size.w - total - gaps) / 2;
        for width in &wanted {
            spans.push((x, *width));
            x += width + gap;
        }
    }

    let column = |(x, width): (i32, i32), height: i32| {
        let height = height.min(room.size.h);
        let y = room.loc.y + (room.size.h - height) / 2;
        Rectangle::new((x, y).into(), (width, height).into())
    };
    let main_rects = mains
        .iter()
        .zip(&spans)
        .map(|(main, span)| column(*span, main.size().h))
        .collect();

    let mut sub_rects = Vec::with_capacity(subs.len());
    for (column, &(x, width)) in sub_columns_of.iter().zip(&spans[mains.len()..]) {
        let count = column.len() as i32;
        // An even share of the column each, but for those whose least is more than that.
        let leasts: Vec<i32> = column.iter().map(|sub| sub.least.h).collect();
        let shares = share(
            room.size.h - gap * (count - 1),
            &vec![1; column.len()],
            &leasts,
        );
        let heights: Vec<i32> = column
            .iter()
            .zip(shares)
            .map(|(sub, share)| sub.size().h.min(share))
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

    fn size(w: i32, h: i32) -> Wanted {
        least(w, h, 0, 0)
    }

    fn least(w: i32, h: i32, least_w: i32, least_h: i32) -> Wanted {
        Wanted {
            size: (w, h).into(),
            least: (least_w, least_h).into(),
        }
    }

    #[test]
    fn a_window_on_its_own_goes_in_the_middle_at_the_size_it_wants() {
        let arranged = arrange(rect(0, 0, 3000, 1600), 10, &[size(1400, 900)], &[]);
        assert_eq!(arranged.mains, [rect(800, 350, 1400, 900)]);
        assert!(arranged.subs.is_empty());
    }

    #[test]
    fn a_window_too_big_both_ways_fills_the_room() {
        let room = rect(10, 40, 1260, 700);
        let arranged = arrange(room, 10, &[size(1400, 900)], &[]);
        assert_eq!(arranged.mains, [room]);
    }

    #[test]
    fn a_window_too_big_one_way_fills_the_room_that_way_and_keeps_its_size_the_other() {
        let room = rect(10, 40, 1260, 700);
        let too_wide = arrange(room, 10, &[size(1400, 600)], &[]);
        assert_eq!(too_wide.mains, [rect(10, 90, 1260, 600)]);
        let too_tall = arrange(room, 10, &[size(1000, 900)], &[]);
        assert_eq!(too_tall.mains, [rect(140, 40, 1000, 700)]);
    }

    #[test]
    fn a_window_too_tall_leaves_the_ones_beside_it_as_they_were() {
        let arranged = arrange(
            rect(0, 0, 3000, 1000),
            10,
            &[size(1400, 1400)],
            &[size(700, 500)],
        );
        assert_eq!(arranged.mains, [rect(445, 0, 1400, 1000)]);
        assert_eq!(arranged.subs, [rect(1855, 250, 700, 500)]);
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
    fn windows_that_dont_fit_side_by_side_share_the_rooms_width() {
        let arranged = arrange(
            rect(0, 0, 1610, 900),
            10,
            &[size(1400, 800)],
            &[size(600, 500)],
        );
        // 1600 between them, 7 parts to 3, at the heights they wanted.
        assert_eq!(arranged.mains, [rect(0, 50, 1120, 800)]);
        assert_eq!(arranged.subs, [rect(1130, 200, 480, 500)]);
    }

    #[test]
    fn terminals_that_fit_down_one_column_stack_in_it() {
        let arranged = arrange(
            rect(0, 0, 3000, 1600),
            10,
            &[size(1400, 900)],
            &[size(700, 600), size(700, 600)],
        );
        // 1210 down the column, with 195 above and below.
        assert_eq!(arranged.subs[0], rect(1855, 195, 700, 600));
        assert_eq!(arranged.subs[1], rect(1855, 805, 700, 600));
    }

    #[test]
    fn terminals_share_one_column_when_theres_no_room_for_another() {
        let arranged = arrange(
            rect(0, 0, 2400, 1010),
            10,
            &[size(1400, 900)],
            &[size(700, 600), size(700, 600)],
        );
        // Two don't fit at 600 high, so each has half of what there is.
        assert_eq!(arranged.mains, [rect(145, 55, 1400, 900)]);
        assert_eq!(arranged.subs[0], rect(1555, 0, 700, 500));
        assert_eq!(arranged.subs[1], rect(1555, 510, 700, 500));
    }

    #[test]
    fn terminals_too_tall_to_stack_go_side_by_side_on_a_wide_screen() {
        let arranged = arrange(
            rect(0, 0, 3000, 1010),
            10,
            &[size(900, 900)],
            &[size(900, 900), size(900, 900)],
        );
        // Three columns of 900 and two gaps, which leaves 140 either side.
        assert_eq!(arranged.mains, [rect(140, 55, 900, 900)]);
        assert_eq!(
            arranged.subs,
            [rect(1050, 55, 900, 900), rect(1960, 55, 900, 900)]
        );
    }

    #[test]
    fn terminals_take_no_more_columns_than_they_need() {
        let arranged = arrange(
            rect(0, 0, 4000, 1010),
            10,
            &[size(900, 900)],
            &[
                size(700, 500),
                size(700, 500),
                size(700, 500),
                size(700, 500),
            ],
        );
        // Two to a column fit, so they don't go four across.
        let places: Vec<(i32, i32)> = arranged.subs.iter().map(|r| (r.loc.x, r.loc.y)).collect();
        assert_eq!(places, [(1750, 0), (1750, 510), (2460, 0), (2460, 510)]);
    }

    #[test]
    fn terminals_spread_over_the_columns_there_are_when_none_is_enough() {
        let arranged = arrange(
            rect(0, 0, 2800, 1010),
            10,
            &[size(900, 900)],
            &[size(900, 900), size(900, 900), size(900, 900)],
        );
        // Room for two columns of terminals, not three: two share the first.
        assert_eq!(
            arranged.subs,
            [
                rect(950, 0, 900, 500),
                rect(950, 510, 900, 500),
                rect(1860, 55, 900, 900)
            ]
        );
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

    #[test]
    fn a_window_keeps_its_least_width_when_the_room_is_shared() {
        let room = rect(0, 0, 1610, 900);
        // Without a least the terminal would get 480, as above.
        let arranged = arrange(room, 10, &[size(1400, 800)], &[least(600, 500, 740, 0)]);
        assert_eq!(arranged.mains, [rect(0, 50, 860, 800)]);
        assert_eq!(arranged.subs, [rect(870, 200, 740, 500)]);
    }

    #[test]
    fn the_others_share_what_a_least_width_leaves() {
        let arranged = arrange(
            rect(0, 0, 2020, 900),
            10,
            &[size(1500, 800), size(500, 800), least(500, 800, 800, 0)],
            &[],
        );
        // 2000 between them. The last would like 800, and at 3 parts to 1 of the 1200 left
        // the first two get 900 and 300.
        let widths: Vec<i32> = arranged.mains.iter().map(|r| r.size.w).collect();
        assert_eq!(widths, [900, 300, 800]);
        assert_eq!(arranged.mains[2].loc.x + 800, 2020);
    }

    #[test]
    fn leasts_the_room_cant_hold_are_left_aside() {
        let room = rect(0, 0, 1010, 900);
        let with = arrange(
            room,
            10,
            &[least(1400, 800, 700, 0)],
            &[least(600, 500, 600, 0)],
        );
        let without = arrange(room, 10, &[size(1400, 800)], &[size(600, 500)]);
        assert_eq!(with, without);
    }

    #[test]
    fn a_window_would_like_at_least_its_least() {
        let arranged = arrange(
            rect(0, 0, 3000, 1600),
            10,
            &[least(500, 400, 800, 600)],
            &[],
        );
        assert_eq!(arranged.mains, [rect(1100, 500, 800, 600)]);
    }

    #[test]
    fn a_terminal_keeps_its_least_height_in_the_stack() {
        let arranged = arrange(
            rect(0, 0, 2400, 1010),
            10,
            &[size(1400, 900)],
            &[least(700, 600, 0, 700), size(700, 600)],
        );
        // An even share is 500 each, and the first should have 700.
        assert_eq!(arranged.subs[0], rect(1555, 0, 700, 700));
        assert_eq!(arranged.subs[1], rect(1555, 710, 700, 300));
    }

    #[test]
    fn shares_keep_to_leasts_and_use_all_the_room() {
        assert_eq!(share(1000, &[1, 1], &[0, 0]), [500, 500]);
        assert_eq!(share(1000, &[3, 1], &[0, 400]), [600, 400]);
        assert_eq!(share(1000, &[1, 1, 1], &[500, 0, 400]), [500, 100, 400]);
        // Leasts that are all there is.
        assert_eq!(share(1000, &[1, 1], &[600, 400]), [600, 400]);
        // More than there is.
        assert_eq!(share(1000, &[3, 1], &[900, 400]), [750, 250]);
        for (room, weights, leasts) in [
            (997, vec![3, 5, 7], vec![0, 400, 0]),
            (10, vec![900, 900, 900], vec![0, 0, 0]),
            (801, vec![2, 2, 3], vec![300, 300, 200]),
        ] {
            assert_eq!(share(room, &weights, &leasts).iter().sum::<i32>(), room);
        }
    }
}
