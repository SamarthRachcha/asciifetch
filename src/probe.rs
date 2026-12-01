use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use std::path::Path;
use std::process::Command;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum MediaKind {
    Still,
    Animated,
}

#[derive(Debug, PartialEq)]
pub struct MediaInfo {
    pub kind: MediaKind,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub duration_ms: u64,
}

#[derive(Deserialize)]
struct ProbeOutput {
    #[serde(default)]
    streams: Vec<Stream>,
    format: Option<Format>,
}

#[derive(Deserialize)]
struct Stream {
    codec_type: String,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
    avg_frame_rate: Option<String>,
    duration: Option<String>,
    nb_frames: Option<String>,
}

#[derive(Deserialize)]
struct Format {
    duration: Option<String>,
}

/// Parse ffprobe's JSON output (see `probe` for the exact invocation).
pub fn parse_ffprobe_json(json: &str) -> Result<MediaInfo> {
    let output: ProbeOutput = serde_json::from_str(json).context("invalid ffprobe JSON output")?;

    let stream = output
        .streams
        .iter()
        .find(|s| s.codec_type == "video")
        .context("no video stream found in media input")?;

    let fps = stream
        .avg_frame_rate
        .as_deref()
        .map(parse_frame_rate)
        .unwrap_or(0.0);

    let duration_secs = stream
        .duration
        .as_deref()
        .and_then(parse_seconds)
        .filter(|secs| *secs > 0.0)
        .or_else(|| {
            output
                .format?
                .duration
                .as_deref()
                .and_then(parse_seconds)
                .filter(|secs| *secs > 0.0)
        });
    let duration_ms = duration_secs.map_or(0, |s| (s * 1000.0).round() as u64);

    let nb_frames = stream
        .nb_frames
        .as_deref()
        .and_then(|s| s.trim().parse::<u64>().ok());
    let animated = match nb_frames {
        Some(frames) => frames > 1,
        None => duration_ms > 0 && fps > 0.0,
    };
    let kind = if animated {
        MediaKind::Animated
    } else {
        MediaKind::Still
    };
    let fps = if animated { fps } else { 0.0 };

    Ok(MediaInfo {
        kind,
        width: stream.width,
        height: stream.height,
        fps,
        duration_ms,
    })
}

