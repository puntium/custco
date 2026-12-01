//! The layout switcher, which is what Win+Tab shows while it goes through the desktop and the
//! layouts (`crate::wm::layouts`). A band across the middle of the screen holds a card for each,
//! most recently used first: a small picture of its screen with its windows on it, and under
//! that, for a layout, its primary window's icon, its app's name and its title. The desktop's
//! card says that's what it is, and how many windows it has.
//!
//! The selection stays put, in a frame in the middle of the band, and the cards slide along
//! under it, leftwards as Tab goes on through the layouts, so the card of the layout that's
//! chosen comes to rest in the frame.
//!
//! A card is painted once, with a plain slab for each window. The windows' own contents are
//! drawn over those slabs each frame, shrunk to fit, so a card shows what its windows last
//! looked like. A window that isn't on screen draws nothing new until it's back.

use cosmic_text::Weight;
use smithay::{
    backend::renderer::{
        element::{
            memory::MemoryRenderBuffer, solid::SolidColorRenderElement,
            utils::RescaleRenderElement, Id, Kind,
        },
        gles::GlesRenderer,
        Color32F,
    },
    desktop::Window,
    input::keyboard::{keysyms, ModifiersState},
    utils::{Logical, Physical, Point, Rectangle, Scale, Size},
};

use crate::{
    backend::window_surfaces,
    backend::Element,
    protocols::toplevel_icon,
    state::State,
    ui::badges,
    ui::bar::slab,
    ui::icons::{draw_icon, IconCache, Lookup, WindowIcon},
    ui::paint::{
        self, app_color, baseline, rgb, wash_out, Canvas, Rgb, TextPainter, INK, OUTLINE, PAPER,
    },
    ui::titlebar,
    wm::geometry::{border_rects, grown},
    wm::identity,
    wm::layouts::Workspace,
};

// Sizes are in logical pixels.
/// How wide a card's picture of the screen is: this share of the output's width, within
/// limits.
const PREVIEW_SHARE: i32 = 7;
const PREVIEW_MIN: i32 = 200;
const PREVIEW_MAX: i32 = 380;
/// Space between a card's edge and what's on it, and between its picture and its caption.
pub(crate) const CARD_PAD: i32 = 10;
const CAPTION_GAP: i32 = 8;
const CAPTION_HEIGHT: i32 = 34;
const ICON: i32 = 28;
const NAME_SIZE: f32 = 12.0;
const TITLE_SIZE: f32 = 10.0;
/// Space between two cards.
const CARD_GAP: i32 = 18;
/// Space above and below the cards on the band.
const BAND_PAD: i32 = 22;
/// The frame round the chosen card: how far out from the card it is, and how thick.
const FRAME_GAP: i32 = 4;
const FRAME: i32 = 4;
/// How thick the line round a window in a card's picture is.
const WINDOW_LINE: f32 = 1.0;

/// What's behind the windows in a card's picture.
const DESK: Rgb = rgb(0x2a2a30);
/// How faint the words are on the cards that aren't chosen.
const ELSEWHERE_TEXT: f32 = 0.6;
const TITLE_TEXT: f32 = 0.7;

/// The desktop or a layout in the switcher.
pub struct Card {
    pub workspace: Workspace,
    /// A layout's primary window. The desktop has none.
    pub window: Option<Window>,
    /// What to call it: the window's title, or what a window rule says in its place. For the
    /// desktop, how many windows it has.
    pub title: String,
    /// What a window rule says to call its app, in place of its process name. For the
    /// desktop, that it's the desktop.
    pub name: Option<String>,
    /// The icon a window rule gives a layout's primary window, in place of its own and its
    /// app's.
    pub icon: Option<String>,
    /// The screen the layout's windows are arranged on.
    pub screen: Rectangle<i32, Logical>,
    /// The layout's windows from bottom to top, each with where the layout puts it on that
    /// screen, title bar included.
    pub windows: Vec<(Window, Rectangle<i32, Logical>)>,
}

/// What the layout switcher shows.
pub struct LayoutSwitcherView {
    /// The layouts, most recently used first.
    pub cards: Vec<Card>,
    /// The card of the layout that's chosen.
    pub cursor: usize,
    /// How far along the cards the selection is, which is on its way to `cursor`.
    pub position: f64,
}

/// The part of the switcher at some point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    /// The card this far along.
    Card(usize),
    /// The band the cards are on.
    Band,
}

