//! Live strip mode: geometry, escape sequences, registry, painter, parent.
//!
//! The parent never enters raw mode and never reads input. It prepares frames,
//! reserves the bottom rows with a DECSTBM scroll region, spawns this same
//! binary as a detached painter, and exits so the shell prompt comes straight
//! back.

pub mod geometry;

pub mod escape;

pub mod registry;

pub mod painter;

pub mod pin;

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};

use crate::ansi;
use crate::chars::Ramp;
use crate::cli;
use crate::frames;
use crate::probe::MediaInfo;
use crate::tty;

/// Set up the strip, spawn the painter, and return control to the shell.
pub fn run(
    args: &cli::Args,
    input: &Path,
    media: &MediaInfo,
    ramp: Option<&Ramp>,
    renderer: &crate::render::Renderer,
) -> anyhow::Result<()> {
    if !tty::is_tty(1) {
        bail!("strip mode needs a terminal on stdout");
    }
    let term = std::env::var("TERM").unwrap_or_default();
    if term.is_empty() || term == "dumb" {
        bail!("strip mode needs a real terminal (TERM is unset or \"dumb\")");
    }
    check_foreground(tty::foreground_pgrp(1)?, tty::process_group())?;

    let (cols, rows) = tty::size(1)?;
    let strip = geometry::strip_rows(rows, args.strip_rows)?;
    let tty_path = tty::name(1)?;

    // Capture the info column once, before any terminal bytes are written, so a
    // broken fastfetch is an error instead of a half-installed strip.
    let available = geometry::strip_cols(cols);
    let mut info = if args.no_fetch {
        Vec::new()
    } else {
        let env = std::env::var("ASCIIFETCH_FASTFETCH").ok();
        let backend = crate::backend::resolve(
            args.backend,
            env.as_deref(),
            crate::backend::which,
            crate::backend::probe_features,
        );
        let mut lines =
            crate::backend::capture_info(backend.binary(), &args.fastfetch_passthrough())
                .context("failed to capture the system info column (use --no-fetch to omit it)")?;
        while lines.last().is_some_and(|line| line.trim().is_empty()) {
            lines.pop();
        }
        lines
    };
    let natural = info
        .iter()
        .map(|line| ansi::visible_width(line))
        .max()
        .unwrap_or(0);
    let natural = u16::try_from(natural).unwrap_or(u16::MAX);
    let (width, info_w) = geometry::widths(available, natural, args.width);
    if info_w == 0 {
        info.clear();
    } else {
        for line in &mut info {
            *line = ansi::clip_visible(line, usize::from(info_w));
        }
    }
    if info.len() > usize::from(strip) {
        eprintln!(
            "asciifetch: the info is {} rows but the strip is {strip}; extra rows are hidden (try --strip-rows {})",
            info.len(),
            info.len()
        );
    }
    let cap = if let Some(height) = args.height {
        Some(height.min(strip))
    } else if args.width.is_some() {
        // An explicit width already binds; the art may simply be cropped.
        None
    } else {
        match geometry::fit(media.width, media.height, width, strip) {
            geometry::Fit::Width => None,
            geometry::Fit::Height { cap } => Some(cap),
        }
    };

    let fps = args.fps.unwrap_or(media.fps.min(30.0)).max(0.001);
    let (cell_px_w, cell_px_h) = tty::cell_px(1);
    let opts = frames::render_options(
        args,
        frames::RenderRequest {
            media,
            cols: width,
            rows: None,
            height_cap: cap,
            fps,
            ramp,
            renderer,
            max_rows: strip,
            cell_px_w,
            cell_px_h,
        },
    );
    let prepared = frames::prepare(input, media, &opts, args.no_cache, args.cache_max_size)?;

    // A previous strip on this tty must be gone before the new region is set.
    stop_this_tty_and_wait()?;

    // The info column lives beside the painter registry entry; the painter
    // reads it once and composes it with every frame.
    let info_file = if info.is_empty() {
        std::path::PathBuf::new()
    } else {
        registry::write_info(&tty_path, &info)?
    };

    let mut out = io::stdout().lock();
    out.write_all(&escape::setup(rows, strip))?;
    out.flush()?;
    drop(out);

    let registry_path = registry::path(&tty_path);
    let argv = painter_argv(PainterArgs {
        entry: &prepared.dir,
        info: &info_file,
        art_width: width,
        geometry: painter::Geometry::Bottom { strip },
        rows,
        cols,
        start_pgrp: tty::process_group(),
        shell_pgrp: tty::parent_process_group().unwrap_or(0),
        loops: args.loops.unwrap_or(0),
        registry: &registry_path,
        pixels: false,
    });
    let mut child = match spawn(&argv) {
        Ok(child) => child,
        Err(err) => {
            remove_info(&info_file);
            write_teardown(rows, strip);
            return Err(err);
        }
    };

    let entry = registry::Entry {
        pid: child.id(),
        key: prepared.key.clone(),
        entry: prepared.dir.clone(),
        tty: tty_path.to_string_lossy().into_owned(),
        rows,
        strip,
        started_unix: now_unix(),
        mode: registry::Mode::Bottom,
        top: 0,
    };
    if let Err(err) = registry::write(&entry, &registry_path) {
        // A painter the registry cannot name is a painter `--stop` cannot stop.
        // SAFETY: the child was just spawned and is ours to signal.
        unsafe {
            libc::kill(child.id() as i32, libc::SIGTERM);
        }
        remove_info(&info_file);
        write_teardown(rows, strip);
        return Err(err);
    }

    std::thread::sleep(Duration::from_millis(30));
    if child.try_wait()?.is_some() {
        let _ = registry::remove_if_ours(&registry_path, entry.pid);
        remove_info(&info_file);
        write_teardown(rows, strip);
        bail!("the painter exited immediately");
    }
    Ok(())
}

