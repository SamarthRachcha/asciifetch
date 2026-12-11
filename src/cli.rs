//! Command-line surface. Runtime orchestration lives in `main::run`.

use std::path::PathBuf;

use clap::Parser;

use crate::backend::BackendChoice;

/// Play pre-rendered ASCII beside system information.
#[derive(Debug, Parser)]
#[command(
    name = "asciifetch",
    version,
    about = "Play ASCII art from an image, GIF, or video beside system info",
    disable_version_flag = true
)]
pub struct Args {
    /// Media file to render (image, GIF, or video)
    #[arg(value_name = "INPUT", required_unless_present = "stop")]
    pub input: Option<PathBuf>,

    /// Play animated inputs full-screen (blocking) instead of a pinned fetch
    #[arg(long)]
    pub full: bool,

    /// Keep the animation playing in a live strip below the prompt
    #[arg(long, conflicts_with = "full")]
    pub strip: bool,

    /// Stop the live painter (strip or pinned) on this terminal
    #[arg(long)]
    pub stop: bool,

    /// Art width in character cells (default: auto from the terminal)
    #[arg(short = 'W', long, value_parser = clap::value_parser!(u16).range(1..))]
    pub width: Option<u16>,

    /// Art height in character cells
    #[arg(short = 'H', long, value_parser = clap::value_parser!(u16).range(1..))]
    pub height: Option<u16>,

    /// Height of the live strip in rows (default: half the screen)
    #[arg(long = "strip-rows", value_name = "ROWS", requires = "strip", value_parser = clap::value_parser!(u16).range(3..))]
    pub strip_rows: Option<u16>,

    /// Playback fps (default: source fps, capped at 30)
    #[arg(long, value_parser = parse_fps)]
    pub fps: Option<f32>,

    /// Loops; 0 = infinite (default: infinite; stills print once)
    #[arg(long = "loop")]
    pub loops: Option<u32>,

    /// Truecolor output (the default; -g/-m/-b take precedence)
    #[arg(short = 'C', long)]
    pub color: bool,

    /// Render in grayscale
    #[arg(short = 'g', long)]
    pub grayscale: bool,

    /// Custom character ramp
    #[arg(short = 'm', long, value_name = "STR")]
    pub map: Option<String>,

    /// Named glyph ramp: ascii, blocks, kana, kanji, emoji, or a config name
    #[arg(
        long,
        value_name = "SET",
        conflicts_with_all = ["map", "braille", "symbols"]
    )]
    pub chars: Option<String>,

    /// Use the braille renderer
    #[arg(short = 'b', long)]
    pub braille: bool,

    /// Frame renderer
    #[arg(long, value_enum, default_value = "auto")]
    pub renderer: crate::render::RendererChoice,

    /// chafa symbol expression; implies the chafa renderer
    #[arg(
        long,
        value_name = "EXPR",
        allow_hyphen_values = true,
        conflicts_with_all = ["map", "chars", "braille"]
    )]
    pub symbols: Option<String>,

    /// Show the media itself as real pixels (kitty graphics via chafa)
    #[arg(long, conflicts_with_all = ["map", "chars", "symbols", "braille"])]
    pub pixels: bool,

    /// Mosaic mode: chunky half-block tiles at an 8/16/32/64 fidelity level
    #[arg(
        long,
        value_name = "LEVEL",
        value_parser = parse_mosaic_level,
        conflicts_with_all = ["pixels", "map", "chars", "symbols", "braille", "grayscale"]
    )]
    pub mosaic: Option<u8>,

    /// System-info refresh period in milliseconds
    #[arg(long = "info-interval", value_name = "MS", default_value_t = 1000)]
    pub info_interval_ms: u32,

    /// Extra fastfetch arguments, appended last (split on whitespace)
    #[arg(long, value_name = "ARGS", allow_hyphen_values = true)]
    pub fastfetch_args: Option<String>,

    /// Backend to use
    #[arg(long, value_enum, default_value = "auto")]
    pub backend: BackendChoice,

    /// Ignore keypresses (Ctrl-C still works)
    #[arg(long)]
    pub no_key_exit: bool,

    /// Do not read or write the render cache
    #[arg(long)]
    pub no_cache: bool,

    /// Clear the cache, then continue
    #[arg(long)]
    pub clear_cache: bool,

    /// LRU cache cap, e.g. 2G (binary units)
    #[arg(
        long,
        value_name = "SIZE",
        default_value = "2G",
        value_parser = parse_size
    )]
    pub cache_max_size: u64,

    /// Animation only: no system-info column (forces the compat backend)
    #[arg(long)]
    pub no_fetch: bool,

    /// Print version
    #[arg(short = 'v', long = "version", action = clap::ArgAction::Version)]
    _version: Option<bool>,
}