impl Part {
    /// Which card it is, if it's one.
    pub fn card(self) -> Option<usize> {
        match self {
            Part::Card(index) => Some(index),
            Part::Band => None,
        }
    }
}

/// What a key press means to the layout switcher.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    /// Win+Tab, or Win+Shift+Tab going backwards: on to the next layout, which brings the
    /// switcher up if it isn't.
    Cycle { backwards: bool },
    /// Escape, which goes back to what was up when it started.
    Cancel,
}

/// Whether this is Win+Tab, with or without Shift, which goes through the layouts from the
/// most recently used.
fn cycles_layouts(modifiers: &ModifiersState, keysym: u32) -> bool {
    let tab = keysym == keysyms::KEY_Tab || keysym == keysyms::KEY_ISO_Left_Tab;
    modifiers.logo && !modifiers.ctrl && !modifiers.alt && tab
}

/// What a key press does as the shortcut that brings the layout switcher up, which is
/// Win+Tab.
pub fn shortcut(modifiers: &ModifiersState, keysym: u32) -> Option<Key> {
    cycles_layouts(modifiers, keysym).then_some(Key::Cycle {
        backwards: modifiers.shift,
    })
}

/// What a key press does to the layout switcher while Win+Tab has it up: Tab and the arrows
/// move it along, and Escape calls it off. Other keys do what they always do.
pub fn key(modifiers: &ModifiersState, keysym: u32) -> Option<Key> {
    if let Some(key) = shortcut(modifiers, keysym) {
        return Some(key);
    }
    match keysym {
        keysyms::KEY_Escape => Some(Key::Cancel),
        keysyms::KEY_Left => Some(Key::Cycle { backwards: true }),
        keysyms::KEY_Right => Some(Key::Cycle { backwards: false }),
        _ => None,
    }
}

impl State {
    /// Does what a key press means to the layout switcher.
    pub fn layout_switcher_key(&mut self, key: Key) {
        match key {
            Key::Cycle { backwards } => self.cycle_layouts(backwards),
            Key::Cancel => self.cancel_layout_cycle(),
        }
    }
}

/// Where the switcher's parts are on an output, from its top-left corner.
struct Strip {
    output: Size<i32, Logical>,
    /// A card's picture of the screen.
    preview: Size<i32, Logical>,
    card: Size<i32, Logical>,
}

impl Strip {
    fn new(output: Size<i32, Logical>) -> Self {
        let width = (output.w / PREVIEW_SHARE).clamp(PREVIEW_MIN, PREVIEW_MAX);
        // The output's shape, within reason.
        let height = (width * output.h / output.w.max(1)).clamp(width / 3, width);
        let preview = Size::from((width, height));
        let card = card_size(preview);
        Self {
            output,
            preview,
            card,
        }
    }

    /// The band, which goes right across the output, half way down.
    fn band(&self) -> Rectangle<i32, Logical> {
        let height = self.card.h + 2 * BAND_PAD;
        Rectangle::new(
            (0, (self.output.h - height) / 2).into(),
            (self.output.w, height).into(),
        )
    }

    /// Where the chosen card comes to rest, in the middle of the band.
    fn slot(&self) -> Rectangle<i32, Logical> {
        let x = (self.output.w - self.card.w) / 2;
        Rectangle::new((x, self.band().loc.y + BAND_PAD).into(), self.card)
    }

    /// The left edge of the card `index` along, with the selection at `position`.
    fn card_left(&self, index: usize, position: f64) -> f64 {
        let pitch = f64::from(self.card.w + CARD_GAP);
        f64::from(self.slot().loc.x) + (index as f64 - position) * pitch
    }

    /// The part of the switcher at `pos`, with `count` cards and the selection at `position`.
    fn part_at(&self, count: usize, position: f64, pos: Point<f64, Logical>) -> Option<Part> {
        if !self.band().to_f64().contains(pos) {
            return None;
        }
        let slot = self.slot();
        let rows = f64::from(slot.loc.y)..f64::from(slot.loc.y + slot.size.h);
        let card = (0..count).find(|&index| {
            let left = self.card_left(index, position);
            (left..left + f64::from(self.card.w)).contains(&pos.x)
        });
        Some(match card {
            Some(index) if rows.contains(&pos.y) => Part::Card(index),
            _ => Part::Band,
        })
    }
}

