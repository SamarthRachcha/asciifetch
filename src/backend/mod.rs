//! Backend selection: play the cached render with a patched fastfetch or
//! composite it beside stock fastfetch in Rust.
//!
//! [`resolve`] picks a backend from the environment and the available binaries;
//! [`Backend::run`] drives playback; [`supervise`] keeps a child process alive
//! until it exits or the user quits.

pub mod compat;
pub mod native;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::Context;

use crate::manifest::Manifest;
use crate::term::Terminal;

/// How the user asked playback to be produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum BackendChoice {
    Auto,
    Native,
    Compat,
}

/// A resolved playback strategy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backend {
    Native { fastfetch_anim: PathBuf },
    Compat { fastfetch: PathBuf },
}

/// Per-run playback settings shared by both backends.
#[derive(Debug, Clone)]
pub struct RunOpts {
    pub info_interval_ms: u64,
    pub passthrough: Vec<String>,
    /// Skip capturing fastfetch's info column. Only the Compat backend consumes
    /// this; the Native backend renders info inside fastfetch itself. Task 9
    /// must therefore not select Native when `--no-fetch` is requested.
    pub no_fetch: bool,
    pub no_key_exit: bool,
    pub loops: u32,
    /// Frames are kitty-graphics pixel blobs (`--pixels`): paint them raw
    /// with info below the image instead of composing text lines. Compat
    /// only; the caller forces Compat when this is set.
    pub pixels: bool,
}

impl Backend {
    /// The fastfetch binary this backend drives; strip mode captures its info.
    pub fn binary(&self) -> &Path {
        match self {
            Backend::Native { fastfetch_anim } => fastfetch_anim,
            Backend::Compat { fastfetch } => fastfetch,
        }
    }

    /// Play the cached render in `dir` until it ends or the user quits.
    pub fn run(
        &self,
        dir: &Path,
        manifest: &Manifest,
        opts: &RunOpts,
        term: &mut Terminal,
    ) -> anyhow::Result<()> {
        match self {
            Backend::Native { fastfetch_anim } => {
                let argv = native::args(
                    dir,
                    manifest,
                    opts.info_interval_ms,
                    opts.loops,
                    &opts.passthrough,
                );
                let child = Command::new(fastfetch_anim)
                    .args(&argv)
                    .stdin(Stdio::inherit())
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit())
                    .spawn()
                    .with_context(|| format!("failed to run {}", fastfetch_anim.display()))?;
                if manifest.fps > 0.0 {
                    // Animated fastfetch enters the alternate screen and a
                    // SIGKILL on user quit skips its own leave sequence.
                    term.note_alternate_screen();
                }
                if let Some(status) = supervise(child, term, !opts.no_key_exit)? {
                    if !status.success() {
                        // A real SIGINT can reap the child before this loop
                        // observes the flag; report the signal, not a failure.
                        if term.interrupted() {
                            return Ok(());
                        }
                        anyhow::bail!("fastfetch exited with {status}");
                    }
                    if manifest.fps > 0.0 {
                        let cols = usize::from(term.size().0);
                        reprint_final_frame(dir, manifest, opts, fastfetch_anim, cols)?;
                    }
                }
                Ok(())
            }
            Backend::Compat { fastfetch } => {
                if manifest.fps == 0.0 {
                    let info = if opts.no_fetch {
                        Vec::new()
                    } else {
                        capture_info(fastfetch, &opts.passthrough)?
                    };
                    let index = compat::frame_at(0, manifest.fps, manifest.frame_count, opts.loops)
                        .unwrap_or(0);
                    if opts.pixels {
                        let blob = read_frame_bytes(dir, index)?;
                        term.compose_ready()?;
                        paint_pixels(&blob, &info, term)?;
                        return Ok(());
                    }
                    let art = read_frame(dir, index)?;
                    let lines = compose_inline(&art, &info, usize::from(term.size().0));
                    term.compose_ready()?;
                    write_lines(&lines)?;
                    return Ok(());
                }

                run_compat_animated(dir, manifest, opts, term, fastfetch)
            }
        }
    }
}

