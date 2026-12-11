//! Render a media file into ANSI frames using ffmpeg and a frame renderer
//! (`ascii-image-converter` by default, or chafa).
//!
//! ffmpeg decodes the input, resamples it to the requested frame rate, and
//! writes PNG intermediates scaled to [`PIXELS_PER_CELL`] pixels per character
//! cell. Each PNG is then converted by the active renderer and saved as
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

/// Install hint for a chafa request when the binary is missing.
///
/// Shared by the early `main::run` preflight and the mid-run version lookup so
/// the two failure paths cannot drift.
pub const CHAFA_HINT: &str =
    "chafa is required for --symbols/--renderer chafa (install chafa, or drop the flag)";

/// Which frame renderer the user asked for on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum RendererChoice {
    Auto,
    Converter,
    Chafa,
}

/// The renderer that actually runs for this invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Renderer {
    Converter,
    Chafa {
        symbols: Option<String>,
        color: bool,
    },
    /// Real-pixel frames via chafa's kitty-graphics format (`--pixels`).
    Pixels,
    /// Solid colour tiles at a fidelity level (`--mosaic`).
    Mosaic {
        level: u8,
    },
}

impl Renderer {
    /// The executable that turns PNG frames into ANSI.
    pub fn program(&self) -> &'static str {
        match self {
            Renderer::Converter => "ascii-image-converter",
            Renderer::Chafa { .. } | Renderer::Pixels | Renderer::Mosaic { .. } => "chafa",
        }
    }

    /// Arguments that make the program print its version banner.
    pub fn version_args(&self) -> &'static [&'static str] {
        match self {
            Renderer::Converter => &["--version"],
            Renderer::Chafa { .. } | Renderer::Pixels | Renderer::Mosaic { .. } => &["--version"],
        }
    }

    /// Whether this renderer needs chafa on PATH.
    pub fn uses_chafa(&self) -> bool {
        matches!(self, Renderer::Chafa { .. } | Renderer::Mosaic { .. })
    }
}

