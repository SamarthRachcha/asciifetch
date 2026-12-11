//! End-to-end tests over a real pty: setup bytes, stop, takeover, crash repair.
//!
//! These drive the actual binary, so they exercise the tty checks, the painter
//! process, and the registry together. Each harness owns its own `openpty`
//! master/slave pair, cache, and runtime dir, so tests do not interfere.
//!
//! A pty alone is not a terminal session: someone has to stay the session
//! leader, or the foreground process group vanishes as soon as the parent
//! exits. A small `bash` read-loop is that leader. It keeps the tty's
//! foreground group alive, and `set -m` gives every command its own process
//! group and hands it the tty — the same `tcsetpgrp` dance a real interactive
//! shell performs. That is what makes pause/resume testable.

#![cfg(unix)]

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Write as _};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_asciifetch");
const DONE: &[u8] = b"\x01DONE:";
/// The row the canned DSR reply reports. The pty does not model a cursor, but
/// the parent only needs a plausible row to compute the pinned layout.
const DSR_ROW: u16 = 3;

/// A pty, its long-lived session leader, and one generated video.
struct Harness {
    _root: tempfile::TempDir,
    cache: PathBuf,
    runtime: PathBuf,
    fixture: PathBuf,
    fake_fastfetch: PathBuf,
    master: File,
    shell: Child,
    stdin: Mutex<std::process::ChildStdin>,
    /// Answer the parent's cursor query, or stay silent to exercise the
    /// play-once fallback.
    answer_dsr: bool,
}

impl Harness {
    fn new() -> Harness {
        Self::with_dsr(true)
    }

    fn new_without_dsr() -> Harness {
        Self::with_dsr(false)
    }

