//! Layout arithmetic for the bottom strip.
//!
//! All functions are pure: the caller supplies the terminal size and the art
//! size, and gets back numbers, so the whole layout is unit-testable without
//! a terminal.

use anyhow::bail;

/// How many rows the bottom strip should occupy.
///
/// Defaults to half the screen (at least four rows) and is clamped so at least
/// two rows remain above it for the shell. Screens shorter than five rows are
/// refused.
pub fn strip_rows(rows: u16, requested: Option<u16>) -> anyhow::Result<u16> {
    if rows < 5 {
        bail!("the terminal is too short for a strip (needs at least 5 rows; use --full)");
    }
    if let Some(n) = requested
        && n < 3
    {
        bail!("--strip-rows must be at least 3");
    }
    let n = requested.unwrap_or((rows / 2).max(4));
    Ok(n.min(rows - 2))
}

/// Target art width for the strip: the screen width minus a small margin,
/// rounded to a multiple of five, clamped to `20..=160`, never wider than the
/// screen.
pub fn strip_cols(cols: u16) -> u16 {
    ((cols.saturating_sub(4) + 2) / 5 * 5)
        .clamp(20, 160)
        .min(cols)
}

/// Gap between the art and the info column, in cells.
pub const INFO_GAP: u16 = 2;
/// The narrowest info column worth drawing.
pub const MIN_INFO: u16 = 8;
/// The narrowest art column kept when the info is shown.
pub const MIN_ART: u16 = 20;

/// Split `available` cells between art and info.
///
/// The info is capped at half the strip so the animation keeps at least half;
/// the art never drops below `MIN_ART`; a leftover info column narrower than
/// `MIN_INFO` is dropped and the art takes the whole width. An explicit art
/// width wins, and the info takes what is left after it.
pub fn widths(available: u16, natural_info: u16, explicit_art: Option<u16>) -> (u16, u16) {
    if natural_info == 0 {
        return (explicit_art.unwrap_or(available).min(available), 0);
    }
    if let Some(art) = explicit_art {
        let art = art.min(available);
        let info = available
            .saturating_sub(art.saturating_add(INFO_GAP))
            .min(natural_info);
        return (art, if info < MIN_INFO { 0 } else { info });
    }
    let info = natural_info.min(available / 2);
    let art = available.saturating_sub(INFO_GAP + info);
    if art >= MIN_ART {
        (art, info)
    } else {
        (available, 0)
    }
}

/// Split `available` cells between art and info for in-place playback.
///
/// Unlike the strip, the info may use everything left after the art's
/// `MIN_ART`, so a one-shot fetch is not clipped to half the screen. An
/// explicit art width wins; a leftover info column narrower than `MIN_INFO` is
/// dropped and the art takes the whole width.
pub fn inline_widths(available: u16, natural_info: u16, explicit_art: Option<u16>) -> (u16, u16) {
    if natural_info == 0 {
        return (explicit_art.unwrap_or(available).min(available), 0);
    }
    if let Some(art) = explicit_art {
        return widths(available, natural_info, Some(art));
    }
    let info = natural_info.min(available.saturating_sub(INFO_GAP + MIN_ART));
    let art = available.saturating_sub(INFO_GAP + info);
    if info < MIN_INFO || art < MIN_ART {
        (available, 0)
    } else {
        (art, info)
    }
}

/// Whether the art should be sized by width or by a height cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// Width binds; let the converter preserve aspect with `-W`.
    Width,
    /// The strip's height binds; cap it with `-H`.
    Height { cap: u16 },
}

/// Decide how to fit a source of `src_w`×`src_h` into `cols` cells and a strip
/// of `cap` rows.
///
/// Terminal cells are roughly twice as tall as they are wide, so the natural
/// row count for a width-bound render is `cols * src_h / (2 * src_w)`; aspect
/// is never distorted.
pub fn fit(src_w: u32, src_h: u32, cols: u16, cap: u16) -> Fit {
    let w = u64::from(src_w.max(1));
    let h = u64::from(src_h.max(1));
    let natural = u64::from(cols) * h / (2 * w);
    if natural <= u64::from(cap) {
        Fit::Width
    } else {
        Fit::Height { cap }
    }
}

