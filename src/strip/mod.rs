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

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};

use crate::cli;
use crate::frames;
use crate::probe::MediaInfo;
use crate::tty;

/// Set up the strip, spawn the painter, and return control to the shell.
pub fn run(args: &cli::Args, input: &Path, media: &MediaInfo) -> anyhow::Result<()> {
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
    let width = args.width.unwrap_or_else(|| geometry::strip_cols(cols));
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
    let opts = frames::render_options(args, width, None, cap, fps);
    let prepared = frames::prepare(input, media, &opts, args.no_cache, args.cache_max_size)?;

    // A previous strip on this tty must be gone before the new region is set.
    stop_this_tty(false)?;

    let mut out = io::stdout().lock();
    out.write_all(&escape::setup(rows, strip))?;
    out.flush()?;
    drop(out);

    let tty_path = tty::name(1)?;
    let registry_path = registry::path(&tty_path);
    let argv = painter_argv(PainterArgs {
        entry: &prepared.dir,
        strip,
        rows,
        cols,
        start_pgrp: tty::process_group(),
        shell_pgrp: tty::parent_process_group().unwrap_or(0),
        loops: args.loops,
        registry: &registry_path,
    });
    let mut child = match spawn(&argv) {
        Ok(child) => child,
        Err(err) => {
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
    };
    if let Err(err) = registry::write(&entry, &registry_path) {
        // A painter the registry cannot name is a painter `--stop` cannot stop.
        // SAFETY: the child was just spawned and is ours to signal.
        unsafe {
            libc::kill(child.id() as i32, libc::SIGTERM);
        }
        write_teardown(rows, strip);
        return Err(err);
    }

    std::thread::sleep(Duration::from_millis(30));
    if child.try_wait()?.is_some() {
        let _ = registry::remove_if_ours(&registry_path, entry.pid);
        write_teardown(rows, strip);
        bail!("the painter exited immediately");
    }
    Ok(())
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
    pub strip: u16,
    pub rows: u16,
    pub cols: u16,
    pub start_pgrp: i32,
    pub shell_pgrp: i32,
    pub loops: u32,
    pub registry: &'a Path,
}

/// The exact argv the parent re-execs itself with.
pub fn painter_argv(args: PainterArgs<'_>) -> Vec<OsString> {
    vec![
        OsString::from("__painter"),
        args.entry.as_os_str().to_owned(),
        OsString::from(args.strip.to_string()),
        OsString::from(args.rows.to_string()),
        OsString::from(args.cols.to_string()),
        OsString::from(args.start_pgrp.to_string()),
        OsString::from(args.shell_pgrp.to_string()),
        OsString::from(args.loops.to_string()),
        args.registry.as_os_str().to_owned(),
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
    fn painter_argv_is_hidden_and_positional() {
        let argv = painter_argv(PainterArgs {
            entry: Path::new("/e"),
            strip: 12,
            rows: 24,
            cols: 80,
            start_pgrp: 777,
            shell_pgrp: 778,
            loops: 0,
            registry: Path::new("/r/x.json"),
        });
        let text: Vec<_> = argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            text,
            [
                "__painter",
                "/e",
                "12",
                "24",
                "80",
                "777",
                "778",
                "0",
                "/r/x.json"
            ]
        );
    }

    #[test]
    fn only_the_foreground_process_group_may_start_a_strip() {
        assert!(check_foreground(777, 777).is_ok());
        assert!(check_foreground(778, 777).is_err());
    }
}
