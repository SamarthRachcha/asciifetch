# Text-cell mosaic (`--mosaic`) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add `--mosaic 8|16|32|64`, a standalone chunky half-block renderer that works in every playback mode.

**Architecture:** A new `Renderer::Mosaic { level }` variant makes chafa emit `vhalf` half-blocks in full colour from an ffmpeg-produced raster that is exactly one pixel per column and two per row. The level picks a column fraction and a colour budget (256 / RGB565 / true colour / true colour). Frames stay ordinary ANSI, so cache, replay, pinned, strip and `--full` need no new code.

**Tech Stack:** Rust 2024, clap, ffmpeg (raster + colour step), chafa ≥ 1.16 (`vhalf`, `-c full`, `--stretch`).

**Spec:** `docs/superpowers/specs/2026-12-11-text-cells-mosaic-design.md`

## Global Constraints

- No new crates; `Cargo.toml` is unchanged.
- chafa stays optional: required only for chafa-backed modes, missing chafa exits 1 **before** probe/paint.
- Exit 2 for flag conflicts and invalid levels; exit 1 for probe/tool/render failures.
- Manifest schema stays 1; `converter` is a free string.
- Existing cache keys and rendered frames must not change.
- `cargo fmt --check`, full `cargo test`, and `cargo clippy --all-targets -- -D warnings` must pass.
- Frames are ANSI text: never route mosaic through the kitty-graphics path.

## Review Focus

- **Very narrow terminal at level 64** (e.g. 20 cols): must shrink to the available width, never overflow or panic.
- **`--height` below the aspect-derived row count**: must clamp and letterbox, not stretch the tiles.
- **Missing chafa with `--mosaic`**: exit 1 with the install hint before probing or painting.
- **Portrait source at a low level**: rows must follow the source aspect and stay within the terminal, not assume landscape.
- **Same input at two levels**: must produce different cache keys (no frame sharing).
- **`--mosaic 8 --renderer converter`**: clap cannot see the renderer's value, so the resolver must reject it with exit 2.

---

### Task 1: Mosaic renderer skeleton — flag, resolution, sizing, fingerprint

**Files:**
- Modify: `src/cli.rs` (Args field + parser, near `pixels` at ~line 91)
- Modify: `src/render.rs` (`Renderer`, `resolve_renderer`, `program`, `version_args`, `renderer_version`, `renderer_hint`, `fingerprint`, `render_into`, new `mosaic_size`)
- Modify: `src/main.rs:88-103` (pass the flag, extend the chafa preflight)
- Test: `src/render.rs` (`mod tests`), `tests/cli.rs`

**Interfaces:**
- Consumes: nothing.
- Produces:
  - `Renderer::Mosaic { level: u8 }`
  - `Renderer::uses_chafa(&self) -> bool`
  - `resolve_renderer(choice, symbols, has_ramp, braille, grayscale, pixels, mosaic: Option<u8>) -> Result<Renderer, String>` (new last parameter)
  - `mosaic_size(opts: &RenderOptions) -> (u16, u16)` — tile grid `(cols, rows)`
  - `mosaic_columns(level: u8, available: u16) -> u16` (private)

- [ ] **Step 1: Write the failing unit tests** in `src/render.rs`'s `mod tests`

