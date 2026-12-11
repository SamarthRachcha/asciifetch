use std::process::Command;

fn bin() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_asciifetch"));
    // A path that does not exist, so a developer's real config never changes
    // these results. Config tests override this with their own tempdir.
    command.env(
        "XDG_CONFIG_HOME",
        std::env::temp_dir().join("asciifetch-cli-tests-no-config"),
    );
    command
}

fn config_dir(dir: &std::path::Path) {
    let asciifetch = dir.join("asciifetch");
    std::fs::create_dir_all(&asciifetch).unwrap();
}

#[test]
fn help_lists_every_documented_flag() {
    let out = bin().arg("--help").output().unwrap();
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("INPUT"), "help did not mention INPUT:\n{s}");
    for flag in [
        "-W, --width",
        "-H, --height",
        "--fps",
        "--loop <",
        "-C, --color",
        "-g, --grayscale",
        "-m, --map",
        "-b, --braille",
        "--info-interval <",
        "--fastfetch-args",
        "--backend",
        "--no-key-exit",
        "--no-cache",
        "--clear-cache",
        "--cache-max-size",
        "--no-fetch",
        "-v, --version",
        "--full",
        "--strip",
        "--stop",
        "--strip-rows",
        "--chars <",
        "--renderer <",
        "--symbols <",
        "--pixels",
        "--mosaic <",
    ] {
        assert!(s.contains(flag), "help did not mention `{flag}`:\n{s}");
    }
    assert!(
        !s.contains("--info-interval-ms"),
        "the derived field name leaked into the flag surface:\n{s}"
    );
}

#[test]
fn no_cache_in_strip_mode_is_a_usage_error_for_animations() {
    let output = bin()
        .args(["example.mp4", "--strip", "--no-cache"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn no_cache_with_the_default_is_a_usage_error_for_animations() {
    let output = bin().args(["example.mp4", "--no-cache"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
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
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("nope.mp4"),
        "stderr did not name the missing file: {err}"
    );
    assert_eq!(err.lines().count(), 1, "expected exactly one line: {err}");
}

#[test]
fn a_corrupt_input_fails_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.mp4");
    std::fs::write(&bad, b"not a video").unwrap();
    let out = bin().arg(&bad).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    // The failure must come from probing, not from the tty guard: with piped
    // output a tty error would otherwise make this test pass for the wrong
    // reason even if the probe ran after `Terminal::enter`.
    assert!(
        err.contains("ffprobe"),
        "expected a probe failure naming ffprobe: {err}"
    );
    assert!(
        !err.contains("interactive terminal"),
        "the input was never probed: {err}"
    );
    assert_eq!(err.lines().count(), 1, "expected exactly one line: {err}");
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

#[test]
fn info_interval_is_the_documented_name() {
    // A valid booleans-only invocation would still fail on the missing file,
    // which is enough to prove parsing succeeded.
    let out = bin()
        .args(["--info-interval", "500", "/nonexistent/nope.mp4"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("nope.mp4"));

    let out = bin()
        .args(["--info-interval-ms", "500", "/nonexistent/nope.mp4"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn chafa_flags_conflict_as_documented() {
    for args in [
        vec![
            "example.mp4",
            "--renderer",
            "converter",
            "--symbols",
            "block",
        ],
        vec!["example.mp4", "--renderer", "chafa", "--chars", "kanji"],
        vec!["example.mp4", "--renderer", "chafa", "-m", " .#"],
        vec!["example.mp4", "--symbols", "block", "-m", " .#"],
        vec!["example.mp4", "--symbols", "block", "-b"],
    ] {
        let out = bin().args(&args).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected a usage error for {args:?}:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn mosaic_flags_conflict_as_documented() {
    for args in [
        vec!["example.mp4", "--mosaic", "8", "--pixels"],
        vec!["example.mp4", "--mosaic", "8", "--symbols", "block"],
        vec!["example.mp4", "--mosaic", "8", "-m", " .#"],
        vec!["example.mp4", "--mosaic", "8", "--chars", "kanji"],
        vec!["example.mp4", "--mosaic", "8", "-b"],
        vec!["example.mp4", "--mosaic", "8", "-g"],
        vec!["example.mp4", "--mosaic", "8", "--renderer", "converter"],
    ] {
        let out = bin().args(&args).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected a usage error for {args:?}:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn an_invalid_mosaic_level_is_a_usage_error() {
    let out = bin()
        .args(["example.mp4", "--mosaic", "12"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("8, 16, 32, 64"), "{err}");
}

#[test]
fn pixels_in_strip_mode_is_a_usage_error() {
    // example.mp4 in the repo root is probeable, so this reaches the
    // post-probe mode check without needing a render.
    let out = bin()
        .args(["example.mp4", "--pixels", "--strip"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--pixels"));
}

#[test]
fn a_corrupt_input_with_pixels_is_a_probe_error_not_a_mode_error() {
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.mp4");
    std::fs::write(&bad, b"garbage").unwrap();
    let out = bin()
        .args([bad.to_str().unwrap(), "--pixels"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn an_unknown_chars_name_is_a_usage_error() {
    let out = bin()
        .args(["example.mp4", "--chars", "nope"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    for name in ["ascii", "blocks", "kana", "kanji", "emoji"] {
        assert!(err.contains(name), "missing built-in `{name}`: {err}");
    }
}

#[test]
fn config_defined_ramps_are_listed_in_the_unknown_name_error() {
    let dir = tempfile::tempdir().unwrap();
    config_dir(dir.path());
    std::fs::write(
        dir.path().join("asciifetch/config.json"),
        r#"{"chars":{"mykanji":"　丶小木森"}}"#,
    )
    .unwrap();

    let out = bin()
        .env("XDG_CONFIG_HOME", dir.path())
        .args(["example.mp4", "--chars", "nope"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("mykanji"), "config name missing: {err}");
}

#[test]
fn an_invalid_config_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    config_dir(dir.path());
    let path = dir.path().join("asciifetch/config.json");
    std::fs::write(&path, b"{ nope").unwrap();

    let out = bin()
        .env("XDG_CONFIG_HOME", dir.path())
        .args(["example.mp4", "--chars", "kanji"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&path.display().to_string()),
        "config path missing: {err}"
    );
}
