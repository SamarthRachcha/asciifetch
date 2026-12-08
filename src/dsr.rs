//! Ask the terminal where the cursor is.
//!
//! The pinned layout has to know the row the shell prompt will start on, and
//! the only portable way to learn it is the ANSI cursor-position report
//! (DSR). The reply arrives as input on the tty, so this module owns raw mode
//! for the short exchange and always restores it.

use std::io;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

/// How long to wait for the terminal's reply.
const TIMEOUT: Duration = Duration::from_millis(300);

/// The row of the controlling terminal's cursor, or `None` when there is no
/// tty, raw mode fails, or the terminal does not answer in time.
#[allow(dead_code)] // consumed by the pinned parent
pub fn cursor_row() -> Option<u16> {
    // `/dev/tty`, not stdin: a redirect such as `</dev/null` must not turn the
    // query into a hard failure.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .ok()?;
    let fd = file.as_raw_fd();

    // SAFETY: a zeroed termios is a valid out-parameter for TIOCGETA/TCGETS.
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: `saved` is valid for writes and `fd` is an open descriptor.
    if unsafe { libc::tcgetattr(fd, &mut saved) } == -1 {
        return None;
    }
    let mut raw = saved;
    // SAFETY: `raw` was initialized from the terminal's own settings.
    unsafe { libc::cfmakeraw(&mut raw) };
    // SAFETY: the terminal is ours for this exchange; settings are restored below.
    let switched = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != -1;

    let answer = if switched {
        // SAFETY: `fd` is open for writing and the literal is a valid buffer.
        let written = unsafe { libc::write(fd, b"\x1b[6n".as_ptr().cast(), 4) };
        if written == 4 {
            read_reply(fd, TIMEOUT)
        } else {
            None
        }
    } else {
        None
    };

    // SAFETY: `saved` came from this descriptor a moment ago.
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &saved) };
    answer
}

/// The row in the last `ESC[row;colR` report in `bytes`.
pub fn parse_reply(bytes: &[u8]) -> Option<u16> {
    let end = bytes.iter().rposition(|b| *b == b'R')?;
    let open = bytes.get(..end)?.iter().rposition(|b| *b == b'[')?;
    if open == 0 || bytes[open - 1] != 0x1b {
        return None;
    }
    let (row, col) = std::str::from_utf8(&bytes[open + 1..end])
        .ok()?
        .split_once(';')?;
    let row: u16 = row.parse().ok()?;
    let col: u16 = col.parse().ok()?;
    (row > 0 && col > 0).then_some(row)
}

/// Read until a cursor report arrives or `timeout` elapses.
pub fn read_reply(fd: i32, timeout: Duration) -> Option<u16> {
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid `pollfd`, and the timeout is a plain integer.
        let ready =
            unsafe { libc::poll(&mut pfd, 1, remaining.as_millis().clamp(1, 60_000) as i32) };
        if ready < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        if ready == 0 {
            return None;
        }
        let mut chunk = [0u8; 256];
        // SAFETY: `chunk` is writable for its whole length and `fd` is open.
        let read = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
        if read <= 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..read as usize]);
        if let Some(row) = parse_reply(&buf) {
            return Some(row);
        }
        if buf.len() > 4096 {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_dsr_reply_yields_its_row() {
        assert_eq!(parse_reply(b"\x1b[12;1R"), Some(12));
        assert_eq!(parse_reply(b"junk\x1b[3;40R"), Some(3));
        assert_eq!(parse_reply(b"\x1b[0;1R"), None);
        assert_eq!(parse_reply(b"\x1b[12R"), None);
        assert_eq!(parse_reply(b"nope"), None);
    }

    #[test]
    fn a_reply_over_a_pipe_is_read() {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: the array is ours and `pipe` fills both ends.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: the write end is open and the slice is a valid buffer.
        let n = unsafe { libc::write(fds[1], b"\x1b[12;1R".as_ptr().cast(), 8) };
        assert_eq!(n, 8);
        assert_eq!(read_reply(fds[0], Duration::from_millis(200)), Some(12));
        // SAFETY: these descriptors came from `pipe` and are closed once.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }

    #[test]
    fn silence_times_out() {
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        assert_eq!(read_reply(fds[0], Duration::from_millis(50)), None);
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }
}