```rust
#[test]
fn mosaic_levels_resolve_to_the_mosaic_renderer() {
    for level in [8u8, 16, 32, 64] {
        let r = resolve_renderer(RendererChoice::Auto, None, false, false, false, false, Some(level))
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
    let call = |symbols: Option<&str>, ramp: bool, braille: bool, grayscale: bool, pixels: bool| {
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
    assert!(call(None, false, false, false, true)
        .unwrap_err()
        .contains("--pixels"));
    assert!(call(Some("block"), false, false, false, false)
        .unwrap_err()
        .contains("--symbols"));
    assert!(call(None, true, false, false, false)
        .unwrap_err()
        .contains("--chars"));
    assert!(call(None, false, true, false, false)
        .unwrap_err()
        .contains("--braille"));
    assert!(call(None, false, false, true, false)
        .unwrap_err()
        .contains("--grayscale"));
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
fn mosaic_size_follows_the_ladder() {
    let mut o = opts(80);
    for (level, cols, rows) in [(8u8, 20u16, 4u16), (16, 40, 8), (32, 60, 13), (64, 80, 17)] {
        o.renderer = Renderer::Mosaic { level };
        assert_eq!(mosaic_size(&o), (cols, rows), "level {level}");
    }
}

#[test]
fn mosaic_size_clamps_and_respects_the_row_cap() {
    let mut o = opts(30);
    o.renderer = Renderer::Mosaic { level: 64 };
    assert_eq!(mosaic_size(&o).0, 30, "never wider than the terminal");
    o.renderer = Renderer::Mosaic { level: 8 };
    assert_eq!(mosaic_size(&o).0, 16, "8-bit keeps its minimum columns");

    let mut o = opts(80);
    o.renderer = Renderer::Mosaic { level: 64 };
    o.height_cap = Some(8);
    assert_eq!(mosaic_size(&o).1, 8, "row cap wins over aspect");

    let mut o = opts(80);
    o.src_w = 1080;
    o.src_h = 2560;
    o.renderer = Renderer::Mosaic { level: 64 };
    assert_eq!(
        mosaic_size(&o),
        (80, 24),
        "portrait sources stay within the terminal rows"
    );
}

#[test]
fn mosaic_fingerprint_tracks_level_and_size() {
    let mut o = opts(80);
    o.renderer = Renderer::Mosaic { level: 8 };
    let eight = o.fingerprint();
    assert!(eight.contains("renderer=mosaic;level=8;enc=mosaic-1;size=20x4"), "{eight}");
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
```

- [ ] **Step 2: Run the tests to confirm they fail**

Run: `cargo test --lib render::tests::mosaic`
Expected: compile error — `Renderer::Mosaic` and `mosaic_size` do not exist.

- [ ] **Step 3: Add the CLI flag**

In `src/cli.rs`, after `pixels`:

```rust
    /// Mosaic mode: chunky half-block tiles at an 8/16/32/64 fidelity level
    #[arg(
        long,
        value_name = "LEVEL",
        value_parser = parse_mosaic_level,
        conflicts_with_all = ["pixels", "map", "chars", "symbols", "braille", "grayscale"]
    )]
    pub mosaic: Option<u8>,
```

and at the bottom of the file:

```rust
/// Accept only the documented mosaic levels; anything else is a usage error.
fn parse_mosaic_level(raw: &str) -> Result<u8, String> {
    match raw {
        "8" | "16" | "32" | "64" => Ok(raw.parse().expect("matched numeric literal")),
        _ => Err("mosaic level must be one of 8, 16, 32, 64".to_string()),
    }
}
```

- [ ] **Step 4: Add the renderer variant and sizing**

In `src/render.rs`:

1. Add `Mosaic { level: u8 }` to `Renderer` with a doc comment naming `--mosaic`.
2. `program()`: `Renderer::Chafa { .. } | Renderer::Pixels | Renderer::Mosaic { .. } => "chafa"`; same for `version_args()`.
3. Add:

```rust
    /// Whether this renderer needs chafa on PATH.
    pub fn uses_chafa(&self) -> bool {
        matches!(self, Renderer::Chafa { .. } | Renderer::Mosaic { .. })
    }
```

4. Add to `resolve_renderer` as the first block, before the pixels checks:

```rust
    if let Some(level) = mosaic {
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
```

5. Add `mosaic` as the seventh parameter of `resolve_renderer` and update every existing call site with `None` (main.rs and the unit tests around lines 1290-1380).

6. Add `mosaic_size` and its helper:

```rust
/// Column count for a level: a fraction of the available width, with a floor
/// so a narrow terminal still shows a picture, and never more than the width.
fn mosaic_columns(level: u8, available: u16) -> u16 {
    let available = available.max(1);
    let (num, den, min_cols): (u32, u32, u16) = match level {
        8 => (1, 4, 16),
        16 => (1, 2, 20),
        32 => (3, 4, 24),
        _ => (1, 1, 32),
    };
    let scaled = (u32::from(available) * num / den) as u16;
    scaled.max(min_cols).min(available)
}

/// Tile grid `(cols, rows)` for the mosaic renderer. One tile is one cell
/// horizontally and a half cell vertically, so rows follow the source aspect
/// at a 2:1 cell aspect and are capped by `-H`/height cap/terminal rows.
pub fn mosaic_size(opts: &RenderOptions) -> (u16, u16) {
    let fallback = || {
        (
            opts.cols.max(1),
            opts.rows.or(opts.height_cap).unwrap_or(opts.max_rows).max(1),
        )
    };
    let Renderer::Mosaic { level } = &opts.renderer else {
        return fallback();
    };
    let cols = mosaic_columns(*level, opts.cols);
    let src_w = u64::from(opts.src_w.max(1));
    let src_h = u64::from(opts.src_h.max(1));
    let by_aspect = (u64::from(cols) * src_h + src_w) / (2 * src_w);
    let cap = u64::from(
        opts.rows
            .or(opts.height_cap)
            .unwrap_or(opts.max_rows)
            .max(1),
    );
    (cols, u16::try_from(by_aspect.clamp(1, cap)).unwrap_or(u16::MAX))
}
```

- [ ] **Step 5: Wire the fingerprint, versions and render dispatch**

In `src/render.rs`:

1. `fingerprint()` — add before the `Chafa` arm:

```rust
            Renderer::Mosaic { level } => {
                let (cols, rows) = mosaic_size(self);
                format!("renderer=mosaic;level={level};enc=mosaic-1;size={cols}x{rows}")
            }
```

2. `renderer_version()` — chafa's version plus the encoder tag, so a chafa upgrade and a tag bump both invalidate:

```rust
        Renderer::Mosaic { .. } => {
            let version = tool_version("chafa", &["--version"])
                .with_context(|| CHAFA_HINT.to_string())?;
            Ok(format!("{version};mosaic-1"))
        }
```

3. `renderer_hint()` — `Renderer::Mosaic { .. } => CHAFA_HINT.to_string()`.
4. `render_into()` — the non-pixels arg match: `Renderer::Mosaic { .. } => chafa_args(png, opts)`. Leave the `Renderer::Pixels` early-return branch untouched.
5. `chafa_args()` — only the size branch for now, so the flag renders at the tile grid:

```rust
    let (width, height, stretch) = match &opts.renderer {
        Renderer::Mosaic { .. } => {
            let (cols, rows) = mosaic_size(opts);
            (cols, rows, true)
        }
        _ => chafa_size(opts),
    };
```

- [ ] **Step 6: Wire main.rs**

- Pass `args.mosaic` as the last argument to `resolve_renderer`.
- Replace the chafa preflight match with `if renderer.uses_chafa() && backend::which("chafa").is_none() { ... }`.

- [ ] **Step 7: Add the CLI tests** in `tests/cli.rs`

Add `"--mosaic <"` to the `help_lists_every_documented_flag` list, then:

```rust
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
```

- [ ] **Step 8: Run the tests**

Run: `cargo test`
Expected: PASS, including the new `mosaic_*` unit tests and both CLI tests.

- [ ] **Step 9: Gates and commit**

```bash
cargo fmt && cargo fmt --check
cargo clippy --all-targets -- -D warnings
git add src/cli.rs src/render.rs src/main.rs tests/cli.rs
git commit -m "feat: add --mosaic renderer skeleton and sizing"
```

---

### Task 2: chafa half-block tiles in full colour