/// Probe a media file by running `ffprobe` directly (no shell involved).
pub fn probe(path: &Path) -> Result<MediaInfo> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_streams",
            "-show_format",
        ])
        .arg(path)
        .output()
        .with_context(|| format!("failed to run ffprobe for {}", path.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        if detail.is_empty() {
            bail!(
                "ffprobe exited with {} for {}",
                output.status,
                path.display()
            );
        }
        bail!("ffprobe failed for {}: {detail}", path.display());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_ffprobe_json(&stdout)
        .map_err(|err| anyhow!("failed to probe {}: {err:#}", path.display()))
}

/// Parse an ffprobe frame rate such as `"30/1"` or `"30000/1001"`.
fn parse_frame_rate(rate: &str) -> f32 {
    let rate = rate.trim();
    match rate.split_once('/') {
        Some((n, d)) => {
            let (Ok(n), Ok(d)) = (n.trim().parse::<f64>(), d.trim().parse::<f64>()) else {
                return 0.0;
            };
            if d == 0.0 { 0.0 } else { (n / d) as f32 }
        }
        None => rate.parse().unwrap_or(0.0),
    }
}

/// Parse a duration in seconds, rejecting negative or non-finite values.
fn parse_seconds(secs: &str) -> Option<f64> {
    let secs = secs.trim().parse::<f64>().ok()?;
    (secs.is_finite() && secs >= 0.0).then_some(secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn parses_a_video_stream() {
        let json = r#"{"streams":[{"codec_type":"video","width":2560,"height":1080,"avg_frame_rate":"30/1","duration":"10.400000"}],"format":{"duration":"10.400000"}}"#;
        let m = parse_ffprobe_json(json).unwrap();
        assert_eq!(m.kind, MediaKind::Animated);
        assert_eq!((m.width, m.height), (2560, 1080));
        assert_eq!(m.fps, 30.0);
        assert_eq!(m.duration_ms, 10_400);
    }

    #[test]
    fn a_png_is_still_despite_nominal_frame_rate() {
        let json = r#"{"streams":[{"codec_name":"png","codec_type":"video","width":320,"height":240,"avg_frame_rate":"25/1"}],"format":{"format_name":"png_pipe"}}"#;
        let m = parse_ffprobe_json(json).unwrap();
        assert_eq!(m.kind, MediaKind::Still);
        assert_eq!(m.fps, 0.0);
        assert_eq!(m.duration_ms, 0);
    }

    #[test]
    fn a_gif_without_nb_frames_is_animated() {
        let json = r#"{"streams":[{"codec_type":"video","width":64,"height":64,"avg_frame_rate":"10/1","duration":"0.400000"}],"format":{"duration":"0.400000"}}"#;
        let m = parse_ffprobe_json(json).unwrap();
        assert_eq!(m.kind, MediaKind::Animated);
        assert_eq!(m.fps, 10.0);
        assert_eq!(m.duration_ms, 400);
    }

    #[test]
    fn falls_back_to_format_duration() {
        let json = r#"{"streams":[{"codec_type":"video","width":64,"height":64,"avg_frame_rate":"10/1"}],"format":{"duration":"1.500000"}}"#;
        let m = parse_ffprobe_json(json).unwrap();
        assert_eq!(m.duration_ms, 1_500);
    }

    #[test]
    fn zero_stream_duration_falls_back_to_format_duration() {
        let json = r#"{"streams":[{"codec_type":"video","width":64,"height":64,"avg_frame_rate":"10/1","duration":"0.000000"}],"format":{"duration":"2.500000"}}"#;
        let m = parse_ffprobe_json(json).unwrap();
        assert_eq!(m.duration_ms, 2_500);
        assert_eq!(m.kind, MediaKind::Animated);
    }

    #[test]
    fn unparsable_nb_frames_falls_back_to_duration_and_fps() {
        let json = r#"{"streams":[{"codec_type":"video","width":64,"height":64,"avg_frame_rate":"10/1","duration":"1.000000","nb_frames":"N/A"}]}"#;
        let m = parse_ffprobe_json(json).unwrap();
        assert_eq!(m.kind, MediaKind::Animated);
        assert_eq!(m.fps, 10.0);
    }

    #[test]
    fn parses_frame_rates() {
        for (input, expected) in [
            ("30/1", 30.0),
            ("0/0", 0.0),
            ("25/0", 0.0),
            ("30000/1001", 29.97),
            ("N/A", 0.0),
            ("", 0.0),
        ] {
            let actual = parse_frame_rate(input);
            assert!(
                (actual - expected).abs() < 1e-3,
                "parse_frame_rate({input:?}) = {actual}, expected {expected}"
            );
        }
    }

    #[test]
    fn audio_only_input_is_an_error() {
        let json = r#"{"streams":[{"codec_type":"audio","sample_rate":"44100"}],"format":{"duration":"1.000000"}}"#;
        let err = parse_ffprobe_json(json).unwrap_err();
        assert!(
            err.to_string().contains("no video stream"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn malformed_json_is_an_error() {
        assert!(parse_ffprobe_json("not json").is_err());
    }

    #[test]
    fn probes_example_mp4_end_to_end() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("example.mp4");
        assert!(path.exists(), "missing test fixture: {}", path.display());
        let m = probe(&path).unwrap();
        assert_eq!(m.kind, MediaKind::Animated);
        assert_eq!((m.width, m.height), (2560, 1080));
        assert_eq!(m.fps, 30.0);
        assert_eq!(m.duration_ms, 10_400);
    }
}