    fn with_dsr(answer_dsr: bool) -> Harness {
        let root = tempfile::tempdir().expect("temp dir");
        let cache = root.path().join("cache");
        let runtime = root.path().join("runtime");
        let config = root.path().join("config");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::create_dir_all(&config).unwrap();

        let fixture = root.path().join("testsrc.gif");
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=64x32:rate=4",
                "-t",
                "0.6",
            ])
            .arg(&fixture)
            .status()
            .expect("run ffmpeg");
        assert!(status.success(), "ffmpeg failed to build the fixture");

        // A fake fastfetch keeps these tests hermetic: no test depends on the
        // host's install or its modules. `FAKE_INFO_ROWS` makes it tall on
        // demand to exercise the strip's clipping warning.
        let fake_fastfetch = root.path().join("fake-fastfetch");
        std::fs::write(
            &fake_fastfetch,
            "#!/bin/sh\ni=0\nn=${FAKE_INFO_ROWS:-2}\nwhile [ \"$i\" -lt \"$n\" ]; do\n  printf 'FAKE_OS: TestOS %s\\n' \"$i\"\n  i=$((i + 1))\ndone\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_fastfetch, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut master: RawFd = -1;
        let mut slave: RawFd = -1;
        // SAFETY: `openpty` fills the two out-params; the window size is a
        // plain struct we own.
        unsafe {
            let mut ws: libc::winsize = std::mem::zeroed();
            ws.ws_row = 24;
            ws.ws_col = 80;
            let rc = libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &ws,
            );
            assert_eq!(rc, 0, "openpty: {}", io::Error::last_os_error());
        }
        // SAFETY: the fds came from `openpty` and are uniquely ours.
        let master = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { File::from_raw_fd(slave) };
        set_nonblocking(master.as_raw_fd());

        let slave_path =
            std::fs::read_link(format!("/proc/self/fd/{}", slave.as_raw_fd())).expect("slave path");
        let slave_path = CString::new(slave_path.as_os_str().as_bytes()).unwrap();

        // `eval` keeps the command in the leader's own shell, so the child's
        // parent is the shell; job control (`set -m`) still gives the command
        // its own process group and the tty foreground.
        let script = r#"set -m; while IFS= read -r line; do eval "$line" </dev/null; printf '\001DONE:%s\001' "$?"; done"#;
        let mut cmd = Command::new("bash");
        cmd.arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave.try_clone().unwrap()))
            .env("XDG_CACHE_HOME", &cache)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_CONFIG_HOME", &config)
            .env("ASCIIFETCH_FASTFETCH", &fake_fastfetch)
            .env("TERM", "xterm-256color");
        // SAFETY: `setsid`, `open`, `ioctl`, and `close` are async-signal-safe
        // and run in the forked child before exec. Claiming the pty here, from
        // a process that will stay alive, keeps the foreground group valid
        // after every `asciifetch` parent exits.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                let fd = libc::open(slave_path.as_ptr(), libc::O_RDWR);
                if fd == -1 {
                    return Err(io::Error::last_os_error());
                }
                let rc = libc::ioctl(fd, libc::TIOCSCTTY, 0);
                libc::close(fd);
                if rc == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut shell = cmd.spawn().expect("spawn session leader");
        let stdin = shell.stdin.take().expect("shell stdin");
        drop(slave);

        Harness {
            _root: root,
            cache,
            runtime,
            fixture,
            fake_fastfetch,
            master,
            shell,
            stdin: Mutex::new(stdin),
            answer_dsr,
        }
    }

    fn fixture(&self) -> &Path {
        &self.fixture
    }

    /// `asciifetch <fixture> [extra…]`, shell-quoted.
    fn line_for(&self, extra: &[&str]) -> String {
        let fixture = self.fixture.to_string_lossy();
        let mut line = format!("{} {}", quote(BIN), quote(&fixture));
        for arg in extra {
            line.push(' ');
            line.push_str(&quote(arg));
        }
        line
    }

    /// Resize the pty for tests that need a different terminal.
    fn set_size(&self, cols: u16, rows: u16) {
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: TIOCSWINSZ only reads the struct for the duration of the call.
        let rc = unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
        assert_eq!(rc, 0, "TIOCSWINSZ: {}", io::Error::last_os_error());
    }

    /// Keep draining painter output for `duration` without running a command.
    fn drain(&self, duration: Duration) -> Vec<u8> {
        let mut out = Vec::new();
        read_for(&self.master, &mut out, duration, self.answer_dsr);
        out
    }

    /// Start the strip and wait for the parent to exit (plus a moment of
    /// painter output).
    fn start(&self, extra: &[&str]) -> Run<'_> {
        let mut line = self.line_for(extra);
        line.push_str(" --strip --loop 0");

        let (bytes, status) = self.run_line(&line, Duration::from_millis(1200));
        assert_eq!(
            status.code(),
            Some(0),
            "the strip parent failed:\n{}",
            String::from_utf8_lossy(&bytes)
        );
        Run {
            harness: self,
            bytes,
        }
    }

    /// Start the pinned default and wait for the parent to exit.
    fn start_pin(&self, extra: &[&str]) -> Run<'_> {
        let line = self.line_for(extra);
        let (bytes, status) = self.run_line(&line, Duration::from_millis(1200));
        assert_eq!(
            status.code(),
            Some(0),
            "the pinned parent failed:\n{}",
            String::from_utf8_lossy(&bytes)
        );
        Run {
            harness: self,
            bytes,
        }
    }

    /// Run a command on the pty and return its exit code (success not required).
    fn exit_code(&self, extra: &[&str]) -> i32 {
        let (_bytes, status) = self.run_line(&self.line_for(extra), Duration::from_millis(300));
        status.code().unwrap_or(-1)
    }

    /// Run `asciifetch --stop` on the pty and return everything it wrote.
    fn stop(&self) -> Vec<u8> {
        let (bytes, status) = self.run_line(
            &format!("{} --stop", quote(BIN)),
            Duration::from_millis(500),
        );
        assert_eq!(
            status.code(),
            Some(0),
            "`--stop` failed:\n{}",
            String::from_utf8_lossy(&bytes)
        );
        bytes
    }

    fn stop_quiet(&self) {
        let _ = self.run_line(
            &format!("{} --stop", quote(BIN)),
            Duration::from_millis(300),
        );
    }

    /// Send one shell line, wait for the sentinel, then keep draining the pty
    /// for `after` so painter frames are captured.
    fn run_line(&self, line: &str, after: Duration) -> (Vec<u8>, ExitStatus) {
        {
            let mut stdin = self.stdin.lock().unwrap();
            stdin
                .write_all(line.as_bytes())
                .and_then(|()| stdin.write_all(b"\n"))
                .and_then(|()| stdin.flush())
                .expect("write to session leader");
        }

        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            read_step(&self.master, &mut out, 50, self.answer_dsr);
            if let Some(code) = find_done(&out) {
                read_for(&self.master, &mut out, after, self.answer_dsr);
                return (out, exit_status(code));
            }
            assert!(
                Instant::now() < deadline,
                "the session leader never reported completion:\n{}",
                String::from_utf8_lossy(&out)
            );
        }
    }

    /// The single registry JSON for this pty, or a path that does not exist.
    fn registry(&self) -> PathBuf {
        let dir = self.runtime.join("asciifetch").join("painters");
        let mut files: Vec<PathBuf> = match std::fs::read_dir(&dir) {
            Ok(entries) => entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
                .collect(),
            Err(_) => Vec::new(),
        };
        files.sort();
        match files.len() {
            0 => dir.join("missing.json"),
            1 => files.remove(0),
            n => panic!("expected one registry entry, found {n}: {files:?}"),
        }
    }

    /// The info file the painter for this pty composes beside the art.
    fn info_file(&self) -> PathBuf {
        self.registry().with_extension("info")
    }

    fn fake_fastfetch(&self) -> &Path {
        &self.fake_fastfetch
    }

    fn read_pid(&self) -> u32 {
        let path = self.registry();
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("reading {}: {err}", path.display()));
        let value: serde_json::Value = serde_json::from_str(&text).expect("registry json");
        value["pid"].as_u64().expect("pid") as u32
    }

    /// Kill any painter left behind and then the session leader.
    fn reap(&self) {
        let dir = self.runtime.join("asciifetch").join("painters");
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if let Ok(text) = std::fs::read_to_string(entry.path())
                    && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
                    && let Some(pid) = value["pid"].as_u64()
                {
                    // SAFETY: the registry names a process we spawned.
                    unsafe {
                        libc::kill(pid as i32, libc::SIGKILL);
                    }
                }
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.reap();
        let _ = self.shell.kill();
        let _ = self.shell.wait();
    }
}

