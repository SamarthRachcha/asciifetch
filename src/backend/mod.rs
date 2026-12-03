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
    pub no_fetch: bool,
    pub no_key_exit: bool,
    pub loops: u32,
}

impl Backend {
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
                supervise(child, term, !opts.no_key_exit)?;
                Ok(())
            }
            Backend::Compat { fastfetch } => {
                if manifest.fps == 0.0 {
                    let info = if opts.no_fetch {
                        Vec::new()
                    } else {
                        capture_info(fastfetch)?
                    };
                    let index = compat::frame_at(0, manifest.fps, manifest.frame_count, opts.loops)
                        .unwrap_or(0);
                    let art = read_frame(dir, index)?;
                    let lines = compat::compose(&art, &info, 2);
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
            term.interrupted()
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
                info = capture_info(fastfetch)?;
                last_refresh = Some(iteration_start);
            }
        }

        let art = read_frame(dir, index)?;
        let lines = compat::compose(&art, &info, 2);
        term.compose_ready()?;
        write_lines(&lines)?;

        // Sleep only the remainder of this iteration's budget: the frame index
        // comes from absolute elapsed time, so overruns drop frames instead of
        // drifting the whole animation.
        let spent = iteration_start.elapsed();
        if spent < budget {
            std::thread::sleep(budget - spent);
        }
    }
}

/// Read one cached frame, dropping exactly one trailing newline.
fn read_frame(dir: &Path, index: u32) -> anyhow::Result<Vec<String>> {
    let path = dir.join("frames").join(format!("{:06}.ansi", index + 1));
    let bytes = std::fs::read(&path)
        .with_context(|| format!("failed to read cached frame {}", path.display()))?;
    Ok(split_lines(&String::from_utf8_lossy(&bytes)))
}

/// Capture one stock-fastfetch info column.
///
/// Failures are errors: silently showing an empty column would hide a broken
/// `fastfetch` install.
fn capture_info(fastfetch: &Path) -> anyhow::Result<Vec<String>> {
    let output = compat::info_command(fastfetch, compat::color_enabled())
        .output()
        .with_context(|| format!("failed to run {}", fastfetch.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "{} -l none failed: {}",
            fastfetch.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(split_lines(&String::from_utf8_lossy(&output.stdout)))
}

/// Split on `\n` and drop exactly one trailing empty line.
///
/// This mirrors trimming one final newline: intentional blank lines inside the
/// art survive, while the terminator from the converter/fastfetch does not add
/// a phantom row. Empty input yields no lines.
fn split_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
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
            fastfetch: which("fastfetch").unwrap_or_else(|| PathBuf::from("fastfetch")),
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
/// real signal does (`term.interrupted`). A failure from the terminal is not
/// allowed to leak a zombie: the child is killed and waited for before the
/// error is returned.
pub fn supervise(
    mut child: Child,
    term: &mut Terminal,
    quit_on_key: bool,
) -> anyhow::Result<ExitStatus> {
    loop {
        let quit = if quit_on_key {
            term.should_quit()
        } else {
            Ok(term.interrupted())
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
            return child.wait().context("failed to wait for fastfetch");
        }

        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => std::thread::sleep(Duration::from_millis(16)),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err).context("failed to poll fastfetch");
            }
        }
    }
}

/// Locate `name` in `$PATH`.
///
/// Used by Task 9's CLI wiring. A hit must be a regular file; the spawn itself
/// still reports a non-executable file.
#[allow(dead_code)]
pub(crate) fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// True when `<bin> --list-features` prints a line exactly equal to `ascii-anim`.
///
/// Used by Task 9's CLI wiring.
#[allow(dead_code)]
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
    use std::path::Path;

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
