//! Escape sequences that install, paint, and remove the bottom strip.
//!
//! Every buffer here addresses rows by absolute position inside the strip, so
//! nothing the painter writes can touch the scroll region above it. The cursor
//! position is saved and restored around each paint.

use std::fmt::Write as _;

use super::geometry::Layout;

/// Byte sequence that resets the scroll margins without moving the cursor.
pub fn reset_margins() -> &'static [u8] {
    b"\x1b[r"
}

/// Byte sequence that releases the scroll region, leaving the cursor where it
/// was (DECSC/DECRC around `ESC[r`, which homes the cursor).
pub fn release() -> &'static [u8] {
    b"\x1b7\x1b[r\x1b8"
}

/// Scroll the screen up `strip` rows, set the region above the strip, and move
/// the cursor to a fresh prompt line at the bottom of that region.
///
/// The leading `ESC[r` clears a region left behind by a crashed painter, so the
/// scroll amount is always the whole screen.
pub fn setup(rows: u16, strip: u16) -> Vec<u8> {
    let top = rows.saturating_sub(strip);
    let mut out = String::new();
    out.push_str("\x1b[r");
    let _ = write!(out, "\x1b[{strip}S");
    let _ = write!(out, "\x1b[1;{top}r");
    let _ = write!(out, "\x1b[{top};1H");
    out.push('\n');
    out.into_bytes()
}

/// One repaint: save the cursor, re-assert the region, clear every strip row,
/// draw the art lines that fit, and restore the cursor.
pub fn frame(rows: u16, strip: u16, layout: Layout, lines: &[&str]) -> Vec<u8> {
    let top = rows.saturating_sub(strip);
    let mut out = String::new();
    out.push_str("\x1b7");
    let _ = write!(out, "\x1b[1;{top}r");
    for i in 0..strip {
        let row = top + 1 + i;
        let _ = write!(out, "\x1b[{row};1H\x1b[2K");
        if let Some(line) = i
            .checked_sub(layout.top)
            .and_then(|j| lines.get(usize::from(j)))
        {
            let _ = write!(out, "\x1b[{row};{}H", layout.left.saturating_add(1));
            out.push_str(line);
            out.push_str("\x1b[0m");
        }
    }
    out.push_str("\x1b8");
    out.into_bytes()
}

/// Tear the strip down: clear its rows and restore full-screen margins.
pub fn teardown(rows: u16, strip: u16) -> Vec<u8> {
    let top = rows.saturating_sub(strip);
    let mut out = String::new();
    out.push_str("\x1b7");
    for i in 0..strip {
        let _ = write!(out, "\x1b[{};1H\x1b[2K", top + 1 + i);
    }
    out.push_str(std::str::from_utf8(reset_margins()).unwrap_or_default());
    out.push_str("\x1b8");
    out.into_bytes()
}

/// Set up a pinned block: clear any stale region, then scroll up only when the
/// block would otherwise leave the shell less than its reserved rows.
pub fn pin_preamble(scroll: u16) -> Vec<u8> {
    let mut out = String::from("\x1b[r");
    if scroll > 0 {
        let _ = write!(out, "\x1b[{scroll}S");
    }
    out.into_bytes()
}

/// One pinned repaint: save the cursor, re-assert the region below the block,
/// clear and draw the block rows, and restore the cursor.
pub fn pin_frame(rows: u16, top: u16, height: u16, lines: &[&str]) -> Vec<u8> {
    let shell_top = (top + height).min(rows);
    let mut out = String::new();
    out.push_str("\x1b7");
    let _ = write!(out, "\x1b[{shell_top};{rows}r");
    for i in 0..height {
        let row = top + i;
        let _ = write!(out, "\x1b[{row};1H\x1b[2K");
        if let Some(line) = lines.get(usize::from(i)) {
            out.push_str(line);
            out.push_str("\x1b[0m");
        }
    }
    out.push_str("\x1b8");
    out.into_bytes()
}

