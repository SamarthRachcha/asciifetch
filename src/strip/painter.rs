//! The detached painter: repaints the strip from cached frames.
//!
//! The painter owns no input and renders nothing but absolute-addressed strip
//! rows. It pauses whenever another process group owns the terminal's
//! foreground, so `vim`, `less`, and the like get the full screen, and it
//! removes its registry entry on every clean exit.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

use crate::manifest::Manifest;
use crate::{ansi, frames, tty};

use super::{escape, geometry, registry};

/// How long to sleep while another process group owns the terminal.
const PAUSE_POLL: Duration = Duration::from_millis(50);
/// Never sleep longer than this, so input, signals, and pauses stay responsive.
const MAX_SLEEP_MS: u64 = 33;

/// One thing the painter should do next.
#[derive(Debug, PartialEq)]
pub enum Action {
    Write(Vec<u8>),
    Sleep(Duration),
    Exit,
}

/// Command-line arguments of the hidden `__painter` entry point.
pub struct Args {
    pub entry: PathBuf,
    pub strip: u16,
    pub rows: u16,
    pub cols: u16,
    pub start_pgrp: i32,
    pub loops: u32,
    pub registry: PathBuf,
}

fn number<T>(value: &OsStr, what: &str) -> anyhow::Result<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let text = value
        .to_str()
        .with_context(|| format!("painter {what} is not valid UTF-8"))?;
    text.parse()
        .map_err(|err| anyhow::anyhow!("invalid painter {what} {text:?}: {err}"))
}

/// Parse the positional painter arguments (without the `__painter` marker).
pub fn parse(argv: &[OsString]) -> anyhow::Result<Args> {
    let [entry, strip, rows, cols, start_pgrp, loops, registry] = argv else {
        bail!("the painter expects 7 positional arguments");
    };
    Ok(Args {
        entry: PathBuf::from(entry),
        strip: number(strip, "strip")?,
        rows: number(rows, "rows")?,
        cols: number(cols, "cols")?,
        start_pgrp: number(start_pgrp, "start_pgrp")?,
        loops: number(loops, "loops")?,
        registry: PathBuf::from(registry),
    })
}

/// Animation state plus the frame bytes to paint.
pub struct Painter {
    entry: PathBuf,
    frame_count: u32,
    fps: f32,
    strip: u16,
    rows: u16,
    cols: u16,
    start_pgrp: i32,
    loops: u32,
    layout: geometry::Layout,
    last_index: Option<u64>,
    paused: bool,
    shell_pgrp: Option<i32>,
}

impl Painter {
    /// Load the first frame and the manifest a parent prepared.
    pub fn load(
        entry: &Path,
        strip: u16,
        rows: u16,
        cols: u16,
        start_pgrp: i32,
        loops: u32,
    ) -> anyhow::Result<Painter> {
        let manifest_path = entry.join("manifest.json");
        let bytes = std::fs::read(&manifest_path)
            .with_context(|| format!("failed to read {}", manifest_path.display()))?;
        let manifest: Manifest =
            serde_json::from_slice(&bytes).context("corrupt render manifest")?;
        if manifest.frame_count == 0 {
            bail!("the cached render has no frames");
        }
        if manifest.fps <= 0.0 || !manifest.fps.is_finite() {
            bail!("the cached render has no frame rate");
        }

        let first = std::fs::read(frames::frame_path(entry, 0))?;
        let lines = frames::split_lines(&String::from_utf8_lossy(&first));
        let art_rows = u16::try_from(lines.len()).unwrap_or(u16::MAX);
        let art_cols = lines
            .iter()
            .map(|line| ansi::visible_width(line))
            .max()
            .unwrap_or(0);
        let art_cols = u16::try_from(art_cols).unwrap_or(u16::MAX);

        Ok(Painter {
            entry: entry.to_path_buf(),
            frame_count: manifest.frame_count,
            fps: manifest.fps,
            strip,
            rows,
            cols,
            start_pgrp,
            loops,
            layout: geometry::layout(strip, cols, art_rows, art_cols),
            last_index: None,
            paused: false,
            shell_pgrp: None,
        })
    }

