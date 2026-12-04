use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_asciifetch"))
}

#[test]
fn help_lists_the_input_argument() {
    let out = bin().arg("--help").output().unwrap();
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("INPUT"), "help did not mention INPUT:\n{s}");
    assert!(
        s.contains("--backend"),
        "help did not mention --backend:\n{s}"
    );
    assert!(s.contains("--loop"), "help did not mention --loop:\n{s}");
    assert!(
        s.contains("--cache-max-size"),
        "help did not mention --cache-max-size:\n{s}"
    );
}

#[test]
fn version_exits_zero() {
    let out = bin().arg("-v").output().unwrap();
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(
        s.contains(env!("CARGO_PKG_VERSION")),
        "version output did not contain the package version: {s}"
    );
}

#[test]
fn missing_file_exits_one_with_a_message() {
    let out = bin().arg("/nonexistent/nope.mp4").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("nope.mp4"),
        "stderr did not name the missing file: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_corrupt_input_fails_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.mp4");
    std::fs::write(&bad, b"not a video").unwrap();
    let out = bin().arg(&bad).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.lines().count() <= 3,
        "expected a short error, got: {err}"
    );
}

#[test]
fn an_invalid_cache_size_is_a_usage_error() {
    let out = bin()
        .args(["--cache-max-size", "nope", "/nonexistent/nope.mp4"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "clap should reject the size before running"
    );
}