/// How big a card is whose picture is `preview` big: the picture, the caption under it, and
/// the space round them.
pub(crate) fn card_size(preview: Size<i32, Logical>) -> Size<i32, Logical> {
    Size::from((
        preview.w + 2 * CARD_PAD,
        CARD_PAD + preview.h + CAPTION_GAP + CAPTION_HEIGHT + CARD_PAD,
    ))
}

/// The part of the switcher at `pos` on an output `output` big, with `count` cards and the
/// selection at `position`.
pub fn part_at(
    output: Size<i32, Logical>,
    count: usize,
    position: f64,
    pos: Point<f64, Logical>,
) -> Option<Part> {
    Strip::new(output).part_at(count, position, pos)
}

/// Shrinks what's on a screen into a card's picture of it.
struct Shrink {
    screen: Point<i32, Logical>,
    by: f64,
    /// Where the screen's corner goes in the picture, which the screen sits in the middle of
    /// when it's another shape.
    corner: (f64, f64),
}

impl Shrink {
    fn new(screen: Rectangle<i32, Logical>, preview: Size<i32, Logical>) -> Self {
        let (w, h) = (
            f64::from(screen.size.w.max(1)),
            f64::from(screen.size.h.max(1)),
        );
        let by = (f64::from(preview.w) / w).min(f64::from(preview.h) / h);
        Self {
            screen: screen.loc,
            by,
            corner: (
                (f64::from(preview.w) - w * by) / 2.0,
                (f64::from(preview.h) - h * by) / 2.0,
            ),
        }
    }

    /// Where `rect` on the screen is in the picture, from the picture's corner. It keeps at
    /// least a pixel each way.
    fn rect(&self, rect: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
        let x = |x: i32| (self.corner.0 + f64::from(x - self.screen.x) * self.by).round() as i32;
        let y = |y: i32| (self.corner.1 + f64::from(y - self.screen.y) * self.by).round() as i32;
        let (left, top) = (x(rect.loc.x), y(rect.loc.y));
        let right = x(rect.loc.x + rect.size.w).max(left + 1);
        let bottom = y(rect.loc.y + rect.size.h).max(top + 1);
        Rectangle::new((left, top).into(), (right - left, bottom - top).into())
    }

    /// How tall a title bar `height` tall is in the picture, for a window that's `within`
    /// tall there: enough to see, and never the whole window.
    fn bar(&self, height: i32, within: i32) -> i32 {
        if height <= 0 {
            return 0;
        }
        let shrunk = (f64::from(height) * self.by).round() as i32;
        shrunk.max(2).min((within - 1).max(0))
    }
}

/// A window in a card's picture, from the card's corner.
#[derive(Clone, PartialEq)]
pub(crate) struct Mini {
    /// The whole of it, title bar included.
    pub frame: Rectangle<i32, Logical>,
    /// How tall its title bar is, which is nothing for a window that draws its own.
    pub bar: i32,
    pub color: Rgb,
}

impl Mini {
    /// Where the window's own contents go.
    pub(crate) fn body(&self) -> Rectangle<i32, Logical> {
        Rectangle::new(
            (self.frame.loc.x, self.frame.loc.y + self.bar).into(),
            (self.frame.size.w, self.frame.size.h - self.bar).into(),
        )
    }
}

/// What a card was painted from.
#[derive(PartialEq)]
pub(crate) struct CardLook {
    pub title: String,
    pub name: Option<String>,
    pub app_id: Option<String>,
    pub process: String,
    /// The icon a window rule gives the window and the one it has set for itself, if any.
    pub icon: WindowIcon,
    /// The count its app wants on its icon, if any (`crate::ui::badges`).
    pub badge: Option<u32>,
    pub chosen: bool,
    pub preview: Size<i32, Logical>,
    pub size: Size<i32, Logical>,
    /// The layout's windows from bottom to top.
    pub minis: Vec<Mini>,
    pub buffer_scale: i32,
}

/// Paints the layout switcher. Cards are kept until they'd look different.
pub struct LayoutSwitcherPainter {
    cards: Vec<(Workspace, CardLook, Option<u64>, MemoryRenderBuffer)>,
    /// The frame round the chosen card, and the band's two rules and its paper.
    frame: [Id; 4],
    band: [Id; 3],
}

impl LayoutSwitcherPainter {
    pub fn new() -> Self {
        Self {
            cards: Vec::new(),
            frame: std::array::from_fn(|_| Id::new()),
            band: std::array::from_fn(|_| Id::new()),
        }
    }