**Files:**
- Modify: `src/render.rs` (`chafa_args`)
- Test: `src/render.rs` (`mod tests`)

**Interfaces:**
- Consumes: `mosaic_size` and `Renderer::Mosaic` from Task 1.
- Produces: chafa argv with `--symbols vhalf`, `-c full`, no `--fg-only`, always `--stretch`, `--size`/`--view-size` equal to the tile grid.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn mosaic_chafa_args_are_half_blocks_in_full_colour() {
    let mut o = opts(80);
    o.src_w = 640;
    o.src_h = 640;
    o.renderer = Renderer::Mosaic { level: 8 };
    let a = chafa_args(Path::new("/f.png"), &o);

    assert!(a.windows(2).any(|w| w[0] == "--symbols" && w[1] == "vhalf"), "{a:?}");
    assert!(a.windows(2).any(|w| w[0] == "-c" && w[1] == "full"), "{a:?}");
    assert!(!a.contains(&"--fg-only".to_string()), "{a:?}");
    assert!(a.contains(&"--stretch".to_string()), "{a:?}");
    assert!(a.windows(2).any(|w| w[0] == "--size" && w[1] == "20x10"), "{a:?}");
    assert!(a.windows(2).any(|w| w[0] == "--view-size" && w[1] == "20x10"), "{a:?}");
}
```

- [ ] **Step 2: Run it to confirm it fails**

Run: `cargo test --lib render::tests::mosaic_chafa_args`
Expected: FAIL — no `vhalf`, `--fg-only` present.

- [ ] **Step 3: Implement the mosaic branches in `chafa_args`**

Replace the single symbols branch and the colour match with:

```rust
    match &opts.renderer {
        Renderer::Mosaic { .. } => args.extend(["--symbols".into(), "vhalf".into()]),
        Renderer::Chafa {
            symbols: Some(symbols),
            ..
        } => args.extend(["--symbols".into(), symbols.clone()]),
        _ => {}
    }
    match &opts.renderer {
        // Half-blocks paint the upper sample as foreground and the lower as
        // background, which needs backgrounds enabled.
        Renderer::Mosaic { .. } => args.extend(["-c".into(), "full".into()]),
        Renderer::Chafa { color: true, .. } => {
            args.extend(["-c".into(), "full".into(), "--fg-only".into()])
        }
        _ => args.extend(["-c".into(), "none".into()]),
    }
```

- [ ] **Step 4: Run the test**

Run: `cargo test --lib render::tests::`
Expected: PASS, and the existing `chafa_args_pin_size_symbols_and_politeness` still passes.

- [ ] **Step 5: Gates and commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add src/render.rs
git commit -m "feat: render mosaic frames as vhalf tiles in full colour"
```

---

### Task 3: ffmpeg raster and per-level colour step

**Files:**
- Modify: `src/render.rs` (`ffmpeg_args`)
- Test: `src/render.rs` (`mod tests`)

**Interfaces:**
- Consumes: `mosaic_size` from Task 1.
- Produces: a `-vf` chain that scales to `cols × rows*2`, pads with black, and applies the level's colour step.

- [ ] **Step 1: Write the failing test**

```rust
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
    let vf = a.windows(2).find(|w| w[0] == "-vf").map(|w| w[1].clone()).unwrap();
    assert_eq!(
        vf,
        "fps=30,scale=20:20:force_original_aspect_ratio=decrease,format=rgb24,\
pad=20:20:(ow-iw)/2:0:color=black,split[a][b];\
[a]palettegen=max_colors=256:stats_mode=single[p];[b][p]paletteuse=dither=none"
    );

    o.renderer = Renderer::Mosaic { level: 16 };
    let a = ffmpeg_args(
        Path::new("/v.mp4"),
        Path::new("/o/%06d.png"),
        &animated_info(30.0),
        &o,
    );
    let vf = a.windows(2).find(|w| w[0] == "-vf").map(|w| w[1].clone()).unwrap();
    assert!(vf.contains("rgb565le"), "{vf}");
    assert!(!vf.contains("palettegen"), "{vf}");

    o.renderer = Renderer::Mosaic { level: 32 };
    let a = ffmpeg_args(
        Path::new("/v.mp4"),
        Path::new("/o/%06d.png"),
        &animated_info(30.0),
        &o,
    );
    let vf = a.windows(2).find(|w| w[0] == "-vf").map(|w| w[1].clone()).unwrap();
    assert!(!vf.contains("palettegen") && !vf.contains("rgb565le"), "{vf}");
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
```

