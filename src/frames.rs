//! Frame preparation shared by full playback and the live strip.

use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::cache;
use crate::chars::Ramp;
use crate::cli;
use crate::manifest::Manifest;
use crate::probe::MediaInfo;
use crate::render::{self, RenderOptions};
use crate::strip::registry;

/// A render that is ready to play.
pub struct Prepared {
    pub key: String,
    pub dir: PathBuf,
    pub manifest: Manifest,
    /// Keeps a `--no-cache` staging directory alive for the whole run.
    _staging: Option<tempfile::TempDir>,
}

/// Everything one render call needs besides the CLI arguments.
pub struct RenderRequest<'a> {
    pub media: &'a MediaInfo,
    pub cols: u16,
    pub rows: Option<u16>,
    pub height_cap: Option<u16>,
    pub fps: f32,
    pub ramp: Option<&'a Ramp>,
    pub renderer: &'a render::Renderer,
    pub max_rows: u16,
    pub cell_px_w: u16,
    pub cell_px_h: u16,
}

/// The single place the art-mode precedence lives: colour only applies when no
/// other mode is set, and the resolved ramp is cloned, not moved.
pub fn render_options(args: &cli::Args, req: RenderRequest<'_>) -> RenderOptions {
    RenderOptions {
        cols: req.cols,
        rows: req.rows,
        height_cap: req.height_cap,
        fps: req.fps,
        color: args.color || (req.ramp.is_none() && !args.grayscale && !args.braille),
        grayscale: args.grayscale,
        braille: args.braille,
        map: req.ramp.cloned(),
        src_w: req.media.width,
        src_h: req.media.height,
        renderer: req.renderer.clone(),
        max_rows: req.max_rows,
        cell_px_w: req.cell_px_w,
        cell_px_h: req.cell_px_h,
    }
}

/// Look up or render `input`. Live painters' cached renders and the key about
/// to be used are protected from the cache sweep, on every playback path.
pub fn prepare(
    input: &Path,
    media: &MediaInfo,
    opts: &RenderOptions,
    no_cache: bool,
    cache_max: u64,
) -> anyhow::Result<Prepared> {
    // The cache key must change when either renderer tool changes, or an
    // upgrade would keep serving frames made by the old version.
    let (converter, ffmpeg) = render::tool_versions(&opts.renderer)?;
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

    let active = registry::active_keys()?;
    let mut protected: Vec<&str> = active.iter().map(String::as_str).collect();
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
    use crate::chars::Ramp;
    use crate::probe::{MediaInfo, MediaKind};
    use clap::Parser;

    const CONVERTER: render::Renderer = render::Renderer::Converter;

    fn args_with(extra: &[&str]) -> crate::cli::Args {
        let mut argv = vec!["asciifetch", "x"];
        argv.extend(extra);
        crate::cli::Args::parse_from(argv)
    }

    fn media() -> MediaInfo {
        MediaInfo {
            kind: MediaKind::Animated,
            width: 64,
            height: 48,
            fps: 30.0,
            duration_ms: 300,
        }
    }

    fn request<'a>(media: &'a MediaInfo, ramp: Option<&'a Ramp>) -> RenderRequest<'a> {
        RenderRequest {
            media,
            cols: 40,
            rows: None,
            height_cap: None,
            fps: 30.0,
            ramp,
            renderer: &CONVERTER,
            max_rows: 24,
            cell_px_w: 10,
            cell_px_h: 15,
        }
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
    fn render_options_carries_the_resolved_ramp_and_source_dims() {
        let media = media();
        let kanji = Ramp::parse("　丶小木森").unwrap();
        let opts = render_options(&args_with(&[]), request(&media, Some(&kanji)));
        assert_eq!(opts.map.as_ref(), Some(&kanji));
        assert_eq!(opts.src_w, 64);
        assert_eq!(opts.src_h, 48);
        assert!(!opts.color);
    }

    #[test]
    fn render_options_is_the_single_place_for_mode_precedence() {
        let media = media();
        let plain = render_options(&args_with(&[]), request(&media, None));
        assert!(plain.color && !plain.grayscale && !plain.braille && plain.map.is_none());

        let gray = render_options(&args_with(&["-g"]), request(&media, None));
        assert!(!gray.color && gray.grayscale);

        let ramp = Ramp::parse(" .#").unwrap();
        let mapped = render_options(&args_with(&[]), request(&media, Some(&ramp)));
        assert!(!mapped.color && mapped.map.as_ref().map(|r| r.glyphs.as_str()) == Some(" .#"));

        let sized = render_options(
            &args_with(&[]),
            RenderRequest {
                media: &media,
                cols: 40,
                rows: Some(10),
                height_cap: Some(8),
                fps: 12.0,
                ramp: None,
                renderer: &CONVERTER,
                max_rows: 24,
                cell_px_w: 10,
                cell_px_h: 15,
            },
        );
        assert_eq!(sized.rows, Some(10));
        assert_eq!(sized.height_cap, Some(8));
        assert_eq!(sized.fps, 12.0);
    }
}