    /// Call when the switcher isn't up, to let go of the cards it had.
    pub fn put_away(&mut self) {
        self.cards.clear();
    }

    /// The switcher on an output `size` big, front to back: the frame round the chosen card,
    /// the cards with their windows' contents over them, and the band they're on.
    #[allow(clippy::too_many_arguments)]
    pub fn elements(
        &mut self,
        renderer: &mut GlesRenderer,
        text: &mut TextPainter,
        icons: &mut IconCache,
        view: &LayoutSwitcherView,
        size: Size<i32, Logical>,
        scale: f64,
    ) -> Vec<Element> {
        let strip = Strip::new(size);
        let buffer_scale = scale.ceil() as i32;
        let physical = |rect: Rectangle<i32, Logical>| -> Rectangle<i32, Physical> {
            rect.to_physical_precise_round(scale)
        };
        let mut elements = Vec::new();

        let slot = strip.slot();
        let out = FRAME_GAP + FRAME;
        let sides = border_rects(grown(slot, out), FRAME);
        let sides = sides.into_iter().zip(&self.frame);
        elements.extend(sides.map(|(side, id)| solid(id, physical(side), INK)));

        // Cards of layouts that have gone, or that were painted for another screen that has
        // gone, aren't kept.
        self.cards
            .retain(|(id, ..)| view.cards.iter().any(|card| card.workspace == *id));
        for (index, card) in view.cards.iter().enumerate() {
            let left = strip.card_left(index, view.position);
            if left + f64::from(strip.card.w) <= 0.0 || left >= f64::from(size.w) {
                continue;
            }
            let shrink = Shrink::new(card.screen, strip.preview);
            let minis = card.windows.iter().map(|(window, frame)| {
                let mut frame = shrink.rect(*frame);
                frame.loc += Point::from((CARD_PAD, CARD_PAD));
                let (_, app_id) = identity::toplevel_names(window);
                let process = identity::process_name_of(window);
                Mini {
                    frame,
                    bar: shrink.bar(titlebar::height(window), frame.size.h),
                    color: app_color(app_id.as_deref().unwrap_or(&process)),
                }
            });
            // The desktop has no window to take an icon and a colour from, and gets a tile
            // with its initial, as an app whose icon wasn't found does.
            let (app_id, process, own_icon) = match &card.window {
                Some(window) => (
                    identity::toplevel_names(window).1,
                    identity::process_name_of(window),
                    toplevel_icon::of(window),
                ),
                None => (None, "desktop".to_owned(), None),
            };
            let look = CardLook {
                title: card.title.clone(),
                name: card.name.clone(),
                badge: badges::of(app_id.as_deref()),
                app_id,
                process,
                icon: WindowIcon {
                    ruled: card.icon.clone(),
                    own: own_icon,
                },
                chosen: index == view.cursor,
                preview: strip.preview,
                size: strip.card,
                minis: minis.collect(),
                buffer_scale,
            };

            // One painting per layout for each size of card, since two screens can differ.
            let same_card =
                |(id, painted, ..): &(Workspace, CardLook, Option<u64>, MemoryRenderBuffer)| {
                    *id == card.workspace
                        && painted.size == look.size
                        && painted.buffer_scale == look.buffer_scale
                };
            let icons_revision = icons.revision();
            let kept = match self.cards.iter().position(same_card) {
                Some(kept)
                    if self.cards[kept].1 == look
                        && self.cards[kept].2.is_none_or(|rev| rev == icons_revision) =>
                {
                    kept
                }
                kept => {
                    let (buffer, pending) = paint_card(text, icons, &look);
                    let pending_at = pending.then_some(icons.revision());
                    if let Some(kept) = kept {
                        self.cards.swap_remove(kept);
                    }
                    self.cards.push((card.workspace, look, pending_at, buffer));
                    self.cards.len() - 1
                }
            };
            let (_, look, _, buffer) = &self.cards[kept];

            let corner: Point<i32, Physical> =
                Point::<f64, Logical>::from((left, f64::from(slot.loc.y)))
                    .to_physical_precise_round(scale);
            // The windows' contents, from the top one down, over the slabs painted for them.
            for ((window, _), mini) in card.windows.iter().zip(&look.minis).rev() {
                elements.extend(window_elements(
                    renderer,
                    window,
                    corner,
                    mini.body(),
                    scale,
                    1.0,
                ));
            }
            match paint::buffer_element_at(renderer, buffer, corner.to_f64(), None) {
                Ok(element) => elements.push(element.into()),
                Err(error) => tracing::error!(?error, "failed to draw a layout's card"),
            }
        }

        let band = strip.band();
        let rule = |y: i32| Rectangle::new((band.loc.x, y).into(), (band.size.w, OUTLINE).into());
        let pieces = [
            (rule(band.loc.y), INK),
            (rule(band.loc.y + band.size.h - OUTLINE), INK),
            (band, PAPER),
        ];
        let pieces = pieces.into_iter().zip(&self.band);
        elements.extend(pieces.map(|((piece, color), id)| solid(id, physical(piece), color)));
        elements
    }
}