/// The art height cap for a pinned block.
///
/// An explicit `-H` wins but is never allowed past the usable rows. Without it
/// the art is fit to `max_block` even when `-W` fixes the width, so a tall
/// source is scaled instead of rendered only to be cropped.
pub fn pin_cap(
    explicit: Option<u16>,
    src_w: u32,
    src_h: u32,
    art_width: u16,
    max_block: u16,
) -> Option<u16> {
    if let Some(height) = explicit {
        return Some(height.min(max_block));
    }
    match fit(src_w, src_h, art_width, max_block) {
        Fit::Width => None,
        Fit::Height { cap } => Some(cap),
    }
}

/// Where the art sits inside the strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Rows of padding above the art, inside the strip.
    pub top: u16,
    /// Columns of padding to the left of the art.
    pub left: u16,
}

/// Centre `art_rows`×`art_cols` inside a `strip`-row, `cols`-wide strip.
pub fn layout(strip: u16, cols: u16, art_rows: u16, art_cols: u16) -> Layout {
    Layout {
        top: strip.saturating_sub(art_rows) / 2,
        left: cols.saturating_sub(art_cols) / 2,
    }
}

/// The frame playing at `elapsed_ms` for a `fps` animation.
pub fn frame_index(elapsed_ms: u64, fps: f32) -> u64 {
    ((elapsed_ms as f64 * f64::from(fps.max(0.0))) / 1000.0).floor() as u64
}

/// Rows kept for the shell below a pinned fetch.
pub const MIN_SHELL: u16 = 6;
/// The shortest block worth pinning.
pub const MIN_BLOCK: u16 = 3;

/// The tallest block a pinned fetch may use.
///
/// A screen with no room for the block plus the shell is refused; `--full` is
/// the way to show a taller fetch.
pub fn pin_block_rows(rows: u16) -> anyhow::Result<u16> {
    if rows < MIN_SHELL + MIN_BLOCK {
        bail!("the terminal is too short for a pinned fetch (needs at least 9 rows; use --full)");
    }
    Ok(rows - MIN_SHELL)
}

/// Where a pinned block lands, and how far the screen scrolls to make room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinLayout {
    /// First row of the block.
    pub top: u16,
    /// Rows the block occupies.
    pub height: u16,
    /// Screen rows to scroll up before painting; zero when it already fits.
    pub scroll: u16,
}