fn remove_info(path: &Path) {
    if !path.as_os_str().is_empty() {
        let _ = std::fs::remove_file(path);
    }
}

/// Stop this terminal's painter; optionally repair a region left by a parent
/// that died between setup and the registry write.
pub fn stop_this_tty(repair: bool) -> anyhow::Result<()> {
    let tty_path = tty::name(1)?;
    let path = registry::path(&tty_path);
    if repair && registry::read(&path)?.is_none() {
        let mut out = io::stdout().lock();
        out.write_all(escape::release())?;
        out.flush()?;
    }
    registry::stop(&path, &tty_path)?;
    Ok(())
}

/// Stop this terminal's painter and wait for the process to exit.
///
/// The registry entry disappearing is not enough: the painter removes it
/// before its final teardown runs, so a new parent that painted over it could
/// still have its region reset from under it.
pub fn stop_this_tty_and_wait() -> anyhow::Result<()> {
    let tty_path = tty::name(1)?;
    let path = registry::path(&tty_path);
    let waiting = registry::read(&path)?
        .filter(|entry| registry::is_live_painter(entry, &path))
        .map(|entry| entry.pid);
    registry::stop(&path, &tty_path)?;
    if let Some(pid) = waiting {
        let deadline = Instant::now() + Duration::from_secs(2);
        while registry::alive(pid) {
            if Instant::now() >= deadline {
                bail!("a previous painter did not exit");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    Ok(())
}

/// The hidden entry point: run the painter and return its exit code.
pub fn painter_entry(argv: Vec<OsString>) -> anyhow::Result<i32> {
    painter::run(painter::parse(&argv)?)
}

/// Refuse to paint unless we are the terminal's foreground job.
pub fn check_foreground(foreground: i32, own: i32) -> anyhow::Result<()> {
    if foreground != own {
        bail!("refusing to paint: asciifetch is not the foreground job (run it without `&`)");
    }
    Ok(())
}

/// Everything the hidden painter needs from its parent.
pub struct PainterArgs<'a> {
    pub entry: &'a Path,
    /// Where the captured info column lives; empty when there is none.
    pub info: &'a Path,
    /// The art width the parent rendered at, so the info column never shifts.
    pub art_width: u16,
    pub geometry: painter::Geometry,
    pub rows: u16,
    pub cols: u16,
    pub start_pgrp: i32,
    pub shell_pgrp: i32,
    pub loops: u32,
    pub registry: &'a Path,
    pub pixels: bool,
}

/// The exact argv the parent re-execs itself with.
pub fn painter_argv(args: PainterArgs<'_>) -> Vec<OsString> {
    let (label, block, top) = match args.geometry {
        painter::Geometry::Bottom { strip } => ("bottom", strip, 0),
        painter::Geometry::Pin { top, height } => ("pin", height, top),
    };
    vec![
        OsString::from("__painter"),
        OsString::from(label),
        args.entry.as_os_str().to_owned(),
        args.info.as_os_str().to_owned(),
        OsString::from(args.art_width.to_string()),
        OsString::from(block.to_string()),
        OsString::from(top.to_string()),
        OsString::from(args.rows.to_string()),
        OsString::from(args.cols.to_string()),
        OsString::from(args.start_pgrp.to_string()),
        OsString::from(args.shell_pgrp.to_string()),
        OsString::from(args.loops.to_string()),
        args.registry.as_os_str().to_owned(),
        OsString::from(u8::from(args.pixels).to_string()),
    ]
}

fn spawn(argv: &[OsString]) -> anyhow::Result<Child> {
    let exe = std::env::current_exe().context("failed to locate the asciifetch binary")?;
    let mut command = Command::new(exe);
    command.args(argv).stdin(Stdio::null());
    // SAFETY: `setpgid` is async-signal-safe and runs in the forked child
    // before exec. A new process group keeps the painter out of the shell's
    // foreground group so it can write without stealing input.
    unsafe {
        use std::os::unix::process::CommandExt as _;
        command.pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn().context("failed to spawn the strip painter")
}

fn write_teardown(rows: u16, strip: u16) {
    let mut out = io::stdout().lock();
    let _ = out
        .write_all(&escape::teardown(rows, strip))
        .and_then(|()| out.flush());
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn the_argv_names_the_geometry_and_omits_nothing() {
        fn text(geometry: painter::Geometry, pixels: bool) -> Vec<String> {
            painter_argv(PainterArgs {
                geometry,
                entry: Path::new("/e"),
                info: Path::new("/r/x.info"),
                art_width: 44,
                rows: 24,
                cols: 80,
                start_pgrp: 777,
                shell_pgrp: 778,
                loops: 0,
                registry: Path::new("/r/x.json"),
                pixels,
            })
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
        }
        let bottom = text(painter::Geometry::Bottom { strip: 12 }, false);
        assert_eq!(bottom[..3], ["__painter", "bottom", "/e"]);
        assert_eq!(bottom[5..8], ["12", "0", "24"]);
        assert_eq!(bottom[13], "0");

        let pin = text(painter::Geometry::Pin { top: 7, height: 12 }, true);
        assert_eq!(pin[1..3], ["pin", "/e"]);
        assert_eq!(pin[13], "1");
        assert_eq!(pin[5..8], ["12", "7", "24"]);
    }

    #[test]
    fn only_the_foreground_process_group_may_start_a_strip() {
        assert!(check_foreground(777, 777).is_ok());
        assert!(check_foreground(778, 777).is_err());
    }
}