/// `window`'s contents, shrunk to fill `body`, which is where they go on a card whose corner
/// is at `corner`, `alpha` opaque.
pub(crate) fn window_elements(
    renderer: &mut GlesRenderer,
    window: &Window,
    corner: Point<i32, Physical>,
    body: Rectangle<i32, Logical>,
    scale: f64,
    alpha: f32,
) -> Vec<Element> {
    let geometry = window.geometry();
    if geometry.size.w <= 0 || geometry.size.h <= 0 || body.size.w <= 0 || body.size.h <= 0 {
        return Vec::new();
    }
    let at: Point<i32, Physical> = corner + body.loc.to_physical_precise_round(scale);
    let shrink = Scale::from((
        f64::from(body.size.w) / f64::from(geometry.size.w),
        f64::from(body.size.h) / f64::from(geometry.size.h),
    ));
    let origin = at - geometry.loc.to_physical_precise_round(scale);
    window_surfaces(renderer, window, origin, scale, alpha)
        .into_iter()
        .map(|surface| Element::from(RescaleRenderElement::from_element(surface, at, shrink)))
        .collect()
}

pub(crate) fn solid(id: &Id, area: Rectangle<i32, Physical>, [r, g, b]: Rgb) -> Element {
    let color = Color32F::from([r, g, b, 1.0]);
    SolidColorRenderElement::new(id.clone(), area, 0, color, Kind::Unspecified).into()
}