/// Animated compat playback: composite one cached frame per tick.
fn run_compat_animated(
    dir: &Path,
    manifest: &Manifest,
    opts: &RunOpts,
    term: &mut Terminal,
    fastfetch: &Path,
) -> anyhow::Result<()> {
    let start = Instant::now();
    // A frame budget in nanoseconds, never below 1 ms, so a very high fps
    // cannot turn this into a busy loop.
    let frame_ns = (1_000_000_000.0 / f64::from(manifest.fps)) as u64;
    let budget = Duration::from_nanos(frame_ns.max(1_000_000));

    let mut info: Vec<String> = Vec::new();
    let mut last_refresh: Option<Instant> = None;

    loop {
        let iteration_start = Instant::now();

        let quit = if opts.no_key_exit {
            term.should_quit_ctrl_c_only()?
        } else {
            term.should_quit()?
        };
        if quit {
            return Ok(());
        }

        let elapsed_ms = start.elapsed().as_millis() as u64;
        let Some(index) =
            compat::frame_at(elapsed_ms, manifest.fps, manifest.frame_count, opts.loops)
        else {
            return Ok(());
        };

        if opts.no_fetch {
            info.clear();
        } else {
            let refresh = match last_refresh {
                None => true,
                Some(last) => {
                    iteration_start.duration_since(last)
                        >= Duration::from_millis(opts.info_interval_ms)
                }
            };
            if refresh {
                info = capture_info(fastfetch, &opts.passthrough)?;
                last_refresh = Some(iteration_start);
            }
        }

        if opts.pixels {
            let blob = read_frame_bytes(dir, index)?;
            term.compose_ready()?;
            paint_pixels(&blob, &info, term)?;
        } else {
            let art = read_frame(dir, index)?;
            let lines = compose_inline(&art, &info, usize::from(term.size().0));
            term.compose_ready()?;
            write_lines(&lines)?;
        }

        // Sleep only the remainder of this iteration's budget: the frame index
        // comes from absolute elapsed time, so overruns drop frames instead of
        // drifting the whole animation.
        let spent = iteration_start.elapsed();
        if spent < budget {
            std::thread::sleep(budget - spent);
        }
    }
}

/// Play a render once in place at the cursor, leaving the last frame on screen.
///
/// This is the default for animated inputs. Unlike full-screen playback it
/// never homes or clears the screen: the block is redrawn by moving the cursor
/// back over the lines already written, so the art and info stay ordinary
/// output and the shell prompt appears directly below them.
pub fn play_inline(
    dir: &Path,
    manifest: &Manifest,
    opts: &RunOpts,
    info: &[String],
    term: &mut Terminal,
) -> anyhow::Result<()> {
    if manifest.frame_count == 0 {
        return Ok(());
    }
    let cols = usize::from(term.size().0);

    // A still has nothing to animate; paint it once where the cursor is.
    if manifest.fps <= 0.0 {
        if opts.pixels {
            let blob = read_frame_bytes(dir, 0)?;
            let cols16 = u16::try_from(cols).unwrap_or(u16::MAX);
            paint_pixels_inline(&blob, info, cols16, 0)?;
            return Ok(());
        }
        let art = read_frame(dir, 0)?;
        let lines = compose_inline(&art, info, cols);
        paint_inline(&lines, 0)?;
        finish_inline(!lines.is_empty())?;
        return Ok(());
    }

    let start = Instant::now();
    // A frame budget in nanoseconds, never below 1 ms, so a very high fps
    // cannot turn this into a busy loop.
    let frame_ns = (1_000_000_000.0 / f64::from(manifest.fps)) as u64;
    let budget = Duration::from_nanos(frame_ns.max(1_000_000));
    let mut drawn = 0usize;

    loop {
        let iteration_start = Instant::now();

        let quit = if opts.no_key_exit {
            term.should_quit_ctrl_c_only()?
        } else {
            term.should_quit()?
        };
        if quit {
            break;
        }

        let elapsed_ms = start.elapsed().as_millis() as u64;
        let Some(index) =
            compat::frame_at(elapsed_ms, manifest.fps, manifest.frame_count, opts.loops)
        else {
            break;
        };

        if opts.pixels {
            let blob = read_frame_bytes(dir, index)?;
            let cols16 = u16::try_from(cols).unwrap_or(u16::MAX);
            drawn = paint_pixels_inline(&blob, info, cols16, drawn)?;
        } else {
            let art = read_frame(dir, index)?;
            let lines = compose_inline(&art, info, cols);
            paint_inline(&lines, drawn)?;
            drawn = lines.len();
        }

        let spent = iteration_start.elapsed();
        if spent < budget {
            std::thread::sleep(budget - spent);
        }
    }

    if !opts.pixels {
        finish_inline(drawn > 0)?;
    }
    Ok(())
}

/// Compose one frame beside the info and clip it to the terminal width.
///
/// Clipping keeps every logical line on one terminal row: a wrapped line would
/// make the block taller than `lines.len()` and break the cursor-up repaint.
/// The clip stops one column short of the edge for the same reason: a line
/// exactly as wide as the terminal leaves the cursor in autowrap-pending
/// state, and the CRLF written after it wraps onto an extra blank row in
/// terminals such as Ghostty.
fn compose_inline(art: &[String], info: &[String], cols: usize) -> Vec<String> {
    let limit = cols.saturating_sub(1).max(1);
    let mut lines = compat::compose(art, info, 2);
    for line in &mut lines {
        *line = crate::ansi::clip_visible(line, limit);
    }
    lines
}

