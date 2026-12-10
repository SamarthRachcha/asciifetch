//! Thin wrappers over the tty ioctls the strip mode needs.
//!
//! Everything here reports "no tty" as an error rather than panicking, so a
//! caller can refuse gracefully outside an interactive terminal.

use std::ffi::CStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

/// Whether `fd` refers to a terminal.
pub fn is_tty(fd: i32) -> bool {
    // SAFETY: `isatty` only inspects the descriptor.
    unsafe { libc::isatty(fd) == 1 }
}

/// The terminal's `(columns, rows)`, refusing a zero-sized report.
pub fn size(fd: i32) -> io::Result<(u16, u16)> {
    // SAFETY: a zeroed `winsize` is a valid out-parameter for TIOCGWINSZ.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: `ws` is valid for writes for the duration of the call.
    let rc = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) };
    if rc == -1 {
        return Err(io::Error::last_os_error());
    }
    if ws.ws_col == 0 || ws.ws_row == 0 {
        return Err(io::Error::other("tty reports a zero size"));
    }
    Ok((ws.ws_col, ws.ws_row))
}

/// Cell pixel size used when the terminal reports none (pty tests,
/// some tmux panes). Matches chafa's own off-tty fallback.
pub(crate) const FALLBACK_CELL_PX: (u16, u16) = (10, 20);

/// The terminal's cell size in pixels, `(width, height)` per cell.
///
/// Falls back per-component to [`FALLBACK_CELL_PX`] when the ioctl fails
/// or the terminal reports zero pixels.
pub fn cell_px(fd: i32) -> (u16, u16) {
    // SAFETY: a zeroed `winsize` is a valid out-parameter for TIOCGWINSZ.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: `ws` is valid for writes for the duration of the call.
    let rc = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) };
    if rc == -1 || ws.ws_col == 0 || ws.ws_row == 0 {
        return FALLBACK_CELL_PX;
    }
    let px = |pixels: u16, cells: u16, fallback: u16| {
        let cell = pixels / cells;
        if cell == 0 { fallback } else { cell }
    };
    (
        px(ws.ws_xpixel, ws.ws_col, FALLBACK_CELL_PX.0),
        px(ws.ws_ypixel, ws.ws_row, FALLBACK_CELL_PX.1),
    )
}

/// The device path of the terminal behind `fd`, such as `/dev/pts/3`.
pub fn name(fd: i32) -> io::Result<PathBuf> {
    let mut buf = [0 as libc::c_char; 128];
    // SAFETY: `buf` is a valid, writable array and its length is passed.
    let rc = unsafe { libc::ttyname_r(fd, buf.as_mut_ptr(), buf.len()) };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
    }
    // SAFETY: on success ttyname_r wrote a NUL-terminated string into `buf`.
    let name = unsafe { CStr::from_ptr(buf.as_ptr()) };
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(name.to_bytes())))
}

/// The process group that currently owns the terminal's foreground.
pub fn foreground_pgrp(fd: i32) -> io::Result<i32> {
    // SAFETY: `tcgetpgrp` only reads kernel state for the descriptor.
    let pgrp = unsafe { libc::tcgetpgrp(fd) };
    if pgrp == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(pgrp)
    }
}

/// Our own process group id.
pub fn process_group() -> i32 {
    // SAFETY: `getpgrp` has no preconditions and cannot fail.
    unsafe { libc::getpgrp() }
}

/// The shell's process group, or `None` when the parent is in our own group.
///
/// With job control the shell puts us in a fresh foreground group, so the group
/// we must hand the tty back to is our parent's. A wrapper that forks (`sh -c
/// '…; …'`, a script, `nix run`) stays in *our* group though, and its group is
/// not the one the tty returns to. `None` then tells the painter to adopt the
/// next foreground group it sees instead of pausing forever on a dead job.
pub fn shell_group(our_pgrp: i32, parent_pgrp: i32) -> Option<i32> {
    (parent_pgrp > 0 && parent_pgrp != our_pgrp).then_some(parent_pgrp)
}

/// The process group of the process that started us — the shell, when we were
/// launched from an interactive one.
///
/// `None` means the parent is gone, the lookup failed, or the parent shares our
/// group; the painter then falls back to adopting the next foreground group.
pub fn parent_process_group() -> Option<i32> {
    // SAFETY: `getppid` and `getpgid` only read kernel state.
    let parent = unsafe { libc::getppid() };
    if parent <= 0 {
        return None;
    }
    shell_group(process_group(), unsafe { libc::getpgid(parent) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    fn a_char_device_that_is_not_a_tty_is_rejected() {
        let f = std::fs::File::open("/dev/null").unwrap();
        let fd = f.as_raw_fd();
        assert!(!is_tty(fd));
        assert!(size(fd).is_err());
        assert!(name(fd).is_err());
        assert!(foreground_pgrp(fd).is_err());
    }

    #[test]
    fn process_group_is_positive() {
        assert!(process_group() > 0);
    }

    #[test]
    fn the_parents_process_group_is_positive_when_available() {
        if let Some(pgrp) = parent_process_group() {
            assert!(pgrp > 0);
        }
    }

    #[test]
    fn the_shell_group_is_the_first_ancestor_outside_our_group() {
        assert_eq!(shell_group(100, 200), Some(200));
        assert_eq!(shell_group(100, 100), None);
        assert_eq!(shell_group(100, 0), None);
        assert_eq!(shell_group(100, -1), None);
    }

    #[test]
    fn cell_px_falls_back_when_the_fd_is_not_a_terminal() {
        assert_eq!(cell_px(-1), FALLBACK_CELL_PX);
        assert_eq!(FALLBACK_CELL_PX, (10, 20));
    }
}