    /// Decide what to do at `now_ms`, given the tty's foreground group and size.
    pub fn tick(&mut self, now_ms: u64, pgrp: i32, size: (u16, u16)) -> Vec<Action> {
        if size != (self.rows, self.cols) {
            return vec![Action::Exit];
        }

        // The parent is the foreground group by construction; the first other
        // positive group is the shell that took the tty back.
        if self.shell_pgrp.is_none() && pgrp > 0 && pgrp != self.start_pgrp {
            self.shell_pgrp = Some(pgrp);
            self.paused = false;
            return self.paint(now_ms);
        }

        let at_shell = self.shell_pgrp.is_none_or(|shell| pgrp == shell);
        if !at_shell {
            if self.paused {
                return vec![Action::Sleep(PAUSE_POLL)];
            }
            self.paused = true;
            return vec![
                Action::Write(escape::release().to_vec()),
                Action::Sleep(PAUSE_POLL),
            ];
        }
        if self.paused {
            self.paused = false;
            return self.paint(now_ms);
        }

        let index = geometry::frame_index(now_ms, self.fps);
        if self.past_the_last_loop(index) {
            return vec![Action::Exit];
        }
        if self.last_index == Some(index) {
            return vec![Action::Sleep(self.sleep_for(index, now_ms))];
        }
        self.paint(now_ms)
    }

    fn paint(&mut self, now_ms: u64) -> Vec<Action> {
        let index = geometry::frame_index(now_ms, self.fps);
        if self.past_the_last_loop(index) {
            return vec![Action::Exit];
        }
        match self.frame_bytes(index) {
            Ok(bytes) => {
                self.last_index = Some(index);
                vec![Action::Write(bytes)]
            }
            Err(_) => vec![Action::Exit],
        }
    }

    fn past_the_last_loop(&self, index: u64) -> bool {
        self.loops > 0 && index >= u64::from(self.frame_count) * u64::from(self.loops)
    }

    fn sleep_for(&self, index: u64, now_ms: u64) -> Duration {
        let next_ms = (((index + 1) as f64) * 1000.0 / f64::from(self.fps)).ceil() as u64;
        Duration::from_millis(next_ms.saturating_sub(now_ms).min(MAX_SLEEP_MS))
    }

    fn frame_bytes(&self, index: u64) -> anyhow::Result<Vec<u8>> {
        let frame = (index % u64::from(self.frame_count)) as u32;
        let bytes = std::fs::read(frames::frame_path(&self.entry, frame))?;
        let lines = frames::split_lines(&String::from_utf8_lossy(&bytes));
        let width = usize::from(self.cols.saturating_sub(self.layout.left));
        let clipped: Vec<String> = lines
            .iter()
            .map(|line| ansi::clip_visible(line, width))
            .collect();
        let refs: Vec<&str> = clipped.iter().map(String::as_str).collect();
        Ok(escape::frame(self.rows, self.strip, self.layout, &refs))
    }
}