/// Repaint a composed block over the one already on screen.
///
/// `drawn` is the number of lines the previous paint wrote. The cursor rests on
/// the block's last row (the last line is written without a newline), so moving
/// up `drawn - 1` lands on its first row; `ESC[J` then erases any rows the new
/// frame no longer fills. Keeping the cursor on the block, rather than below it,
/// also survives the scroll that happens when the block reaches the bottom row.
fn paint_inline(lines: &[String], drawn: usize) -> anyhow::Result<()> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if drawn > 1 {
        write!(out, "\x1b[{}A\r\x1b[J", drawn - 1)?;
    } else if drawn == 1 {
        out.write_all(b"\r\x1b[J")?;
    }
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.write_all(b"\r\n")?;
        }
        out.write_all(line.as_bytes())?;
    }
    out.flush()?;
    Ok(())
}

/// Leave the cursor on a fresh line below the block so the prompt follows it.
fn finish_inline(drawn: bool) -> anyhow::Result<()> {
    if drawn {
        let mut out = std::io::stdout().lock();
        out.write_all(b"\r\n")?;
        out.flush()?;
    }
    Ok(())
}

/// Read one cached frame, dropping exactly one trailing newline.
fn read_frame(dir: &Path, index: u32) -> anyhow::Result<Vec<String>> {
    let path = crate::frames::frame_path(dir, index);
    let bytes = std::fs::read(&path)
        .with_context(|| format!("failed to read cached frame {}", path.display()))?;
    Ok(crate::frames::split_lines(&String::from_utf8_lossy(&bytes)))
}

/// Raw frame bytes for pixels mode: one kitty-graphics blob, never split
/// or composed — splitting/clipping would corrupt the escape sequence.
fn read_frame_bytes(dir: &Path, index: u32) -> anyhow::Result<Vec<u8>> {
    let path = crate::frames::frame_path(dir, index);
    std::fs::read(&path).with_context(|| format!("failed to read cached frame {}", path.display()))
}

/// Write one pixels blob verbatim, guaranteeing the trailing newline the
/// info-below placement relies on (spike-verified cursor behaviour).
fn write_blob(blob: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    out.write_all(blob)?;
    if !blob.ends_with(b"\n") {
        out.write_all(b"\n")?;
    }
    out.flush()?;
    Ok(())
}

/// Cell width declared in a kitty blob's header (`c=`), if present.
pub(crate) fn kitty_cols(blob: &[u8]) -> Option<u16> {
    kitty_cell_dim(blob, b",c=")
}

/// Cell rows declared in a kitty blob's header (`r=`), if present.
pub(crate) fn kitty_rows(blob: &[u8]) -> Option<u16> {
    kitty_cell_dim(blob, b",r=")
}

fn kitty_cell_dim(blob: &[u8], tag: &[u8]) -> Option<u16> {
    let at = blob.windows(tag.len()).position(|w| w == tag)? + tag.len();
    let mut value: u32 = 0;
    let mut digits = 0;
    for &byte in &blob[at..] {
        if !byte.is_ascii_digit() {
            break;
        }
        value = value * 10 + u32::from(byte - b'0');
        digits += 1;
    }
    (digits > 0).then(|| u16::try_from(value).ok())?
}

/// Rows a pixels frame + info occupy: beside → max(image, info);
/// below → image + info. Image dims come from the blob header.
pub(crate) fn pixels_block_height(blob: &[u8], info: &[String], term_cols: u16) -> usize {
    let img_rows = usize::from(kitty_rows(blob).unwrap_or(1));
    let img_cols = u32::from(kitty_cols(blob).unwrap_or(0));
    if beside_fits(img_cols, u32::from(term_cols)) {
        img_rows.max(info.len())
    } else {
        img_rows + info.len()
    }
}

/// Positioned, width-clipped info rows for beside-image placement, or
/// `None` when the image leaves no room (`cols + gap + min-info` must
/// fit the terminal). Clipping to the remaining columns guarantees a
/// long fastfetch line can never wrap back over the image.
pub(crate) fn beside_fits(cols: u32, term_cols: u32) -> bool {
    const INFO_GAP: u32 = 2;
    const MIN_INFO: u32 = 8;
    cols > 0 && cols + INFO_GAP + MIN_INFO <= term_cols
}

pub(crate) fn beside_rows(
    info: &[String],
    cols: u32,
    term_cols: u32,
    row_start: u16,
) -> Option<Vec<String>> {
    if !beside_fits(cols, term_cols) {
        return None;
    }
    let col = cols + 2 + 1; // 1-based cursor column (gap = 2)
    let remaining = (term_cols + 1 - col) as usize;
    Some(
        info.iter()
            .enumerate()
            .map(|(index, line)| {
                format!(
                    "\x1b[{};{col}H{}\x1b[K",
                    u32::from(row_start) + index as u32,
                    crate::ansi::clip_visible(line, remaining)
                )
            })
            .collect(),
    )
}

