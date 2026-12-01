# Shared async icon cache

Status: idea, not started. Asked for 2026-12-01.

## The problem

The `architecture-refinements` pass (`1be7aa2`) cleanly split `src/titlebar.rs` into
`src/paint.rs` (`TextPainter`, `Canvas`, colours), `src/notices.rs`, and `src/identity.rs`.
Two structural issues remain in icon loading across the built-in UI:

1. **Duplicated icon caches across painters:**
   - `BarPainter` (`src/bar.rs`), `SwitcherPainter` (`src/switcher.rs`),
     `LayoutSwitcherPainter` (`src/layout_switcher.rs`), and `FinderPainter`
     (`src/finder.rs`) each keep their own separate `Icons` map (`switcher::Icons`), so the
     same app icon is looked up and rasterized multiple times across overlays and the task
     bar.

2. **Synchronous filesystem I/O and SVG rasterization on the render thread:**
   - `icons::find()` and `icons::named()` (`src/icons.rs`) synchronously walk XDG
     `applications/` directories (`fs::read_dir` and reading `.desktop` files to match
     `StartupWMClass`), read PNGs from disk, and rasterize SVGs with `resvg` directly inside
     frame painting when a window first appears in the task bar, Alt+Tab, Super+Tab, or the
     window finder.
   - On a 120 Hz display (8.3 ms frame budget), a cold `.desktop` scan or SVG decode can
     stall the compositor main thread and drop frames.

## What a fix would involve

- Replace the four per-painter `Icons` maps with a single shared `IconCache` owned by
  `Painters` (`src/backend/mod.rs`), keyed by `(icon key, target size)` and passed into the
  bar and overlay painters alongside `&mut TextPainter`.
- Move `.desktop` scanning, theme lookup, PNG decoding, and `resvg` rasterization onto a
  background worker thread, following the same calloop channel pattern `src/screenshot.rs`
  already uses for PNG encoding:
  - Cache hits return the decoded `Icon` immediately.
  - Cache misses enqueue a lookup request on the worker thread (deduplicating in-flight keys),
    render the fallback initial tile for the current frame, and trigger `state.queue_redraw()`
    when the worker replies over the channel.
  - Index `.desktop` files (`Icon=` and `StartupWMClass=`) once on the worker thread instead
    of re-scanning `applications/` for every unknown app ID.

Things for the user to decide: whether the `.desktop` index should refresh automatically
when new apps are installed while custco is running, or invalidate on a miss/timer.

## When

Low-risk standalone improvement that pays off immediately for 120 Hz smoothness and removes
the remaining cross-imports between `bar.rs`, `switcher.rs`, `layout_switcher.rs`, and
`finder.rs`. Good first item in Phase 1 (`architecture-refactor-phases.md`).