/// A started strip. Dropping it stops the painter so a failed assertion never
/// leaks a background process.
struct Run<'a> {
    harness: &'a Harness,
    bytes: Vec<u8>,
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        self.harness.stop_quiet();
    }
}

// `ExitStatus` cannot be constructed from a code, so tests that only need the
// code get a tiny shim that keeps the call sites readable.
fn exit_status(code: i32) -> ExitStatus {
    use std::os::unix::process::ExitStatusExt as _;
    ExitStatus::from_raw(code << 8)
}

fn quote(text: &str) -> String {
    let mut out = String::from("'");
    for ch in text.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn set_nonblocking(fd: RawFd) {
    // SAFETY: `F_GETFL`/`F_SETFL` only read and set flags on our own fd.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        assert!(
            flags != -1,
            "fcntl(F_GETFL): {}",
            io::Error::last_os_error()
        );
        let rc = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        assert!(rc != -1, "fcntl(F_SETFL): {}", io::Error::last_os_error());
    }
}

fn read_available(fd: RawFd, out: &mut Vec<u8>, answer_dsr: bool) {
    let mut buf = [0u8; 8192];
    loop {
        // SAFETY: `buf` is a live, writable array and `fd` is the pty master.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            // `EAGAIN` means the buffer is empty; `EIO` means no slave is open.
            break;
        }
        let chunk = &buf[..n as usize];
        out.extend_from_slice(chunk);
        // A real terminal answers the cursor query on its input side; do the
        // same so the default path reaches the pin instead of the fallback.
        if answer_dsr && contains(chunk, b"\x1b[6n") {
            let reply = format!("\x1b[{DSR_ROW};1R");
            // SAFETY: the reply buffer is valid and `fd` is our pty master.
            unsafe {
                libc::write(fd, reply.as_ptr().cast(), reply.len());
            }
        }
    }
}

/// One poll/read cycle of at most `timeout` ms.
fn read_step(master: &File, out: &mut Vec<u8>, timeout: i32, answer_dsr: bool) {
    let mut pfd = libc::pollfd {
        fd: master.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid `pollfd`.
    if unsafe { libc::poll(&mut pfd, 1, timeout) } > 0 {
        read_available(master.as_raw_fd(), out, answer_dsr);
    }
}

fn read_for(master: &File, out: &mut Vec<u8>, duration: Duration, answer_dsr: bool) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        read_step(master, out, 50, answer_dsr);
    }
    read_available(master.as_raw_fd(), out, answer_dsr);
}

/// Find `\x01DONE:<code>\x01` and return the code.
fn find_done(bytes: &[u8]) -> Option<i32> {
    let mut from = 0;
    while let Some(pos) = bytes[from..]
        .windows(DONE.len())
        .position(|window| window == DONE)
    {
        let start = from + pos + DONE.len();
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end < bytes.len() && bytes[end] == 1 {
            return std::str::from_utf8(&bytes[start..end])
                .ok()
                .and_then(|text| text.parse().ok());
        }
        from = start;
    }
    None
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// Whether any character of `glyphs` appears in the captured bytes.
fn contains_any(bytes: &[u8], glyphs: &str) -> bool {
    let text = String::from_utf8_lossy(bytes);
    glyphs.chars().any(|glyph| text.contains(glyph))
}

/// Every row number in an `ESC[row;colH` sequence that sits between a cursor
/// save (`ESC7`) and restore (`ESC8`) — i.e. rows the painter addressed.
fn rows_inside_cursor_saves(bytes: &[u8]) -> Vec<u16> {
    let mut rows = Vec::new();
    let mut inside = false;
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] != 0x1b {
            i += 1;
            continue;
        }
        match bytes[i + 1] {
            b'7' => {
                inside = true;
                i += 2;
            }
            b'8' => {
                inside = false;
                i += 2;
            }
            b'[' => {
                let start = i + 2;
                let mut j = start;
                while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b';') {
                    j += 1;
                }
                if j >= bytes.len() {
                    break;
                }
                if inside && bytes[j] == b'H' {
                    let params = &bytes[start..j];
                    if let Some(semi) = params.iter().position(|&b| b == b';')
                        && let Ok(row) = std::str::from_utf8(&params[..semi])
                            .unwrap_or("")
                            .parse::<u16>()
                    {
                        rows.push(row);
                    }
                }
                i = j + 1;
            }
            _ => i += 2,
        }
    }
    rows
}

