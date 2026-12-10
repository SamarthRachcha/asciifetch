# Sixel Pixels Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add `--sixel`: play stills and `--full` video as real pixels (chafa sixel blobs) in Ghostty instead of glyph art, through the existing extract/render/cache/replay pipeline.

**Architecture:** A third `render::Renderer::Sixel` variant. ffmpeg extracts PNGs at the terminal's real pixel box; chafa (`-f sixels`) turns each into one sixel blob cached as a frame file; the compat backend (forced) replays blobs with info printed below the image. Pinned/strip reject `--sixel` in v1.

**Tech Stack:** Rust (clap, anyhow, rayon), ffmpeg/ffprobe, chafa 1.18.3 (optional, this mode only), tmux/pty test harness.

**Spec:** docs/superpowers/specs/2026-12-10-sixel-pixels-design.md

## Global Constraints

- No new Rust crates. Sixel encoding stays in chafa; asciifetch gains no codec.
- No flags → byte-identical frames and behaviour; the golden first-frame test still pins the default path. `tests/golden/` untouched.
- chafa opt-in only: required only for `--sixel` and the existing symbol-chafa paths. Missing chafa → exit 1 with install hint, **before** probe/cache/paint; never replay stale frames.
- Exit 2: usage, conflicts, `--sixel` in pinned/strip for animations. Exit 1: probe/tool/render failures and missing chafa. Precedence: chafa preflight (1, before probe) → probe (1) → sixel mode rejection (2) → clear-cache side effects.
- Manifest schema stays 1; `converter` field stores the active renderer's version (chafa's for sixel).
- Fingerprint base stays `asciifetch-render-v2`; sixel appends its clause including pixel dimensions (font-size changes must miss the cache).
- Every task ends green: `cargo fmt --check`, full `cargo test`, `cargo clippy --all-targets -- -D warnings`.
- Pinned mode has no `--pin` flag and must not gain one. Legacy `-m`+`-b` (braille wins) unchanged.

## Review Focus

1. **Terminal without sixel (plain pty, dumb TERM):** a reasonable user expects no hang/crash — the blob is ignored/garbled by the terminal and playback still exits cleanly. Pinned by Task 4's pty `--full` test (a pty cannot render sixel).
2. **Corrupt animated input with `--sixel` and no `--full`:** probe fails first, so exit 1 (probe), not exit 2 (mode). Pinned by Task 2's CLI test.
3. **Zero cell-pixel report (`ws_xpixel`/`ws_ypixel` = 0, pty/some tmux):** fallback cell 10×15 is used and is part of the fingerprint, so cache keys stay deterministic across runs. Pinned by Task 3's `tty::cell_px` unit test and fingerprint test.
4. **Portrait source in a landscape box:** aspect preserved, raster fits the pixel box, height > width. Pinned by Task 3's gated render test (48×64 source).
5. **Ctrl-C / keypress quit mid-sixel-frame in `--full`:** terminal restored (cursor visible again, alt screen left) with the existing exit-code semantics. Pinned by Task 4's pty test asserting restore sequences in captured output.

---

### Task 1: Spike — verify chafa sixel in Ghostty (gate)

No product code. This task decides whether Approach B lives; if the spike
fails in Ghostty, STOP and return to the spec (Approach A) instead of
building on sand.

**Files:**
- Modify: `docs/superpowers/specs/2026-12-10-sixel-pixels-design.md` (append "Spike findings")

**Interfaces:**
- Produces: recorded answers to (a) renders in Ghostty at expected size?,
  (b) cursor position after blob + trailing newline (top row, or below
  image?), (c) terminal rows occupied vs `ceil(H / cell_px_h)`,
  (d) behaviour inside a tmux pane (passthrough on/off),
  (e) the exact chafa argv that pins pixel dimensions deterministically
  when stdout is redirected to a file.
- Consumed by: Task 3 (`sixel_args` argv), Task 4 (paint strategy:
  natural flow vs CUP-down by `sixel_rows`).

- [ ] **Step 1: Generate a sample frame and its sixel blob**