/// Park the cursor on the shell's first row, directly below the block.
/// One pinned repaint of a pixels frame: save the cursor, re-assert the
/// region below the block, clear every block row, place the blob at the
/// block's top-left, add the info (beside rows pre-positioned by the
/// caller, or below lines), and restore the cursor.
///
/// The blob reuses image/placement id 1, so the terminal replaces the
/// previous frame in place; clearing rows only removes stale text.
pub fn pin_pixels_frame(
    rows: u16,
    top: u16,
    height: u16,
    blob: &[u8],
    beside: Option<&[String]>,
    below: &[String],
) -> Vec<u8> {
    let shell_top = (top + height).min(rows);
    let mut out = Vec::new();
    out.extend_from_slice(b"\x1b7");
    out.extend_from_slice(format!("\x1b[{shell_top};{rows}r").as_bytes());
    for i in 0..height {
        out.extend_from_slice(format!("\x1b[{};1H\x1b[2K", top + i).as_bytes());
    }
    out.extend_from_slice(format!("\x1b[{top};1H").as_bytes());
    out.extend_from_slice(blob);
    if !blob.ends_with(b"\n") {
        out.push(b'\n');
    }
    match beside {
        Some(rows) => {
            for row in rows {
                out.extend_from_slice(row.as_bytes());
            }
        }
        None => {
            for line in below {
                out.extend_from_slice(line.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
        }
    }
    out.extend_from_slice(b"\x1b8");
    out
}

pub fn pin_finish(rows: u16, top: u16, height: u16) -> Vec<u8> {
    let shell_top = (top + height).min(rows);
    format!("\x1b[{shell_top};1H").into_bytes()
}

/// Release a pinned block: restore the margins and leave the last frame.
pub fn pin_teardown() -> &'static [u8] {
    release()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strip::geometry::Layout;

    #[test]
    fn setup_resets_margins_scrolls_and_opens_a_prompt_line() {
        assert_eq!(
            setup(24, 12),
            b"\x1b[r\x1b[12S\x1b[1;12r\x1b[12;1H\n".to_vec()
        );
    }

    #[test]
    fn a_frame_saves_the_cursor_clears_every_strip_row_and_restores() {
        let bytes = frame(24, 2, Layout { top: 0, left: 2 }, &["ab", "cd"]);
        assert_eq!(
            bytes,
            b"\x1b7\x1b[1;22r\
              \x1b[23;1H\x1b[2K\x1b[23;3Hab\x1b[0m\
              \x1b[24;1H\x1b[2K\x1b[24;3Hcd\x1b[0m\
              \x1b8"
                .to_vec()
        );
    }

    #[test]
    fn missing_and_extra_art_lines_never_escape_the_strip() {
        let one = frame(24, 3, Layout { top: 1, left: 0 }, &["x"]);
        assert_eq!(one.iter().filter(|b| **b == b'K').count(), 3);
        let many = frame(24, 1, Layout { top: 0, left: 0 }, &["a", "b", "c"]);
        assert!(many.contains(&b'a'));
        assert!(!many.contains(&b'b') && !many.contains(&b'c'));
    }

    #[test]
    fn teardown_clears_the_strip_and_restores_the_region() {
        assert_eq!(
            teardown(24, 2),
            b"\x1b7\x1b[23;1H\x1b[2K\x1b[24;1H\x1b[2K\x1b[r\x1b8".to_vec()
        );
        assert_eq!(release(), b"\x1b7\x1b[r\x1b8");
        assert_eq!(reset_margins(), b"\x1b[r");
    }

    #[test]
    fn a_pinned_preamble_resets_margins_and_maybe_scrolls() {
        assert_eq!(pin_preamble(0), b"\x1b[r".to_vec());
        assert_eq!(pin_preamble(13), b"\x1b[r\x1b[13S".to_vec());
    }

    #[test]
    fn a_pinned_pixels_frame_clears_its_rows_paints_the_blob_and_restores() {
        let beside = ["\x1b[3;9HINFO\x1b[K".to_string()];
        let bytes = pin_pixels_frame(24, 3, 2, b"BLOB\n", Some(&beside), &[]);
        assert_eq!(
            bytes,
            b"\x1b7\x1b[5;24r\
              \x1b[3;1H\x1b[2K\x1b[4;1H\x1b[2K\
              \x1b[3;1HBLOB\n\
              \x1b[3;9HINFO\x1b[K\
              \x1b8"
                .to_vec()
        );
        let below = pin_pixels_frame(
            24,
            3,
            4,
            b"BLOB\n",
            None,
            &["L1".to_string(), "L2".to_string()],
        );
        assert!(
            below.windows(11).any(|w| w == b"BLOB\nL1\r\nL2"),
            "{below:?}"
        );
        assert!(below.ends_with(b"\x1b8"));
    }

    #[test]
    fn a_pinned_frame_only_touches_its_rows_and_restores_the_cursor() {
        let bytes = pin_frame(24, 3, 2, &["ab", "cd"]);
        assert_eq!(
            bytes,
            b"\x1b7\x1b[5;24r\
              \x1b[3;1H\x1b[2Kab\x1b[0m\
              \x1b[4;1H\x1b[2Kcd\x1b[0m\
              \x1b8"
                .to_vec()
        );
        assert_eq!(pin_finish(24, 3, 2), b"\x1b[5;1H".to_vec());
    }

    #[test]
    fn a_pinned_frame_ignores_lines_past_its_height() {
        let bytes = pin_frame(24, 3, 1, &["a", "b", "c"]);
        assert!(bytes.contains(&b'a'));
        assert!(!bytes.contains(&b'b') && !bytes.contains(&b'c'));
    }

    #[test]
    fn the_pinned_teardown_only_resets_margins() {
        assert_eq!(pin_teardown(), b"\x1b7\x1b[r\x1b8");
    }
}