/// Every row count in an `ESC[<n>A` (cursor up) sequence.
fn cursor_ups(bytes: &[u8]) -> Vec<u16> {
    let mut rows = Vec::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] != 0x1b {
            i += 1;
            continue;
        }
        if bytes[i + 1] != b'[' {
            i += 2;
            continue;
        }
        let start = i + 2;
        let mut j = start;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > start
            && j < bytes.len()
            && bytes[j] == b'A'
            && let Ok(n) = std::str::from_utf8(&bytes[start..j]).unwrap_or("").parse()
        {
            rows.push(n);
        }
        i = j + 1;
    }
    rows
}

/// Every `ESC[<top>;<bottom>r` scroll region, in order.
fn regions(bytes: &[u8]) -> Vec<(u16, u16)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] != 0x1b || bytes[i + 1] != b'[' {
            i += 1;
            continue;
        }
        let start = i + 2;
        let mut j = start;
        while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b';') {
            j += 1;
        }
        if j < bytes.len() && bytes[j] == b'r' {
            let parts: Vec<&[u8]> = bytes[start..j].split(|b| *b == b';').collect();
            if let [top, bottom] = parts[..]
                && let (Ok(top), Ok(bottom)) = (
                    std::str::from_utf8(top).unwrap_or("").parse(),
                    std::str::from_utf8(bottom).unwrap_or("").parse(),
                )
            {
                out.push((top, bottom));
            }
        }
        i = j + 1;
    }
    out
}