```bash
ffmpeg -v error -f lavfi -i testsrc=size=320x240 -vframes 1 -y /tmp/opencode/spike.png
chafa -f sixels --size 40x20 /tmp/opencode/spike.png > /tmp/opencode/spike.six
head -c 90 /tmp/opencode/spike.six | cat -v
```

Expected: one blob starting `ESC[?25l`, `ESC P0;1;0q`, raster `"1;1;W;H`,
ending `ESC \` + `ESC[?25h`, exactly one trailing newline (verified
during design; re-confirm).

- [ ] **Step 2: USER runs it in Ghostty directly (outside tmux)**

Run in a Ghostty window: `cat /tmp/opencode/spike.six` then a text line
`echo AFTER`. Record: image visible? at what size? is `AFTER` below the
image, or overprinted on it? How many rows does the image occupy?

- [ ] **Step 3: USER repeats inside tmux**

Same command in a tmux pane (default tmux 3.8 settings; then with
`set -g allow-passthrough on` if the first attempt shows nothing/garbage).
Record which settings render, if any.

- [ ] **Step 4: Determine deterministic pixel sizing**

Try candidate invocations writing to a **file** (stdout redirected), e.g.
`--size {cols}x{rows}` (cells → chafa tty query/fallback),
`--scale max`, and any explicit pixel-size flag chafa offers
(`chafa --help`). Pick the argv whose raster `"1;1;W;H` exactly equals
the requested pixel box in both tty and redirected cases. If none does,
use cells `--size` and let chafa's cell query define the box — then the
fingerprint's `px=` clause records chafa's raster instead (Task 3
adjusts accordingly; note it in findings).

- [ ] **Step 5: Record findings and commit**

Append a "Spike findings" section to the spec answering (a)–(e) plus the
chosen argv verbatim. Gate: if (a) fails in Ghostty direct, stop the plan
and report back.

```bash
git add docs/superpowers/specs/2026-12-10-sixel-pixels-design.md
git commit -m "docs: record sixel spike findings"
```

---

### Task 2: CLI surface, renderer resolution, mode rejection

**Files:**
- Modify: `src/cli.rs` (Args.sixel + conflicts; parse tests)
- Modify: `src/render.rs` (Renderer::Sixel, resolve_renderer signature, CHAFA_HINT text; unit tests)
- Modify: `src/main.rs` (preflight matches Sixel; mode rejection after probe)
- Modify: `tests/cli.rs` (exit-code tests)
- Test: `src/render.rs` tests, `src/cli.rs` tests, `tests/cli.rs`

**Interfaces:**
- Consumes: nothing (first code task).
- Produces:
  - `cli::Args.sixel: bool` —`#[arg(long, conflicts_with_all = ["map", "chars", "symbols", "braille"])]`
  - `render::Renderer::Sixel` (add variant; `program()` → `"chafa"`, `version_args()` → `&["--version"]`)
  - `render::resolve_renderer(choice, symbols, has_ramp, braille, grayscale, sixel: bool) -> Result<Renderer, String>` — new last param. Rules, in order: (1) `sixel && choice == Converter` → Err `"--sixel needs the chafa renderer; drop --renderer converter or use --renderer chafa"`; (2) `sixel && (has_ramp || braille || symbols.is_some())` → Err (defensive; clap prevents) `"--renderer chafa cannot be combined with --chars/--map; use --symbols, or drop --renderer chafa"` (existing ramp message); (3) `sixel` → `Ok(Renderer::Sixel)`; (4) existing rules unchanged.
  - `render::CHAFA_HINT` new text: `"chafa is required for --symbols/--renderer chafa/--sixel (install chafa, or drop the flag)"`
  - In `main::run`, after `probe` and the `animated`/`strip_mode`/`pinned` computation, before the `--no-cache` check and any clear-cache:
    `if matches!(renderer, render::Renderer::Sixel) && (pinned || strip_mode) { eprintln!("asciifetch: --sixel needs --full (stills print once)"); return Ok(2); }`
  - Preflight condition becomes `matches!(renderer, Renderer::Chafa{..} | Renderer::Sixel)`.

- [ ] **Step 1: Write failing tests**

In `src/render.rs` tests, extend `renderer_resolution_*`:

```rust
#[test]
fn renderer_resolution_handles_sixel() {
    assert_eq!(
        resolve_renderer(RendererChoice::Auto, None, false, false, false, true).unwrap(),
        Renderer::Sixel
    );
    assert_eq!(
        resolve_renderer(RendererChoice::Chafa, None, false, false, false, true).unwrap(),
        Renderer::Sixel
    );
    let converter = resolve_renderer(RendererChoice::Converter, None, false, false, false, true).unwrap_err();
    assert!(converter.contains("--sixel"), "{converter}");
    let ramp = resolve_renderer(RendererChoice::Auto, None, true, false, false, true).unwrap_err();
    assert!(ramp.contains("--chars"), "{ramp}");
}
```

(Update every existing `resolve_renderer(...)` call in tests with the extra `false` arg.)

In `src/cli.rs` tests: `--sixel` parses; `--sixel --chars kanji`, `--sixel -m x`, `--sixel --symbols block`, `--sixel -b` all error.

In `tests/cli.rs` (hermetic `bin()` already pins `XDG_CONFIG_HOME`):

```rust
#[test]
fn sixel_in_pinned_mode_is_a_usage_error() {
    // example.mp4 in the repo root is probeable, so this reaches the
    // post-probe mode check without needing a render.
    let out = bin().args(["example.mp4", "--sixel"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--sixel"));
}

#[test]
fn a_corrupt_input_with_sixel_is_a_probe_error_not_a_mode_error() {
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.mp4");
    std::fs::write(&bad, b"garbage").unwrap();
    let out = bin().args([bad.to_str().unwrap(), "--sixel"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test sixel 2>&1 | tail -20`
Expected: compile errors (`Renderer::Sixel` missing, `resolve_renderer` arity).

- [ ] **Step 3: Implement**

cli.rs field + conflicts; render.rs variant/program/version_args/resolve_renderer/CHAFA_HINT; main.rs: pass `args.sixel`, widen preflight match, add post-probe rejection above. Help text gains `--sixel` in `tests/cli.rs`'s help assertion list (`"--sixel"` substring).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test`
Expected: all green (171+ unit incl. new, CLI tests incl. 2 new).

- [ ] **Step 5: Gates + commit**

Run: `cargo fmt --check && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add src/cli.rs src/render.rs src/main.rs tests/cli.rs
git commit -m "feat: add --sixel flag and renderer resolution"
```

---

### Task 3: Pixel box, ffmpeg extraction, chafa sixel render, fingerprint

**Files:**
- Modify: `src/tty.rs` (`cell_px`)
- Modify: `src/render.rs` (RenderOptions fields, `sixel_args`, `sixel_size`, ffmpeg sixel branch, fingerprint, render dispatch)
- Modify: `src/frames.rs` (RenderRequest fields, `render_options`)
- Modify: `src/main.rs` (query cell px in run_playback; pass through)
- Modify: `src/strip/mod.rs`, `src/strip/pin.rs` (pass `tty::cell_px(1)` into RenderRequest — values unused there since sixel is rejected, but the struct requires them)
- Test: `src/tty.rs` / `src/render.rs` / `src/frames.rs` unit tests

**Interfaces:**
- Consumes: Task 1 spike argv; Task 2 `Renderer::Sixel`.
- Produces:
  - `tty::cell_px(fd: i32) -> (u16, u16)` — panel pixel size via TIOCGWINSZ (`ws_xpixel / ws_col`, `ws_ypixel / ws_row`, integer division); any failure or zero → `FALLBACK_CELL_PX`.
  - `pub(crate) const FALLBACK_CELL_PX: (u16, u16) = (10, 15);` in `src/tty.rs`.
  - `RenderOptions { ..., pub cell_px_w: u16, pub cell_px_h: u16 }` and `RenderRequest { ..., pub cell_px_w: u16, pub cell_px_h: u16 }`; `render_options` copies both.
  - `render::sixel_size(opts: &RenderOptions) -> (u16, u16)` — `(cols, rows_budget)` where rows_budget = `opts.rows.unwrap_or(opts.max_rows)` (mirror `chafa_size` precedence minus stretch).
  - `render::sixel_args(frame: &Path, opts: &RenderOptions) -> Vec<String>` — exact argv from Task 1 findings, frame argument position as spiked. Primary shape:
    `[frame, "-f", "sixels", "-O", "0", "--probe", "off", "--animate", "off", "--relative", "off", "--polite", "on", "--margin-bottom", "0", "--margin-right", "0", "--size", "{cols}x{rows}", "--view-size", "{cols}x{rows}", "--scale", "max"]`
  - `ffmpeg_args` sixel branch: animated → `fps={fps},scale={px_w}:{px_h}:force_original_aspect_ratio=decrease`; still → `scale={px_w}:{px_h}:force_original_aspect_ratio=decrease` (+ existing `-vframes 1`); `px_w = cols * cell_px_w`, `px_h = rows_budget * cell_px_h` (u32 math via `sixel_size`).
  - Fingerprint Sixel clause: `renderer=sixel;size={cols}x{rows};px={px_w}x{px_h}`.
  - `render_into` dispatch adds `Renderer::Sixel => sixel_args(png, opts)`; substitution stays converter-only (existing condition).

- [ ] **Step 1: Write failing tests**

`src/tty.rs`: fallback constant test (no fd games in unit tests — test the pure helper if you factor one; simplest: assert `cell_px(-1) == FALLBACK_CELL_PX` since ioctl on -1 fails).

`src/render.rs`:

```rust
#[test]
fn sixel_args_pin_the_spiked_invocation() {
    let mut o = opts(40);
    o.max_rows = 24;
    o.cell_px_w = 10; o.cell_px_h = 15;
    o.renderer = Renderer::Sixel;
    let a = sixel_args(Path::new("/f.png"), &o);
    // assert exact Vec from Task 1 findings, incl. "--size" "40x24"
}

#[test]
fn sixel_ffmpeg_args_use_the_pixel_box() {
    let mut o = opts(40); // cols 40, max_rows 24 in test helper
    o.cell_px_w = 10; o.cell_px_h = 15;
    o.renderer = Renderer::Sixel;
    let a = ffmpeg_args(Path::new("/in.mp4"), Path::new("/o/%06d.png"), &animated_info(30.0), &o);
    assert!(a.iter().any(|x| x == "fps=30,scale=400:360:force_original_aspect_ratio=decrease"), "{a:?}");
}

#[test]
fn sixel_size_is_in_the_fingerprint() {
    let mut a = opts(40); a.renderer = Renderer::Sixel; a.cell_px_w = 10; a.cell_px_h = 15;
    let mut b = a.clone(); b.cell_px_w = 8;
    assert_ne!(a.fingerprint(), b.fingerprint());
    assert!(a.fingerprint().contains("renderer=sixel"), "{}", a.fingerprint());
    assert_ne!(a.fingerprint(), opts(40).fingerprint());
}

#[test]
fn sixel_renders_a_single_sixel_blob_within_the_pixel_box() {
    if crate::backend::which("chafa").is_none() { eprintln!("skipping: chafa not on PATH"); return; }
    // landscape 64x48 -> cols 20, cell 10x15, max_rows 10 => box 200x150
    // render via render_into; read frames/000001.ansi as bytes:
    // starts with b"\x1b[?25l\x1bP", contains b"\"1;1;", raster W<=200 && H<=150,
    // exactly one b'\n' and it is the last byte.
}

#[test]
fn sixel_portrait_source_fits_the_box_preserving_aspect() {
    if crate::backend::which("chafa").is_none() { return; }
    // 48x64 portrait source, same 200x150 box: raster H > W, W<=200, H<=150.
}
```

Parse raster dims in the test with a small local helper (find `"1;1;`, read two `;`-separated ints). Update the `opts()` test helper with `cell_px_w: 10, cell_px_h: 15` defaults and every `RenderOptions` literal in tests; update `frames.rs` test `request()` helper likewise.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test sixel 2>&1 | tail -20`
Expected: compile errors (`cell_px`, `sixel_args`, missing fields).

- [ ] **Step 3: Implement**

tty::cell_px + FALLBACK const; RenderOptions/RenderRequest fields + plumbing (main playback: `let (cpw, cph) = tty::cell_px(1);` — stdout fd; strip/pin same); ffmpeg_args branch before the existing scale match (keep Still `-vframes 1` tail); sixel_size/sixel_args per spike; fingerprint Sixel arm; render_into dispatch arm.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test`
Expected: all green; sixel render tests run (chafa present on dev host) and assert raster-in-box.

- [ ] **Step 5: Gates + commit**

Run: `cargo fmt --check && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add src/tty.rs src/render.rs src/frames.rs src/main.rs src/strip/mod.rs src/strip/pin.rs
git commit -m "feat: render sixel frames at the terminal pixel box"
```

---

### Task 4: Sixel playback (compat still + full, info below image)

**Files:**
- Modify: `src/backend/mod.rs` (RunOpts.sixel + cell_px_h, still branch, animated paint branch, `sixel_rows` parser + paint helper)
- Modify: `src/main.rs` (`run_playback`: force Compat when Sixel, set RunOpts fields)
- Test: `src/backend/mod.rs` unit tests, `tests/pty.rs`

**Interfaces:**
- Consumes: Task 3 frame blobs (`frames/%06d.ansi` containing one sixel blob); Task 1 spike paint strategy (natural flow vs CUP-down).
- Produces:
  - `RunOpts { ..., pub sixel: bool, pub cell_px_h: u16 }` (cell_px_h only used when sixel; set from the same `tty::cell_px(1)` query in run_playback).
  - `fn sixel_rows(blob: &[u8], cell_px_h: u16) -> usize` in backend/mod.rs — parse `"1;1;W;H` from the raster attributes; `ceil(H / cell_px_h.max(1))`; missing/garbled header → 1.
  - Still paint (Compat, `manifest.fps == 0.0` branch, when `opts.sixel`): `compose_ready()`, write blob bytes verbatim (`std::fs::read(frame_path(dir, index))` — new `read_frame_bytes` helper beside `read_frame`), then info lines below via existing `write_lines(&info)` (skip when `no_fetch`), return.
  - Animated paint (inside `run_compat_animated` loop, when `opts.sixel`): after info refresh, `compose_ready()`, write blob bytes, then — per spike strategy — either nothing more (natural flow) or `ESC[{n}B` cursor-down `sixel_rows` (only if spike showed cursor stays at top row) before `write_lines(&info)`. No-fetch → info stays empty as today.
  - `run_playback` backend choice: `let choice = if args.no_fetch || matches!(renderer, render::Renderer::Sixel) { Compat } else { args.backend };`

- [ ] **Step 1: Write failing tests**

Backend unit test:

```rust
#[test]
fn sixel_rows_parses_the_raster_header() {
    let blob = b"\x1b[?25l\x1bP0;1;0q\"1;1;400;300#0;2;0;0;0\x1b\\";
    assert_eq!(sixel_rows(blob, 15), 20);
    assert_eq!(sixel_rows(blob, 16), 19); // ceil(300/16)
    assert_eq!(sixel_rows(b"no header here", 15), 1);
    assert_eq!(sixel_rows(blob, 0), 300); // zero cell height clamps to 1px
}
```

PTY tests (harness fixture is an animated GIF; generate a PNG still with ffmpeg lavfi into a tempdir for the still test, following the render-test pattern):

```rust
#[test]
fn a_sixel_still_prints_a_sixel_blob() {
    // chafa present on dev host; skip-guard via PATH check if harness allows.
    // Run: BIN <png> --sixel ; assert output contains "\x1bP0;1;0q" and exit 0.
}

#[test]
fn a_sixel_full_run_plays_and_restores() {
    // h.run_line(line_for(&["--full", "--sixel", "--loop", "1"]), ...)
    // assert exit 0 (or 130-style completion per frame_at), output contains
    // "\x1bP0;1;0q" (sixel painted) and "\x1b[?25h" (cursor restored on exit).
}

#[test]
fn a_sixel_request_without_chafa_exits_one_with_a_hint() {
    // PATH=/nonexistent BIN <fixture> --sixel --full -> exit 1, stderr
    // contains "install chafa". (Extends the symbol-chafa preflight test shape.)
}
```

Note: the pty has `ws_xpixel=0`, exercising the 10×15 fallback (Review Focus 3); blob bytes still flow.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --test pty sixel 2>&1 | tail -20`
Expected: failures (no sixel paint path; output lacks DCS intro).

- [ ] **Step 3: Implement**

RunOpts fields + construction in main; forced-compat choice; `read_frame_bytes`; `sixel_rows`; still branch; animated branch paint per spike strategy. Keep non-sixel paths byte-identical (branch on `opts.sixel` only).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test`
Expected: all green incl. new pty tests; existing 30 pty tests unchanged.

- [ ] **Step 5: Gates + commit**

Run: `cargo fmt --check && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add src/backend/mod.rs src/main.rs tests/pty.rs
git commit -m "feat: play sixel frames with info below the image"
```

---

### Task 5: README, release verification in Ghostty, spec status

**Files:**
- Modify: `README.md`
- Modify: `docs/superpowers/specs/2026-12-10-sixel-pixels-design.md` (Status → implemented, only after manual checks pass)

**Interfaces:**
- Consumes: Tasks 2–4 behavior.
- Produces: documented `--sixel` matching behavior; manual evidence recorded in this plan's commit message or spec addendum.

- [ ] **Step 1: Document**

README: `--sixel` row in the flag table; a short "Sixel pixels (optional)" section — Ghostty (and other sixel terminals) requirement, chafa required for this mode only, stills + `--full` only (pinned/strip exit 2), info below the image, tmux passthrough caveat from spike findings, tested chafa version. Requirements section: chafa already mentioned as optional; extend the sentence to cover `--sixel`. Exit-code table unchanged (already accurate).

- [ ] **Step 2: Build release and verify in Ghostty (USER runs in Ghostty)**

```bash
cargo build --release
target/release/asciifetch photo.png --sixel
target/release/asciifetch clip.mp4 --sixel --full --loop 1
target/release/asciifetch clip.mp4 --sixel          # expect exit 2 guidance
target/release/asciifetch clip.mp4 --full --loop 1  # default path unchanged
```

In tmux pane: repeat the still; record whether passthrough settings were needed. Ctrl-C during `--full --sixel --loop 0`: terminal restored (cursor visible, prompt usable).

Expected: image renders at expected size in Ghostty direct; tmux result recorded honestly either way (README caveat updated to match reality if it differs).

- [ ] **Step 3: Gates**

Run: `cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings`
Expected: all green.

- [ ] **Step 4: Mark spec implemented and commit**

Change `Status: proposed` → `Status: implemented` in the spec. Fix any README instruction the manual checks proved wrong, in the same commit.

```bash
git add README.md docs/superpowers/specs/2026-12-10-sixel-pixels-design.md
git commit -m "docs: document --sixel and mark the spec implemented"
```

---

## Self-Review Notes

- **Spec coverage:** CLI/conflicts (Task 2), preflight + hint (Task 2), mode scope + exit precedence (Task 2), pixel box + ffmpeg (Task 3), chafa argv (Tasks 1+3), fingerprint/manifest (Task 3), playback compat-forced + info-below (Task 4), README + manual Ghostty verification (Task 5), spike gate (Task 1). Anti-goals: no new crates (Task 3 uses chafa only), default path untouched (golden test + Task 5 default run), no silent fallback (Task 2 exit codes).
- **Ordering contradiction resolved:** builder review caught before-probe vs post-probe; design now says post-probe with explicit precedence, pinned by Task 2's corrupt-input test.
- **Type consistency:** `Renderer::Sixel`, `resolve_renderer(..., sixel: bool)`, `sixel_args/sixel_size`, `tty::cell_px`, `FALLBACK_CELL_PX`, `RenderOptions.cell_px_w/cell_px_h`, `RenderRequest.cell_px_w/cell_px_h`, `RunOpts.sixel/cell_px_h`, `sixel_rows` — names fixed here, used identically in every task.
- **Spike-dependent details are isolated:** exact chafa argv (Task 3) and paint strategy (Task 4) are the only spike outputs; both tasks name the fallback if the spike surprises (cells-from-chafa fingerprint, art-only full).
- **Test hermeticity:** pty harness pins `XDG_CONFIG_HOME`; sixel pty tests run under the pty's zero pixel size (fallback path), bytes-only assertions.
