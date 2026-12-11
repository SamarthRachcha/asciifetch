mod ansi;
mod backend;
mod cache;
mod chars;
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
    // Validate the symbol ramp and config before probing or entering the
    // terminal, so a typo never paints half a screen.
    let config = match chars::Config::load() {
        Ok(config) => config,
        Err(message) => {
            eprintln!("asciifetch: {message}");
            return Ok(2);
        }
    };
    let ramp = match chars::resolve(args.map.as_deref(), args.chars.as_deref(), &config) {
        Ok(ramp) => ramp,
        Err(message) => {
            eprintln!("asciifetch: {message}");
            return Ok(2);
        }
    };
    // Choose the renderer in one place, then fail before probing, cache lookup,
    // or painting when chafa is missing: never replay or half-paint.
    let renderer = match render::resolve_renderer(
        args.renderer,
        args.symbols.as_deref(),
        ramp.is_some(),
        args.braille,
        args.grayscale,
        args.pixels,
        args.mosaic,
    ) {
        Ok(renderer) => renderer,
        Err(message) => {
            eprintln!("asciifetch: {message}");
            return Ok(2);
        }
    };
    if renderer.uses_chafa() && backend::which("chafa").is_none() {
        eprintln!("asciifetch: {}", render::CHAFA_HINT);
        return Ok(1);
    }
    // Probe before touching the terminal so a corrupt input fails cleanly and
    // does not depend on stdout being a tty.
    let media = probe::probe(&input)?;

    // Animated inputs pin the fetch above a live shell by default; `--strip`
    // keeps the live bottom strip, and `--full` keeps the blocking full-screen
    // playback. Stills always print once.
    let animated = media.kind == MediaKind::Animated;
    let strip_mode = animated && args.strip;
    let pinned = animated && !args.full && !args.strip;
    if matches!(renderer, render::Renderer::Pixels) && strip_mode {
        eprintln!("asciifetch: --pixels needs --full in strip mode (pinned and stills work)");
        return Ok(2);
    }
    if (strip_mode || pinned) && args.no_cache {
        eprintln!("asciifetch: --no-cache needs --full");
        return Ok(2);
    }
    if args.clear_cache {
        // Frames a live painter is playing must not be deleted underneath it,
        // whichever playback path this run takes.
        strip::registry::stop_all()?;
        cache::clear()?;
    }
    if pinned {
        strip::pin::run(&args, &input, &media, ramp.as_ref(), &renderer)?;
        return Ok(0);
    }
    if strip_mode {
        strip::run(&args, &input, &media, ramp.as_ref(), &renderer)?;
        return Ok(0);
    }

    let mut term = Terminal::enter()?;
    // Stills and `--full` keep the existing full-screen compositor.
    let code = run_playback(&args, &media, &mut term, ramp.as_ref(), &renderer)?;
    // Restore cursor/mode before the process exits (never exit while alive).
    drop(term);
    Ok(code)
}

fn run_playback(
    args: &cli::Args,
    media: &probe::MediaInfo,
    term: &mut Terminal,
    ramp: Option<&chars::Ramp>,
    renderer: &render::Renderer,
) -> anyhow::Result<i32> {
    // Stills render a single frame and print it once; `--loop` only applies to
    // animated inputs, which stay infinite (0) unless told otherwise.
    let (fps, loops) = match media.kind {
        MediaKind::Still => (0.0, 1),
        // The renderer labels fps with three decimals; a source rate that
        // rounds to zero would produce an invalid `fps=0` ffmpeg filter.
        MediaKind::Animated => (
            args.fps.unwrap_or(media.fps.min(30.0)).max(0.001),
            args.loops.unwrap_or(0),
        ),
    };

    // The native backend cannot suppress fastfetch's own info column, so
    // `--no-fetch` is served by the compat compositor regardless of `--backend`.
    let choice = if args.no_fetch || matches!(renderer, render::Renderer::Pixels) {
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

    let cols = args.width.unwrap_or_else(|| {
        // Mosaic tiles are the picture itself, with no glyph detail to
        // reserve width from, so they span the full terminal width —
        // flush left, with no centred or info-reserved margins. Strip
        // mode keeps the auto width so the info column still fits
        // beside the art. One column stays reserved: a frame line
        // exactly as wide as the terminal sits in autowrap-pending
        // state, and painters that separate lines with LF would wrap
        // it onto an extra blank row in terminals like Ghostty.
        if matches!(renderer, render::Renderer::Mosaic { .. }) && !args.strip {
            term.size().0.saturating_sub(1).max(1)
        } else {
            term::auto_width(term.size().0)
        }
    });

    let (cell_px_w, cell_px_h) = tty::cell_px(1);
    let render_opts = frames::render_options(
        args,
        frames::RenderRequest {
            media,
            cols,
            rows: args.height,
            height_cap: None,
            fps,
            ramp,
            renderer,
            max_rows: term.size().1,
            cell_px_w,
            cell_px_h,
        },
    );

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
        pixels: matches!(renderer, render::Renderer::Pixels),
    };

    backend.run(&prepared.dir, &prepared.manifest, &run_opts, term)?;
    Ok(if term.interrupted() { 130 } else { 0 })
}