/// Run until stopped, resized, signalled, or the loops run out.
pub fn run(args: Args) -> anyhow::Result<i32> {
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        signal_hook::flag::register(signal, Arc::clone(&stop))
            .with_context(|| format!("failed to handle signal {signal}"))?;
    }

    let mut painter = Painter::load(
        &args.entry,
        args.strip,
        args.rows,
        args.cols,
        args.start_pgrp,
        args.loops,
    )?;
    let start = Instant::now();
    let expected = (args.rows, args.cols);
    let mut resized = false;
    let stdout = io::stdout();

    'paint: loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(pgrp) = tty::foreground_pgrp(1) else {
            break;
        };
        let Ok((cols, rows)) = tty::size(1) else {
            break;
        };
        let size = (rows, cols);
        if size != expected {
            resized = true;
        }
        let now_ms = start.elapsed().as_millis() as u64;
        for action in painter.tick(now_ms, pgrp, size) {
            match action {
                Action::Write(bytes) => {
                    let mut out = stdout.lock();
                    if out.write_all(&bytes).and_then(|()| out.flush()).is_err() {
                        break 'paint;
                    }
                }
                Action::Sleep(duration) => std::thread::sleep(duration),
                Action::Exit => break 'paint,
            }
        }
    }

    let tail = if resized {
        // The old geometry is gone; never address rows that may no longer exist.
        escape::release().to_vec()
    } else {
        escape::teardown(args.rows, args.strip)
    };
    let mut out = stdout.lock();
    let _ = out.write_all(&tail).and_then(|()| out.flush());
    drop(out);
    let _ = registry::remove_if_ours(&args.registry, std::process::id());
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn write_fixture(dir: &std::path::Path) {
        std::fs::create_dir(dir.join("frames")).unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            br#"{"schema":1,"frame_count":2,"fps":2.0,"cols":80,"rows":0,"source":"x","converter":"c","ffmpeg":"f","last_used_unix":0}"#,
        )
        .unwrap();
        std::fs::write(dir.join("frames/000001.ansi"), b"aa\naa\n").unwrap();
        std::fs::write(dir.join("frames/000002.ansi"), b"bb\nbb\n").unwrap();
    }

    fn painter() -> (tempfile::TempDir, Painter) {
        let dir = tempfile::tempdir().unwrap();
        write_fixture(dir.path());
        let p = Painter::load(dir.path(), 2, 24, 80, 100, 0).unwrap();
        (dir, p)
    }

    #[test]
    fn paints_frame_zero_then_waits_for_the_next_period() {
        let (_dir, mut p) = painter();
        let first = p.tick(0, 100, (24, 80));
        assert!(matches!(first.as_slice(), [Action::Write(_)]));
        let early = p.tick(400, 100, (24, 80));
        assert!(matches!(early.as_slice(), [Action::Sleep(_)]));
        let due = p.tick(500, 100, (24, 80));
        assert!(matches!(due.as_slice(), [Action::Write(_)]));
    }

    #[test]
    fn finite_loops_exit_after_the_last_frame() {
        let dir = tempfile::tempdir().unwrap();
        write_fixture(dir.path());
        let mut p = Painter::load(dir.path(), 2, 24, 80, 100, 1).unwrap();
        let _ = p.tick(0, 100, (24, 80));
        let _ = p.tick(500, 100, (24, 80));
        assert_eq!(p.tick(1000, 100, (24, 80)), vec![Action::Exit]);
    }

    #[test]
    fn the_shell_group_is_adopted_and_apps_pause_the_painter() {
        let (_dir, mut p) = painter();
        // Parent is still the foreground group.
        let _ = p.tick(0, 100, (24, 80));
        // Parent exits; the shell reclaims the tty. Adopt 200 and repaint.
        assert!(matches!(
            p.tick(10, 200, (24, 80)).as_slice(),
            [Action::Write(_)]
        ));
        // vim takes the foreground: pause once and reset the margins.
        assert_eq!(
            p.tick(20, 300, (24, 80)),
            vec![
                Action::Write(b"\x1b7\x1b[r\x1b8".to_vec()),
                Action::Sleep(Duration::from_millis(50))
            ]
        );
        // Back at the shell: repaint immediately.
        assert!(matches!(
            p.tick(30, 200, (24, 80)).as_slice(),
            [Action::Write(_)]
        ));
    }

    #[test]
    fn a_resize_ends_the_painter() {
        let (_dir, mut p) = painter();
        assert_eq!(p.tick(0, 100, (25, 80)), vec![Action::Exit]);
    }
}
