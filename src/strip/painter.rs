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

/// Which part of the screen the painter owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Geometry {
    /// The original bottom strip, `strip` rows tall.
    Bottom { strip: u16 },
    /// A block pinned at `top`, `height` rows tall, with the shell below it.
    Pin { top: u16, height: u16 },
}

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
    /// The info column captured by the parent; empty when there is none.
    pub info: PathBuf,
    pub art_width: u16,
    pub geometry: Geometry,
    pub rows: u16,
    pub cols: u16,
    pub start_pgrp: i32,
    /// The shell's process group, or 0 when the parent could not report it.
    pub shell_pgrp: i32,
    pub loops: u32,
    pub registry: PathBuf,
    /// Frames are kitty-graphics pixel blobs, not text lines.
    pub pixels: bool,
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
/// A 13th argument (`1`/`0`) marks pixels frames; 12-argument argv from
/// older parents still parses (pixels = false).
pub fn parse(argv: &[OsString]) -> anyhow::Result<Args> {
    if argv.len() != 12 && argv.len() != 13 {
        bail!("the painter expects 12 or 13 positional arguments");
    }
    let [
        geometry,
        entry,
        info,
        art_width,
        block,
        top,
        rows,
        cols,
        start_pgrp,
        shell_pgrp,
        loops,
        registry,
    ] = &argv[..12]
    else {
        bail!("the painter expects 12 positional arguments");
    };
    let label = geometry
        .to_str()
        .context("painter geometry is not valid UTF-8")?;
    let geometry = match label {
        "bottom" => Geometry::Bottom {
            strip: number(block, "strip")?,
        },
        "pin" => Geometry::Pin {
            top: number(top, "top")?,
            height: number(block, "height")?,
        },
        other => bail!("unknown painter geometry {other:?}"),
    };
    Ok(Args {
        geometry,
        entry: PathBuf::from(entry),
        info: PathBuf::from(info),
        art_width: number(art_width, "art_width")?,
        rows: number(rows, "rows")?,
        cols: number(cols, "cols")?,
        start_pgrp: number(start_pgrp, "start_pgrp")?,
        shell_pgrp: number(shell_pgrp, "shell_pgrp")?,
        loops: number(loops, "loops")?,
        registry: PathBuf::from(registry),
        pixels: match argv.get(12) {
            None => false,
            Some(value) => number::<u8>(value, "pixels")? != 0,
        },
    })
}

/// Everything `Painter::load` needs from the parent.
pub struct LoadArgs<'a> {
    pub entry: &'a Path,
    pub info: &'a Path,
    pub art_width: u16,
    pub geometry: Geometry,
    pub rows: u16,
    pub cols: u16,
    pub pixels: bool,
    pub start_pgrp: i32,
    pub shell_pgrp: i32,
    pub loops: u32,
}

/// Animation state plus the frame bytes to paint.
pub struct Painter {
    entry: PathBuf,
    /// The captured info column, laid out beside the art on every frame.
    info: Vec<String>,
    /// The art width the parent rendered at; art lines are padded to it so the
    /// info column never moves between frames.
    art_width: u16,
    frame_count: u32,
    fps: f32,
    geometry: Geometry,
    rows: u16,
    cols: u16,
    start_pgrp: i32,
    /// 0 until the shell's group is known; the painter then falls back to
    /// adopting the first group that takes the tty from the parent.
    shell_pgrp: i32,
    loops: u32,
    pixels: bool,
    /// Art block size at load, for re-laying-out a Bottom strip when the
    /// terminal size is adopted at startup.
    block_rows: u16,
    block_cols: u16,
    layout: geometry::Layout,
    last_index: Option<u64>,
    /// Milliseconds spent active. Time spent paused is excluded so a command
    /// run does not consume a finite `--loop` budget.
    anim_ms: u64,
    last_now_ms: u64,
    paused: bool,
}

