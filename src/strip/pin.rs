//! Pinned fetch: draw the block below the command and keep the shell below it.
//!
//! The parent paints frame 0 where the command left the cursor, reserves a
//! scroll region below the block, and hands the animation to a detached
//! painter. The shell then prints its prompt on the region's first row, so the
//! fetch stays visible while the terminal is used.
//!
//! A terminal that does not answer the cursor query falls back to the old
//! play-once painter, using the frames and info this parent already prepared.

use std::io::{self, Write as _};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, bail};

use crate::ansi;
use crate::backend::{self, RunOpts};
use crate::chars::Ramp;
use crate::cli;
use crate::frames;
use crate::probe::MediaInfo;
use crate::term::Terminal;
use crate::tty;

use super::{escape, geometry, painter, registry};

/// Rows an animation waits before the painter is checked for a clean start.
const SPAWN_SETTLE: Duration = Duration::from_millis(30);

/// Compose the art and info into the lines the block occupies.
///
/// The art is padded to `art_width` when an info column follows, so the column
/// never moves, and every line is clipped to `cols` so it cannot wrap. Lines
/// past `max_rows` are dropped: the shell needs the rest of the screen.
pub fn compose_lines(
    art: &[String],
    info: &[String],
    art_width: u16,
    cols: u16,
    max_rows: u16,
) -> Vec<String> {
    let width = usize::from(cols);
    let composed = if info.is_empty() {
        art.to_vec()
    } else {
        let padded: Vec<String> = art
            .iter()
            .map(|line| ansi::clip_visible(&ansi::pad_right(line, usize::from(art_width)), width))
            .collect();
        backend::compat::compose(&padded, info, usize::from(geometry::INFO_GAP))
    };
    composed
        .into_iter()
        .map(|line| ansi::clip_visible(&line, width))
        .take(usize::from(max_rows))
        .collect()
}

