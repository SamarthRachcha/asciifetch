//! Compatibility backend: compose rendered art beside stock fastfetch info.

use std::path::Path;
use std::process::Command;

use crate::ansi::{pad_right, visible_width};

/// Compose art and info side by side.
///
/// The result has `max(art.len(), info.len())` lines. Every art line is padded
/// to the widest art line (so ragged art stays aligned), followed by `gap`
/// spaces and the matching info line. Info lines are never truncated.
pub fn compose(art: &[String], info: &[String], gap: usize) -> Vec<String> {
    let art_width = art
        .iter()
        .map(|line| visible_width(line))
        .max()
        .unwrap_or(0);
    let separator = " ".repeat(gap);
    let len = art.len().max(info.len());
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let mut line = pad_right(art.get(i).map(String::as_str).unwrap_or(""), art_width);
        line.push_str(&separator);
        line.push_str(info.get(i).map(String::as_str).unwrap_or(""));
        out.push(line);
    }
    out
}

/// Frame index for an elapsed time, mirroring the C tick exactly.
///
/// `total` is the number of frame periods elapsed, computed in `f64` so large
/// elapsed times cannot overflow the multiplication. A still (`fps <= 0`) or an
/// empty render (`count == 0`) always shows frame 0. `None` means a finite loop
/// budget is exhausted.
pub fn frame_at(elapsed_ms: u64, fps: f32, count: u32, loops: u32) -> Option<u32> {
    if fps <= 0.0 || count == 0 {
        return Some(0);
    }

    let total = (elapsed_ms as f64 * f64::from(fps) / 1000.0).floor() as u64;
    let count = u64::from(count);
    if loops > 0 && total >= count.saturating_mul(u64::from(loops)) {
        return None;
    }
    Some((total % count) as u32)
}

/// Build the stock-fastfetch command that prints info only.
///
/// fastfetch drops colour when stdout is not a tty; `--pipe false` keeps it,
/// so it is only added when the caller wants colour. `passthrough` is appended
/// last, so user flags win over the generated ones.
pub fn info_command(fastfetch: &Path, color: bool, passthrough: &[String]) -> Command {
    let mut cmd = Command::new(fastfetch);
    cmd.arg("-l").arg("none");
    if color {
        cmd.arg("--pipe").arg("false");
    }
    cmd.args(passthrough);
    cmd
}

/// Whether colour may be emitted, per `NO_COLOR` and `TERM=dumb`.
pub fn color_enabled() -> bool {
    let no_color = std::env::var_os("NO_COLOR").is_some();
    let term_dumb = std::env::var_os("TERM").is_some_and(|t| t == "dumb");
    color_enabled_for(no_color, term_dumb)
}

fn color_enabled_for(no_color: bool, term_dumb: bool) -> bool {
    !no_color && !term_dumb
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_pads_the_shorter_side() {
        let art = vec!["AA".into(), "BB".into()];
        let info = vec!["i1".into(), "i2".into(), "i3".into()];
        let out = compose(&art, &info, 2);
        assert_eq!(out.len(), 3);
        assert!(out[2].starts_with("    "));
        assert!(out[0].ends_with("i1"));
    }

    #[test]
    fn ragged_art_is_padded_to_one_column_width() {
        let art = vec!["AA".into(), "B".into()];
        let info = vec!["x".into(), "y".into()];
        let out = compose(&art, &info, 2);
        assert_eq!(out[1], "B   y"); // "B" -> 2 cells, then 2-cell gap
    }

    #[test]
    fn info_command_forces_colour_only_when_asked() {
        let ff = std::path::Path::new("/usr/bin/fastfetch");
        let args = |cmd: &Command| -> Vec<String> {
            cmd.get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        let colour = info_command(ff, true, &[]);
        assert_eq!(args(&colour), ["-l", "none", "--pipe", "false"]);
        let plain = info_command(ff, false, &[]);
        assert_eq!(args(&plain), ["-l", "none"]);
        let passthrough = info_command(ff, false, &["--logo".into(), "none".into()]);
        assert_eq!(args(&passthrough), ["-l", "none", "--logo", "none"]);
    }

    #[test]
    fn frame_at_matches_the_c_implementation() {
        assert_eq!(frame_at(0, 10.0, 3, 0), Some(0));
        assert_eq!(frame_at(99, 10.0, 3, 0), Some(0));
        assert_eq!(frame_at(100, 10.0, 3, 0), Some(1));
        assert_eq!(frame_at(299, 10.0, 3, 0), Some(2));
        assert_eq!(frame_at(300, 10.0, 3, 0), Some(0));
        assert_eq!(frame_at(299, 10.0, 3, 1), Some(2));
        assert_eq!(frame_at(300, 10.0, 3, 1), None);
        assert_eq!(frame_at(99999, 10.0, 3, 0), Some(0));
        assert_eq!(frame_at(5000, 0.0, 1, 0), Some(0));
    }

    #[test]
    fn colour_is_enabled_unless_the_environment_opts_out() {
        assert!(color_enabled_for(false, false));
        assert!(!color_enabled_for(true, false));
        assert!(!color_enabled_for(false, true));
        assert!(!color_enabled_for(true, true));
    }
}
