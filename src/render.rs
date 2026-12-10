//! Render a media file into ANSI frames using ffmpeg and `ascii-image-converter`.
//!
//! ffmpeg decodes the input, resamples it to the requested frame rate, and
//! writes PNG intermediates scaled to [`PIXELS_PER_CELL`] pixels per character
//! cell. Each PNG is then converted by `ascii-image-converter` and saved as
//! `frames/%06d.ansi`; the intermediates never survive a successful render.

use crate::cache;
use crate::chars::Ramp;
use crate::manifest::Manifest;
use crate::probe::{MediaInfo, MediaKind};
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// Width of the ffmpeg PNG intermediate, in source pixels, per character cell.
///
/// Braille needs two pixels per cell horizontally and four vertically, so four
/// pixels per cell keeps every art mode sharp while making intermediates far
/// smaller and cheaper to convert than native resolution.
pub const PIXELS_PER_CELL: u16 = 4;

const PNG_DIR: &str = "png";
const FRAMES_DIR: &str = "frames";
const MANIFEST_FILE: &str = "manifest.json";

#[derive(Debug, Clone, PartialEq)]
pub struct RenderOptions {
    pub cols: u16,
    pub rows: Option<u16>,
    pub height_cap: Option<u16>,
    pub fps: f32,
    pub color: bool,
    pub grayscale: bool,
    pub braille: bool,
    pub map: Option<Ramp>,
    pub src_w: u32,
    pub src_h: u32,
}

impl RenderOptions {
    /// Stable identity of everything that changes rendered bytes.
    ///
    /// Feed this to [`crate::cache::key`]; it must change when any
    /// render-affecting field changes and stay identical otherwise. The custom
    /// map is length-prefixed so values containing the separators cannot alias.
    pub fn fingerprint(&self) -> String {
        let rows = self
            .rows
            .map(|r| r.to_string())
            .unwrap_or_else(|| "-".into());
        let cap = self
            .height_cap
            .map(|c| c.to_string())
            .unwrap_or_else(|| "-".into());
        let map = match &self.map {
            Some(map) => format!("{}:{}:{}", map.glyphs.len(), map.cells, map.glyphs),
            None => "-".to_string(),
        };
        // Precedence means `color` only changes the bytes when no other art
        // mode is set, so `-C -g` and `-g` must share a cache entry.
        let color = self.color && !self.grayscale && !self.braille && self.map.is_none();
        format!(
            "asciifetch-render-v2;cols={};rows={};cap={};fps={};color={};grayscale={};braille={};map={}",
            self.cols,
            rows,
            cap,
            fps_label(self.fps),
            u8::from(color),
            u8::from(self.grayscale),
            u8::from(self.braille),
            map,
        )
    }
}

/// The ramp that actually shapes the art: braille wins over a legacy `-m`.
fn active_ramp(opts: &RenderOptions) -> Option<&Ramp> {
    opts.map.as_ref().filter(|_| !opts.braille)
}