/// Place a block of `height` rows at `cursor_row`, scrolling only as far as
/// needed to leave `MIN_SHELL` rows below it.
///
/// `height` is clamped to what the screen can hold, and a cursor report from
/// outside the screen is clamped into it. `scroll` is how far the content must
/// move up for the block to sit at `top`.
pub fn pin_layout(rows: u16, cursor_row: u16, height: u16) -> PinLayout {
    let usable = rows.saturating_sub(MIN_SHELL).max(1);
    let height = height.clamp(1, usable);
    let cursor = cursor_row.clamp(1, rows.max(1));
    let end = cursor + height - 1;
    let deficit = end.saturating_sub(usable);
    let top = cursor.saturating_sub(deficit).max(1);
    PinLayout {
        top,
        height,
        scroll: cursor - top,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_height_defaults_to_half_and_clamps() {
        assert_eq!(strip_rows(24, None).unwrap(), 12);
        assert_eq!(strip_rows(9, None).unwrap(), 4);
        assert_eq!(strip_rows(7, None).unwrap(), 4);
        assert_eq!(strip_rows(5, None).unwrap(), 3);
        assert!(strip_rows(4, None).is_err());
        assert_eq!(strip_rows(24, Some(20)).unwrap(), 20);
        assert_eq!(strip_rows(10, Some(50)).unwrap(), 8);
        assert!(strip_rows(24, Some(2)).is_err());
    }

    #[test]
    fn strip_width_rounds_and_clamps() {
        assert_eq!(strip_cols(80), 75);
        assert_eq!(strip_cols(100), 95);
        assert_eq!(strip_cols(30), 25);
        assert_eq!(strip_cols(20), 20);
        assert_eq!(strip_cols(10), 10);
        assert_eq!(strip_cols(200), 160);
    }

    #[test]
    fn the_strip_width_splits_between_art_and_info() {
        assert_eq!(widths(75, 0, None), (75, 0));
        assert_eq!(widths(75, 20, None), (53, 20));
        assert_eq!(widths(75, 60, None), (36, 37)); // info capped at half
        assert_eq!(widths(30, 60, None), (30, 0)); // no room: art only
        assert_eq!(widths(75, 60, Some(40)), (40, 33)); // explicit width wins
        assert_eq!(widths(75, 60, Some(70)), (70, 0)); // leftover too narrow
    }

    #[test]
    fn in_place_gives_the_info_its_natural_width_before_the_art() {
        assert_eq!(inline_widths(75, 0, None), (75, 0));
        // The info is not capped at half; the art keeps at least 20 cells.
        assert_eq!(inline_widths(75, 60, None), (20, 53));
        assert_eq!(inline_widths(100, 55, None), (43, 55));
        assert_eq!(inline_widths(75, 20, None), (53, 20));
        assert_eq!(inline_widths(30, 60, None), (20, 8));
        // Too narrow for a useful info column: art takes everything.
        assert_eq!(inline_widths(25, 60, None), (25, 0));
        // An explicit art width wins, exactly as in the strip.
        assert_eq!(inline_widths(75, 60, Some(40)), (40, 33));
        assert_eq!(inline_widths(75, 60, Some(70)), (70, 0));
    }

    #[test]
    fn fit_preserves_aspect_and_prefers_height_when_needed() {
        // 16:9 at 80 cells would be 16 rows; a 12-row strip binds.
        assert_eq!(fit(2560, 1080, 80, 12), Fit::Height { cap: 12 });
        // A wide panorama at 100 cells is only 5 rows: width binds.
        assert_eq!(fit(1000, 100, 100, 12), Fit::Width);
    }

    #[test]
    fn layout_centres_within_the_strip() {
        assert_eq!(layout(12, 80, 6, 40), Layout { top: 3, left: 20 });
        assert_eq!(layout(12, 80, 12, 80), Layout { top: 0, left: 0 });
    }

    #[test]
    fn frame_index_is_floor_of_elapsed_times_fps() {
        assert_eq!(frame_index(0, 30.0), 0);
        assert_eq!(frame_index(33, 30.0), 0);
        assert_eq!(frame_index(34, 30.0), 1);
        assert_eq!(frame_index(1000, 30.0), 30);
        assert_eq!(frame_index(500, 2.0), 1);
    }

    #[test]
    fn the_block_leaves_six_shell_rows_and_refuses_short_screens() {
        assert_eq!(pin_block_rows(24).unwrap(), 18);
        assert_eq!(pin_block_rows(9).unwrap(), 3);
        assert!(pin_block_rows(8).is_err());
        assert!(pin_block_rows(7).is_err());
    }

    #[test]
    fn a_block_that_fits_keeps_its_row_and_scrolls_nothing() {
        let l = pin_layout(24, 3, 12);
        assert_eq!(
            l,
            PinLayout {
                top: 3,
                height: 12,
                scroll: 0
            }
        );
        assert_eq!(l.top + l.height, 15);
    }

    #[test]
    fn a_low_block_scrolls_up_to_leave_six_shell_rows() {
        let l = pin_layout(24, 20, 12);
        assert_eq!(
            l,
            PinLayout {
                top: 7,
                height: 12,
                scroll: 13
            }
        );
        assert_eq!(l.top + l.height, 19);
    }

    #[test]
    fn a_tall_block_is_capped_and_scrolled_into_place() {
        assert_eq!(
            pin_layout(24, 5, 30),
            PinLayout {
                top: 1,
                height: 18,
                scroll: 4
            }
        );
        assert_eq!(pin_layout(24, 24, 18).top + 18, 19);
    }

    #[test]
    fn a_pinned_height_cap_respects_the_block_and_the_aspect() {
        // An explicit `-H` never grows the block past the usable rows.
        assert_eq!(pin_cap(Some(40), 1280, 720, 60, 18), Some(18));
        assert_eq!(pin_cap(Some(10), 1280, 720, 60, 18), Some(10));
        // A tall source narrowed by `-W` is still fit by height: no silent crop.
        assert_eq!(pin_cap(None, 1280, 720, 100, 18), Some(18));
        // A short, wide source binds by width and needs no cap.
        assert_eq!(pin_cap(None, 1920, 400, 60, 18), None);
    }
}