impl Painter {
    /// Load the first frame, the manifest, and the parent's info column.
    pub fn load(args: LoadArgs<'_>) -> anyhow::Result<Painter> {
        let entry = args.entry;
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
        // Pixels frames are one-line blobs; their height is the header's r=.
        let art_rows = if args.pixels {
            crate::backend::kitty_rows(&first).unwrap_or(art_rows)
        } else {
            art_rows
        };

        let info = read_info(args.info);
        let info_rows = u16::try_from(info.len()).unwrap_or(u16::MAX);
        let info_cols = u16::try_from(
            info.iter()
                .map(|line| ansi::visible_width(line))
                .max()
                .unwrap_or(0),
        )
        .unwrap_or(u16::MAX);
        let block_rows = art_rows.max(info_rows);
        // With no info the strip stays centred on the art itself; with info the
        // art is padded to the render width so the column beside it never moves.
        let art_cols = if info.is_empty() {
            u16::try_from(
                lines
                    .iter()
                    .map(|line| ansi::visible_width(line))
                    .max()
                    .unwrap_or(0),
            )
            .unwrap_or(u16::MAX)
        } else {
            args.art_width
        };
        let block_cols = if info.is_empty() {
            art_cols
        } else {
            art_cols
                .saturating_add(geometry::INFO_GAP)
                .saturating_add(info_cols)
        };

        Ok(Painter {
            entry: entry.to_path_buf(),
            info,
            art_width: args.art_width,
            frame_count: manifest.frame_count,
            fps: manifest.fps,
            geometry: args.geometry,
            rows: args.rows,
            cols: args.cols,
            start_pgrp: args.start_pgrp,
            shell_pgrp: args.shell_pgrp,
            loops: args.loops,
            pixels: args.pixels,
            block_rows,
            block_cols,
            layout: match args.geometry {
                Geometry::Bottom { strip } => {
                    geometry::layout(strip, args.cols, block_rows, block_cols)
                }
                Geometry::Pin { .. } => geometry::Layout { top: 0, left: 0 },
            },
            last_index: None,
            anim_ms: 0,
            last_now_ms: 0,
            paused: false,
        })
    }

    /// Adopt a terminal size reported before the first paint.
    ///
    /// A freshly opened window can still be resizing when the parent
    /// queries its size; the painter then sees a different size on its
    /// first tick and would exit before painting anything (the parent
    /// reports that as "the painter exited immediately"). Adopting is
    /// only safe before the first paint and only when the block still
    /// fits the new size; any later resize ends the painter as before.
    fn adopt_startup_size(&mut self, size: (u16, u16)) -> bool {
        if self.last_index.is_some() {
            return false;
        }
        let (rows, cols) = size;
        let fits = match self.geometry {
            Geometry::Bottom { strip } => strip <= rows,
            Geometry::Pin { top, height } => top + height <= rows,
        };
        if !fits {
            return false;
        }
        self.rows = rows;
        self.cols = cols;
        if let Geometry::Bottom { strip } = self.geometry {
            self.layout = geometry::layout(strip, cols, self.block_rows, self.block_cols);
        }
        true
    }

    /// Decide what to do at `now_ms`, given the tty's foreground group and size.
    pub fn tick(&mut self, now_ms: u64, pgrp: i32, size: (u16, u16)) -> Vec<Action> {
        if size != (self.rows, self.cols) {
            return vec![Action::Exit];
        }
        let delta = now_ms.saturating_sub(self.last_now_ms);
        self.last_now_ms = now_ms;

        let shell = self.shell_pgrp(pgrp);
        let active = match shell {
            // The parent is the foreground group by construction until it
            // exits, so paint frame 0 immediately instead of leaving the strip
            // blank for the first poll interval.
            Some(shell) => pgrp == shell || pgrp == self.start_pgrp,
            // The parent is still the foreground group by construction; paint
            // until it exits and the shell takes the tty back.
            None => pgrp == self.start_pgrp,
        };
        if !active {
            // Do not release the scroll region here. The shell keeps writing
            // inside its region while a command runs; releasing the margins
            // would let that output (and the next prompt) land in the strip
            // rows, which the first resume frame would then erase.
            self.paused = true;
            return vec![Action::Sleep(PAUSE_POLL)];
        }

        let was_paused = self.paused;
        self.paused = false;
        self.anim_ms = self.anim_ms.saturating_add(delta);

        let index = geometry::frame_index(self.anim_ms, self.fps);
        if self.past_the_last_loop(index) {
            return vec![Action::Exit];
        }
        // A resume always repaints: the strip may have been cleared by `clear`
        // or the region reset by the foreground program.
        if !was_paused && self.last_index == Some(index) {
            return vec![Action::Sleep(self.sleep_for(index, self.anim_ms))];
        }
        self.paint(index)
    }

    /// The shell's group: reported by the parent when possible, otherwise
    /// adopted the first time the tty's foreground group changes.
    fn shell_pgrp(&mut self, pgrp: i32) -> Option<i32> {
        if self.shell_pgrp > 0 {
            return Some(self.shell_pgrp);
        }
        if pgrp > 0 && pgrp != self.start_pgrp {
            self.shell_pgrp = pgrp;
            return Some(pgrp);
        }
        None
    }