/// Paint one pixels blob plus the info column.
///
/// Beside the image (absolute cursor positioning) when it fits —
/// `cols + gap + min-info ≤ term cols` — else below it. The blob's
/// trailing newline leaves the cursor below the image, which the
/// below path uses directly; the beside path repositions per line.
fn paint_pixels(blob: &[u8], info: &[String], term: &mut Terminal) -> anyhow::Result<()> {
    write_blob(blob)?;
    if info.is_empty() {
        return Ok(());
    }
    let cols = u32::from(kitty_cols(blob).unwrap_or(0));
    match beside_rows(info, cols, u32::from(term.size().0), 1) {
        Some(rows) => {
            use std::io::Write;
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            for row in &rows {
                out.write_all(row.as_bytes())?;
            }
            out.flush()?;
            Ok(())
        }
        None => write_lines(info),
    }
}

/// Paint one pixels frame inline (the play-once fallback), repainting over
/// the previous block. Ends with the cursor *below* the block at column 1,
/// so the next repaint moves up `prev_height` rows and the prompt follows
/// on a fresh line. Returns the block height painted.
fn paint_pixels_inline(
    blob: &[u8],
    info: &[String],
    term_cols_u16: u16,
    prev_height: usize,
) -> anyhow::Result<usize> {
    use std::io::Write;
    let height = pixels_block_height(blob, info, term_cols_u16);
    let img_rows = kitty_rows(blob).map(usize::from).unwrap_or(1);
    let img_cols = u32::from(kitty_cols(blob).unwrap_or(0));
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if prev_height > 0 {
        write!(out, "\x1b[{prev_height}A\r\x1b[J")?;
    }
    out.write_all(blob)?;
    if !blob.ends_with(b"\n") {
        out.write_all(b"\n")?;
    }
    // Cursor is now below the image: row offset img_rows from the block top.
    if !info.is_empty() && beside_fits(img_cols, u32::from(term_cols_u16)) {
        let col = img_cols + 3; // gap 2, 1-based
        let remaining = (u32::from(term_cols_u16) + 1 - col) as usize;
        let mut cur = img_rows as i64;
        for (index, line) in info.iter().enumerate() {
            let target = index as i64;
            let delta = cur - target;
            if delta > 0 {
                write!(out, "\x1b[{delta}A")?;
            } else if delta < 0 {
                write!(out, "\x1b[{}B", -delta)?;
            }
            write!(
                out,
                "\r\x1b[{col}G{}\x1b[K",
                crate::ansi::clip_visible(line, remaining)
            )?;
            cur = target;
        }
        let delta = cur - height as i64;
        if delta > 0 {
            write!(out, "\x1b[{delta}A")?;
        } else if delta < 0 {
            write!(out, "\x1b[{}B", -delta)?;
        }
        out.write_all(b"\r")?;
    } else {
        for line in info {
            out.write_all(line.as_bytes())?;
            out.write_all(b"\r\n")?;
        }
    }
    out.flush()?;
    Ok(height)
}

/// Reprint the last frame after a clean native exit.
///
/// fastfetch's `--dynamic-interval` loop runs in the alternate screen, so its
/// exit erases the animation. Drawing the final frame again in the normal
/// screen leaves the user with the fetch they asked for. This deliberately does
/// not call [`Terminal::compose_ready`]: the alternate screen is already gone
/// and homing/clearing would wipe whatever the terminal restored.
fn reprint_final_frame(
    dir: &Path,
    manifest: &Manifest,
    opts: &RunOpts,
    fastfetch_anim: &Path,
    cols: usize,
) -> anyhow::Result<()> {
    let mut lines = build_final_lines(dir, manifest, opts, fastfetch_anim)?;
    // Same wrap guard as `compose_inline`: a line reaching the edge wraps
    // onto a blank row when `write_lines` follows it with CRLF.
    let limit = cols.saturating_sub(1).max(1);
    for line in &mut lines {
        *line = crate::ansi::clip_visible(line, limit);
    }
    write_lines(&lines)
}

/// Compose the last frame beside info, without touching the screen state.
///
/// Split from [`reprint_final_frame`] so the selection and composition can be
/// tested without writing to stdout.
fn build_final_lines(
    dir: &Path,
    manifest: &Manifest,
    opts: &RunOpts,
    fastfetch_anim: &Path,
) -> anyhow::Result<Vec<String>> {
    let Some(index) = final_frame_index(manifest.frame_count) else {
        return Ok(Vec::new());
    };
    let art = read_frame(dir, index)?;
    // Native is never selected with `--no-fetch` by the CLI, but keep this
    // total for a direct caller.
    let info = if opts.no_fetch {
        Vec::new()
    } else {
        capture_info(fastfetch_anim, &opts.passthrough)?
    };
    Ok(compose_final(&art, &info))
}

/// Compose one art frame beside info with the standard gap.
fn compose_final(art: &[String], info: &[String]) -> Vec<String> {
    compat::compose(art, info, 2)
}

/// 0-based index of the last cached frame, or `None` for an empty render.
fn final_frame_index(frame_count: u32) -> Option<u32> {
    frame_count.checked_sub(1)
}

