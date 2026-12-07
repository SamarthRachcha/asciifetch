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
}
