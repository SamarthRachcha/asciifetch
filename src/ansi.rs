//! ANSI-aware text measurement and padding.
//!
//! This module never rewrites or strips colour: it only measures what a
//! terminal would actually draw and appends padding spaces.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Number of terminal cells `s` occupies.
///
/// CSI sequences (`ESC [ ... final`) are skipped, as are other escape
/// sequences (OSC, DCS, two-byte escapes). A lone trailing `ESC` counts as
/// nothing rather than panicking.
pub fn visible_width(s: &str) -> usize {
    let mut visible = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            skip_escape(&mut chars);
        } else {
            visible.push(c);
        }
    }
    visible.width()
}

/// Consume one escape sequence after its `ESC` has been read.
fn skip_escape(chars: &mut std::str::Chars<'_>) {
    match chars.next() {
        None => {}
        // CSI: parameter/intermediate bytes, then a final byte 0x40..=0x7e.
        Some('[') => {
            for c in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    break;
                }
            }
        }
        // OSC and other string sequences: terminated by BEL or ST (`ESC \`).
        Some(']') | Some('P') | Some('X') | Some('^') | Some('_') => {
            while let Some(c) = chars.next() {
                if c == '\x07' {
                    break;
                }
                if c == '\x1b' {
                    // Swallow the `\` of ST if present; a lone ESC ends the scan.
                    if chars.next() != Some('\\') {
                        break;
                    }
                    break;
                }
            }
        }
        // Charset designators: ESC ( B, ESC ) 0, and friends take one more byte.
        Some('(') | Some(')') | Some('*') | Some('+') | Some('#') | Some('%') => {
            chars.next();
        }
        // Two-byte escape (e.g. ESC =, bare ST `ESC \`): the second byte is
        // already consumed by the `match` scrutinee and draws nothing.
        Some(_) => {}
    }
}

/// Copy at most `width` visible cells of `s`, keeping escape sequences intact.
///
/// A wide glyph that would straddle the edge is dropped rather than split. When
/// anything was cut, `ESC[0m` is appended so no colour leaks past the strip.
#[allow(dead_code)] // used by the strip painter from Task 8; drop this attribute then.
pub fn clip_visible(s: &str, width: usize) -> String {
    let mut out = String::with_capacity(s.len());
    let mut used = 0usize;
    let mut cut = false;
    let mut i = 0;
    while i < s.len() {
        // `i` always sits on a char boundary.
        let c = s[i..].chars().next().expect("i is in bounds");
        if c == '\x1b' {
            let rest = &s[i + 1..];
            let mut probe = rest.chars();
            skip_escape(&mut probe);
            let consumed = rest.len() - probe.as_str().len();
            let end = i + 1 + consumed;
            out.push_str(&s[i..end]);
            i = end;
            continue;
        }
        let w = UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > width {
            cut = true;
            break;
        }
        used += w;
        out.push(c);
        i += c.len_utf8();
    }
    if cut {
        out.push_str("\x1b[0m");
    }
    out
}

/// Pad `s` on the right with spaces until it is `width` cells wide.
///
/// Strings that are already at least `width` cells wide are returned unchanged.
pub fn pad_right(s: &str, width: usize) -> String {
    let w = visible_width(s);
    if w >= width {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + (width - w));
    out.push_str(s);
    out.extend(std::iter::repeat_n(' ', width - w));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sgr_escapes_and_wide_chars_do_not_count() {
        assert_eq!(visible_width("\x1b[38;2;1;2;3mab\x1b[0m"), 2);
        assert_eq!(visible_width("a漢b"), 4); // 1 + 2 (漢) + 1 cells
    }

    #[test]
    fn padding_measures_visible_width() {
        let s = pad_right("\x1b[31mx\x1b[0m", 3);
        assert_eq!(visible_width(&s), 3);
    }

    #[test]
    fn no_color_terminal_still_composes() {
        assert_eq!(visible_width("\x1b[0mplain"), 5);
    }

    #[test]
    fn lone_escapes_and_string_sequences_do_not_panic() {
        assert_eq!(visible_width("ab\x1b"), 2);
        assert_eq!(visible_width("\x1b]0;title\x07ab"), 2);
        assert_eq!(visible_width("\x1b]0;title\x1b\\ab"), 2);
        assert_eq!(visible_width("\x1b(Bab"), 2);
    }

    #[test]
    fn csi_boundaries_and_bare_st_measure_zero() {
        assert_eq!(visible_width("\x1b[12"), 0); // truncated CSI
        assert_eq!(visible_width("\x1b[1@AB"), 2); // 0x40 terminates the CSI
        assert_eq!(visible_width("\x1b\\"), 0); // bare ST
    }

    #[test]
    fn padding_never_truncates() {
        assert_eq!(pad_right("abcd", 2), "abcd");
    }

    #[test]
    fn clipping_preserves_escapes_and_drops_a_straddling_wide_glyph() {
        assert_eq!(clip_visible("\x1b[31mab\x1b[0m", 5), "\x1b[31mab\x1b[0m");
        let cut = clip_visible("abcdef", 3);
        assert_eq!(cut, "abc\x1b[0m");
        assert_eq!(clip_visible("a漢b", 2), "a\x1b[0m");
        assert_eq!(clip_visible("a漢b", 4), "a漢b");
    }
}