/// Capture one stock-fastfetch info column.
///
/// Failures are errors: silently showing an empty column would hide a broken
/// `fastfetch` install.
pub(crate) fn capture_info(
    fastfetch: &Path,
    passthrough: &[String],
) -> anyhow::Result<Vec<String>> {
    let output = compat::info_command(fastfetch, compat::color_enabled(), passthrough)
        .output()
        .with_context(|| format!("failed to run {}", fastfetch.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "{} -l none failed: {}",
            fastfetch.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(crate::frames::split_lines(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// Write composed lines with an explicit carriage return per row.
///
/// Raw mode clears `OPOST`, so a bare `\n` does not return the carriage; the
/// `\r` keeps each row starting at column zero.
fn write_lines(lines: &[String]) -> anyhow::Result<()> {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in lines {
        out.write_all(line.as_bytes())?;
        out.write_all(b"\r\n")?;
    }
    out.flush()?;
    Ok(())
}

/// Choose a backend from `choice`, `$ASCIIFETCH_FASTFETCH`, and PATH probes.
///
/// `env` is used only when it names an existing file (a directory must not
/// masquerade as a binary). `Auto` then prefers `fastfetch-anim` on PATH, then
/// `fastfetch` on PATH only when its `--list-features` advertises `ascii-anim`;
/// otherwise it falls back to the compat compositor. An explicit `Native`
/// choice trusts the caller and skips the feature probe.
pub fn resolve(
    choice: BackendChoice,
    env: Option<&str>,
    which: impl Fn(&str) -> Option<PathBuf>,
    features: impl Fn(&Path) -> bool,
) -> Backend {
    // Only a real file may override discovery; a directory must not masquerade
    // as a binary. Probed lazily so an explicit Compat choice does nothing but
    // look up `fastfetch`.
    let existing_env = || {
        env.filter(|value| Path::new(*value).is_file())
            .map(PathBuf::from)
    };

    match choice {
        BackendChoice::Compat => Backend::Compat {
            fastfetch: existing_env()
                .or_else(|| which("fastfetch"))
                .unwrap_or_else(|| PathBuf::from("fastfetch")),
        },
        BackendChoice::Native => {
            let fastfetch_anim = existing_env()
                .or_else(|| which("fastfetch-anim"))
                .or_else(|| which("fastfetch"))
                .unwrap_or_else(|| PathBuf::from("fastfetch"));
            Backend::Native { fastfetch_anim }
        }
        BackendChoice::Auto => {
            if let Some(path) = existing_env() {
                return Backend::Native {
                    fastfetch_anim: path,
                };
            }
            if let Some(anim) = which("fastfetch-anim") {
                return Backend::Native {
                    fastfetch_anim: anim,
                };
            }
            match which("fastfetch") {
                Some(ff) if features(&ff) => Backend::Native { fastfetch_anim: ff },
                Some(ff) => Backend::Compat { fastfetch: ff },
                None => Backend::Compat {
                    fastfetch: PathBuf::from("fastfetch"),
                },
            }
        }
    }
}

/// Poll a child until it exits or the user quits, reaping it on every path.
///
/// `quit_on_key` selects whether any key quits (`term.should_quit`) or only a
/// real signal does (`term.interrupted`).
///
/// Returns `None` when the child was killed because the user quit; `Some(status)`
/// when it exited on its own. A failure from the terminal is not allowed to leak
/// a zombie: the child is killed and waited for before the error is returned.
pub fn supervise(
    mut child: Child,
    term: &mut Terminal,
    accept_any_key: bool,
) -> anyhow::Result<Option<ExitStatus>> {
    loop {
        let quit = if accept_any_key {
            term.should_quit()
        } else {
            term.should_quit_ctrl_c_only()
        };
        let quit = match quit {
            Ok(quit) => quit,
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err);
            }
        };
        if quit {
            let _ = child.kill();
            child.wait().context("failed to wait for fastfetch")?;
            return Ok(None);
        }

        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) => std::thread::sleep(Duration::from_millis(16)),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err).context("failed to poll fastfetch");
            }
        }
    }
}