/// Set up the pinned block, spawn the painter, and return control to the shell.
pub fn run(
    args: &cli::Args,
    input: &Path,
    media: &MediaInfo,
    ramp: Option<&Ramp>,
    renderer: &crate::render::Renderer,
) -> anyhow::Result<()> {
    if !tty::is_tty(1) {
        bail!("pinned mode needs a terminal on stdout");
    }
    let term = std::env::var("TERM").unwrap_or_default();
    if term.is_empty() || term == "dumb" {
        bail!("pinned mode needs a real terminal (TERM is unset or \"dumb\")");
    }
    super::check_foreground(tty::foreground_pgrp(1)?, tty::process_group())?;

    let (cols, rows) = tty::size(1)?;
    let tty_path = tty::name(1)?;
    let max_block = geometry::pin_block_rows(rows)?;

    // A previous painter must be gone before the cursor is read or anything is
    // painted: its teardown could otherwise reset the region we install.
    super::stop_this_tty_and_wait()?;

    // Capture the info column once; the pinned painter composes a launch-time
    // snapshot beside every frame.
    let mut info = if args.no_fetch {
        Vec::new()
    } else {
        let env = std::env::var("ASCIIFETCH_FASTFETCH").ok();
        let backend = backend::resolve(
            args.backend,
            env.as_deref(),
            backend::which,
            backend::probe_features,
        );
        let mut lines = backend::capture_info(backend.binary(), &args.fastfetch_passthrough())
            .context("failed to capture the system info column (use --no-fetch to omit it)")?;
        while lines.last().is_some_and(|line| line.trim().is_empty()) {
            lines.pop();
        }
        lines
    };
    if info.len() > usize::from(max_block) {
        eprintln!(
            "asciifetch: the fetch is {} rows but only {max_block} fit above the prompt; extra rows are hidden (try --no-fetch or --fastfetch-args)",
            info.len()
        );
        info.truncate(usize::from(max_block));
    }
    let natural = info
        .iter()
        .map(|line| ansi::visible_width(line))
        .max()
        .unwrap_or(0);
    let natural = u16::try_from(natural).unwrap_or(u16::MAX);
    let (art_width, info_w) = geometry::inline_widths(cols.min(160), natural, args.width);
    if info_w == 0 {
        info.clear();
    } else {
        for line in &mut info {
            *line = ansi::clip_visible(line, usize::from(info_w));
        }
    }

    let fps = args.fps.unwrap_or(media.fps.min(30.0)).max(0.001);
    // `-H` is an aspect-preserving cap here, exactly as in strip mode. Without
    // it the art is fit to the usable block height even when `-W` fixes the
    // width, so it is never rendered only to be cropped.
    let cap = geometry::pin_cap(args.height, media.width, media.height, art_width, max_block);
    let (cell_px_w, cell_px_h) = tty::cell_px(1);
    let opts = frames::render_options(
        args,
        frames::RenderRequest {
            media,
            cols: art_width,
            rows: None,
            height_cap: cap,
            fps,
            ramp,
            renderer,
            max_rows: max_block,
            cell_px_w,
            cell_px_h,
        },
    );
    let prepared = frames::prepare(input, media, &opts, args.no_cache, args.cache_max_size)?;

    // The cursor query reads the controlling terminal, not stdin, so a
    // `</dev/null` redirect still works.
    let Some(cursor) = crate::dsr::cursor_row() else {
        return play_once(
            args,
            &prepared,
            &info,
            matches!(renderer, crate::render::Renderer::Pixels),
        );
    };

    let layout = if matches!(renderer, crate::render::Renderer::Pixels) {
        let blob = std::fs::read(frames::frame_path(&prepared.dir, 0))?;
        let img_cols = u32::from(backend::kitty_cols(&blob).unwrap_or(art_width));
        let img_rows = usize::from(backend::kitty_rows(&blob).unwrap_or(1));
        let height = u16::try_from(
            backend::pixels_block_height(&blob, &info, cols).min(usize::from(max_block)),
        )
        .unwrap_or(u16::MAX)
        .max(1);
        let layout = geometry::pin_layout(rows, cursor, height);
        let beside = backend::beside_rows(&info, img_cols, u32::from(cols), layout.top);
        let below: Vec<String> = if beside.is_none() {
            info.iter()
                .take(usize::from(height).saturating_sub(img_rows))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let mut out = io::stdout().lock();
        out.write_all(&escape::pin_preamble(layout.scroll))?;
        out.write_all(&escape::pin_pixels_frame(
            rows,
            layout.top,
            layout.height,
            &blob,
            beside.as_deref(),
            &below,
        ))?;
        out.write_all(&escape::pin_finish(rows, layout.top, layout.height))?;
        out.flush()?;
        drop(out);
        layout
    } else {
        let first = std::fs::read(frames::frame_path(&prepared.dir, 0))?;
        let art = frames::split_lines(&String::from_utf8_lossy(&first));
        let lines = compose_lines(&art, &info, art_width, cols, max_block);
        let height = u16::try_from(lines.len()).unwrap_or(u16::MAX).max(1);
        let layout = geometry::pin_layout(rows, cursor, height);

        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut out = io::stdout().lock();
        out.write_all(&escape::pin_preamble(layout.scroll))?;
        out.write_all(&escape::pin_frame(rows, layout.top, layout.height, &refs))?;
        out.write_all(&escape::pin_finish(rows, layout.top, layout.height))?;
        out.flush()?;
        drop(out);
        layout
    };

    // Everything from here on must restore the margins if it fails, or the
    // shell would keep writing inside a block-shaped scroll region.
    let info_file = match if info.is_empty() {
        Ok(std::path::PathBuf::new())
    } else {
        registry::write_info(&tty_path, &info)
    } {
        Ok(path) => path,
        Err(err) => {
            release();
            return Err(err);
        }
    };

    let registry_path = registry::path(&tty_path);
    let argv = super::painter_argv(super::PainterArgs {
        entry: &prepared.dir,
        info: &info_file,
        art_width,
        geometry: painter::Geometry::Pin {
            top: layout.top,
            height: layout.height,
        },
        rows,
        cols,
        start_pgrp: tty::process_group(),
        shell_pgrp: tty::parent_process_group().unwrap_or(0),
        loops: args.loops.unwrap_or(0),
        registry: &registry_path,
        pixels: matches!(renderer, crate::render::Renderer::Pixels),
    });
    let mut child = match super::spawn(&argv) {
        Ok(child) => child,
        Err(err) => {
            super::remove_info(&info_file);
            release();
            return Err(err);
        }
    };

    let entry = registry::Entry {
        pid: child.id(),
        key: prepared.key.clone(),
        entry: prepared.dir.clone(),
        tty: tty_path.to_string_lossy().into_owned(),
        rows,
        strip: layout.height,
        started_unix: super::now_unix(),
        mode: registry::Mode::Pin,
        top: layout.top,
    };
    if let Err(err) = registry::write(&entry, &registry_path) {
        // A painter the registry cannot name is a painter `--stop` cannot stop.
        // SAFETY: the child was just spawned and is ours to signal.
        unsafe {
            libc::kill(child.id() as i32, libc::SIGTERM);
        }
        super::remove_info(&info_file);
        release();
        return Err(err);
    }

    std::thread::sleep(SPAWN_SETTLE);
    if child.try_wait()?.is_some() {
        let _ = registry::remove_if_ours(&registry_path, entry.pid);
        super::remove_info(&info_file);
        release();
        bail!("the painter exited immediately");
    }
    Ok(())
}

/// The old play-once path, reused when the terminal cannot report the cursor.
fn play_once(
    args: &cli::Args,
    prepared: &frames::Prepared,
    info: &[String],
    pixels: bool,
) -> anyhow::Result<()> {
    let run_opts = RunOpts {
        info_interval_ms: u64::from(args.info_interval_ms.max(1)),
        passthrough: args.fastfetch_passthrough(),
        no_fetch: args.no_fetch,
        no_key_exit: false,
        loops: 1,
        pixels,
    };
    let mut term = Terminal::enter()?;
    backend::play_inline(
        &prepared.dir,
        &prepared.manifest,
        &run_opts,
        info,
        &mut term,
    )
}

/// Restore full-screen margins, leaving the painted block as ordinary output.
fn release() {
    let mut out = io::stdout().lock();
    let _ = out
        .write_all(escape::pin_teardown())
        .and_then(|()| out.flush());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_lines_put_the_info_beside_the_art_and_clip_to_the_terminal() {
        let art = vec!["AAAA".to_string()];
        let info = vec!["B".repeat(40)];
        let lines = compose_lines(&art, &info, 4, 12, 18);
        assert_eq!(lines.len(), 1);
        assert!(crate::ansi::visible_width(&lines[0]) <= 12);
        assert!(lines[0].starts_with("AAAA  "));
    }

    #[test]
    fn pinned_lines_truncate_to_the_usable_rows() {
        let art: Vec<String> = (0..30).map(|i| format!("row{i}")).collect();
        let lines = compose_lines(&art, &[], 10, 80, 18);
        assert_eq!(lines.len(), 18);
        assert_eq!(lines[17], "row17");
    }
}