/// A layout's card: a picture of its screen, with a slab for each window where the window's
/// contents go, and under it the primary window's icon, its app's name and its title. The
/// chosen layout's is in its app's colour, and the rest are washed out. Also returns whether
/// the card's icon is still loading on the background thread.
pub(crate) fn paint_card(
    text: &mut TextPainter,
    icons: &mut IconCache,
    look: &CardLook,
) -> (MemoryRenderBuffer, bool) {
    let scale = look.buffer_scale;
    let s = scale as f32;
    let (width, height) = (look.size.w * scale, look.size.h * scale);
    let line = OUTLINE * scale;
    let pad = CARD_PAD * scale;

    let app = look.app_id.as_deref().unwrap_or(&look.process);
    let color = app_color(app);
    let (fill, opacity) = if look.chosen {
        (color, 1.0)
    } else {
        (wash_out(color), ELSEWHERE_TEXT)
    };
    let mut canvas = Canvas::new(width, height, INK);
    canvas.fill(line, line, width - line, height - line, fill);

    // The screen, and the windows on it from the bottom one up.
    let (preview_w, preview_h) = (look.preview.w * scale, look.preview.h * scale);
    let thin = ((WINDOW_LINE * s) as i32).max(1);
    slab(
        &mut canvas,
        pad - thin,
        pad - thin,
        pad + preview_w + thin,
        pad + preview_h + thin,
        thin,
        DESK,
    );
    for mini in &look.minis {
        let (x0, y0) = (mini.frame.loc.x * scale, mini.frame.loc.y * scale);
        let (x1, y1) = (
            x0 + mini.frame.size.w * scale,
            y0 + mini.frame.size.h * scale,
        );
        canvas.fill(x0 - thin, y0 - thin, x1 + thin, y1 + thin, INK);
        canvas.fill(x0, y0, x1, y1, PAPER);
        canvas.fill(x0, y0, x1, y0 + mini.bar * scale, mini.color);
    }

    // The caption: the icon, then the app's name over the window's title.
    let caption_top = pad + preview_h + CAPTION_GAP * scale;
    let caption_bottom = caption_top + CAPTION_HEIGHT * scale;
    let icon_pixels = ICON * scale;
    let icon_left = pad;
    let icon_top = caption_top + (CAPTION_HEIGHT * scale - icon_pixels) / 2;
    let tint = (!look.chosen).then_some(wash_out as fn(Rgb) -> Rgb);
    let (own, app_id) = (&look.icon, look.app_id.as_deref());
    let mut icon_pending = false;
    match icons.lookup(own, app_id, &look.process, icon_pixels) {
        Lookup::Ready(Some(icon)) => {
            let left = icon_left + (icon_pixels - icon.width) / 2;
            let top = icon_top + (icon_pixels - icon.height) / 2;
            draw_icon(&mut canvas, icon, left, top, tint);
        }
        lookup => {
            icon_pending = matches!(lookup, Lookup::Pending);
            // A tile with the app's initial stands in for an icon that wasn't found or is
            // still loading on the background thread.
            let tile = tint.map_or(color, |wash| wash(color));
            let (right, bottom) = (icon_left + icon_pixels, icon_top + icon_pixels);
            slab(&mut canvas, icon_left, icon_top, right, bottom, scale, tile);
            let initial: String = app.chars().next().map_or_else(
                || "?".to_string(),
                |initial| initial.to_uppercase().to_string(),
            );
            let letter = text.shape(&initial, Weight::EXTRA_BOLD, NAME_SIZE * s, 0.0);
            let letter_x = (icon_left + right) as f32 / 2.0 - letter.width() / 2.0;
            let y = baseline(icon_top, bottom, NAME_SIZE, s);
            text.draw_text(&mut canvas, &letter, letter_x, y, opacity);
        }
    }
    if let Some(count) = look.badge {
        let right = icon_left + icon_pixels;
        badges::paint(
            &mut canvas,
            text,
            count,
            right,
            icon_top,
            icon_pixels,
            s,
            tint,
        );
    }

    let text_left = (icon_left + icon_pixels + CAPTION_GAP * scale) as f32;
    let room = (width - pad) as f32 - text_left;
    let mut line_of = |canvas: &mut Canvas, words: &str, size: f32, y: f32, opacity: f32| {
        let words = text.shape_to_fit(&words.to_uppercase(), size * s, room);
        text.draw_text(canvas, &words, text_left, y, opacity);
    };
    let name = match &look.name {
        Some(name) => name,
        None if look.process.is_empty() => app,
        None => &look.process,
    };
    let title = if look.title.is_empty() {
        &look.process
    } else {
        &look.title
    };
    let middle = (caption_top + caption_bottom) / 2;
    let name_y = baseline(caption_top, middle, NAME_SIZE, s);
    line_of(&mut canvas, name, NAME_SIZE, name_y, opacity);
    let title_y = baseline(middle, caption_bottom, TITLE_SIZE, s);
    line_of(
        &mut canvas,
        title,
        TITLE_SIZE,
        title_y,
        opacity * TITLE_TEXT,
    );

    (canvas.into_buffer(scale), icon_pending)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modifiers(logo: bool, shift: bool, alt: bool) -> ModifiersState {
        ModifiersState {
            logo,
            shift,
            alt,
            ..Default::default()
        }
    }

    #[test]
    fn win_tab_goes_through_the_layouts_and_alt_tab_doesnt() {
        let win = modifiers(true, false, false);
        assert_eq!(
            shortcut(&win, keysyms::KEY_Tab),
            Some(Key::Cycle { backwards: false })
        );
        let win_shift = modifiers(true, true, false);
        assert_eq!(
            shortcut(&win_shift, keysyms::KEY_ISO_Left_Tab),
            Some(Key::Cycle { backwards: true })
        );
        let alt = modifiers(false, false, true);
        assert_eq!(shortcut(&alt, keysyms::KEY_Tab), None);
        assert_eq!(shortcut(&win, keysyms::KEY_a), None);
    }

    #[test]
    fn while_layouts_are_cycling_the_arrows_and_escape_are_the_switchers() {
        let win = modifiers(true, false, false);
        assert_eq!(
            key(&win, keysyms::KEY_Tab),
            Some(Key::Cycle { backwards: false })
        );
        let win_shift = modifiers(true, true, false);
        assert_eq!(
            key(&win_shift, keysyms::KEY_ISO_Left_Tab),
            Some(Key::Cycle { backwards: true })
        );
        assert_eq!(
            key(&win, keysyms::KEY_Left),
            Some(Key::Cycle { backwards: true })
        );
        assert_eq!(
            key(&win, keysyms::KEY_Right),
            Some(Key::Cycle { backwards: false })
        );
        assert_eq!(key(&win, keysyms::KEY_Escape), Some(Key::Cancel));
        // Other keys keep their meaning.
        assert_eq!(key(&win, keysyms::KEY_1), None);
    }

    #[test]
    fn the_chosen_card_sits_in_the_middle_and_the_rest_run_off_to_its_sides() {
        let strip = Strip::new((1400, 900).into());
        assert_eq!(strip.preview, Size::from((200, 128)));
        let slot = strip.slot();
        assert_eq!(slot.loc.x + slot.size.w / 2, 700);
        let band = strip.band();
        assert_eq!(band.loc.y + band.size.h / 2, 450);
        assert_eq!((band.loc.x, band.size.w), (0, 1400));

        // With the selection on the second card, that's the one in the slot.
        assert_eq!(strip.card_left(1, 1.0), f64::from(slot.loc.x));
        let pitch = f64::from(strip.card.w + CARD_GAP);
        assert_eq!(strip.card_left(0, 1.0), f64::from(slot.loc.x) - pitch);
        assert_eq!(strip.card_left(3, 1.0), f64::from(slot.loc.x) + 2.0 * pitch);
    }

    #[test]
    fn the_cards_slide_leftwards_as_the_selection_goes_on() {
        let strip = Strip::new((1400, 900).into());
        let before = strip.card_left(2, 1.0);
        let midway = strip.card_left(2, 1.5);
        let after = strip.card_left(2, 2.0);
        assert!(before > midway && midway > after);
        assert_eq!(after, f64::from(strip.slot().loc.x));
    }

    #[test]
    fn the_switcher_knows_which_card_a_point_is_on() {
        let output = Size::from((1400, 900));
        let strip = Strip::new(output);
        let slot = strip.slot();
        let pitch = f64::from(strip.card.w + CARD_GAP);
        let middle = Point::from((700.0, 450.0));
        assert_eq!(part_at(output, 3, 1.0, middle), Some(Part::Card(1)));
        let left = Point::from((700.0 - pitch, 450.0));
        assert_eq!(part_at(output, 3, 1.0, left), Some(Part::Card(0)));
        // The same spot once the cards have slid along.
        assert_eq!(part_at(output, 3, 2.0, middle), Some(Part::Card(2)));
        // Between two cards, above the cards, and past the last one.
        let between = Point::from((f64::from(slot.loc.x) - 5.0, 450.0));
        assert_eq!(part_at(output, 3, 1.0, between), Some(Part::Band));
        let above = Point::from((700.0, f64::from(slot.loc.y) - 5.0));
        assert_eq!(part_at(output, 3, 1.0, above), Some(Part::Band));
        let past = Point::from((700.0 + 2.0 * pitch, 450.0));
        assert_eq!(part_at(output, 3, 1.0, past), Some(Part::Band));
        // Off the band.
        assert_eq!(part_at(output, 3, 1.0, (700.0, 100.0).into()), None);
    }

    #[test]
    fn a_screen_shrinks_into_a_picture_with_its_windows_in_place() {
        // A screen at (1000, 0), a tenth the size in the picture.
        let screen = Rectangle::new((1000, 0).into(), (2000, 1000).into());
        let shrink = Shrink::new(screen, (200, 100).into());
        let window = Rectangle::new((1500, 100).into(), (1000, 800).into());
        assert_eq!(
            shrink.rect(window),
            Rectangle::new((50, 10).into(), (100, 80).into())
        );
        assert_eq!(shrink.bar(30, 80), 3);
        assert_eq!(shrink.bar(0, 80), 0);
        // A title bar never shrinks away, and never takes the whole window.
        assert_eq!(shrink.bar(4, 80), 2);
        assert_eq!(shrink.bar(30, 2), 1);
    }

    #[test]
    fn a_screen_of_another_shape_sits_in_the_middle_of_the_picture() {
        // A square screen in a picture twice as wide as it's tall.
        let screen = Rectangle::new((0, 0).into(), (1000, 1000).into());
        let shrink = Shrink::new(screen, (200, 100).into());
        assert_eq!(
            shrink.rect(screen),
            Rectangle::new((50, 0).into(), (100, 100).into())
        );
        // Something too small to see keeps a pixel.
        let speck = Rectangle::new((500, 500).into(), (2, 2).into());
        assert_eq!(shrink.rect(speck).size, Size::from((1, 1)));
    }
}