impl Args {
    /// `--fastfetch-args`, split the way both playback paths pass it on.
    pub fn fastfetch_passthrough(&self) -> Vec<String> {
        self.fastfetch_args
            .as_deref()
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    }
}

/// Parse a byte size such as `512`, `2K`, `64MiB`, or `2G` (binary units).
///
/// A size must be positive; the suffix is case-insensitive and may be written
/// as `K`, `KB`, or `KiB` (and likewise for M/G/T).
pub fn parse_size(raw: &str) -> Result<u64, String> {
    let text = raw.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (digits, suffix) = text.split_at(split);
    if digits.is_empty() {
        return Err(format!("invalid size `{raw}`: expected a number"));
    }
    let value: u64 = digits
        .parse()
        .map_err(|_| format!("invalid size `{raw}`: number is too large"))?;
    let power = match suffix.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 0,
        "k" | "kb" | "kib" => 1,
        "m" | "mb" | "mib" => 2,
        "g" | "gb" | "gib" => 3,
        "t" | "tb" | "tib" => 4,
        _ => return Err(format!("invalid size `{raw}`: unknown unit `{suffix}`")),
    };
    let bytes = value
        .checked_mul(1u64 << (power * 10))
        .ok_or_else(|| format!("invalid size `{raw}`: value is too large"))?;
    if bytes == 0 {
        return Err("cache size must be greater than zero".to_string());
    }
    Ok(bytes)
}

fn parse_fps(raw: &str) -> Result<f32, String> {
    let fps: f32 = raw
        .parse()
        .map_err(|_| format!("invalid fps `{raw}`: expected a number"))?;
    // 0.001 keeps `fps_label` from rounding to an invalid `fps=0` ffmpeg
    // filter; 240 is the patched fastfetch's own upper bound, so a value it
    // would reject never reaches a render.
    if !fps.is_finite() || !(0.001..=240.0).contains(&fps) {
        return Err(format!(
            "invalid fps `{raw}`: must be between 0.001 and 240"
        ));
    }
    Ok(fps)
}