/// Pick the renderer and reject flag combinations that cannot work.
///
/// Every renderer conflict is decided here so `main::run` only prints the
/// message and exits 2. A ramp is a converter-only concept; chafa takes its own
/// `--symbols` expression instead.
pub fn resolve_renderer(
    choice: RendererChoice,
    symbols: Option<&str>,
    has_ramp: bool,
    braille: bool,
    grayscale: bool,
    pixels: bool,
    mosaic: Option<u8>,
) -> Result<Renderer, String> {
    if let Some(level) = mosaic {
        debug_assert!(
            matches!(level, 8 | 16 | 32 | 64),
            "mosaic level must be one of 8, 16, 32, 64 (enforced by the CLI parser)"
        );
        if pixels {
            return Err("--mosaic cannot be combined with --pixels".to_string());
        }
        if matches!(choice, RendererChoice::Converter) {
            return Err(
                "--mosaic needs the chafa renderer; drop --renderer converter or use --renderer chafa"
                    .to_string(),
            );
        }
        if symbols.is_some() {
            return Err("--mosaic cannot be combined with --symbols".to_string());
        }
        if has_ramp {
            return Err("--mosaic cannot be combined with --chars/--map".to_string());
        }
        if braille {
            return Err("--mosaic cannot be combined with --braille".to_string());
        }
        if grayscale {
            return Err("--mosaic cannot be combined with --grayscale".to_string());
        }
        return Ok(Renderer::Mosaic { level });
    }
    if pixels && matches!(choice, RendererChoice::Converter) {
        return Err(
            "--pixels needs the chafa renderer; drop --renderer converter or use --renderer chafa"
                .to_string(),
        );
    }
    if pixels && (has_ramp || braille || symbols.is_some()) {
        return Err(
            "--renderer chafa cannot be combined with --chars/--map; use --symbols, or drop --renderer chafa"
                .to_string(),
        );
    }
    if pixels {
        return Ok(Renderer::Pixels);
    }
    let wants_chafa = matches!(choice, RendererChoice::Chafa)
        || (matches!(choice, RendererChoice::Auto) && symbols.is_some());
    if has_ramp && wants_chafa {
        return Err(
            "--renderer chafa cannot be combined with --chars/--map; use --symbols, or drop --renderer chafa"
                .to_string(),
        );
    }
    match choice {
        RendererChoice::Auto => match symbols {
            Some(symbols) => Ok(Renderer::Chafa {
                symbols: Some(symbols.to_owned()),
                color: !grayscale,
            }),
            None => Ok(Renderer::Converter),
        },
        RendererChoice::Converter => {
            if symbols.is_some() {
                Err(
                    "--symbols needs the chafa renderer; drop --renderer converter or use --renderer chafa"
                        .to_string(),
                )
            } else {
                Ok(Renderer::Converter)
            }
        }
        RendererChoice::Chafa => Ok(Renderer::Chafa {
            symbols: if braille {
                Some("braille".to_string())
            } else {
                symbols.map(str::to_owned)
            },
            color: !grayscale && !braille,
        }),
    }
}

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
    pub renderer: Renderer,
    pub max_rows: u16,
    pub cell_px_w: u16,
    pub cell_px_h: u16,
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
        let renderer = match &self.renderer {
            Renderer::Converter => "renderer=converter".to_string(),
            Renderer::Pixels => {
                let (cols, rows) = pixels_size(self);
                format!(
                    "renderer=pixels;enc=png4;size={cols}x{rows};px={}x{}",
                    u32::from(cols) * u32::from(self.cell_px_w),
                    u32::from(rows) * u32::from(self.cell_px_h),
                )
            }
            Renderer::Mosaic { level } => {
                let (cols, rows) = mosaic_size(self);
                format!(
                    "renderer=mosaic;level={level};enc={MOSAIC_ENCODER_VERSION};size={cols}x{rows}"
                )
            }
            Renderer::Chafa { symbols, color } => {
                let (width, height, _) = chafa_size(self);
                let symbols = match symbols {
                    Some(expr) => format!("{}:{expr}", expr.len()),
                    None => "-".to_string(),
                };
                format!(
                    "renderer=chafa;symbols={symbols};colour={};size={width}x{height}",
                    if *color { "full" } else { "none" }
                )
            }
        };
        format!(
            "asciifetch-render-v2;cols={};rows={};cap={};fps={};color={};grayscale={};braille={};map={};{renderer}",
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
    if let Renderer::Mosaic { level } = &opts.renderer {
        let (view_cols, view_rows) = mosaic_size(opts);
        let (content_cols, content_rows) = mosaic_content(opts);
        let px_w = u32::from(content_cols);
        // Two pixels per content row: chafa maps raster rows onto cells at
        // 2px per cell row even with `--symbols solid`, so a 1px-per-row
        // raster would fill only the top half of the frame. Chafa averages
        // each pair into the tile's solid foreground colour.
        let px_h = u32::from(content_rows) * 2;
        let base = format!(
            "scale={px_w}:{px_h}:force_original_aspect_ratio=decrease,format=rgb24,\
pad={px_w}:{px_h}:(ow-iw)/2:0:color=black"
        );
        // Magnify the content raster to the view with nearest neighbour so
        // each content pixel becomes a flat block of identical tiles: the
        // footprint stays full-width at every level while low levels keep
        // their chunky tiles. Chafa's own upscale would interpolate.
        let view_w = u32::from(view_cols);
        let view_h = u32::from(view_rows) * 2;
        let upscale = if px_w == view_w && px_h == view_h {
            String::new()
        } else {
            format!(",scale={view_w}:{view_h}:flags=neighbor")
        };
        let filter = match *level {
            8 => format!(
                "{base},split[a][b];\
[a]palettegen=max_colors=256:stats_mode=single[p];[b][p]paletteuse=dither=none{upscale}"
            ),
            16 => format!("{base},format=rgb565le,format=rgb24{upscale}"),
            _ => format!("{base}{upscale}"),
        };
        match media.kind {
            MediaKind::Animated => args.push(format!("fps={},{filter}", fps_label(opts.fps))),
            MediaKind::Still => {
                args.push(filter);
                args.extend(["-vframes".into(), "1".into()]);
            }
        }
        args.extend(["-start_number".into(), "1".into()]);
        args.push(out_pattern.to_string_lossy().into_owned());
        return args;
    }
    if opts.renderer == Renderer::Pixels {
        let (cols, rows) = pixels_size(opts);
        let px_w = u32::from(cols) * u32::from(opts.cell_px_w.max(1));
        let px_h = u32::from(rows) * u32::from(opts.cell_px_h.max(1));
        let filter = format!(
            "scale={px_w}:{px_h}:force_original_aspect_ratio=decrease,format=rgba,pad={px_w}:{px_h}:(ow-iw)/2:0:color=black@0.0"
        );
        match media.kind {
            MediaKind::Animated => args.push(format!("fps={},{}", fps_label(opts.fps), filter)),
            MediaKind::Still => {
                args.push(filter);
                args.extend(["-vframes".into(), "1".into()]);
            }
        }
    } else {
        match media.kind {
            MediaKind::Animated => {
                args.push(format!("fps={},scale={width}:-1", fps_label(opts.fps)))
            }
            MediaKind::Still => {
                args.push(format!("scale={width}:-1"));
                args.extend(["-vframes".into(), "1".into()]);
            }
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

/// Tile grid `(cols, rows)` for the mosaic renderer: the *view* every
/// level shares. The requested width (the full terminal width unless
/// `-W` narrows it), with rows following the source aspect at a 2:1 cell
/// aspect. When the aspect rows would exceed the row cap (`-H`/height
/// cap/terminal rows), the columns shrink to fit the cap at the source
/// aspect instead of padding black bars inside the frame — the picture
/// stays flush and undistorted, just narrower. What differs per level
/// is the content sampling inside this view (see `mosaic_content`) and
/// the colour budget (see `ffmpeg_args`).
pub fn mosaic_size(opts: &RenderOptions) -> (u16, u16) {
    let fallback = || {
        (
            opts.cols.max(1),
            opts.rows
                .or(opts.height_cap)
                .unwrap_or(opts.max_rows)
                .max(1),
        )
    };
    let Renderer::Mosaic { .. } = &opts.renderer else {
        return fallback();
    };
    let want_cols = u64::from(opts.cols.max(1));
    let src_w = u64::from(opts.src_w.max(1));
    let src_h = u64::from(opts.src_h.max(1));
    let cap = u64::from(
        opts.rows
            .or(opts.height_cap)
            .unwrap_or(opts.max_rows)
            .max(1),
    );
    let aspect_rows = |cols: u64| (cols * src_h + src_w) / (2 * src_w);
    let cols = if aspect_rows(want_cols) <= cap {
        want_cols
    } else {
        // Widest grid whose aspect rows still fit the cap.
        (cap * 2 * src_w / src_h).clamp(1, want_cols)
    };
    let rows = aspect_rows(cols).clamp(1, cap);
    (
        u16::try_from(cols).unwrap_or(u16::MAX),
        u16::try_from(rows).unwrap_or(u16::MAX),
    )
}

/// Content grid `(cols, rows)` the mosaic raster is sampled at before
/// being magnified into the view: a level-dependent fraction of the view
/// width (with a floor so a narrow terminal still shows a picture),
/// rows following the source aspect. Low levels sample few pixels, so
/// their magnified tiles are visibly chunky; level 64 samples at the
/// view itself.
fn mosaic_content(opts: &RenderOptions) -> (u16, u16) {
    let (view_cols, _view_rows) = mosaic_size(opts);
    let level = match opts.renderer {
        Renderer::Mosaic { level } => level,
        _ => return (view_cols, _view_rows),
    };
    let (num, den, min_cols): (u32, u32, u16) = match level {
        8 => (1, 4, 16),
        16 => (1, 2, 20),
        32 => (3, 4, 24),
        _ => (1, 1, 32),
    };
    let cols = ((u32::from(view_cols) * num / den) as u16)
        .max(min_cols)
        .min(view_cols);
    let src_w = u64::from(opts.src_w.max(1));
    let src_h = u64::from(opts.src_h.max(1));
    let rows = (u64::from(cols) * src_h + src_w) / (2 * src_w);
    (
        cols,
        u16::try_from(rows.clamp(1, u64::from(u16::MAX))).unwrap_or(u16::MAX),
    )
}

/// Cell box for the pixels renderer: `(cols, rows)`.
///
/// `rows` is the explicit `-H` when given, else the caller's `max_rows`
/// budget (terminal rows in `--full`/stills). No stretch: the extracted
/// PNG is padded to this box's pixel size and chafa fits it exactly.
pub fn pixels_size(opts: &RenderOptions) -> (u16, u16) {
    let rows = opts.rows.or(opts.height_cap).unwrap_or(opts.max_rows);
    (opts.cols.max(1), rows.max(1))
}

/// chafa argv for one still/frame PNG in kitty-graphics (pixels) mode.
///
/// The argv is pinned by the spike: chafa canvases whole cells, so the
/// extracted PNG is transparent-padded to the exact pixel box upstream
/// (see `ffmpeg_args`) and `--scale max` makes chafa fill the cell view.
/// Version tag reported for the built-in pixels encoder in cache keys
/// and manifests. Bump when the emitted blob shape changes.
pub(crate) const PIXELS_ENCODER_VERSION: &str = "asciifetch-kitty-png-4";

/// Mosaic encoder tag, recorded in the fingerprint and the manifest
/// `converter` string. Bump it whenever the mosaic encoding changes so old
/// cached frames are never reused (`mosaic-2`: solid fg tiles at the
/// default size, replacing v1's half-blocks at level-scaled widths;
/// `mosaic-3`: level 8 posterizes to a fixed RGB332 cube instead of an
/// adaptive palette, and the grid fits the row cap by shrinking columns
/// rather than padding black bars).
/// `mosaic-4`: raster restored to two pixels per tile row (chafa maps
/// 2px per cell row even for `solid`; a 1px raster half-filled frames).
/// `mosaic-5`: the colour ladder is re-spaced so every level is a visible
/// quantization step (8 = RGB222, 16 = RGB332, 32 = RGB565, 64 = true).
/// `mosaic-6`: levels also step the content density (¼/½/¾/full of the
/// view, neighbour-magnified to fill it) with the example's colour
/// mapping restored (adaptive 256 / RGB565 / true / true).
const MOSAIC_ENCODER_VERSION: &str = "mosaic-6";

/// One kitty-graphics transmission blob for a padded PNG frame.
///
/// Sends the PNG's own bytes (`f=100`) base64-chunked at 4096 chars per
/// APC escape — ~8× smaller than chafa's raw-RGBA kitty output, which is
/// what made pixels playback/rendering crawl. The preceding ffmpeg step
/// pads the PNG to this exact pixel box, so `s`/`v` are the box dims and
/// `c`/`r` the cell box. Ends with ST + newline (info-below flow).
///
/// Every frame reuses image id 1 / placement 1 (`i=1,p=1`): without it,
/// each `a=T` transmission stacks a new image and animation frames
/// accumulate as offset ghost layers (verified in kitty + Ghostty
/// screenshots). With a fixed id the terminal replaces the image data
/// in place — one frame, swapped atomically.
///
/// Protocol detail that matters: `m` (more-chunks) is a control
/// parameter in the comma list *before* the `;`, never payload — putting
/// it after the `;` corrupts the base64 and terminals silently discard
/// the image (verified in a real kitty window).
pub fn pixels_frame(png: &[u8], opts: &RenderOptions) -> Vec<u8> {
    let (cols, rows) = pixels_size(opts);
    let px_w = u32::from(cols) * u32::from(opts.cell_px_w.max(1));
    let px_h = u32::from(rows) * u32::from(opts.cell_px_h.max(1));
    let encoded = base64_encode(png);
    let chunks: Vec<&[u8]> = encoded.as_bytes().chunks(4096).collect();
    let mut out = Vec::with_capacity(encoded.len() + 64);
    for (index, chunk) in chunks.iter().enumerate() {
        let more = index + 1 < chunks.len();
        if index == 0 {
            out.extend_from_slice(
                format!(
                    "\x1b_Ga=T,f=100,i=1,p=1,s={px_w},v={px_h},c={cols},r={rows},q=2,m={};",
                    u8::from(more)
                )
                .as_bytes(),
            );
        } else {
            out.extend_from_slice(format!("\x1b_Gm={};", u8::from(more)).as_bytes());
        }
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
    if chunks.is_empty() {
        out.extend_from_slice(
            format!("\x1b_Ga=T,f=100,i=1,p=1,s={px_w},v={px_h},c={cols},r={rows},q=2,m=0;\x1b\\")
                .as_bytes(),
        );
    }
    out.push(b'\n');
    out
}

/// Standard base64 with padding (no line wrapping).
fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// chafa argv for one PNG frame.
///
/// The frame path comes first because that is the verified invocation shape;
/// every other flag pins the output so frames are deterministic and sized to
/// the terminal region. `--stretch` is used only when the caller asked for an
/// exact row count.
pub fn chafa_args(frame: &Path, opts: &RenderOptions) -> Vec<String> {
    let (width, height, stretch) = match &opts.renderer {
        Renderer::Mosaic { .. } => {
            let (cols, rows) = mosaic_size(opts);
            (cols, rows, true)
        }
        _ => chafa_size(opts),
    };
    let mut args = vec![
        frame.to_string_lossy().into_owned(),
        "-f".into(),
        "symbols".into(),
        "-O".into(),
        "0".into(),
        "--probe".into(),
        "off".into(),
        "--animate".into(),
        "off".into(),
        "--relative".into(),
        "off".into(),
        "--polite".into(),
        "on".into(),
        "--margin-bottom".into(),
        "0".into(),
        "--margin-right".into(),
        "0".into(),
        "--size".into(),
        format!("{width}x{height}"),
        "--view-size".into(),
        format!("{width}x{height}"),
    ];
    if stretch {
        args.push("--stretch".into());
    }
    match &opts.renderer {
        Renderer::Mosaic { .. } => args.extend(["--symbols".into(), "solid".into()]),
        Renderer::Chafa {
            symbols: Some(symbols),
            ..
        } => args.extend(["--symbols".into(), symbols.clone()]),
        _ => {}
    }
    match &opts.renderer {
        // Mosaic tiles are solid foreground blocks with no background paint:
        // terminals that blend cell backgrounds (e.g. Ghostty's
        // `background-opacity-cells`) would otherwise darken the background
        // half of every two-tone cell into stripes.
        Renderer::Mosaic { .. } | Renderer::Chafa { color: true, .. } => {
            args.extend(["-c".into(), "full".into(), "--fg-only".into()])
        }
        _ => args.extend(["-c".into(), "none".into()]),
    }
    args
}

/// Cell size for chafa, plus whether exact rows require `--stretch`.
pub fn chafa_size(opts: &RenderOptions) -> (u16, u16, bool) {
    if let Some(rows) = opts.rows {
        (opts.cols.max(1), rows.max(1), true)
    } else if let Some(cap) = opts.height_cap {
        (opts.cols.max(1), cap.max(1), false)
    } else {
        (opts.cols.max(1), opts.max_rows.max(1), false)
    }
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
            if opts.renderer == Renderer::Pixels {
                let png_bytes =
                    fs::read(png).with_context(|| format!("failed to read {}", png.display()))?;
                let blob = pixels_frame(&png_bytes, opts);
                fs::write(&out, blob)
                    .with_context(|| format!("failed to write {}", out.display()))?;
                return Ok(out);
            }
            let program = opts.renderer.program();
            let args = match opts.renderer {
                Renderer::Converter => converter_args(png, opts),
                Renderer::Chafa { .. } | Renderer::Mosaic { .. } => chafa_args(png, opts),
                Renderer::Pixels => unreachable!("pixels handled above"),
            };
            let output = Command::new(program)
                .args(&args)
                .output()
                .with_context(|| format!("failed to run {program} for {}", png.display()))?;
            if !output.status.success() {
                bail!(
                    "{program} failed for {}: {}",
                    png.display(),
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            let written = match active_ramp(opts) {
                Some(ramp) if !ramp.is_ascii() && opts.renderer == Renderer::Converter => {
                    fs::write(&out, ramp.substitute(&output.stdout))
                }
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
        converter: renderer_version(&opts.renderer)?,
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
/// by the old one. A missing chafa gets an install hint rather than a bare
/// spawn error.
pub(crate) fn tool_versions(renderer: &Renderer) -> Result<(String, String)> {
    Ok((
        renderer_version(renderer)?,
        tool_version("ffmpeg", &["-version"])?,
    ))
}

/// The active renderer's version string for cache keys and manifests.
/// Pixels is encoded in-process, so its "version" is a constant tag.
fn renderer_version(renderer: &Renderer) -> Result<String> {
    match renderer {
        Renderer::Pixels => Ok(PIXELS_ENCODER_VERSION.to_string()),
        Renderer::Mosaic { .. } => {
            let version =
                tool_version("chafa", &["--version"]).with_context(|| CHAFA_HINT.to_string())?;
            Ok(format!("{version};{MOSAIC_ENCODER_VERSION}"))
        }
        _ => tool_version(renderer.program(), renderer.version_args())
            .with_context(|| renderer_hint(renderer)),
    }
}

/// Install hint for a renderer that could not be started.
fn renderer_hint(renderer: &Renderer) -> String {
    match renderer {
        Renderer::Chafa { .. } | Renderer::Mosaic { .. } => CHAFA_HINT.to_string(),
        Renderer::Pixels => PIXELS_ENCODER_VERSION.to_string(),
        Renderer::Converter => "ascii-image-converter is required for rendering".to_string(),
    }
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
            renderer: Renderer::Converter,
            max_rows: 24,
            cell_px_w: 10,
            cell_px_h: 15,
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
    fn mosaic_ffmpeg_args_target_the_tile_raster() {
        let mut o = opts(80);
        o.src_w = 640;
        o.src_h = 640;
        o.renderer = Renderer::Mosaic { level: 8 };
        let a = ffmpeg_args(
            Path::new("/v.mp4"),
            Path::new("/o/%06d.png"),
            &animated_info(30.0),
            &o,
        );
        let vf = a
            .windows(2)
            .find(|w| w[0] == "-vf")
            .map(|w| w[1].clone())
            .unwrap();
        assert_eq!(
            vf,
            "fps=30,scale=16:16:force_original_aspect_ratio=decrease,format=rgb24,\
pad=16:16:(ow-iw)/2:0:color=black,split[a][b];\
[a]palettegen=max_colors=256:stats_mode=single[p];[b][p]paletteuse=dither=none,\
scale=48:48:flags=neighbor"
        );

        o.renderer = Renderer::Mosaic { level: 16 };
        let a = ffmpeg_args(
            Path::new("/v.mp4"),
            Path::new("/o/%06d.png"),
            &animated_info(30.0),
            &o,
        );
        let vf = a
            .windows(2)
            .find(|w| w[0] == "-vf")
            .map(|w| w[1].clone())
            .unwrap();
        assert!(
            vf.contains("scale=24:24:force_original_aspect_ratio=decrease"),
            "{vf}"
        );
        assert!(vf.contains("rgb565le"), "{vf}");
        assert!(vf.contains("scale=48:48:flags=neighbor"), "{vf}");

        o.renderer = Renderer::Mosaic { level: 32 };
        let a = ffmpeg_args(
            Path::new("/v.mp4"),
            Path::new("/o/%06d.png"),
            &animated_info(30.0),
            &o,
        );
        let vf = a
            .windows(2)
            .find(|w| w[0] == "-vf")
            .map(|w| w[1].clone())
            .unwrap();
        assert!(
            vf.contains("scale=36:36:force_original_aspect_ratio=decrease"),
            "{vf}"
        );
        assert!(
            !vf.contains("palettegen") && !vf.contains("rgb565le"),
            "{vf}"
        );
        assert!(vf.contains("scale=48:48:flags=neighbor"), "{vf}");

        o.renderer = Renderer::Mosaic { level: 64 };
        let a = ffmpeg_args(
            Path::new("/v.mp4"),
            Path::new("/o/%06d.png"),
            &animated_info(30.0),
            &o,
        );
        let vf = a
            .windows(2)
            .find(|w| w[0] == "-vf")
            .map(|w| w[1].clone())
            .unwrap();
        assert!(
            !vf.contains("palettegen") && !vf.contains("rgb565le"),
            "{vf}"
        );
        assert!(!vf.contains("neighbor"), "{vf}");
        assert!(vf.starts_with("fps=30,"), "{vf}");

        let a = ffmpeg_args(
            Path::new("/s.png"),
            Path::new("/o/%06d.png"),
            &still_info(),
            &o,
        );
        assert!(a.iter().any(|x| x == "-vframes"), "{a:?}");
        assert!(!a.join(" ").contains("fps="), "{a:?}");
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
    fn pixels_frame_wraps_png_as_one_kitty_transmission() {
        let mut o = opts(40);
        o.max_rows = 24;
        o.cell_px_w = 10;
        o.cell_px_h = 20;
        o.renderer = Renderer::Pixels;
        let blob = pixels_frame(b"hello", &o);
        assert!(
            blob.starts_with(b"\x1b_Ga=T,f=100,i=1,p=1,s=400,v=480,c=40,r=24,q=2,m=0;"),
            "{:?}",
            String::from_utf8_lossy(&blob[..blob.len().min(60)])
        );
        assert!(blob.windows(7).any(|w| w == b"aGVsbG8"), "{blob:?}");
        assert!(blob.windows(4).any(|w| w == b"m=0;"), "{blob:?}");
        assert!(blob.ends_with(b"aGVsbG8=\x1b\\\n"), "{blob:?}");
        assert_eq!(blob.iter().filter(|b| **b == b'\n').count(), 1);
    }

    #[test]
    fn pixels_frame_chunks_large_payloads() {
        let mut o = opts(40);
        o.renderer = Renderer::Pixels;
        let png = vec![b'A'; 9000];
        let blob = pixels_frame(&png, &o);
        let chunks = blob.windows(3).filter(|w| *w == b"\x1b_G").count();
        assert!(chunks >= 3, "chunks={chunks}");
        assert!(
            blob.windows(4).any(|w| w == b"m=1;"),
            "no continuation chunk"
        );
        assert!(blob.windows(4).any(|w| w == b"m=0;"), "no final chunk");
        assert!(blob.ends_with(b"\x1b\\\n"));
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
    }

    #[test]
    fn pixels_size_honors_the_height_cap() {
        let mut o = opts(40);
        o.renderer = Renderer::Pixels;
        assert_eq!(pixels_size(&o), (40, 24));
        o.height_cap = Some(6);
        assert_eq!(pixels_size(&o), (40, 6));
        o.rows = Some(9);
        assert_eq!(pixels_size(&o), (40, 9));
    }

    #[test]
    fn pixels_ffmpeg_args_use_the_pixel_box() {
        let mut o = opts(40);
        o.cell_px_w = 10;
        o.cell_px_h = 15;
        o.renderer = Renderer::Pixels;
        let a = ffmpeg_args(
            Path::new("/in.mp4"),
            Path::new("/o/%06d.png"),
            &animated_info(30.0),
            &o,
        );
        assert!(
            a.iter().any(|x| x
                == "fps=30,scale=400:360:force_original_aspect_ratio=decrease,format=rgba,pad=400:360:(ow-iw)/2:0:color=black@0.0"),
            "{a:?}"
        );
    }

    #[test]
    fn pixels_size_is_in_the_fingerprint() {
        let mut a = opts(40);
        a.renderer = Renderer::Pixels;
        a.cell_px_w = 10;
        a.cell_px_h = 15;
        let mut b = a.clone();
        b.cell_px_w = 8;
        assert_ne!(a.fingerprint(), b.fingerprint());
        assert!(
            a.fingerprint().contains("renderer=pixels;enc=png4"),
            "{}",
            a.fingerprint()
        );
        assert_ne!(a.fingerprint(), opts(40).fingerprint());
    }

    fn kitty_dims(bytes: &[u8]) -> (u32, u32) {
        let find_num = |tag: &[u8]| -> u32 {
            let at = bytes
                .windows(tag.len())
                .position(|w| w == tag)
                .unwrap_or_else(|| panic!("{tag:?} missing"));
            let mut value = 0u32;
            let mut i = at + tag.len();
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                value = value * 10 + u32::from(bytes[i] - b'0');
                i += 1;
            }
            value
        };
        (find_num(b",s="), find_num(b",v="))
    }

    fn pixels_render_opts(cols: u16, max_rows: u16) -> RenderOptions {
        use std::os::unix::io::AsRawFd;
        let (cell_px_w, cell_px_h) = std::fs::File::open("/dev/tty")
            .map(|f| crate::tty::cell_px(f.as_raw_fd()))
            .unwrap_or(crate::tty::FALLBACK_CELL_PX);
        let mut o = opts(cols);
        o.max_rows = max_rows;
        o.cell_px_w = cell_px_w;
        o.cell_px_h = cell_px_h;
        o.color = false;
        o.renderer = Renderer::Pixels;
        o
    }

    fn render_one_pixels_frame(src_w: u32, src_h: u32) -> (Vec<u8>, u32, u32) {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("s.png");
        let size = format!("{src_w}x{src_h}");
        let status = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc=size={size}"),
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
        let options = pixels_render_opts(20, 10);
        let (box_w, box_h) = (
            20 * u32::from(options.cell_px_w),
            10 * u32::from(options.cell_px_h),
        );
        render_into(&png, &still_info(), &options, &staging).unwrap();
        (
            fs::read(staging.join("frames/000001.ansi")).unwrap(),
            box_w,
            box_h,
        )
    }

    #[test]
    fn pixels_renders_a_kitty_blob_at_the_pixel_box() {
        let (bytes, box_w, box_h) = render_one_pixels_frame(64, 48);
        if bytes.is_empty() {
            return;
        }
        assert!(bytes.starts_with(b"\x1b_Ga=T,f=100"), "bad intro");
        assert_eq!(kitty_dims(&bytes), (box_w, box_h));
        assert_eq!(bytes.iter().filter(|b| **b == b'\n').count(), 1);
        assert_eq!(bytes.last(), Some(&b'\n'));
    }

    #[test]
    fn pixels_portrait_source_fills_the_box_without_distortion() {
        let (bytes, box_w, box_h) = render_one_pixels_frame(48, 64);
        if bytes.is_empty() {
            return;
        }
        assert!(bytes.starts_with(b"\x1b_Ga=T,f=100"), "bad intro");
        assert_eq!(kitty_dims(&bytes), (box_w, box_h));
    }

    #[test]
    fn tool_versions_are_non_empty() {
        let (converter, ffmpeg) = tool_versions(&Renderer::Converter).unwrap();
        assert!(!converter.is_empty(), "converter version was empty");
        assert!(!ffmpeg.is_empty(), "ffmpeg version was empty");
    }

    #[test]
    fn tool_versions_report_the_active_renderer() {
        let (converter, ffmpeg) = tool_versions(&Renderer::Converter).unwrap();
        assert!(!converter.is_empty() && !ffmpeg.is_empty());
        let (pixels, ffmpeg) = tool_versions(&Renderer::Pixels).unwrap();
        assert_eq!(pixels, "asciifetch-kitty-png-4");
        assert!(!ffmpeg.is_empty());
        if crate::backend::which("chafa").is_none() {
            return;
        }
        let (chafa, ffmpeg) = tool_versions(&Renderer::Chafa {
            symbols: Some("block".into()),
            color: false,
        })
        .unwrap();
        assert!(chafa.to_lowercase().contains("chafa"), "{chafa}");
        assert!(!ffmpeg.is_empty());
    }

    #[test]
    fn renderer_resolution_follows_the_flags() {
        assert_eq!(
            resolve_renderer(RendererChoice::Auto, None, false, false, false, false, None).unwrap(),
            Renderer::Converter
        );
        assert_eq!(
            resolve_renderer(
                RendererChoice::Auto,
                Some("block"),
                false,
                false,
                false,
                false,
                None
            )
            .unwrap(),
            Renderer::Chafa {
                symbols: Some("block".into()),
                color: true
            }
        );
        assert_eq!(
            resolve_renderer(
                RendererChoice::Chafa,
                None,
                false,
                false,
                false,
                false,
                None
            )
            .unwrap(),
            Renderer::Chafa {
                symbols: None,
                color: true
            }
        );
        assert_eq!(
            resolve_renderer(RendererChoice::Chafa, None, false, true, false, false, None).unwrap(),
            Renderer::Chafa {
                symbols: Some("braille".into()),
                color: false
            }
        );
        assert_eq!(
            resolve_renderer(RendererChoice::Chafa, None, false, false, true, false, None).unwrap(),
            Renderer::Chafa {
                symbols: None,
                color: false
            }
        );
        assert_eq!(
            resolve_renderer(
                RendererChoice::Converter,
                None,
                false,
                false,
                false,
                false,
                None
            )
            .unwrap(),
            Renderer::Converter
        );
    }

    #[test]
    fn renderer_resolution_rejects_ramp_and_converter_conflicts() {
        let ramp = resolve_renderer(RendererChoice::Chafa, None, true, false, false, false, None)
            .unwrap_err();
        assert!(ramp.contains("--chars"), "{ramp}");
        assert!(ramp.contains("--symbols"), "{ramp}");

        let converter = resolve_renderer(
            RendererChoice::Converter,
            Some("block"),
            false,
            false,
            false,
            false,
            None,
        )
        .unwrap_err();
        assert!(converter.contains("--renderer"), "{converter}");

        let auto = resolve_renderer(
            RendererChoice::Auto,
            Some("block"),
            true,
            false,
            false,
            false,
            None,
        )
        .unwrap_err();
        assert!(auto.contains("--chars"), "{auto}");
    }

    #[test]
    fn renderer_resolution_handles_pixels() {
        assert_eq!(
            resolve_renderer(RendererChoice::Auto, None, false, false, false, true, None).unwrap(),
            Renderer::Pixels
        );
        assert_eq!(
            resolve_renderer(RendererChoice::Chafa, None, false, false, false, true, None).unwrap(),
            Renderer::Pixels
        );
        let converter = resolve_renderer(
            RendererChoice::Converter,
            None,
            false,
            false,
            false,
            true,
            None,
        )
        .unwrap_err();
        assert!(converter.contains("--pixels"), "{converter}");
        let ramp = resolve_renderer(RendererChoice::Auto, None, true, false, false, true, None)
            .unwrap_err();
        assert!(ramp.contains("--chars"), "{ramp}");
    }

    #[test]
    fn chafa_args_pin_size_symbols_and_politeness() {
        let mut o = opts(40);
        o.renderer = Renderer::Chafa {
            symbols: Some("block".into()),
            color: true,
        };
        let a = chafa_args(Path::new("/f.png"), &o);
        assert_eq!(a[0], "/f.png");
        for pair in [
            ["-f", "symbols"],
            ["-O", "0"],
            ["--probe", "off"],
            ["--animate", "off"],
            ["--relative", "off"],
            ["--polite", "on"],
            ["--margin-bottom", "0"],
            ["--margin-right", "0"],
            ["--size", "40x24"],
            ["--view-size", "40x24"],
            ["--symbols", "block"],
            ["-c", "full"],
        ] {
            assert!(
                a.windows(2).any(|w| w[0] == pair[0] && w[1] == pair[1]),
                "missing {} {} in {a:?}",
                pair[0],
                pair[1]
            );
        }
        assert!(a.contains(&"--fg-only".to_string()));
        assert!(!a.contains(&"--stretch".to_string()));

        o.rows = Some(6);
        let a = chafa_args(Path::new("/f.png"), &o);
        assert!(a.windows(2).any(|w| w[0] == "--size" && w[1] == "40x6"));
        assert!(a.contains(&"--stretch".to_string()));

        o.rows = None;
        o.height_cap = Some(6);
        let a = chafa_args(Path::new("/f.png"), &o);
        assert!(a.windows(2).any(|w| w[0] == "--size" && w[1] == "40x6"));
        assert!(!a.contains(&"--stretch".to_string()));

        o.height_cap = None;
        o.renderer = Renderer::Chafa {
            symbols: None,
            color: false,
        };
        let a = chafa_args(Path::new("/f.png"), &o);
        assert!(a.windows(2).any(|w| w[0] == "-c" && w[1] == "none"));
        assert!(!a.contains(&"--fg-only".to_string()));
        assert!(!a.contains(&"--symbols".to_string()));

        o.renderer = Renderer::Chafa {
            symbols: None,
            color: true,
        };
        let a = chafa_args(Path::new("/f.png"), &o);
        assert!(a.windows(2).any(|w| w[0] == "-c" && w[1] == "full"));
        assert!(a.contains(&"--fg-only".to_string()));
        assert!(!a.contains(&"--symbols".to_string()));
    }

    #[test]
    fn mosaic_chafa_args_are_solid_tiles_in_full_colour() {
        let mut o = opts(80);
        o.src_w = 640;
        o.src_h = 640;
        o.renderer = Renderer::Mosaic { level: 8 };
        let a = chafa_args(Path::new("/f.png"), &o);

        assert!(
            a.windows(2).any(|w| w[0] == "--symbols" && w[1] == "solid"),
            "{a:?}"
        );
        assert!(
            a.windows(2).any(|w| w[0] == "-c" && w[1] == "full"),
            "{a:?}"
        );
        assert!(a.contains(&"--fg-only".to_string()), "{a:?}");
        assert!(a.contains(&"--stretch".to_string()), "{a:?}");
        assert!(
            a.windows(2).any(|w| w[0] == "--size" && w[1] == "48x24"),
            "{a:?}"
        );
        assert!(
            a.windows(2)
                .any(|w| w[0] == "--view-size" && w[1] == "48x24"),
            "{a:?}"
        );
    }

    #[test]
    fn chafa_size_is_part_of_the_fingerprint() {
        let mut base = opts(40);
        base.renderer = Renderer::Chafa {
            symbols: Some("block".into()),
            color: true,
        };
        let mut shorter = base.clone();
        shorter.max_rows = 12;
        assert_ne!(base.fingerprint(), shorter.fingerprint());

        assert_ne!(opts(40).fingerprint(), base.fingerprint());

        let mut braille = base.clone();
        braille.renderer = Renderer::Chafa {
            symbols: Some("braille".into()),
            color: true,
        };
        assert_ne!(base.fingerprint(), braille.fingerprint());

        let mut mono = base.clone();
        mono.renderer = Renderer::Chafa {
            symbols: Some("block".into()),
            color: false,
        };
        assert_ne!(base.fingerprint(), mono.fingerprint());
    }

    #[test]
    fn chafa_renders_frames_within_the_requested_width() {
        if crate::backend::which("chafa").is_none() {
            eprintln!("skipping chafa render test: chafa is not on PATH");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("s.png");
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

        let mut options = opts(20);
        options.src_w = 64;
        options.src_h = 48;
        options.max_rows = 10;
        options.color = false;
        options.renderer = Renderer::Chafa {
            symbols: Some("block".into()),
            color: false,
        };
        render_into(&png, &still_info(), &options, &staging).unwrap();

        let text = fs::read_to_string(staging.join("frames/000001.ansi")).unwrap();
        let lines = crate::frames::split_lines(&text);
        assert!(!lines.is_empty());
        for line in &lines {
            assert!(!line.is_empty(), "empty chafa line");
            assert!(
                crate::ansi::visible_width(line) <= 20,
                "line wider than 20: {line:?}"
            );
        }
        assert!(
            lines.len() <= 10,
            "chafa emitted {} rows, cap is 10",
            lines.len()
        );
    }

    #[test]
    fn golden_first_frame_matches_the_committed_snapshot() {
        // The snapshot pins the renderer's exact ANSI output. A different
        // `ascii-image-converter` may legitimately shift colours or spacing,
        // so the test only runs against the pinned version.
        let (converter, _) = tool_versions(&Renderer::Converter).unwrap();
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
            renderer: Renderer::Converter,
            max_rows: 24,
            cell_px_w: 10,
            cell_px_h: 15,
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

    #[test]
    fn mosaic_levels_resolve_to_the_mosaic_renderer() {
        for level in [8u8, 16, 32, 64] {
            let r = resolve_renderer(
                RendererChoice::Auto,
                None,
                false,
                false,
                false,
                false,
                Some(level),
            )
            .unwrap();
            assert_eq!(r, Renderer::Mosaic { level });
        }
        assert_eq!(
            resolve_renderer(RendererChoice::Auto, None, false, false, false, false, None).unwrap(),
            Renderer::Converter
        );
    }

    #[test]
    fn mosaic_conflicts_are_usage_errors() {
        let call =
            |symbols: Option<&str>, ramp: bool, braille: bool, grayscale: bool, pixels: bool| {
                resolve_renderer(
                    RendererChoice::Auto,
                    symbols,
                    ramp,
                    braille,
                    grayscale,
                    pixels,
                    Some(8),
                )
            };
        assert!(
            call(None, false, false, false, true)
                .unwrap_err()
                .contains("--pixels")
        );
        assert!(
            call(Some("block"), false, false, false, false)
                .unwrap_err()
                .contains("--symbols")
        );
        assert!(
            call(None, true, false, false, false)
                .unwrap_err()
                .contains("--chars")
        );
        assert!(
            call(None, false, true, false, false)
                .unwrap_err()
                .contains("--braille")
        );
        assert!(
            call(None, false, false, true, false)
                .unwrap_err()
                .contains("--grayscale")
        );
        let err = resolve_renderer(
            RendererChoice::Converter,
            None,
            false,
            false,
            false,
            false,
            Some(8),
        )
        .unwrap_err();
        assert!(err.contains("--mosaic needs the chafa renderer"), "{err}");
    }

    #[test]
    fn mosaic_size_is_level_independent() {
        // The level picks the colour budget only; every level draws at the
        // default (resolved) size.
        let mut o = opts(80);
        for level in [8u8, 16, 32, 64] {
            o.renderer = Renderer::Mosaic { level };
            assert_eq!(mosaic_size(&o), (80, 17), "level {level}");
        }
    }

    #[test]
    fn mosaic_content_follows_the_density_ladder() {
        // The view (footprint) is level-independent; the content grid the
        // raster is sampled at is not: coarser levels sample fewer pixels
        // and let the neighbour upscale magnify them into chunky tiles.
        let mut o = opts(80);
        for (level, cols, rows) in [(8u8, 20u16, 4u16), (16, 40, 8), (32, 60, 13), (64, 80, 17)] {
            o.renderer = Renderer::Mosaic { level };
            assert_eq!(mosaic_content(&o), (cols, rows), "level {level}");
        }

        // Narrow views keep a minimum content size so a picture remains.
        let mut o = opts(30);
        o.renderer = Renderer::Mosaic { level: 8 };
        assert_eq!(mosaic_content(&o), (16, 3));
    }

    #[test]
    fn mosaic_size_clamps_and_respects_the_row_cap() {
        let mut o = opts(30);
        o.renderer = Renderer::Mosaic { level: 64 };
        assert_eq!(mosaic_size(&o).0, 30, "never wider than the terminal");
        o.renderer = Renderer::Mosaic { level: 8 };
        assert_eq!(mosaic_size(&o).0, 30, "low levels keep the full width too");

        let mut o = opts(80);
        o.renderer = Renderer::Mosaic { level: 64 };
        o.height_cap = Some(8);
        assert_eq!(
            mosaic_size(&o),
            (37, 8),
            "row cap shrinks the columns to fit at the source aspect"
        );

        let mut o = opts(80);
        o.src_w = 1080;
        o.src_h = 2560;
        o.renderer = Renderer::Mosaic { level: 64 };
        assert_eq!(
            mosaic_size(&o),
            (20, 24),
            "portrait sources fit the terminal rows at their aspect"
        );
    }

    #[test]
    fn mosaic_fingerprint_tracks_level_and_size() {
        let mut o = opts(80);
        o.renderer = Renderer::Mosaic { level: 8 };
        let eight = o.fingerprint();
        assert!(
            eight.contains("renderer=mosaic;level=8;enc=mosaic-6;size=80x17"),
            "{eight}"
        );
        o.renderer = Renderer::Mosaic { level: 16 };
        assert_ne!(eight, o.fingerprint());
        o.renderer = Renderer::Mosaic { level: 8 };
        assert_eq!(eight, o.fingerprint());
    }

    #[test]
    fn mosaic_uses_chafa_and_reports_its_version() {
        let r = Renderer::Mosaic { level: 8 };
        assert_eq!(r.program(), "chafa");
        assert!(r.uses_chafa());
        assert!(!Renderer::Converter.uses_chafa());
        assert!(!Renderer::Pixels.uses_chafa());
    }
}
