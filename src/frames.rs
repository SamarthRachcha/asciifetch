//! Frame preparation shared by full playback and the live strip.

use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::cache;
use crate::cli;
use crate::manifest::Manifest;
use crate::probe::MediaInfo;
use crate::render::{self, RenderOptions};

/// A render that is ready to play.
pub struct Prepared {
    #[allow(dead_code)] // read by the strip parent from Task 9; drop this attribute then.
    pub key: String,
    pub dir: PathBuf,
    pub manifest: Manifest,
    /// Keeps a `--no-cache` staging directory alive for the whole run.
    _staging: Option<tempfile::TempDir>,
}

/// The single place the art-mode precedence lives: colour only applies when no
/// other mode is set, and the custom map is cloned, not moved.
pub fn render_options(
    args: &cli::Args,
    cols: u16,
    rows: Option<u16>,
    height_cap: Option<u16>,
    fps: f32,
) -> RenderOptions {
    RenderOptions {
        cols,
        rows,
        height_cap,
        fps,
        color: args.color || (args.map.is_none() && !args.grayscale && !args.braille),
        grayscale: args.grayscale,
        braille: args.braille,
        map: args.map.clone(),
    }
}

/// Look up or render `input`, protecting `extra_protected` keys (renders live
/// painters are using) from the cache sweep.
pub fn prepare(
    input: &Path,
    media: &MediaInfo,
    opts: &RenderOptions,
    no_cache: bool,
    cache_max: u64,
    extra_protected: &[String],
) -> anyhow::Result<Prepared> {
    // The cache key must change when either renderer tool changes, or an
    // upgrade would keep serving frames made by the old version.
    let (converter, ffmpeg) = render::tool_versions()?;
    let fingerprint = format!(
        "{};converter={converter};ffmpeg={ffmpeg}",
        opts.fingerprint()
    );
    let key = cache::key(input, &fingerprint)?;

    if no_cache {
        let tmp = tempfile::tempdir().context("failed to create a temporary render directory")?;
        let manifest = render::render_into(input, media, opts, tmp.path())?;
        let dir = tmp.path().to_path_buf();
        return Ok(Prepared {
            key,
            dir,
            manifest,
            _staging: Some(tmp),
        });
    }

    let mut protected: Vec<&str> = extra_protected.iter().map(String::as_str).collect();
    protected.push(&key);
    cache::sweep(cache_max, &protected)?;

    let (dir, manifest) = if let Some(manifest) = cache::lookup(&key)? {
        cache::touch(&key)?;
        (cache::entry_dir(&key), manifest)
    } else {
        let tmp = tempfile::tempdir().context("failed to create a temporary render directory")?;
        let manifest = render::render_into(input, media, opts, tmp.path())?;
        cache::commit(&key, tmp.path(), &manifest)?;
        (cache::entry_dir(&key), manifest)
    };
    Ok(Prepared {
        key,
        dir,
        manifest,
        _staging: None,
    })
}

/// Split on `\n` and drop exactly one trailing empty line.
///
/// This mirrors trimming one final newline: intentional blank lines inside the
/// art survive, while the terminator from the converter/fastfetch does not add
/// a phantom row. Empty input yields no lines.
pub fn split_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// The `.ansi` file for zero-based `index` inside a render directory.
pub fn frame_path(dir: &Path, index: u32) -> PathBuf {
    dir.join("frames").join(format!("{:06}.ansi", index + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn args_with(extra: &[&str]) -> crate::cli::Args {
        let mut argv = vec!["asciifetch", "x"];
        argv.extend(extra);
        crate::cli::Args::parse_from(argv)
    }

    #[test]
    fn split_lines_drops_exactly_one_terminator() {
        assert_eq!(split_lines("a\nb\n"), vec!["a", "b"]);
        assert_eq!(split_lines("a\n\n"), vec!["a", ""]);
        assert!(split_lines("").is_empty());
    }

    #[test]
    fn frame_paths_are_one_based_and_zero_padded() {
        assert_eq!(
            frame_path(std::path::Path::new("/e"), 0),
            std::path::Path::new("/e/frames/000001.ansi")
        );
        assert_eq!(
            frame_path(std::path::Path::new("/e"), 11),
            std::path::Path::new("/e/frames/000012.ansi")
        );
    }

    #[test]
    fn render_options_is_the_single_place_for_mode_precedence() {
        let plain = render_options(&args_with(&[]), 40, None, None, 30.0);
        assert!(plain.color && !plain.grayscale && !plain.braille && plain.map.is_none());

        let gray = render_options(&args_with(&["-g"]), 40, None, None, 30.0);
        assert!(!gray.color && gray.grayscale);

        let mapped = render_options(&args_with(&["-m", " .#"]), 40, None, None, 30.0);
        assert!(!mapped.color && mapped.map.as_deref() == Some(" .#"));

        let sized = render_options(&args_with(&[]), 40, Some(10), Some(8), 12.0);
        assert_eq!(sized.rows, Some(10));
        assert_eq!(sized.height_cap, Some(8));
        assert_eq!(sized.fps, 12.0);
    }
}