- [ ] **Step 2: Run it to confirm it fails**

Run: `cargo test --lib render::tests::mosaic_ffmpeg_args`
Expected: FAIL — the filter still targets the pixels/converter raster.

- [ ] **Step 3: Implement the mosaic branch in `ffmpeg_args`**

Before the `if opts.renderer == Renderer::Pixels` branch:

```rust
    if let Renderer::Mosaic { level } = &opts.renderer {
        let (cols, rows) = mosaic_size(opts);
        let px_w = u32::from(cols);
        let px_h = u32::from(rows) * 2;
        let base = format!(
            "scale={px_w}:{px_h}:force_original_aspect_ratio=decrease,format=rgb24,\
pad={px_w}:{px_h}:(ow-iw)/2:0:color=black"
        );
        let filter = match *level {
            8 => format!(
                "{base},split[a][b];\
[a]palettegen=max_colors=256:stats_mode=single[p];[b][p]paletteuse=dither=none"
            ),
            16 => format!("{base},format=rgb565le,format=rgb24"),
            _ => base,
        };
        match media.kind {
            MediaKind::Animated => args.push(format!("fps={},{}", fps_label(opts.fps), filter)),
            MediaKind::Still => {
                args.push(filter);
                args.extend(["-vframes".into(), "1".into()]);
            }
        }
        args.extend(["-start_number".into(), "1".into()]);
        args.push(out_pattern.to_string_lossy().into_owned());
        return args;
    }
```

- [ ] **Step 4: Run the test**

Run: `cargo test --lib render::tests::`
Expected: PASS.

- [ ] **Step 5: Verify the filter on real ffmpeg**

```bash
ffmpeg -v error -y -i /tmp/opencode/frame-a.png \
  -vf "scale=20:20:force_original_aspect_ratio=decrease,format=rgb24,pad=20:20:(ow-iw)/2:0:color=black,split[a][b];[a]palettegen=max_colors=256:stats_mode=single[p];[b][p]paletteuse=dither=none" \
  -frames:v 1 /tmp/opencode/check-mosaic.png
```
Expected: exit 0 and a 20×20 PNG.

- [ ] **Step 6: Gates and commit**

```bash
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
git add src/render.rs
git commit -m "feat: build mosaic rasters and per-level colour steps in ffmpeg"
```

---

### Task 4: End-to-end pinned playback over a pty

**Files:**
- Test: `tests/pty.rs`

**Interfaces:**
- Consumes: the completed renderer from Tasks 1-3.
- Produces: proof that mosaic frames pin above the prompt, use half blocks, and fail cleanly without chafa.

- [ ] **Step 1: Write the tests** in `tests/pty.rs`, after `a_wide_ramp_pins_and_stop_releases_it`