    fn paint(&mut self, index: u64) -> Vec<Action> {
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

    fn sleep_for(&self, index: u64, anim_ms: u64) -> Duration {
        let next_ms = (((index + 1) as f64) * 1000.0 / f64::from(self.fps)).ceil() as u64;
        Duration::from_millis(next_ms.saturating_sub(anim_ms).min(MAX_SLEEP_MS))
    }

    fn frame_bytes(&self, index: u64) -> anyhow::Result<Vec<u8>> {
        let frame = (index % u64::from(self.frame_count)) as u32;
        let bytes = std::fs::read(frames::frame_path(&self.entry, frame))?;
        if self.pixels {
            if let Geometry::Pin { top, height } = self.geometry {
                let img_cols =
                    u32::from(crate::backend::kitty_cols(&bytes).unwrap_or(self.art_width));
                let beside =
                    crate::backend::beside_rows(&self.info, img_cols, u32::from(self.cols), top);
                let img_rows = usize::from(crate::backend::kitty_rows(&bytes).unwrap_or(1));
                let below: Vec<String> = if beside.is_none() {
                    self.info
                        .iter()
                        .take(usize::from(height).saturating_sub(img_rows))
                        .cloned()
                        .collect()
                } else {
                    Vec::new()
                };
                return Ok(escape::pin_pixels_frame(
                    self.rows,
                    top,
                    height,
                    &bytes,
                    beside.as_deref(),
                    &below,
                ));
            }
        }
        let lines = frames::split_lines(&String::from_utf8_lossy(&bytes));
        let composed = self.composed(&lines);
        let width = usize::from(self.cols.saturating_sub(self.layout.left));
        let clipped: Vec<String> = composed
            .iter()
            .map(|line| ansi::clip_visible(line, width))
            .collect();
        let refs: Vec<&str> = clipped.iter().map(String::as_str).collect();
        Ok(match self.geometry {
            Geometry::Bottom { strip } => escape::frame(self.rows, strip, self.layout, &refs),
            Geometry::Pin { top, height } => escape::pin_frame(self.rows, top, height, &refs),
        })
    }

    /// Pad every art line to one width so the info column never moves, then
    /// merge the info beside it.
    fn composed(&self, art: &[String]) -> Vec<String> {
        if self.info.is_empty() {
            return art.to_vec();
        }
        let width = usize::from(self.art_width);
        let padded: Vec<String> = art
            .iter()
            .map(|line| ansi::clip_visible(&ansi::pad_right(line, width), width))
            .collect();
        crate::backend::compat::compose(&padded, &self.info, usize::from(geometry::INFO_GAP))
    }
}

/// The bytes a finishing painter leaves behind: a resize never addresses the
/// old rows, a bottom strip is cleared, and a pinned block stays as output.
pub fn teardown_bytes(geometry: Geometry, rows: u16, resized: bool) -> Vec<u8> {
    if resized {
        return escape::release().to_vec();
    }
    match geometry {
        Geometry::Bottom { strip } => escape::teardown(rows, strip),
        Geometry::Pin { .. } => escape::pin_teardown().to_vec(),
    }
}

fn read_info(path: &Path) -> Vec<String> {
    if path.as_os_str().is_empty() {
        return Vec::new();
    }
    std::fs::read_to_string(path)
        .map(|text| frames::split_lines(&text))
        .unwrap_or_default()
}

/// Run until stopped, resized, signalled, or the loops run out.
pub fn run(args: Args) -> anyhow::Result<i32> {
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        signal_hook::flag::register(signal, Arc::clone(&stop))
            .with_context(|| format!("failed to handle signal {signal}"))?;
    }

    let mut painter = Painter::load(LoadArgs {
        entry: &args.entry,
        info: &args.info,
        art_width: args.art_width,
        geometry: args.geometry,
        rows: args.rows,
        cols: args.cols,
        pixels: args.pixels,
        start_pgrp: args.start_pgrp,
        shell_pgrp: args.shell_pgrp,
        loops: args.loops,
    })?;
    let start = Instant::now();
    let mut expected = (args.rows, args.cols);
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
            if painter.adopt_startup_size(size) {
                expected = size;
            } else {
                resized = true;
            }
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