/// Accept only the documented mosaic levels; anything else is a usage error.
fn parse_mosaic_level(raw: &str) -> Result<u8, String> {
    match raw {
        "8" | "16" | "32" | "64" => Ok(raw.parse().expect("matched numeric literal")),
        _ => Err("mosaic level must be one of 8, 16, 32, 64".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_units_are_binary_and_case_insensitive() {
        assert_eq!(parse_size("512").unwrap(), 512);
        assert_eq!(parse_size("2G").unwrap(), 2 * 1024 * 1024 * 1024);
        assert_eq!(parse_size("1KiB").unwrap(), 1024);
        assert_eq!(parse_size("3m").unwrap(), 3 * 1024 * 1024);
        assert_eq!(parse_size("1 TiB").unwrap(), 1024u64.pow(4));
    }

    #[test]
    fn invalid_sizes_are_rejected() {
        assert!(parse_size("").is_err());
        assert!(parse_size("G").is_err());
        assert!(parse_size("0").is_err());
        assert!(parse_size("0G").is_err());
        assert!(parse_size("12X").is_err());
        assert!(parse_size("-1G").is_err());
        assert!(parse_size("999999999999999999999T").is_err());
    }

    #[test]
    fn fps_must_be_positive_and_finite() {
        assert_eq!(parse_fps("29.97").unwrap(), 29.97);
        assert!(parse_fps("0").is_err());
        assert!(parse_fps("0.0001").is_err());
        assert!(parse_fps("-5").is_err());
        assert!(parse_fps("NaN").is_err());
        assert!(parse_fps("inf").is_err());
        assert!(parse_fps("fast").is_err());
        assert!(parse_fps("240").is_ok());
        assert!(parse_fps("240.5").is_err());
    }

    #[test]
    fn info_interval_must_fit_fastfetchs_u32() {
        assert!(
            Args::try_parse_from(["asciifetch", "in.mp4", "--info-interval", "4294967296"])
                .is_err()
        );
    }

    #[test]
    fn every_documented_flag_parses() {
        let args = Args::try_parse_from([
            "asciifetch",
            "in.mp4",
            "-W",
            "40",
            "-H",
            "20",
            "--fps",
            "12.5",
            "--loop",
            "2",
            "-C",
            "-g",
            "-m",
            " .#@",
            "-b",
            "--info-interval",
            "500",
            "--fastfetch-args",
            "--pipe true",
            "--backend",
            "native",
            "--no-key-exit",
            "--no-cache",
            "--clear-cache",
            "--cache-max-size",
            "512M",
            "--no-fetch",
            "--full",
        ])
        .unwrap();
        assert_eq!(args.width, Some(40));
        assert_eq!(args.height, Some(20));
        assert_eq!(args.fps, Some(12.5));
        assert_eq!(args.loops, Some(2));
        assert!(args.color && args.grayscale && args.braille);
        assert_eq!(args.map.as_deref(), Some(" .#@"));
        assert_eq!(args.info_interval_ms, 500);
        assert_eq!(args.fastfetch_args.as_deref(), Some("--pipe true"));
        assert_eq!(args.backend, crate::backend::BackendChoice::Native);
        assert!(args.no_key_exit && args.no_cache && args.clear_cache && args.no_fetch);
        assert_eq!(args.cache_max_size, 512 * 1024 * 1024);
    }

    #[test]
    fn info_interval_is_not_the_derived_ms_name() {
        assert!(
            Args::try_parse_from(["asciifetch", "in.mp4", "--info-interval-ms", "500"]).is_err()
        );
    }

    #[test]
    fn loop_is_the_documented_flag() {
        let args = Args::try_parse_from(["asciifetch", "in.mp4", "--loop", "2"]).unwrap();
        assert_eq!(args.loops, Some(2));
        assert!(Args::try_parse_from(["asciifetch", "in.mp4", "--loops", "2"]).is_err());
        assert_eq!(
            Args::try_parse_from(["asciifetch", "in.mp4"])
                .unwrap()
                .loops,
            None
        );
    }

    #[test]
    fn stop_needs_no_input_and_full_and_strip_rows_conflict() {
        assert!(Args::try_parse_from(["asciifetch", "--stop"]).unwrap().stop);
        assert!(Args::try_parse_from(["asciifetch"]).is_err());
        assert!(Args::try_parse_from(["asciifetch", "in.mp4", "--full", "--strip"]).is_err());
        assert!(Args::try_parse_from(["asciifetch", "in.mp4", "--strip-rows", "10"]).is_err());
        assert_eq!(
            Args::try_parse_from(["asciifetch", "in.mp4", "--strip", "--strip-rows", "10"])
                .unwrap()
                .strip_rows,
            Some(10)
        );
    }

    #[test]
    fn chars_conflicts_with_map_and_braille() {
        assert!(
            Args::try_parse_from(["asciifetch", "in.mp4", "--chars", "kanji", "-m", "x"]).is_err()
        );
        assert!(Args::try_parse_from(["asciifetch", "in.mp4", "--chars", "kanji", "-b"]).is_err());
    }

    #[test]
    fn the_legacy_map_flag_still_parses_with_braille() {
        let args = Args::try_parse_from(["asciifetch", "in.mp4", "-m", " .#", "-b"]).unwrap();
        assert!(args.braille);
        assert_eq!(args.map.as_deref(), Some(" .#"));
    }

    #[test]
    fn renderer_and_symbols_parse_every_documented_value() {
        for value in ["auto", "converter", "chafa"] {
            assert!(
                Args::try_parse_from(["asciifetch", "in.mp4", "--renderer", value]).is_ok(),
                "{value}"
            );
        }
        assert!(Args::try_parse_from(["asciifetch", "in.mp4", "--renderer", "pixels"]).is_err());
        let args = Args::try_parse_from(["asciifetch", "in.mp4", "--symbols", "-braille"]).unwrap();
        assert_eq!(args.symbols.as_deref(), Some("-braille"));
        assert_eq!(args.renderer, crate::render::RendererChoice::Auto);
    }

    #[test]
    fn symbols_conflicts_with_ramps_and_braille() {
        for extra in [
            &["--symbols", "block", "--chars", "kanji"][..],
            &["--symbols", "block", "-m", " .#"][..],
            &["--symbols", "block", "-b"][..],
        ] {
            let mut argv = vec!["asciifetch", "in.mp4"];
            argv.extend(extra);
            assert!(Args::try_parse_from(argv).is_err(), "{extra:?}");
        }
    }

    #[test]
    fn pixels_parses_and_conflicts_with_ramps_and_braille() {
        let args = Args::try_parse_from(["asciifetch", "in.mp4", "--pixels"]).unwrap();
        assert!(args.pixels);
        for extra in [
            &["--pixels", "--chars", "kanji"][..],
            &["--pixels", "-m", " .#"][..],
            &["--pixels", "--symbols", "block"][..],
            &["--pixels", "-b"][..],
        ] {
            let mut argv = vec!["asciifetch", "in.mp4"];
            argv.extend(extra);
            assert!(Args::try_parse_from(argv).is_err(), "{extra:?}");
        }
    }

    #[test]
    fn fastfetch_args_accept_hyphenated_values() {
        let args =
            Args::try_parse_from(["asciifetch", "in.mp4", "--fastfetch-args", "--pipe false"])
                .unwrap();
        assert_eq!(args.fastfetch_args.as_deref(), Some("--pipe false"));
    }
}