```rust
#[test]
fn mosaic_pins_half_block_tiles_and_releases_the_prompt() {
    let h = Harness::new();
    let run = h.start_pin(&["--fps", "2", "--mosaic", "8"]);
    assert!(
        contains_any(&run.bytes, "▄"),
        "no half-block tiles in the pinned fetch:\n{}",
        String::from_utf8_lossy(&run.bytes)
    );
    let stop = h.stop();
    assert!(
        contains(&stop, b"\x1b[r"),
        "region not reset:\n{}",
        String::from_utf8_lossy(&stop)
    );
    assert!(!h.registry().exists());

    let (after, status) = h.run_line("echo AFTER_PROMPT", Duration::from_millis(200));
    assert_eq!(status.code(), Some(0));
    assert!(contains(&after, b"AFTER_PROMPT"));
}

#[test]
fn a_mosaic_request_without_chafa_exits_one_with_a_hint() {
    let h = Harness::new();
    let fixture = h.fixture().to_string_lossy();
    let line = format!(
        "PATH=/nonexistent {} {} --mosaic 8",
        quote(BIN),
        quote(&fixture)
    );
    let (bytes, status) = h.run_line(&line, Duration::from_millis(300));
    assert_eq!(
        status.code(),
        Some(1),
        "missing chafa should be an environment error:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(contains(&bytes, b"chafa"));
}
```

- [ ] **Step 2: Run them**

Run: `cargo test --test pty mosaic`
Expected: PASS. If `▄` is missing, inspect `chafa_args` (Task 2) before touching the renderer.

- [ ] **Step 3: Run the full suite**

Run: `cargo test`
Expected: PASS (unit, CLI, pty).

- [ ] **Step 4: Commit**

```bash
git add tests/pty.rs
git commit -m "test: pin mosaic playback and missing-chafa behaviour over a pty"
```

---

### Task 5: README and real-terminal verification

**Files:**
- Modify: `README.md` (flag summary around line 67; new section after "Pixels mode")

**Interfaces:**
- Consumes: the finished feature.
- Produces: user-facing documentation and a recorded visual check.

- [ ] **Step 1: Add the flag summary line**

After the `--pixels` line in the options list:

```
      --mosaic <LEVEL>    chunky half-block mosaic: 8, 16, 32, or 64
```

- [ ] **Step 2: Add the section** after "Pixels mode (optional)"

```markdown
## Mosaic mode (optional)

`--mosaic 8|16|32|64` redraws the media as chunky half-block tiles — one
cell per block column, two colour samples per cell — instead of glyph art.
Unlike `--pixels`, frames are ordinary text, so it works in every mode:
stills, pinned, `--strip`, and `--full`.

```bash
asciifetch photo.png --mosaic 8       # coarse tiles, 256 colours
asciifetch clip.mp4 --mosaic 16       # pinned, 65k colours
asciifetch clip.mp4 --mosaic 64 --full
```

The level sets both density and colour budget:

| level | width        | colours |
|-------|--------------|---------|
| 8     | ¼ of the terminal | 256, palette sampled from the frame |
| 16    | ½            | 65,536 (RGB565) |
| 32    | ¾            | true colour |
| 64    | full         | true colour |

Needs chafa (the same optional dependency as `--symbols`). Conflicts with
`--pixels`, `--symbols`, `--chars`, `-m/--map`, `-b/--braille`, `-g`, and
`--renderer converter`.
```

- [ ] **Step 3: Verify in real terminals**

Run each in a real Ghostty and a real kitty window:

```bash
asciifetch ~/Downloads/triforce-ocarina-of-time.gif --mosaic 8
asciifetch ~/Downloads/triforce-ocarina-of-time.gif --mosaic 16
asciifetch ~/Downloads/triforce-ocarina-of-time.gif --mosaic 32
asciifetch ~/Downloads/triforce-ocarina-of-time.gif --mosaic 64
asciifetch ~/Downloads/triforce-ocarina-of-time.gif --mosaic 16 --full
asciifetch ~/Downloads/triforce-ocarina-of-time.gif --mosaic 16 --strip
```

Expected: rectangular tiles with hard edges at every level; 8 noticeably
chunkier than 64; colours faithful (no magenta/grey blotches); no shimmer
between frames; the prompt stays usable in pinned mode.

- [ ] **Step 4: Commit**

```bash
git add README.md
git commit -m "docs: document --mosaic and its level ladder"
```