fn pid_alive(pid: u32) -> bool {
    // SAFETY: signal 0 performs only an existence/permission check.
    let rc = unsafe { libc::kill(pid as i32, 0) };
    rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn wait_until_dead(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while pid_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_default_pins_the_fetch_above_the_prompt() {
    let h = Harness::new();
    let (bytes, status) = h.run_line(&h.line_for(&["--fps", "2"]), Duration::from_millis(400));
    assert_eq!(
        status.code(),
        Some(0),
        "the pinned parent failed:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    // A region below the block, never the bottom strip's ESC[1;12r.
    assert!(
        !contains(&bytes, b"\x1b[1;12r"),
        "the default reserved a bottom strip:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    let regions = regions(&bytes);
    // The pinned region ends at the last row; the bottom strip's ends above it.
    assert!(
        regions.iter().any(|(_, bottom)| *bottom == 24),
        "no pinned region in {regions:?}:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(String::from_utf8_lossy(&bytes).contains("FAKE_OS: TestOS 0"));

    let (after, _) = h.run_line("echo AFTER_PROMPT", Duration::from_millis(200));
    let mut all = bytes;
    all.extend_from_slice(&after);
    let text = String::from_utf8_lossy(&all);
    assert!(
        text.find("FAKE_OS").unwrap() < text.find("AFTER_PROMPT").unwrap(),
        "the fetch must stay above the prompt:\n{text}"
    );
}

#[test]
fn the_default_keeps_its_painter_alive() {
    let h = Harness::new();
    let _run = h.start_pin(&["--fps", "4"]);
    assert!(pid_alive(h.read_pid()));
    let more = h.drain(Duration::from_millis(600));
    assert!(
        contains(&more, b"\x1b7"),
        "the pinned painter stopped:\n{}",
        String::from_utf8_lossy(&more)
    );
}

#[test]
fn a_wide_ramp_starts_a_live_strip() {
    let h = Harness::new();
    let run = h.start(&["--fps", "2", "--chars", "kanji"]);
    assert!(
        contains_any(&run.bytes, "　丶小木森"),
        "no kanji in the strip:\n{}",
        String::from_utf8_lossy(&run.bytes)
    );
}

#[test]
fn a_wide_ramp_pins_and_stop_releases_it() {
    let h = Harness::new();
    let run = h.start_pin(&["--fps", "2", "--chars", "kanji"]);
    assert!(
        contains_any(&run.bytes, "　丶小木森"),
        "no kanji in the pinned fetch:\n{}",
        String::from_utf8_lossy(&run.bytes)
    );
    let stop = h.stop();
    assert!(
        contains(&stop, b"\x1b[r"),
        "region not reset:\n{}",
        String::from_utf8_lossy(&stop)
    );
    assert!(!h.registry().exists());
}

#[test]
fn mosaic_pins_half_block_tiles_and_releases_the_prompt() {
    let h = Harness::new();
    let run = h.start_pin(&["--fps", "2", "--mosaic", "8"]);
    assert!(
        contains_any(&run.bytes, "▄"),
        "no half-block tiles in the pinned fetch:\n{}",
        String::from_utf8_lossy(&run.bytes)
    );
    let stop = h.stop();
    assert!(
        contains(&stop, b"\x1b[r"),
        "region not reset:\n{}",
        String::from_utf8_lossy(&stop)
    );
    assert!(!h.registry().exists());

    let (after, status) = h.run_line("echo AFTER_PROMPT", Duration::from_millis(200));
    assert_eq!(status.code(), Some(0));
    assert!(contains(&after, b"AFTER_PROMPT"));
}

#[test]
fn a_mosaic_request_without_chafa_exits_one_with_a_hint() {
    let h = Harness::new();
    let fixture = h.fixture().to_string_lossy();
    let line = format!(
        "PATH=/nonexistent {} {} --mosaic 8",
        quote(BIN),
        quote(&fixture)
    );
    let (bytes, status) = h.run_line(&line, Duration::from_millis(300));
    assert_eq!(
        status.code(),
        Some(1),
        "missing chafa should be an environment error:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(contains(&bytes, b"chafa"));
}

#[test]
fn a_chafa_request_without_chafa_exits_one_with_a_hint() {
    let h = Harness::new();
    let fixture = h.fixture().to_string_lossy();
    let line = format!(
        "PATH=/nonexistent {} {} --symbols block",
        quote(BIN),
        quote(&fixture)
    );
    let (bytes, status) = h.run_line(&line, Duration::from_millis(300));
    assert_eq!(
        status.code(),
        Some(1),
        "missing chafa should be an environment error:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("chafa"), "no chafa hint: {text}");
    assert!(text.contains("install chafa"), "no install hint: {text}");
}

fn chafa_present() -> bool {
    Command::new("chafa")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn a_pixels_still_prints_a_kitty_blob_with_info_beside() {
    if !chafa_present() {
        eprintln!("skipping pixels still test: chafa is not on PATH");
        return;
    }
    let h = Harness::new();
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("still.png");
    let status = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=64x48",
            "-vframes",
            "1",
            "-y",
        ])
        .arg(&png)
        .status()
        .expect("run ffmpeg");
    assert!(status.success(), "ffmpeg failed to build the still");
    let line = format!("{} {} --pixels", quote(BIN), quote(&png.to_string_lossy()));
    let (bytes, status) = h.run_line(&line, Duration::from_millis(400));
    assert_eq!(
        status.code(),
        Some(0),
        "the pixels still failed:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(
        contains(&bytes, b"\x1b_Ga=T"),
        "no kitty image in the output:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(
        contains(&bytes, b"\x1b[1;43HFAKE_OS"),
        "info is not beside the image:\n{}",
        String::from_utf8_lossy(&bytes)
    );
}

#[test]
fn a_pixels_still_with_a_wide_image_puts_info_below() {
    if !chafa_present() {
        eprintln!("skipping pixels wide-still test: chafa is not on PATH");
        return;
    }
    let h = Harness::new();
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("wide.png");
    let status = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=64x48",
            "-vframes",
            "1",
            "-y",
        ])
        .arg(&png)
        .status()
        .expect("run ffmpeg");
    assert!(status.success(), "ffmpeg failed to build the still");
    let line = format!(
        "{} {} --pixels -W 76",
        quote(BIN),
        quote(&png.to_string_lossy())
    );
    let (bytes, status) = h.run_line(&line, Duration::from_millis(400));
    assert_eq!(status.code(), Some(0));
    assert!(
        contains(&bytes, b"\x1b\\\nFAKE_OS"),
        "info is not below the wide image:\n{}",
        String::from_utf8_lossy(&bytes)
    );
}

#[test]
fn a_pixels_full_run_plays_and_restores() {
    if !chafa_present() {
        eprintln!("skipping pixels full test: chafa is not on PATH");
        return;
    }
    let h = Harness::new();
    let line = h.line_for(&["--full", "--pixels", "--loop", "1"]);
    let (bytes, status) = h.run_line(&line, Duration::from_millis(300));
    assert_eq!(
        status.code(),
        Some(0),
        "the pixels full run failed:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(
        contains(&bytes, b"\x1b_Ga=T"),
        "no kitty image in the output:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(
        contains(&bytes, b"\x1b[1;43HFAKE_OS"),
        "info is not beside the image:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(
        contains(&bytes, b"\x1b[?25h"),
        "cursor was not restored:\n{}",
        String::from_utf8_lossy(&bytes)
    );
}

#[test]
fn a_pixels_pin_runs_above_a_usable_prompt() {
    let h = Harness::new();
    let run = h.start_pin(&["--pixels"]);
    assert!(
        contains(&run.bytes, b"\x1b_Ga=T,f=100,i=1,p=1"),
        "no kitty image in the pinned fetch:\n{}",
        String::from_utf8_lossy(&run.bytes)
    );
    // The shell below the block must stay usable while the painter runs.
    let (bytes, _status) = h.run_line("echo PIXELS-$((40+2))", Duration::from_millis(400));
    assert!(
        contains(&bytes, b"PIXELS-42"),
        "prompt unusable while pinned:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    let stop = h.stop();
    assert!(
        contains(&stop, b"\x1b[r"),
        "region not reset:\n{}",
        String::from_utf8_lossy(&stop)
    );
}

#[test]
fn pixels_needs_no_chafa() {
    // Pixels frames are encoded in-process (PNG transmit); only the
    // symbol chafa paths require the binary. Run with a PATH that has
    // ffmpeg/ffprobe but no chafa.
    let h = Harness::new();
    let bin_dir = h._root.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    for tool in ["ffmpeg", "ffprobe"] {
        let host = std::env::var_os("PATH")
            .and_then(|path| {
                std::env::split_paths(&path)
                    .map(|dir| dir.join(tool))
                    .find(|candidate| candidate.is_file())
            })
            .unwrap_or_else(|| panic!("{tool} not on PATH"));
        std::os::unix::fs::symlink(&host, bin_dir.join(tool)).unwrap();
    }
    let fixture = h.fixture().to_string_lossy();
    let line = format!(
        "PATH={} {} {} --pixels --full --loop 1",
        quote(&bin_dir.to_string_lossy()),
        quote(BIN),
        quote(&fixture)
    );
    let (bytes, status) = h.run_line(&line, Duration::from_millis(300));
    assert_eq!(
        status.code(),
        Some(0),
        "pixels without chafa should work:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(contains(&bytes, b"\x1b_Ga=T,f=100"));
}

#[test]
fn stopping_a_pinned_fetch_restores_the_region() {
    let h = Harness::new();
    let _run = h.start_pin(&["--fps", "2"]);
    let stop = h.stop();
    assert!(
        contains(&stop, b"\x1b[r"),
        "region not reset:\n{}",
        String::from_utf8_lossy(&stop)
    );
    assert!(!h.registry().exists());
}

#[test]
fn a_terminal_that_never_answers_the_cursor_query_plays_once() {
    let h = Harness::new_without_dsr();
    let (bytes, status) = h.run_line(&h.line_for(&["--fps", "20"]), Duration::from_millis(300));
    assert_eq!(status.code(), Some(0));
    assert!(String::from_utf8_lossy(&bytes).contains("FAKE_OS"));
    assert!(
        !regions(&bytes).iter().any(|(_, bottom)| *bottom == 24),
        "the fallback installed a pinned region:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(
        !cursor_ups(&bytes).is_empty(),
        "the fallback did not repaint in place:\n{}",
        String::from_utf8_lossy(&bytes)
    );
}

#[test]
fn a_tall_fetch_warns_about_the_rows_that_do_not_fit() {
    let h = Harness::new();
    let line = format!("FAKE_INFO_ROWS=30 {}", h.line_for(&["--fps", "2"]));
    let (bytes, status) = h.run_line(&line, Duration::from_millis(400));
    assert_eq!(status.code(), Some(0));
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("fit above the prompt"), "{text}");
    assert!(text.contains("--no-fetch"), "{text}");
}

#[test]
fn the_strip_is_still_opt_in() {
    let h = Harness::new();
    let (plain, status) = h.run_line(&h.line_for(&["--fps", "2"]), Duration::from_millis(300));
    assert_eq!(status.code(), Some(0));
    assert!(!contains(&plain, b"\x1b[1;12r"));

    let run = h.start(&["--fps", "2"]);
    assert!(
        contains(&run.bytes, b"\x1b[1;12r"),
        "`--strip` did not reserve a strip:\n{}",
        String::from_utf8_lossy(&run.bytes)
    );
}

#[test]
fn pinned_play_refuses_a_broken_fastfetch_with_a_hint() {
    let h = Harness::new();
    let line = format!(
        "ASCIIFETCH_FASTFETCH=/bin/false {}",
        h.line_for(&["--fps", "20"])
    );
    let (bytes, status) = h.run_line(&line, Duration::from_millis(300));
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(status.code(), Some(1), "expected a refusal:\n{text}");
    assert!(text.contains("--no-fetch"), "expected a hint:\n{text}");
    assert!(
        !contains(&bytes, b"\x1b[1;"),
        "nothing may be drawn before the failure:\n{text}"
    );
}

#[test]
fn the_parent_returns_and_the_painter_stays_in_the_strip() {
    let h = Harness::new();
    let run = h.start(&["--fps", "2"]);
    let shown = || String::from_utf8_lossy(&run.bytes).into_owned();
    assert!(
        contains(&run.bytes, b"\x1b[1;12r"),
        "region not set:\n{}",
        shown()
    );
    assert!(
        contains(&run.bytes, b"\x1b7"),
        "no frame painted:\n{}",
        shown()
    );
    let rows = rows_inside_cursor_saves(&run.bytes);
    assert!(
        !rows.is_empty(),
        "no addressed rows inside a frame:\n{}",
        shown()
    );
    for row in rows {
        assert!(row >= 13, "painter addressed row {row}, above the strip");
    }
    assert!(
        !contains(&run.bytes, b"\x1b[2J"),
        "painter cleared the screen"
    );
    assert!(!contains(&run.bytes, b"\x1b[H"), "painter homed the cursor");
}

#[test]
fn the_painter_never_reads_input() {
    let h = Harness::new();
    let _run = h.start(&["--fps", "2"]);
    let pid = h.read_pid();
    let fd0 = std::fs::read_link(format!("/proc/{pid}/fd/0")).expect("read fd 0");
    assert_eq!(fd0, Path::new("/dev/null"));
}

#[test]
fn a_foreground_command_leaves_the_region_and_the_prompt_alone() {
    let h = Harness::new();
    let _run = h.start(&["--fps", "4"]);
    // `sleep` is a real foreground job with its own process group, so the
    // painter pauses and then resumes while bash's prompt is on screen.
    let (bytes, status) = h.run_line("sleep 0.3", Duration::from_millis(400));
    assert_eq!(status.code(), Some(0));
    let shown = String::from_utf8_lossy(&bytes);
    assert!(
        !contains(&bytes, b"\x1b[r"),
        "the painter released the scroll region while paused:\n{shown}"
    );
    assert!(
        contains(&bytes, b"\x1b7"),
        "the painter did not repaint after the command:\n{shown}"
    );
}

#[test]
fn the_painter_keeps_painting_after_a_foreground_job() {
    let h = Harness::new();
    let _run = h.start(&["--fps", "4"]);
    let _ = h.run_line("sleep 0.2", Duration::from_millis(100));
    let more = h.drain(Duration::from_millis(500));
    assert!(
        contains(&more, b"\x1b7"),
        "no frames after the job:\n{}",
        String::from_utf8_lossy(&more)
    );
}

#[test]
fn a_forking_wrapper_keeps_the_strip_alive() {
    let h = Harness::new();
    // A wrapper that stays alive after us leaves us in *its* process group, not
    // the shell's. Once it exits, the painter must adopt the shell instead of
    // pausing forever on the dead job's group.
    let line = format!(
        "sh -c '\"$@\"; true' _ {}",
        h.line_for(&["--strip", "--fps", "4", "--loop", "0"])
    );
    let (bytes, status) = h.run_line(&line, Duration::from_millis(600));
    assert_eq!(
        status.code(),
        Some(0),
        "the wrapper failed:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    let more = h.drain(Duration::from_millis(600));
    assert!(
        contains(&more, b"\x1b7"),
        "no frames after the wrapper exited:\n{}",
        String::from_utf8_lossy(&more)
    );
}

#[test]
fn the_strip_shows_the_info_beside_the_art() {
    let h = Harness::new();
    assert!(h.fake_fastfetch().is_file());
    let run = h.start(&["--fps", "2"]);
    let text = String::from_utf8_lossy(&run.bytes);
    assert!(text.contains("FAKE_OS: TestOS 0"), "info missing:\n{text}");
    assert!(
        text.contains("FAKE_OS: TestOS 1"),
        "second info row missing:\n{text}"
    );
    let needle = b"FAKE_OS: TestOS 0";
    let hits = run
        .bytes
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count();
    assert!(
        hits >= 2,
        "the info must stay on screen across frames (found {hits})"
    );
}

#[test]
fn no_fetch_keeps_the_strip_art_only() {
    let h = Harness::new();
    let run = h.start(&["--fps", "2", "--no-fetch"]);
    assert!(!String::from_utf8_lossy(&run.bytes).contains("FAKE_OS"));
}

#[test]
fn a_broken_fastfetch_is_refused_with_a_hint() {
    let h = Harness::new();
    let line = format!(
        "ASCIIFETCH_FASTFETCH=/bin/false {}",
        h.line_for(&["--strip", "--loop", "0"])
    );
    let (bytes, status) = h.run_line(&line, Duration::from_millis(300));
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(status.code(), Some(1), "expected a refusal:\n{text}");
    assert!(text.contains("--no-fetch"), "expected a hint:\n{text}");
    assert!(
        !contains(&bytes, b"\x1b[1;"),
        "nothing may be drawn before the failure:\n{text}"
    );
}

#[test]
fn stopping_the_strip_removes_the_info_file() {
    let h = Harness::new();
    let _run = h.start(&["--fps", "2"]);
    assert!(
        h.info_file().exists(),
        "the start should write the info file"
    );
    h.stop();
    assert!(!h.info_file().exists(), "the info file outlived the strip");
}

#[test]
fn a_tall_info_block_warns_about_the_clipped_rows() {
    let h = Harness::new();
    let line = format!(
        "FAKE_INFO_ROWS=30 {}",
        h.line_for(&["--strip", "--fps", "2", "--loop", "0"])
    );
    let (bytes, status) = h.run_line(&line, Duration::from_millis(1200));
    assert_eq!(status.code(), Some(0));
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        text.contains("extra rows are hidden"),
        "no warning:\n{text}"
    );
    assert!(
        text.contains("--strip-rows"),
        "warning must name the flag:\n{text}"
    );
}

#[test]
fn a_dumb_terminal_is_refused() {
    let h = Harness::new();
    let line = format!("TERM=dumb {}", h.line_for(&["--strip", "--loop", "0"]));
    let (bytes, status) = h.run_line(&line, Duration::from_millis(200));
    let shown = String::from_utf8_lossy(&bytes);
    assert_eq!(status.code(), Some(1), "expected a refusal:\n{shown}");
    assert!(shown.contains("TERM"), "expected a TERM refusal:\n{shown}");
}

#[test]
fn a_terminal_shorter_than_five_rows_is_refused() {
    let h = Harness::new();
    h.set_size(80, 4);
    let (bytes, status) = h.run_line(
        &h.line_for(&["--strip", "--loop", "0"]),
        Duration::from_millis(200),
    );
    let shown = String::from_utf8_lossy(&bytes);
    assert_eq!(status.code(), Some(1), "expected a refusal:\n{shown}");
    assert!(
        shown.contains("--full"),
        "the refusal should point at --full:\n{shown}"
    );
}

#[test]
fn a_background_invocation_is_refused() {
    let h = Harness::new();
    let line = format!(
        "{} & wait $!; echo CODE:$?",
        h.line_for(&["--strip", "--loop", "0"])
    );
    let (bytes, _status) = h.run_line(&line, Duration::from_millis(500));
    let shown = String::from_utf8_lossy(&bytes);
    assert!(shown.contains("CODE:1"), "expected a refusal:\n{shown}");
    assert!(
        shown.contains("foreground"),
        "expected a foreground refusal:\n{shown}"
    );
}

#[test]
fn stop_with_clear_cache_still_clears_the_cache() {
    let h = Harness::new();
    let _run = h.start(&["--fps", "2"]);
    let root = h.cache.join("asciifetch");
    assert!(
        std::fs::read_dir(&root).unwrap().next().is_some(),
        "the start should have rendered a cache entry"
    );
    let (bytes, status) = h.run_line(
        &format!("{} --stop --clear-cache", quote(BIN)),
        Duration::from_millis(400),
    );
    assert_eq!(
        status.code(),
        Some(0),
        "`--stop --clear-cache` failed:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(!h.registry().exists());
    let cleared = match std::fs::read_dir(&root) {
        Ok(mut entries) => entries.next().is_none(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => true,
        Err(err) => panic!("reading {}: {err}", root.display()),
    };
    assert!(cleared, "the cache was not cleared");
}

#[test]
fn stop_restores_the_region_and_removes_the_entry() {
    let h = Harness::new();
    let _run = h.start(&["--fps", "2"]);
    let stop = h.stop();
    assert!(
        contains(&stop, b"\x1b[r"),
        "region not reset:\n{}",
        String::from_utf8_lossy(&stop)
    );
    assert!(!h.registry().exists());
}

#[test]
fn a_second_run_takes_over_from_the_first() {
    let h = Harness::new();
    let first = h.start(&["--fps", "2"]);
    let first_pid = h.read_pid();
    let _second = h.start(&["--fps", "2"]);
    assert_ne!(h.read_pid(), first_pid);
    wait_until_dead(first_pid);
    assert!(!pid_alive(first_pid), "the first painter survived");
    drop(first);
}

#[test]
fn stop_repairs_a_sigkilled_painter() {
    let h = Harness::new();
    let _run = h.start(&["--fps", "2"]);
    let pid = h.read_pid();
    // SAFETY: the pid names our own painter.
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    wait_until_dead(pid);
    let stop = h.stop();
    assert!(
        contains(&stop, b"\x1b[r"),
        "the region was not repaired:\n{}",
        String::from_utf8_lossy(&stop)
    );
    assert!(!h.registry().exists());
}

#[test]
fn no_cache_in_strip_mode_is_a_usage_error() {
    let h = Harness::new();
    assert_eq!(h.exit_code(&["--strip", "--no-cache"]), 2);
}

#[test]
fn no_cache_in_pinned_mode_is_a_usage_error() {
    let h = Harness::new();
    assert_eq!(h.exit_code(&["--no-cache"]), 2);
}

#[test]
fn piped_output_is_refused() {
    let h = Harness::new();
    let output = Command::new(BIN)
        .arg(h.fixture())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run asciifetch");
    assert_eq!(output.status.code(), Some(1));
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("terminal"),
        "expected a tty refusal, got: {err}"
    );
}