/// Render an fps for ffmpeg and fingerprints: an integer when whole, otherwise
/// at most three decimals (`30`, `29.97`), so values are stable across runs.
///
/// Shared with the native backend so the ffmpeg filter, the cache fingerprint,
/// and the fastfetch flag can never disagree about the effective rate.
pub(crate) fn fps_label(fps: f32) -> String {
    if !fps.is_finite() {
        return "0".to_string();
    }
    let text = format!("{fps:.3}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty()
        || trimmed == "-"
        || trimmed.parse::<f64>().is_ok_and(|value| value == 0.0)
    {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// ffmpeg argv for decoding `input` into `out_pattern` PNG frames.
pub fn ffmpeg_args(
    input: &Path,
    out_pattern: &Path,
    media: &MediaInfo,
    opts: &RenderOptions,
) -> Vec<String> {
    let width = u32::from(opts.cols.max(1)) * u32::from(PIXELS_PER_CELL);
    let mut args: Vec<String> = vec![
        "-y".into(),
        "-v".into(),
        "error".into(),
        "-i".into(),
        input.to_string_lossy().into_owned(),
        "-vf".into(),
    ];
    match media.kind {
        MediaKind::Animated => args.push(format!("fps={},scale={width}:-1", fps_label(opts.fps))),
        MediaKind::Still => {
            args.push(format!("scale={width}:-1"));
            args.extend(["-vframes".into(), "1".into()]);
        }
    }
    // Pin the sequence so frame order and filenames never depend on ffmpeg defaults.
    args.extend(["-start_number".into(), "1".into()]);
    args.push(out_pattern.to_string_lossy().into_owned());
    args
}

/// `ascii-image-converter` argv for one PNG frame.
///
/// Art-mode precedence is braille > custom map > grayscale > colour; at most one
/// mode flag is ever emitted. A two-cell ramp asks for half the runes so the
/// art keeps the requested column count and aspect. The frame path is always
/// the final argument.
pub fn converter_args(frame: &Path, opts: &RenderOptions) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let ramp = active_ramp(opts);
    if ramp.is_some_and(|ramp| ramp.cells == 2) {
        let (width, height) = wide_size(opts);
        args.extend(["-d".into(), format!("{width},{height}")]);
    } else if let Some(cap) = opts.height_cap {
        // Aspect-preserving height cap: never stretches to exact cells.
        args.extend(["-H".into(), cap.to_string()]);
    } else {
        match opts.rows {
            Some(rows) => args.extend(["-d".into(), format!("{},{}", opts.cols, rows)]),
            None => args.extend(["-W".into(), opts.cols.to_string()]),
        }
    }
    if opts.braille {
        args.push("-b".into());
    } else if let Some(ramp) = ramp {
        if ramp.is_ascii() {
            args.extend(["-m".into(), ramp.glyphs.clone()]);
        } else {
            args.extend(["-m".into(), ramp.proxy()]);
        }
    } else if opts.grayscale {
        args.push("-g".into());
    } else if opts.color {
        args.push("-C".into());
    }
    args.push(frame.to_string_lossy().into_owned());
    args
}

/// Rune width and row count for a two-cell ramp.
///
/// Each rune occupies two terminal cells, so the converter is asked for half
/// the columns and the row count that preserves the source aspect. An odd
/// column request therefore renders one cell narrower; the compositor pads it.
fn wide_size(opts: &RenderOptions) -> (u16, u16) {
    let cols = u64::from(opts.cols.max(1));
    let src_w = u64::from(opts.src_w.max(1));
    let src_h = u64::from(opts.src_h.max(1));
    let width = cols / 2;
    let (width, height) = if let Some(cap) = opts.height_cap {
        let cap = u64::from(cap);
        (cap.saturating_mul(src_w) / src_h, cap)
    } else if let Some(rows) = opts.rows {
        (width, u64::from(rows))
    } else {
        (width, cols.saturating_mul(src_h) / (2 * src_w))
    };
    let clamp = |value: u64| u16::try_from(value.max(1)).unwrap_or(u16::MAX);
    (clamp(width), clamp(height))
}

/// Render `input` into `staging` and describe the result.
///
/// On success `staging` contains only `frames/*.ansi` and `manifest.json`. On
/// any tool failure the PNG intermediates are removed, the error carries the
/// tool name and its stderr, and no manifest is written.
pub fn render_into(
    input: &Path,
    media: &MediaInfo,
    opts: &RenderOptions,
    staging: &Path,
) -> Result<Manifest> {
    if opts.cols == 0 {
        bail!("render width must be at least one character cell");
    }

    let png_dir = staging.join(PNG_DIR);
    let frames_dir = staging.join(FRAMES_DIR);
    // A killed earlier run may have left intermediates; never let them join this one.
    cleanup_pngs(&png_dir).with_context(|| format!("failed to clear {}", png_dir.display()))?;
    fs::create_dir_all(&png_dir)
        .with_context(|| format!("failed to create {}", png_dir.display()))?;
    fs::create_dir_all(&frames_dir)
        .with_context(|| format!("failed to create {}", frames_dir.display()))?;

    let pattern = png_dir.join("%06d.png");
    let args = ffmpeg_args(input, &pattern, media, opts);
    let output = Command::new("ffmpeg")
        .args(&args)
        .output()
        .with_context(|| format!("failed to run ffmpeg for {}", input.display()))?;
    if !output.status.success() {
        let _ = cleanup_pngs(&png_dir);
        bail!(
            "ffmpeg failed for {}: {}",
            input.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    let mut pngs = collect_images(&png_dir)?;
    pngs.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    if pngs.is_empty() {
        let _ = cleanup_pngs(&png_dir);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        if detail.is_empty() {
            bail!("ffmpeg produced no frames for {}", input.display());
        }
        bail!(
            "ffmpeg produced no frames for {}: {detail}",
            input.display()
        );
    }

    // `par_iter` keeps the collected order, and each output is named from the
    // PNG's position in the sorted list rather than from completion order.
    let rendered: Result<Vec<PathBuf>> = pngs
        .par_iter()
        .enumerate()
        .map(|(index, png)| {
            let out = frames_dir.join(format!("{:06}.ansi", index + 1));
            let args = converter_args(png, opts);
            let output = Command::new("ascii-image-converter")
                .args(&args)
                .output()
                .with_context(|| {
                    format!("failed to run ascii-image-converter for {}", png.display())
                })?;
            if !output.status.success() {
                bail!(
                    "ascii-image-converter failed for {}: {}",
                    png.display(),
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            let written = match active_ramp(opts) {
                Some(ramp) if !ramp.is_ascii() => fs::write(&out, ramp.substitute(&output.stdout)),
                _ => fs::write(&out, &output.stdout),
            };
            written.with_context(|| format!("failed to write {}", out.display()))?;
            Ok(out)
        })
        .collect();
    let written = match rendered {
        Ok(written) => written,
        Err(err) => {
            let _ = cleanup_pngs(&png_dir);
            return Err(err);
        }
    };

    cleanup_pngs(&png_dir).with_context(|| format!("failed to remove {}", png_dir.display()))?;

    let manifest = Manifest {
        schema: cache::SCHEMA,
        frame_count: written.len() as u32,
        // Stills carry no frame-rate term and are reported as 0 fps, matching
        // [`crate::probe::MediaInfo`].
        fps: if media.kind == MediaKind::Animated {
            opts.fps
        } else {
            0.0
        },
        cols: opts.cols,
        rows: opts.height_cap.or(opts.rows).unwrap_or(0),
        source: input.to_string_lossy().into_owned(),
        converter: tool_version("ascii-image-converter", &["--version"])?,
        ffmpeg: tool_version("ffmpeg", &["-version"])?,
        last_used_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0),
    };

    let manifest_path = staging.join(MANIFEST_FILE);
    let json = serde_json::to_vec_pretty(&manifest).context("failed to serialise manifest")?;
    fs::write(&manifest_path, json)
        .with_context(|| format!("failed to write {}", manifest_path.display()))?;

    Ok(manifest)
}

/// PNG paths in `dir`, in unspecified order.
fn collect_images(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = fs::read_dir(dir).with_context(|| format!("failed to list {}", dir.display()))?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("failed to list {}", dir.display()))?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "png") {
            paths.push(path);
        }
    }
    Ok(paths)
}

/// Remove ffmpeg's PNG intermediates; an absent directory is not an error.
fn cleanup_pngs(dir: &Path) -> std::io::Result<()> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Versions of the tools whose output the cache depends on.
///
/// Part of the cache key: upgrading either tool must invalidate frames rendered
/// by the old one.
pub(crate) fn tool_versions() -> Result<(String, String)> {
    Ok((
        tool_version("ascii-image-converter", &["--version"])?,
        tool_version("ffmpeg", &["-version"])?,
    ))
}

/// First line of a tool's version banner, trimmed.
fn tool_version(tool: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(tool)
        .args(args)
        .output()
        .with_context(|| format!("failed to run {tool} {}", args.join(" ")))?;
    if !output.status.success() {
        bail!(
            "{tool} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let banner = if stdout.trim().is_empty() {
        String::from_utf8_lossy(&output.stderr)
    } else {
        stdout
    };
    Ok(banner.lines().next().unwrap_or("").trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chars::Ramp;
    use crate::probe::{MediaInfo, MediaKind};
    use std::path::Path;

    fn opts(cols: u16) -> RenderOptions {
        RenderOptions {
            cols,
            rows: None,
            height_cap: None,
            fps: 30.0,
            color: true,
            grayscale: false,
            braille: false,
            map: None,
            src_w: 2560,
            src_h: 1080,
        }
    }

    fn animated_info(fps: f32) -> MediaInfo {
        MediaInfo {
            kind: MediaKind::Animated,
            width: 64,
            height: 48,
            fps,
            duration_ms: 300,
        }
    }

    fn still_info() -> MediaInfo {
        MediaInfo {
            kind: MediaKind::Still,
            width: 64,
            height: 48,
            fps: 0.0,
            duration_ms: 0,
        }
    }

    #[test]
    fn ffmpeg_resamples_and_scales() {
        let a = ffmpeg_args(
            Path::new("/v.mp4"),
            Path::new("/o/%06d.png"),
            &animated_info(30.0),
            &opts(40),
        );
        let s = a.join(" ");
        // Scale target is 4 px per character cell: enough detail for braille and colour,
        // while keeping intermediates ~100x smaller and conversion ~30x faster than full res.
        assert!(s.contains("-vf fps=30,scale=160:-1"));
        assert!(a.iter().any(|x| x == "-i"));
    }

    #[test]
    fn converter_flags_follow_options() {
        let mut o = opts(40);
        let a = converter_args(Path::new("/f.png"), &o);
        assert!(a.windows(2).any(|w| w[0].as_str() == "-W" && w[1] == "40"));
        assert!(a.contains(&"-C".to_string()));

        o.color = false;
        o.grayscale = true;
        let a = converter_args(Path::new("/f.png"), &o);
        assert!(a.contains(&"-g".to_string()));

        o.grayscale = false;
        o.map = Some(Ramp::parse(" .:-=#@").unwrap());
        let a = converter_args(Path::new("/f.png"), &o);
        assert_eq!(a.iter().filter(|x| *x == " .:-=#@").count(), 1);
        assert!(
            a.windows(2)
                .any(|w| w[0].as_str() == "-m" && w[1] == " .:-=#@")
        );
        assert!(!a.iter().any(|x| ["-C", "-g", "-b"].contains(&x.as_str())));

        o.rows = Some(20);
        let a = converter_args(Path::new("/f.png"), &o);
        assert!(
            a.windows(2)
                .any(|w| w[0].as_str() == "-d" && w[1] == "40,20")
        );
        assert!(!a.contains(&"-W".to_string()));

        o.braille = true;
        let a = converter_args(Path::new("/f.png"), &o);
        assert!(a.contains(&"-b".to_string()));
        assert!(!a.iter().any(|x| ["-C", "-g", "-m"].contains(&x.as_str())));
        assert!(!a.contains(&" .:-=#@".to_string()));
    }

    #[test]
    fn gif_with_transparency_is_normalised_first() {
        // Review Focus 1: the converter rejects subimage/transparency GIFs, so we must go through ffmpeg.
        let dir = tempfile::tempdir().unwrap();
        let gif = dir.path().join("t.gif");
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=64x48:rate=10:duration=0.3",
                "-vf",
                "format=rgba,geq=r='r(X,Y)':a='if(gt(X,32),0,255)'",
                "-y",
            ])
            .arg(&gif)
            .status()
            .unwrap();
        assert!(status.success());
        let staging = dir.path().join("out");
        std::fs::create_dir_all(&staging).unwrap();
        let m = render_into(
            &gif,
            &MediaInfo {
                kind: MediaKind::Animated,
                width: 64,
                height: 48,
                fps: 10.0,
                duration_ms: 300,
            },
            &opts(20),
            &staging,
        )
        .unwrap();
        assert!(
            m.frame_count >= 3,
            "expected at least 3 frames, got {}",
            m.frame_count
        );
    }

    #[test]
    fn paths_with_spaces_are_single_arguments() {
        // Review Focus 3
        let p = Path::new("/tmp/my video file.mp4");
        let a = ffmpeg_args(p, Path::new("/o/%06d.png"), &animated_info(30.0), &opts(40));
        assert!(a.contains(&"/tmp/my video file.mp4".to_string()));
    }

    #[test]
    fn fingerprint_changes_with_every_render_setting() {
        let base = opts(40).fingerprint();
        assert_eq!(base, opts(40).fingerprint());
        assert_ne!(base, opts(60).fingerprint());
        let mut o = opts(40);
        o.fps = 24.0;
        assert_ne!(base, o.fingerprint());
        let mut o = opts(40);
        o.braille = true;
        o.color = false;
        assert_ne!(base, o.fingerprint());
        let mut o = opts(40);
        o.rows = Some(20);
        assert_ne!(base, o.fingerprint());
        let mut o = opts(40);
        o.map = Some(Ramp::parse(" .#@").unwrap());
        assert_ne!(base, o.fingerprint());
    }

    #[test]
    fn fingerprint_ignores_overridden_colour() {
        let mut grayscale = opts(40);
        grayscale.grayscale = true;
        grayscale.color = false;
        let mut grayscale_colour = grayscale.clone();
        grayscale_colour.color = true;
        assert_eq!(grayscale.fingerprint(), grayscale_colour.fingerprint());
    }

    #[test]
    fn a_height_cap_uses_h_and_never_stretches() {
        let mut o = opts(40);
        o.height_cap = Some(12);
        let args = converter_args(Path::new("f.png"), &o);
        assert!(args.windows(2).any(|w| w[0] == "-H" && w[1] == "12"));
        assert!(!args.iter().any(|a| a == "-d" || a == "-W"));
    }

    #[test]
    fn the_height_cap_changes_the_fingerprint() {
        let base = opts(40).fingerprint();
        let mut capped = opts(40);
        capped.height_cap = Some(12);
        assert_ne!(base, capped.fingerprint());
        let mut dimensioned = opts(40);
        dimensioned.rows = Some(12);
        assert_ne!(capped.fingerprint(), dimensioned.fingerprint());
    }

    #[test]
    fn a_narrow_multibyte_ramp_uses_the_proxy_and_keeps_geometry() {
        let ramp = Ramp::parse(" ░▒▓█").unwrap();
        let mut o = opts(40);
        o.map = Some(ramp.clone());
        let a = converter_args(Path::new("/f.png"), &o);
        assert!(a.windows(2).any(|w| w[0] == "-W" && w[1] == "40"));
        assert!(a.windows(2).any(|w| w[0] == "-m" && w[1] == ramp.proxy()));
        assert!(!a.iter().any(|x| ["-C", "-g", "-b"].contains(&x.as_str())));
    }

    #[test]
    fn a_wide_ramp_halves_the_runes_and_preserves_aspect() {
        let ramp = Ramp::parse("　丶小木森").unwrap();
        let mut o = opts(40);
        o.map = Some(ramp);
        let a = converter_args(Path::new("/f.png"), &o);
        assert!(a.windows(2).any(|w| w[0] == "-d" && w[1] == "20,8"));
        assert!(!a.iter().any(|x| x == "-W" || x == "-H"));

        o.cols = 41;
        let a = converter_args(Path::new("/f.png"), &o);
        assert!(a.windows(2).any(|w| w[0] == "-d" && w[1] == "20,8"));

        o.cols = 40;
        o.height_cap = Some(6);
        let a = converter_args(Path::new("/f.png"), &o);
        assert!(a.windows(2).any(|w| w[0] == "-d" && w[1] == "14,6"));
        assert!(!a.iter().any(|x| x == "-W" || x == "-H"));

        o.height_cap = None;
        o.rows = Some(10);
        let a = converter_args(Path::new("/f.png"), &o);
        assert!(a.windows(2).any(|w| w[0] == "-d" && w[1] == "20,10"));
    }

    #[test]
    fn a_pure_ascii_ramp_is_byte_identical_to_today() {
        let mut o = opts(40);
        o.map = Some(Ramp::parse(" .#@").unwrap());
        let a = converter_args(Path::new("/f.png"), &o);
        assert!(a.windows(2).any(|w| w[0] == "-W" && w[1] == "40"));
        assert!(a.windows(2).any(|w| w[0] == "-m" && w[1] == " .#@"));
        assert!(!a.iter().any(|x| x == "-d"));
    }

    #[test]
    fn braille_still_wins_over_a_map() {
        let mut o = opts(40);
        o.braille = true;
        o.map = Some(Ramp::parse("　丶小木森").unwrap());
        let a = converter_args(Path::new("/f.png"), &o);
        assert!(a.contains(&"-b".to_string()));
        assert!(!a.iter().any(|x| x == "-m" || x == "-d"));
    }

    #[test]
    fn kanji_frames_fit_the_requested_width_and_contain_no_proxy() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("k.png");
        let status = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=64x48",
                "-vframes",
                "1",
                "-y",
            ])
            .arg(&png)
            .status()
            .unwrap();
        assert!(status.success());
        let staging = dir.path().join("out");
        std::fs::create_dir_all(&staging).unwrap();

        let ramp = Ramp::parse("　丶小木森").unwrap();
        let mut options = opts(20);
        options.src_w = 64;
        options.src_h = 48;
        options.map = Some(ramp.clone());
        options.color = false;
        render_into(&png, &still_info(), &options, &staging).unwrap();

        let text = fs::read_to_string(staging.join("frames/000001.ansi")).unwrap();
        let lines = crate::frames::split_lines(&text);
        assert!(!lines.is_empty());
        let proxy = ramp.proxy();
        for line in &lines {
            assert_eq!(crate::ansi::visible_width(line), 20, "line {line:?}");
            for ch in line.chars() {
                if ch != ' ' {
                    assert!(ramp.glyphs.contains(ch), "unexpected {ch:?} in {line:?}");
                }
                assert!(!proxy.contains(ch), "proxy {ch:?} left in {line:?}");
            }
        }
    }

    #[test]
    fn blocks_frames_keep_one_cell_per_glyph() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("b.png");
        let status = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=64x48",
                "-vframes",
                "1",
                "-y",
            ])
            .arg(&png)
            .status()
            .unwrap();
        assert!(status.success());
        let staging = dir.path().join("out");
        std::fs::create_dir_all(&staging).unwrap();

        let ramp = Ramp::parse(" ░▒▓█").unwrap();
        let mut options = opts(20);
        options.src_w = 64;
        options.src_h = 48;
        options.map = Some(ramp.clone());
        options.color = false;
        render_into(&png, &still_info(), &options, &staging).unwrap();

        let text = fs::read_to_string(staging.join("frames/000001.ansi")).unwrap();
        let lines = crate::frames::split_lines(&text);
        assert!(!lines.is_empty());
        let proxy = ramp.proxy();
        for line in &lines {
            assert_eq!(line.chars().count(), 20, "line {line:?}");
            assert_eq!(crate::ansi::visible_width(line), 20, "line {line:?}");
            for ch in line.chars() {
                assert!(ramp.glyphs.contains(ch), "unexpected {ch:?} in {line:?}");
                assert!(!proxy.contains(ch), "proxy {ch:?} left in {line:?}");
            }
        }
    }

    #[test]
    fn the_fingerprint_is_v2_and_distinguishes_ramp_width_class() {
        let base = opts(40).fingerprint();
        assert!(base.starts_with("asciifetch-render-v2;"), "{base}");
        let mut narrow = opts(40);
        narrow.map = Some(Ramp::parse(" .#@").unwrap());
        let mut wide = opts(40);
        wide.map = Some(Ramp::parse("　丶小木森").unwrap());
        assert_ne!(narrow.fingerprint(), wide.fingerprint());
        assert_ne!(narrow.fingerprint(), opts(40).fingerprint());
    }

    #[test]
    fn tool_versions_are_non_empty() {
        let (converter, ffmpeg) = tool_versions().unwrap();
        assert!(!converter.is_empty(), "converter version was empty");
        assert!(!ffmpeg.is_empty(), "ffmpeg version was empty");
    }

    #[test]
    fn golden_first_frame_matches_the_committed_snapshot() {
        // The snapshot pins the renderer's exact ANSI output. A different
        // `ascii-image-converter` may legitimately shift colours or spacing,
        // so the test only runs against the pinned version.
        let (converter, _) = tool_versions().unwrap();
        if !converter.contains("1.13.1") {
            eprintln!("skipping golden frame test: ascii-image-converter is {converter}");
            return;
        }

        let input = Path::new(env!("CARGO_MANIFEST_DIR")).join("example.mp4");
        let media = MediaInfo {
            kind: MediaKind::Still,
            width: 2560,
            height: 1080,
            fps: 30.0,
            duration_ms: 10_400,
        };
        let options = RenderOptions {
            cols: 30,
            rows: None,
            height_cap: None,
            fps: 0.0,
            color: false,
            grayscale: true,
            braille: false,
            map: None,
            src_w: 2560,
            src_h: 1080,
        };
        let staging = tempfile::tempdir().unwrap();
        render_into(&input, &media, &options, staging.path()).unwrap();

        let got = fs::read(staging.path().join("frames/000001.ansi")).unwrap();
        let want =
            fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/example-frame.ansi"))
                .unwrap();
        assert_eq!(got, want, "first-frame ANSI output changed");
    }

    #[test]
    fn a_still_renders_exactly_one_frame() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("s.png");
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=64x48",
                "-vframes",
                "1",
                "-y",
            ])
            .arg(&png)
            .status()
            .unwrap();
        assert!(status.success());
        let staging = dir.path().join("out");
        std::fs::create_dir_all(&staging).unwrap();
        let info = still_info();
        let m = render_into(&png, &info, &opts(20), &staging).unwrap();
        assert_eq!(m.frame_count, 1);
        assert_eq!(m.fps, 0.0);
        assert!(staging.join("frames/000001.ansi").exists());
        assert!(staging.join("manifest.json").exists());
        assert!(!staging.join("png").exists());
        let args = ffmpeg_args(&png, &staging.join("png/%06d.png"), &info, &opts(20));
        assert!(!args.iter().any(|arg| arg.contains("fps=")));
    }

    #[test]
    fn stale_intermediates_are_cleared_before_rendering() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("s.png");
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=64x48",
                "-vframes",
                "1",
                "-y",
            ])
            .arg(&png)
            .status()
            .unwrap();
        assert!(status.success());

        let staging = dir.path().join("out");
        let stale = staging.join("png");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("999999.png"), b"junk from a killed run").unwrap();

        let m = render_into(&png, &still_info(), &opts(20), &staging).unwrap();
        assert_eq!(m.frame_count, 1);
        assert!(staging.join("frames/000001.ansi").exists());
        assert!(!staging.join("frames/999999.ansi").exists());
        assert!(!staging.join("png").exists());
    }
}