    let tail = teardown_bytes(args.geometry, args.rows, resized);
    let mut out = stdout.lock();
    let _ = out.write_all(&tail).and_then(|()| out.flush());
    drop(out);
    // The info file goes first so a parent that waits for the registry entry to
    // vanish never races a dying painter's cleanup.
    super::remove_info(&args.info);
    let _ = registry::remove_if_ours(&args.registry, std::process::id());
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let p = load(dir.path(), Geometry::Bottom { strip: 2 }, 24, 80, 100, 0, 0).unwrap();
        (dir, p)
    }

    fn load(
        dir: &Path,
        geometry: Geometry,
        rows: u16,
        cols: u16,
        start_pgrp: i32,
        shell_pgrp: i32,
        loops: u32,
    ) -> anyhow::Result<Painter> {
        Painter::load(LoadArgs {
            entry: dir,
            info: Path::new(""),
            art_width: 2,
            geometry,
            rows,
            cols,
            pixels: false,
            start_pgrp,
            shell_pgrp,
            loops,
        })
    }

    fn with_info(lines: &str) -> (tempfile::TempDir, Painter) {
        let dir = tempfile::tempdir().unwrap();
        write_fixture(dir.path());
        let info = dir.path().join("info.txt");
        std::fs::write(&info, lines).unwrap();
        let p = Painter::load(LoadArgs {
            entry: dir.path(),
            info: &info,
            art_width: 2,
            geometry: Geometry::Bottom { strip: 2 },
            rows: 24,
            cols: 80,
            pixels: false,
            start_pgrp: 100,
            shell_pgrp: 0,
            loops: 0,
        })
        .unwrap();
        (dir, p)
    }

    #[test]
    fn the_info_is_composed_beside_every_frame() {
        let (_dir, p) = with_info("INFO1\nINFO2\n");
        assert_eq!(
            p.composed(&["aa".to_string()]),
            vec!["aa  INFO1", "    INFO2"]
        );
    }

    #[test]
    fn the_info_column_does_not_move_between_frames() {
        let (_dir, p) = with_info("INFO1\n");
        let narrow = p.composed(&["b".to_string()]);
        let wide = p.composed(&["aaaa".to_string()]);
        let at = |line: &str| {
            // A truncated art line keeps a trailing SGR reset, so measure the
            // visible prefix rather than a byte offset.
            let prefix = &line[..line.find("INFO1").unwrap()];
            ansi::visible_width(prefix)
        };
        // Visible column: art width 2 plus the gap.
        assert_eq!(at(&narrow[0]), usize::from(geometry::INFO_GAP) + 2);
        assert_eq!(at(&wide[0]), at(&narrow[0]));
    }

    #[test]
    fn a_missing_info_file_keeps_the_art_centred() {
        let (_dir, p) = painter();
        assert_eq!(p.layout, geometry::layout(2, 80, 2, 2));
        assert!(p.info.is_empty());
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
        let mut p = load(dir.path(), Geometry::Bottom { strip: 2 }, 24, 80, 100, 0, 1).unwrap();
        let _ = p.tick(0, 100, (24, 80));
        let _ = p.tick(500, 100, (24, 80));
        assert_eq!(p.tick(1000, 100, (24, 80)), vec![Action::Exit]);
    }

    #[test]
    fn the_shell_group_is_adopted_and_apps_pause_the_painter() {
        let (_dir, mut p) = painter();
        // Parent is still the foreground group.
        let _ = p.tick(0, 100, (24, 80));
        // Parent exits; the shell reclaims the tty. The frame is already on
        // screen, so adoption just adopts the group.
        assert!(matches!(
            p.tick(10, 200, (24, 80)).as_slice(),
            [Action::Sleep(_)]
        ));
        // vim takes the foreground: pause without writing anything.
        assert!(matches!(
            p.tick(20, 300, (24, 80)).as_slice(),
            [Action::Sleep(_)]
        ));
        // Back at the shell: repaint immediately.
        assert!(matches!(
            p.tick(30, 200, (24, 80)).as_slice(),
            [Action::Write(_)]
        ));
    }

    #[test]
    fn a_pause_never_releases_the_scroll_region() {
        let (_dir, mut p) = painter();
        let _ = p.tick(0, 100, (24, 80));
        let _ = p.tick(10, 200, (24, 80));
        // Repeated paused ticks write nothing: the shell keeps its region.
        assert_eq!(p.tick(20, 300, (24, 80)), vec![Action::Sleep(PAUSE_POLL)]);
        assert_eq!(p.tick(70, 300, (24, 80)), vec![Action::Sleep(PAUSE_POLL)]);
        // Resuming repaints frame bytes that only address strip rows.
        match p.tick(120, 200, (24, 80)).as_slice() {
            [Action::Write(bytes)] => {
                assert!(bytes.starts_with(b"\x1b7"));
                assert!(!bytes.windows(3).any(|w| w == b"\x1b[r"));
                assert!(bytes.windows(4).any(|w| w == b"\x1b[1;"));
            }
            other => panic!("expected one frame, got {other:?}"),
        }
    }

    #[test]
    fn the_reported_shell_group_is_never_re_adopted() {
        let dir = tempfile::tempdir().unwrap();
        write_fixture(dir.path());
        let mut p = load(
            dir.path(),
            Geometry::Bottom { strip: 2 },
            24,
            80,
            100,
            200,
            0,
        )
        .unwrap();
        // The parent is still foreground: paint frame 0 right away.
        assert!(matches!(
            p.tick(0, 100, (24, 80)).as_slice(),
            [Action::Write(_)]
        ));
        // A command gets the tty before the shell is ever sampled: stay paused
        // instead of adopting that command as the shell.
        assert_eq!(p.tick(50, 300, (24, 80)), vec![Action::Sleep(PAUSE_POLL)]);
        // The real shell: paint.
        assert!(matches!(
            p.tick(100, 200, (24, 80)).as_slice(),
            [Action::Write(_)]
        ));
    }

    #[test]
    fn a_pause_does_not_consume_the_loop_budget() {
        let dir = tempfile::tempdir().unwrap();
        write_fixture(dir.path());
        // Two frames at 2 fps: the loop ends once 1000 ms of active time pass.
        let mut p = load(
            dir.path(),
            Geometry::Bottom { strip: 2 },
            24,
            80,
            100,
            200,
            1,
        )
        .unwrap();
        let _ = p.tick(0, 200, (24, 80));
        // A long command runs; none of its time may count.
        assert_eq!(
            p.tick(10_000, 300, (24, 80)),
            vec![Action::Sleep(PAUSE_POLL)]
        );
        assert_eq!(
            p.tick(60_000, 300, (24, 80)),
            vec![Action::Sleep(PAUSE_POLL)]
        );
        // Resume: still on the first frame's time.
        assert!(matches!(
            p.tick(60_050, 200, (24, 80)).as_slice(),
            [Action::Write(_)]
        ));
        let _ = p.tick(60_600, 200, (24, 80));
        assert_eq!(
            p.tick(61_200, 200, (24, 80)),
            vec![Action::Exit],
            "active time must still end a finite loop"
        );
    }

    #[test]
    fn a_resize_ends_the_painter() {
        let (_dir, mut p) = painter();
        assert_eq!(p.tick(0, 100, (25, 80)), vec![Action::Exit]);
    }

    #[test]
    fn a_startup_resize_is_adopted_before_the_first_paint() {
        let (_dir, mut p) = painter();
        assert!(p.adopt_startup_size((30, 90)));
        // Paints at the adopted size instead of exiting.
        assert_eq!(p.tick(0, 100, (30, 90)).len(), 1);
        // A later resize still ends the painter.
        assert_eq!(p.tick(16, 100, (24, 80)), vec![Action::Exit]);
    }

    #[test]
    fn a_startup_size_too_small_for_the_block_is_not_adopted() {
        let (_dir, mut p) = painter();
        assert!(!p.adopt_startup_size((1, 80)));
        assert_eq!(p.tick(0, 100, (1, 80)), vec![Action::Exit]);
    }

    #[test]
    fn a_pinned_frame_only_addresses_the_block_rows() {
        let dir = tempfile::tempdir().unwrap();
        write_fixture(dir.path());
        let mut p = Painter::load(LoadArgs {
            entry: dir.path(),
            info: Path::new(""),
            art_width: 2,
            geometry: Geometry::Pin { top: 3, height: 2 },
            rows: 24,
            cols: 80,
            pixels: false,
            start_pgrp: 100,
            shell_pgrp: 0,
            loops: 0,
        })
        .unwrap();
        match p.tick(0, 100, (24, 80)).as_slice() {
            [Action::Write(bytes)] => assert_eq!(
                bytes.as_slice(),
                &b"\x1b7\x1b[5;24r\x1b[3;1H\x1b[2Kaa\x1b[0m\
                  \x1b[4;1H\x1b[2Kaa\x1b[0m\x1b8"[..]
            ),
            other => panic!("expected one frame, got {other:?}"),
        }
    }

    #[test]
    fn a_pinned_teardown_leaves_the_frame_and_a_bottom_one_clears_it() {
        assert_eq!(
            teardown_bytes(Geometry::Pin { top: 7, height: 12 }, 24, false),
            escape::pin_teardown().to_vec()
        );
        assert_eq!(
            teardown_bytes(Geometry::Bottom { strip: 12 }, 24, false),
            escape::teardown(24, 12)
        );
        assert_eq!(
            teardown_bytes(Geometry::Pin { top: 7, height: 12 }, 24, true),
            escape::release().to_vec()
        );
    }
}
