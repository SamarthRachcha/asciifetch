mod ansi;
mod backend;
mod cache;
mod cli;
mod frames;
mod manifest;
mod probe;
mod render;
#[allow(dead_code)] // wired into main from Task 9; drop this attribute then.
mod strip;
mod term;
#[allow(dead_code)] // wired into strip mode from Task 9; drop this attribute then.
mod tty;

use anyhow::{Context, bail};
use clap::Parser;

use backend::{BackendChoice, RunOpts};
use probe::MediaKind;
use term::Terminal;

fn main() {
    let args = cli::Args::parse();
    match run(args) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            // One line only: children such as ffmpeg put whole logs in their
            // stderr, so collapse every whitespace run before printing.
            let message = format!("{err:#}")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            eprintln!("asciifetch: {message}");
            std::process::exit(1);
        }
    }
}

/// Validate, probe, and play. The terminal guard lives here so it is dropped
/// before `main` converts the result into an exit code.
fn run(mut args: cli::Args) -> anyhow::Result<i32> {
    if !args.input.is_file() {
        bail!("input file not found: {}", args.input.display());
    }
    // One identity per file: the cache key hashes an absolute path, so running
    // from different working directories hits the same entry.
    args.input = std::path::absolute(&args.input)
        .with_context(|| format!("failed to resolve {}", args.input.display()))?;
    // Probe before touching the terminal so a corrupt input fails cleanly and
    // does not depend on stdout being a tty.
    let media = probe::probe(&args.input)?;

    let mut term = Terminal::enter()?;
    let code = run_playback(&args, &media, &mut term)?;
    // Restore cursor/mode before the process exits (never exit while alive).
    drop(term);
    Ok(code)
}

fn run_playback(
    args: &cli::Args,
    media: &probe::MediaInfo,
    term: &mut Terminal,
) -> anyhow::Result<i32> {
    let cols = args
        .width
        .unwrap_or_else(|| term::auto_width(term.size().0));

    // Stills render a single frame and print it once; `--loop` only applies to
    // animated inputs. Animated fps defaults to the source rate capped at 30.
    let (fps, loops) = match media.kind {
        MediaKind::Still => (0.0, 1),
        // The renderer labels fps with three decimals; a source rate that
        // rounds to zero would produce an invalid `fps=0` ffmpeg filter.
        MediaKind::Animated => (
            args.fps.unwrap_or(media.fps.min(30.0)).max(0.001),
            args.loops,
        ),
    };

    let render_opts = frames::render_options(args, cols, args.height, None, fps);

    if args.clear_cache {
        cache::clear()?;
    }
    let prepared = frames::prepare(
        &args.input,
        media,
        &render_opts,
        args.no_cache,
        args.cache_max_size,
        &[],
    )?;

    // The native backend cannot suppress fastfetch's own info column, so
    // `--no-fetch` is served by the compat compositor regardless of `--backend`.
    let choice = if args.no_fetch {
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

    let run_opts = RunOpts {
        // A zero interval would let the compat refresh gate spin every frame.
        info_interval_ms: u64::from(args.info_interval_ms.max(1)),
        passthrough: args
            .fastfetch_args
            .as_deref()
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect(),
        no_fetch: args.no_fetch,
        no_key_exit: args.no_key_exit,
        loops,
    };

    backend.run(&prepared.dir, &prepared.manifest, &run_opts, term)?;
    Ok(if term.interrupted() { 130 } else { 0 })
}