/// Locate `name` under `path`, requiring a regular file with an execute bit.
///
/// A non-executable file is not a usable binary, so it must not shadow a
/// runnable one later in `$PATH`.
pub(crate) fn which_in(name: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

/// True when `candidate` is a regular file with at least one execute bit set.
fn is_executable(candidate: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    candidate
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Locate `name` in `$PATH`.
///
/// A hit must be a regular file with an execute bit set.
pub(crate) fn which(name: &str) -> Option<PathBuf> {
    which_in(name, &std::env::var_os("PATH")?)
}

/// True when `<bin> --list-features` prints a line whose trimmed content equals
/// `ascii-anim`.
pub(crate) fn probe_features(bin: &Path) -> bool {
    match Command::new(bin).arg("--list-features").output() {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line.trim() == "ascii-anim"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::native;
    use super::*;
    use crate::manifest::Manifest;
    use crate::term::{FakeKeys, Key};
    use std::path::Path;

    #[test]
    fn kitty_cols_parses_the_header_cell_count() {
        assert_eq!(
            kitty_cols(b"\x1b_Ga=T,f=100,s=400,v=480,c=40,r=24,q=2;m=0;AAAA\x1b\\\n"),
            Some(40)
        );
        assert_eq!(kitty_cols(b"no image here"), None);
        assert_eq!(kitty_cols(b"\x1b_Ga=T,f=100,s=400"), None);
    }

    #[test]
    fn beside_rows_position_and_clip_info_lines() {
        let info = vec!["short".to_string(), "x".repeat(100), "ok".to_string()];
        let rows = beside_rows(&info, 40, 80, 1).expect("fits beside");
        assert_eq!(rows.len(), 3);
        assert!(rows[0].starts_with("\x1b[1;43Hshort"), "{rows:?}");
        // Long line clipped to the remaining 38 columns (cols 43..=80),
        // so it can never wrap back over the image.
        assert_eq!(crate::ansi::visible_width(&rows[1]), 38, "{rows:?}");
        assert!(rows[2].starts_with("\x1b[3;43Hok"), "{rows:?}");
        // Too wide: image 76 + gap 2 + min-info 8 > 80 → below fallback.
        assert!(beside_rows(&info, 76, 80, 1).is_none());
        assert!(beside_rows(&info, 0, 80, 1).is_none());
        // Offset blocks (pinned) start at their own top row.
        let pinned = beside_rows(&info, 40, 80, 15).expect("fits beside");
        assert!(pinned[0].starts_with("\x1b[15;43Hshort"), "{pinned:?}");
        assert!(pinned[2].starts_with("\x1b[17;43Hok"), "{pinned:?}");
    }

    #[test]
    fn kitty_rows_and_block_height_follow_the_header() {
        let blob = b"\x1b_Ga=T,f=100,i=1,p=1,s=400,v=480,c=40,r=24,q=2,m=0;AAAA\x1b\\\n";
        assert_eq!(kitty_rows(blob), Some(24));
        assert_eq!(kitty_rows(b"garbage"), None);
        let info: Vec<String> = (0..5).map(|i| format!("info{i}")).collect();
        // Beside: block is as tall as the taller of image/info.
        assert_eq!(pixels_block_height(blob, &info, 80), 24);
        // Below (image too wide): image rows + info rows.
        let wide = b"\x1b_Ga=T,f=100,i=1,p=1,s=760,v=480,c=76,r=24,q=2,m=0;AAAA\x1b\\\n";
        assert_eq!(pixels_block_height(wide, &info, 80), 29);
        assert_eq!(pixels_block_height(wide, &[], 80), 24);
    }

    #[test]
    fn inline_lines_never_wrap_past_the_terminal() {
        let art = vec!["AAAA".to_string()];
        let info = vec!["B".repeat(40)];
        let lines = compose_inline(&art, &info, 12);
        assert_eq!(lines.len(), 1);
        // One column short of the edge: a line exactly as wide as the
        // terminal sits in autowrap-pending state, and the CRLF that
        // follows it wraps it onto an extra blank row (Ghostty), which
        // would break the cursor-up repaint accounting.
        assert!(crate::ansi::visible_width(&lines[0]) <= 11);
        // The art survives; the info is what gets clipped.
        assert!(lines[0].starts_with("AAAA"));

        // Art exactly filling the width gets the same one-column margin.
        let art = vec!["A".repeat(12)];
        let lines = compose_inline(&art, &[], 12);
        assert!(crate::ansi::visible_width(&lines[0]) <= 11);
    }

    fn manifest(fps: f32, frame_count: u32) -> Manifest {
        Manifest {
            schema: 1,
            frame_count,
            fps,
            cols: 40,
            rows: 0,
            source: "x".into(),
            converter: "c".into(),
            ffmpeg: "f".into(),
            last_used_unix: 0,
        }
    }

    #[test]
    fn resolution_prefers_env_then_anim_then_feature_probe() {
        // The env override must point at a real file: a missing override must
        // never become a broken Native backend (asserted by the last case).
        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join("ff");
        std::fs::write(&env, b"").unwrap();
        let want = env.clone();
        let b = resolve(
            BackendChoice::Auto,
            Some(env.to_str().unwrap()),
            |_| None,
            |_| false,
        );
        assert!(matches!(b, Backend::Native{fastfetch_anim} if fastfetch_anim == want));

        let b = resolve(
            BackendChoice::Auto,
            None,
            |n| (n == "fastfetch-anim").then(|| "/usr/bin/fastfetch-anim".into()),
            |_| false,
        );
        assert!(matches!(b, Backend::Native { .. }));

        let b = resolve(
            BackendChoice::Auto,
            None,
            |n| (n == "fastfetch").then(|| "/usr/bin/fastfetch".into()),
            |_| true,
        );
        assert!(matches!(b, Backend::Native { .. }));

        let b = resolve(
            BackendChoice::Auto,
            None,
            |n| (n == "fastfetch").then(|| "/usr/bin/fastfetch".into()),
            |_| false,
        );
        assert!(matches!(b, Backend::Compat { .. }));

        let b = resolve(BackendChoice::Compat, Some("/env/ff"), |_| None, |_| true);
        assert!(matches!(b, Backend::Compat { .. }));

        // A real override must also steer the compat compositor's info capture,
        // not just the native backend.
        let explicit = resolve(
            BackendChoice::Compat,
            Some(env.to_str().unwrap()),
            |_| None,
            |_| false,
        );
        assert!(matches!(b, Backend::Compat { .. }));
        assert!(matches!(explicit, Backend::Compat { fastfetch } if fastfetch == want));

        // An explicit env override that does not exist must not become a broken Native.
        let b = resolve(
            BackendChoice::Auto,
            Some("/missing/ff"),
            |n| (n == "fastfetch").then(|| "/usr/bin/fastfetch".into()),
            |_| false,
        );
        assert!(matches!(b, Backend::Compat { .. }));
    }

    #[test]
    fn native_args_pass_the_effective_rate() {
        let m = Manifest {
            schema: 1,
            frame_count: 30,
            fps: 20.0,
            cols: 40,
            rows: 20,
            source: "x".into(),
            converter: "1.13.1".into(),
            ffmpeg: "8".into(),
            last_used_unix: 0,
        };
        let a = native::args(
            Path::new("/cache/k"),
            &m,
            1000,
            0,
            &["--pipe".into(), "false".into()],
        );
        let s = a.join(" ");
        assert!(s.contains("--logo-ascii-anim /cache/k"));
        assert!(s.contains("--logo-ascii-anim-fps 20"));
        assert!(s.contains("--dynamic-interval 50"));
        assert!(s.contains("--logo-ascii-anim-info-interval 1000"));
        assert!(s.ends_with("--pipe false"));
    }

    #[test]
    fn native_args_pin_the_exact_vector() {
        let m = Manifest {
            schema: 1,
            frame_count: 30,
            fps: 20.0,
            cols: 40,
            rows: 20,
            source: "x".into(),
            converter: "1.13.1".into(),
            ffmpeg: "8".into(),
            last_used_unix: 0,
        };
        let a = native::args(
            Path::new("/cache/k"),
            &m,
            1000,
            0,
            &["--pipe".into(), "false".into()],
        );
        assert_eq!(
            a,
            [
                "--logo-ascii-anim",
                "/cache/k",
                "--logo-ascii-anim-fps",
                "20",
                "--dynamic-interval",
                "50",
                "--logo-ascii-anim-info-interval",
                "1000",
                "--pipe",
                "false",
            ]
        );
    }

    #[test]
    fn native_args_include_finite_loops_only_when_set() {
        let m = manifest(10.0, 3);
        let s = native::args(Path::new("/k"), &m, 1000, 2, &[]).join(" ");
        assert!(s.contains("--logo-ascii-anim-loop 2"));
        let s = native::args(Path::new("/k"), &m, 1000, 0, &[]).join(" ");
        assert!(!s.contains("--logo-ascii-anim-loop"));
    }

    #[test]
    fn native_args_for_a_still_emit_no_timer() {
        let m = manifest(0.0, 1);
        let a = native::args(Path::new("/k"), &m, 1000, 1, &[]);
        let s = a.join(" ");
        // A still has nothing to tick: without --dynamic-interval fastfetch
        // prints the single frame once and exits, and loops are meaningless.
        assert!(!s.contains("--dynamic-interval"));
        assert!(!s.contains("--logo-ascii-anim-loop"));
        // The zero rate is still explicit: fastfetch's parser defaults to 24
        // fps, so passing 0 makes the manifest's still semantics unambiguous.
        assert!(s.contains("--logo-ascii-anim-fps 0"));
    }

    #[test]
    fn resolution_prefers_anim_over_features_and_survives_a_missing_env() {
        // Anim wins even when fastfetch advertises ascii-anim; the probe is not
        // consulted at all.
        let probed = std::cell::Cell::new(false);
        let b = resolve(
            BackendChoice::Auto,
            None,
            |n| match n {
                "fastfetch-anim" => Some("/usr/bin/fastfetch-anim".into()),
                "fastfetch" => Some("/usr/bin/fastfetch".into()),
                _ => None,
            },
            |_| {
                probed.set(true);
                true
            },
        );
        assert!(
            matches!(b, Backend::Native{fastfetch_anim} if fastfetch_anim == Path::new("/usr/bin/fastfetch-anim"))
        );
        assert!(!probed.get(), "anim must not trigger the feature probe");

        // A missing env override falls through to anim, not to the compat path.
        let b = resolve(
            BackendChoice::Auto,
            Some("/missing/ff"),
            |n| (n == "fastfetch-anim").then(|| "/usr/bin/fastfetch-anim".into()),
            |_| false,
        );
        assert!(
            matches!(b, Backend::Native{fastfetch_anim} if fastfetch_anim == Path::new("/usr/bin/fastfetch-anim"))
        );
    }

    #[test]
    fn supervise_reports_a_natural_success() {
        let child = Command::new("true").spawn().unwrap();
        let mut term = Terminal::with_source(Box::new(FakeKeys::new(vec![])));
        let status = supervise(child, &mut term, true)
            .unwrap()
            .expect("natural exit");
        assert!(status.success());
    }

    #[test]
    fn supervise_reports_a_natural_failure() {
        let child = Command::new("false").spawn().unwrap();
        let mut term = Terminal::with_source(Box::new(FakeKeys::new(vec![])));
        let status = supervise(child, &mut term, true)
            .unwrap()
            .expect("natural exit");
        assert!(!status.success());
    }

    #[test]
    fn supervise_returns_none_on_key_quit() {
        let child = Command::new("sleep").arg("5").spawn().unwrap();
        let mut term = Terminal::with_source(Box::new(FakeKeys::new(vec![Some(Key::Char('q'))])));
        let start = Instant::now();
        let status = supervise(child, &mut term, true).unwrap();
        assert!(status.is_none());
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "quit must not wait for the child"
        );
    }

    #[test]
    fn supervise_returns_none_on_signal_quit() {
        let child = Command::new("sleep").arg("5").spawn().unwrap();
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let mut term = Terminal::with_source_and_flag(Box::new(FakeKeys::new(vec![])), flag);
        let status = supervise(child, &mut term, false).unwrap();
        assert!(status.is_none());
    }

    #[test]
    fn which_in_requires_an_executable_bit() {
        use std::os::unix::fs::PermissionsExt;

        let plain_dir = tempfile::tempdir().unwrap();
        let exec_dir = tempfile::tempdir().unwrap();
        let plain = plain_dir.path().join("fastfetch-anim");
        let exec = exec_dir.path().join("fastfetch-anim");
        std::fs::write(&plain, b"").unwrap();
        std::fs::write(&exec, b"").unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(&exec, std::fs::Permissions::from_mode(0o755)).unwrap();

        let path = std::env::join_paths([plain_dir.path(), exec_dir.path()]).unwrap();
        let found = which_in("fastfetch-anim", &path).expect("executable found");
        assert_eq!(
            found, exec,
            "a non-executable file must not shadow an executable one"
        );

        assert!(which_in("missing-anim", &path).is_none());
    }

    #[test]
    fn reprint_writes_the_final_frame_without_clearing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("frames")).unwrap();
        std::fs::write(dir.path().join("frames/000001.ansi"), b"FIRST-FRAME\n").unwrap();
        std::fs::write(dir.path().join("frames/000002.ansi"), b"SECOND-FRAME\n").unwrap();

        let opts = RunOpts {
            info_interval_ms: 1000,
            passthrough: Vec::new(),
            no_fetch: true,
            no_key_exit: false,
            loops: 0,
            pixels: false,
        };
        let m = manifest(20.0, 2);
        let lines = build_final_lines(dir.path(), &m, &opts, Path::new("/nonexistent")).unwrap();
        let joined = lines.join("\n");
        assert!(
            joined.contains("SECOND-FRAME"),
            "must reprint the last frame"
        );
        assert!(
            !joined.contains("FIRST-FRAME"),
            "must not reprint an earlier frame"
        );
        // The alternate screen is already gone: homing or clearing would erase
        // whatever the terminal restored.
        assert!(!joined.contains("\x1b[H"));
        assert!(!joined.contains("\x1b[J"));
        assert_eq!(lines.len(), 1);

        // Fixed info text still lands beside the art, with no screen control.
        let composed =
            compose_final(&["SECOND-FRAME".to_string()], &["INFO-LINE".to_string()]).join("\n");
        assert!(composed.contains("SECOND-FRAME"));
        assert!(composed.contains("INFO-LINE"));
        assert!(!composed.contains("\x1b[H"));
        assert!(!composed.contains("\x1b[J"));

        assert_eq!(final_frame_index(0), None);
        assert_eq!(final_frame_index(1), Some(0));
        assert_eq!(final_frame_index(2), Some(1));
    }

    #[test]
    fn resolve_native_choice_uses_env_without_probing() {
        let dir = tempfile::tempdir().unwrap();

        let env = dir.path().join("ff");
        std::fs::write(&env, b"").unwrap();
        let probed = std::cell::Cell::new(false);
        let b = resolve(
            BackendChoice::Native,
            Some(env.to_str().unwrap()),
            |_| None,
            |_| {
                probed.set(true);
                false
            },
        );
        assert!(matches!(b, Backend::Native{fastfetch_anim} if fastfetch_anim == env));
        assert!(!probed.get(), "Native choice must not probe features");
    }
}
