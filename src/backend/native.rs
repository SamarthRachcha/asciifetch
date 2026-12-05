//! Native backend: argv for the patched fastfetch (`fastfetch-anim`).

use std::path::Path;

use crate::manifest::Manifest;
use crate::render::fps_label;

/// fastfetch argv for playing the cached render in `dir`.
///
/// Flags are `--logo-…` because the patched fastfetch routes them through
/// `ffOptionsParseLogoCommandLine`. The order is fixed so tests and the C side
/// agree: source, rate, dynamic interval, info interval, finite loops, then the
/// caller's passthrough arguments verbatim.
pub fn args(
    dir: &Path,
    manifest: &Manifest,
    info_interval_ms: u64,
    loops: u32,
    passthrough: &[String],
) -> Vec<String> {
    let mut args = Vec::with_capacity(10 + passthrough.len());
    args.push("--logo-ascii-anim".to_string());
    args.push(dir.to_string_lossy().into_owned());

    args.push("--logo-ascii-anim-fps".to_string());
    args.push(fps_label(manifest.fps));

    // A still has no timer: omitting --dynamic-interval makes fastfetch print
    // the single frame once and exit instead of entering its dynamic loop.
    if manifest.fps > 0.0 {
        // The design pins `ceil(1000/fps)` so the loop never runs faster than
        // the frame rate; the elapsed-time tick drops frames if it runs slower.
        let interval = (1000.0 / f64::from(manifest.fps)).ceil() as u64;
        args.push("--dynamic-interval".to_string());
        args.push(interval.max(1).to_string());
    }

    args.push("--logo-ascii-anim-info-interval".to_string());
    args.push(info_interval_ms.to_string());

    // Finite loops only matter while animating; a still is always one frame.
    if manifest.fps > 0.0 && loops > 0 {
        args.push("--logo-ascii-anim-loop".to_string());
        args.push(loops.to_string());
    }

    args.extend(passthrough.iter().cloned());
    args
}
