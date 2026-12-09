mod ansi;
mod backend;
mod cache;
mod cli;
mod dsr;
mod frames;
mod manifest;
mod probe;
mod render;
mod strip;
mod term;
mod tty;

use anyhow::{Context, bail};
use clap::Parser;

use backend::{BackendChoice, RunOpts};
use probe::MediaKind;
use term::Terminal;

fn main() {
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let result = if argv
        .get(1)
        .is_some_and(|arg| arg.as_os_str() == "__painter")
    {
        strip::painter_entry(argv[2..].to_vec())
    } else {
        run(cli::Args::parse())
    };
    match result {
        Ok(code) => std::process::exit(code),
        Err(err) => exit_with_error(err),
    }
}

fn exit_with_error(err: anyhow::Error) -> ! {
    // One line only: children such as ffmpeg put whole logs in their
    // stderr, so collapse every whitespace run before printing.
    let message = format!("{err:#}")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    eprintln!("asciifetch: {message}");
    std::process::exit(1);
}

/// Validate, probe, and play. The terminal guard lives here so it is dropped
/// before `main` converts the result into an exit code.
fn run(mut args: cli::Args) -> anyhow::Result<i32> {
    if args.stop {
        strip::stop_this_tty(true)?;
        if args.clear_cache {
            strip::registry::stop_all()?;
            cache::clear()?;
        }
        return Ok(0);
    }

    let requested = args.input.as_ref().context("missing INPUT")?;
    if !requested.is_file() {
        bail!("input file not found: {}", requested.display());
    }
    // One identity per file: the cache key hashes an absolute path, so running
    // from different working directories hits the same entry.
    let input = std::path::absolute(requested)
        .with_context(|| format!("failed to resolve {}", requested.display()))?;
    args.input = Some(input.clone());
    // Probe before touching the terminal so a corrupt input fails cleanly and
    // does not depend on stdout being a tty.
    let media = probe::probe(&input)?;

    // Animated inputs play once in place by default so the fetch stays above
    // the next prompt; `--pin` keeps it pinned above a live shell, `--strip`
    // keeps the live bottom strip, and `--full` keeps the blocking full-screen
    // playback. Stills always print once.
    let animated = media.kind == MediaKind::Animated;
    let strip_mode = animated && args.strip;
    let pinned = animated && args.pin;
    let inline = animated && !args.full && !args.strip && !args.pin;
    if (strip_mode || pinned) && args.no_cache {
        eprintln!("asciifetch: --no-cache needs the in-place or --full mode");
        return Ok(2);
    }
    if args.clear_cache {
        // Frames a live painter is playing must not be deleted underneath it,
        // whichever playback path this run takes.
        strip::registry::stop_all()?;
        cache::clear()?;
    }
    if pinned {
        strip::pin::run(&args, &input, &media)?;
        return Ok(0);
    }
    if strip_mode {
        strip::run(&args, &input, &media)?;
        return Ok(0);
    }

    let mut term = Terminal::enter()?;
    // Animated, non-`--full` runs paint once in place; everything else keeps
    // the existing full-screen compositor.
    let code = run_playback(&args, &media, &mut term, inline)?;
    // Restore cursor/mode before the process exits (never exit while alive).
    drop(term);
    Ok(code)
}

fn run_playback(
    args: &cli::Args,
    media: &probe::MediaInfo,
    term: &mut Terminal,
    inline: bool,
) -> anyhow::Result<i32> {
    // Stills render a single frame and print it once; `--loop` only applies to
    // animated inputs. In place defaults to a single pass so the prompt comes
    // back; full-screen and the live modes stay infinite unless told otherwise.
    let (fps, loops) = match media.kind {
        MediaKind::Still => (0.0, 1),
        // The renderer labels fps with three decimals; a source rate that
        // rounds to zero would produce an invalid `fps=0` ffmpeg filter.
        MediaKind::Animated => (
            args.fps.unwrap_or(media.fps.min(30.0)).max(0.001),
            args.loops.unwrap_or(if inline { 1 } else { 0 }),
        ),
    };

    // The native backend cannot suppress fastfetch's own info column, so
    // `--no-fetch` is served by the compat compositor regardless of `--backend`.
    // In-place playback is compositor-only too: it draws the cached art beside
    // a captured info column rather than handing the screen to fastfetch.
    let choice = if inline || args.no_fetch {
        BackendChoice::Compat
    } else {
        args.backend
    };
    let env = std::env::var("ASCIIFETCH_FASTFETCH").ok();
    let backend = backend::resolve(
        choice,
        env.as_deref(),
        backend::which,
        backend::probe_features,
    );
    let passthrough = args.fastfetch_passthrough();

    // In place, the info column is a launch-time snapshot; measure it before
    // rendering so the art is narrowed to leave it room instead of having the
    // composed line wrap (which would break the cursor-up repaint).
    let mut info = Vec::new();
    let cols = if inline {
        let cols = term.size().0;
        if !args.no_fetch {
            info = backend::capture_info(backend.binary(), &passthrough)
                .context("failed to capture the system info column (use --no-fetch to omit it)")?;
        }
        let natural = info
            .iter()
            .map(|line| ansi::visible_width(line))
            .max()
            .unwrap_or(0);
        let natural = u16::try_from(natural).unwrap_or(u16::MAX);
        let (art, info_w) = strip::geometry::inline_widths(cols.min(160), natural, args.width);
        if info_w == 0 {
            info.clear();
        } else {
            for line in &mut info {
                *line = ansi::clip_visible(line, usize::from(info_w));
            }
        }
        art
    } else {
        args.width
            .unwrap_or_else(|| term::auto_width(term.size().0))
    };

    let render_opts = frames::render_options(args, cols, args.height, None, fps);

    let input = args.input.as_deref().context("missing INPUT")?;
    let prepared = frames::prepare(
        input,
        media,
        &render_opts,
        args.no_cache,
        args.cache_max_size,
    )?;

    let run_opts = RunOpts {
        // A zero interval would let the compat refresh gate spin every frame.
        info_interval_ms: u64::from(args.info_interval_ms.max(1)),
        passthrough,
        no_fetch: args.no_fetch,
        no_key_exit: args.no_key_exit,
        loops,
    };

    if inline {
        backend::play_inline(&prepared.dir, &prepared.manifest, &run_opts, &info, term)?;
    } else {
        backend.run(&prepared.dir, &prepared.manifest, &run_opts, term)?;
    }
    Ok(if term.interrupted() { 130 } else { 0 })
}
