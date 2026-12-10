# Pixels Pixels Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add `--pixels`: play stills and `--full` video as real pixels (chafa pixels blobs) in Ghostty instead of glyph art, through the existing extract/render/cache/replay pipeline.

**Architecture:** A third `render::Renderer::Pixels` variant. ffmpeg extracts PNGs at the terminal's real pixel box (scale-fit + transparent pad to exact box); chafa (`-f kitty`) turns each into one kitty-graphics blob cached as a frame file; the compat backend (forced) replays blobs with info printed below the image. Pinned/strip reject `--pixels` in v1. (Spike pivot: sixel rendered nothing in Ghostty; kitty verified — see spec findings.)

**Tech Stack:** Rust (clap, anyhow, rayon), ffmpeg/ffprobe, chafa 1.18.3 (optional, this mode only), tmux/pty test harness.

**Spec:** docs/superpowers/specs/2026-12-10-sixel-pixels-design.md

## Global Constraints

- No new Rust crates. Pixels encoding stays in chafa; asciifetch gains no codec.
- No flags → byte-identical frames and behaviour; the golden first-frame test still pins the default path. `tests/golden/` untouched.
- chafa opt-in only: required only for `--pixels` and the existing symbol-chafa paths. Missing chafa → exit 1 with install hint, **before** probe/cache/paint; never replay stale frames.
- Exit 2: usage, conflicts, `--pixels` in pinned/strip for animations. Exit 1: probe/tool/render failures and missing chafa. Precedence: chafa preflight (1, before probe) → probe (1) → pixels mode rejection (2) → clear-cache side effects.
- Manifest schema stays 1; `converter` field stores the active renderer's version (chafa's for pixels).
- Fingerprint base stays `asciifetch-render-v2`; pixels appends its clause including pixel dimensions (font-size changes must miss the cache).
- Every task ends green: `cargo fmt --check`, full `cargo test`, `cargo clippy --all-targets -- -D warnings`.
- Pinned mode has no `--pin` flag and must not gain one. Legacy `-m`+`-b` (braille wins) unchanged.

## Review Focus

1. **Terminal without kitty graphics (plain pty, dumb TERM):** a reasonable user expects no hang/crash — the blob is ignored/garbled by the terminal and playback still exits cleanly. Pinned by Task 4's pty `--full` test (a pty cannot render kitty graphics).
2. **Corrupt animated input with `--pixels` and no `--full`:** probe fails first, so exit 1 (probe), not exit 2 (mode). Pinned by Task 2's CLI test.
3. **Zero cell-pixel report (`ws_xpixel`/`ws_ypixel` = 0, pty/some tmux):** fallback cell 10×20 is used and is part of the fingerprint, so cache keys stay deterministic across runs. Pinned by Task 3's `tty::cell_px` unit test and fingerprint test.
4. **Portrait source in a landscape box:** aspect preserved, image dims fit the pixel box, height > width. Pinned by Task 3's gated render test (48×64 source).
5. **Ctrl-C / keypress quit mid-pixels-frame in `--full`:** terminal restored (cursor visible again, alt screen left) with the existing exit-code semantics. Pinned by Task 4's pty test asserting restore sequences in captured output.

---

### Task 1: Spike — verify chafa pixels in Ghostty (gate)

No product code. This task decides whether Approach B lives; if the spike
fails in Ghostty, STOP and return to the spec (Approach A) instead of
building on sand.

**Executed 2026-12-10:** sixel rendered nothing in Ghostty direct; kitty
format rendered with cursor below the image. Pivot ruled: `-f kitty`,
flag `--pixels` (see spec Spike findings + ledger). Tmux behaviour was
not tested in the spike; Task 5 owns it.

**Files:**
- Modify: `docs/superpowers/specs/2026-12-10-sixel-pixels-design.md` (append "Spike findings")

**Interfaces:**
- Produces: recorded answers to (a) renders in Ghostty at expected size?,
  (b) cursor position after blob + trailing newline (top row, or below
  image?), (c) terminal rows occupied vs `ceil(H / cell_px_h)`,
  (d) behaviour inside a tmux pane (passthrough on/off),
  (e) the exact chafa argv that pins pixel dimensions deterministically
  when stdout is redirected to a file.
- Consumed by: Task 3 (`pixels_args` argv), Task 4 (paint strategy:
  natural flow confirmed by spike: cursor below image).

- [ ] **Step 1: Generate a sample frame and its pixels blob**

```bash
ffmpeg -v error -f lavfi -i testsrc=size=320x240 -vframes 1 -y /tmp/opencode/spike.png
chafa -f pixelss --size 40x20 /tmp/opencode/spike.png > /tmp/opencode/spike.six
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
git commit -m "docs: record pixels spike findings"
```

---

### Task 2: CLI surface, renderer resolution, mode rejection

**Files:**
- Modify: `src/cli.rs` (Args.pixels + conflicts; parse tests)
- Modify: `src/render.rs` (Renderer::Pixels, resolve_renderer signature, CHAFA_HINT text; unit tests)
- Modify: `src/main.rs` (preflight matches Pixels; mode rejection after probe)
- Modify: `tests/cli.rs` (exit-code tests)
- Test: `src/render.rs` tests, `src/cli.rs` tests, `tests/cli.rs`

**Interfaces:**
- Consumes: nothing (first code task).
- Produces:
  - `cli::Args.pixels: bool` —`#[arg(long, conflicts_with_all = ["map", "chars", "symbols", "braille"])]`
  - `render::Renderer::Pixels` (add variant; `program()` → `"chafa"`, `version_args()` → `&["--version"]`)
  - `render::resolve_renderer(choice, symbols, has_ramp, braille, grayscale, pixels: bool) -> Result<Renderer, String>` — new last param. Rules, in order: (1) `pixels && choice == Converter` → Err `"--pixels needs the chafa renderer; drop --renderer converter or use --renderer chafa"`; (2) `pixels && (has_ramp || braille || symbols.is_some())` → Err (defensive; clap prevents) `"--renderer chafa cannot be combined with --chars/--map; use --symbols, or drop --renderer chafa"` (existing ramp message); (3) `pixels` → `Ok(Renderer::Pixels)`; (4) existing rules unchanged.
  - `render::CHAFA_HINT` new text: `"chafa is required for --symbols/--renderer chafa/--pixels (install chafa, or drop the flag)"`
  - In `main::run`, after `probe` and the `animated`/`strip_mode`/`pinned` computation, before the `--no-cache` check and any clear-cache:
    `if matches!(renderer, render::Renderer::Pixels) && (pinned || strip_mode) { eprintln!("asciifetch: --pixels needs --full (stills print once)"); return Ok(2); }`
  - Preflight condition becomes `matches!(renderer, Renderer::Chafa{..} | Renderer::Pixels)`.

- [ ] **Step 1: Write failing tests**

In `src/render.rs` tests, extend `renderer_resolution_*`:

```rust
#[test]
fn renderer_resolution_handles_pixels() {
    assert_eq!(
        resolve_renderer(RendererChoice::Auto, None, false, false, false, true).unwrap(),
        Renderer::Pixels
    );
    assert_eq!(
        resolve_renderer(RendererChoice::Chafa, None, false, false, false, true).unwrap(),
        Renderer::Pixels
    );
    let converter = resolve_renderer(RendererChoice::Converter, None, false, false, false, true).unwrap_err();
    assert!(converter.contains("--pixels"), "{converter}");
    let ramp = resolve_renderer(RendererChoice::Auto, None, true, false, false, true).unwrap_err();
    assert!(ramp.contains("--chars"), "{ramp}");
}
```

(Update every existing `resolve_renderer(...)` call in tests with the extra `false` arg.)

In `src/cli.rs` tests: `--pixels` parses; `--pixels --chars kanji`, `--pixels -m x`, `--pixels --symbols block`, `--pixels -b` all error.

In `tests/cli.rs` (hermetic `bin()` already pins `XDG_CONFIG_HOME`):

```rust
#[test]
fn pixels_in_pinned_mode_is_a_usage_error() {
    // example.mp4 in the repo root is probeable, so this reaches the
    // post-probe mode check without needing a render.
    let out = bin().args(["example.mp4", "--pixels"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--pixels"));
}

#[test]
fn a_corrupt_input_with_pixels_is_a_probe_error_not_a_mode_error() {
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.mp4");
    std::fs::write(&bad, b"garbage").unwrap();
    let out = bin().args([bad.to_str().unwrap(), "--pixels"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test pixels 2>&1 | tail -20`
Expected: compile errors (`Renderer::Pixels` missing, `resolve_renderer` arity).

- [ ] **Step 3: Implement**

cli.rs field + conflicts; render.rs variant/program/version_args/resolve_renderer/CHAFA_HINT; main.rs: pass `args.pixels`, widen preflight match, add post-probe rejection above. Help text gains `--pixels` in `tests/cli.rs`'s help assertion list (`"--pixels"` substring).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test`
Expected: all green (171+ unit incl. new, CLI tests incl. 2 new).

- [ ] **Step 5: Gates + commit**

Run: `cargo fmt --check && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add src/cli.rs src/render.rs src/main.rs tests/cli.rs
git commit -m "feat: add --pixels flag and renderer resolution"
```

---

### Task 3: Pixel box, ffmpeg extraction, chafa pixels render, fingerprint

**Files:**
- Modify: `src/tty.rs` (`cell_px`)
- Modify: `src/render.rs` (RenderOptions fields, `pixels_args`, `pixels_size`, ffmpeg pixels branch, fingerprint, render dispatch)
- Modify: `src/frames.rs` (RenderRequest fields, `render_options`)
- Modify: `src/main.rs` (query cell px in run_playback; pass through)
- Modify: `src/strip/mod.rs`, `src/strip/pin.rs` (pass `tty::cell_px(1)` into RenderRequest — values unused there since pixels is rejected, but the struct requires them)
- Test: `src/tty.rs` / `src/render.rs` / `src/frames.rs` unit tests

**Interfaces:**
- Consumes: Task 1 spike argv; Task 2 `Renderer::Pixels`.
- Produces:
  - `tty::cell_px(fd: i32) -> (u16, u16)` — panel pixel size via TIOCGWINSZ (`ws_xpixel / ws_col`, `ws_ypixel / ws_row`, integer division); any failure or zero → `FALLBACK_CELL_PX`.
  - `pub(crate) const FALLBACK_CELL_PX: (u16, u16) = (10, 20);` in `src/tty.rs` (matches chafa's off-tty fallback cell, spike-verified).
  - `RenderOptions { ..., pub cell_px_w: u16, pub cell_px_h: u16 }` and `RenderRequest { ..., pub cell_px_w: u16, pub cell_px_h: u16 }`; `render_options` copies both.
  - `render::pixels_size(opts: &RenderOptions) -> (u16, u16)` — `(cols, rows_budget)` where rows_budget = `opts.rows.unwrap_or(opts.max_rows)` (mirror `chafa_size` precedence minus stretch).
  - `render::pixels_args(frame: &Path, opts: &RenderOptions) -> Vec<String>` — exact argv from Task 1 findings, frame argument position as spiked. Primary shape:
    `[frame, "-f", "kitty", "-O", "0", "--probe", "off", "--animate", "off", "--relative", "off", "--polite", "on", "--margin-bottom", "0", "--margin-right", "0", "--size", "{cols}x{rows}", "--view-size", "{cols}x{rows}", "--scale", "max"]`
  - `ffmpeg_args` pixels branch: animated → `fps={fps},scale={px_w}:{px_h}:force_original_aspect_ratio=decrease,format=rgba,pad={px_w}:{px_h}:(ow-iw)/2:(oh-ih)/2:color=black@0.0`; still → same scale/pad without fps (+ existing `-vframes 1`); `px_w = cols * cell_px_w`, `px_h = rows_budget * cell_px_h` (u32 math via `pixels_size`). The pad makes chafa's whole-cell canvas match the image aspect exactly (zero distortion, spike-verified).
  - `render_into` spawns chafa pixels renders with stdin = `/dev/tty` when openable (else null `Stdio`), so chafa's cell-size query sees the real terminal (spike-verified: stdin tty == stdout tty results). Other renderers keep inherited/null stdin as today.
  - Fingerprint Pixels clause: `renderer=pixels;size={cols}x{rows};px={px_w}x{px_h}`.
  - `render_into` dispatch adds `Renderer::Pixels => pixels_args(png, opts)`; substitution stays converter-only (existing condition).

- [ ] **Step 1: Write failing tests**

`src/tty.rs`: fallback constant test (no fd games in unit tests — test the pure helper if you factor one; simplest: assert `cell_px(-1) == FALLBACK_CELL_PX` since ioctl on -1 fails).

`src/render.rs`:

```rust
#[test]
fn pixels_args_pin_the_spiked_invocation() {
    let mut o = opts(40);
    o.max_rows = 24;
    o.cell_px_w = 10; o.cell_px_h = 15;
    o.renderer = Renderer::Pixels;
    let a = pixels_args(Path::new("/f.png"), &o);
    // assert exact Vec from Task 1 findings, incl. "--size" "40x24"
}

#[test]
fn pixels_ffmpeg_args_use_the_pixel_box() {
    let mut o = opts(40); // cols 40, max_rows 24 in test helper
    o.cell_px_w = 10; o.cell_px_h = 15;
    o.renderer = Renderer::Pixels;
    let a = ffmpeg_args(Path::new("/in.mp4"), Path::new("/o/%06d.png"), &animated_info(30.0), &o);
    assert!(a.iter().any(|x| x == "fps=30,scale=400:360:force_original_aspect_ratio=decrease,format=rgba,pad=400:360:(ow-iw)/2:(oh-ih)/2:color=black@0.0"), "{a:?}");
}

#[test]
fn pixels_size_is_in_the_fingerprint() {
    let mut a = opts(40); a.renderer = Renderer::Pixels; a.cell_px_w = 10; a.cell_px_h = 15;
    let mut b = a.clone(); b.cell_px_w = 8;
    assert_ne!(a.fingerprint(), b.fingerprint());
    assert!(a.fingerprint().contains("renderer=pixels"), "{}", a.fingerprint());
    assert_ne!(a.fingerprint(), opts(40).fingerprint());
}

#[test]
fn pixels_renders_a_single_pixels_blob_within_the_pixel_box() {
    if crate::backend::which("chafa").is_none() { eprintln!("skipping: chafa not on PATH"); return; }
    // landscape 64x48 -> cols 20, cell 10x15, max_rows 10 => box 200x150
    // render via render_into; read frames/000001.ansi as bytes:
    // starts with b"\x1b[?25l\x1b_G", header carries s=<w>,v=<h> with w<=200 && h<=150,
    // exactly one b'\n' and it is the last byte.
}

#[test]
fn pixels_portrait_source_fits_the_box_preserving_aspect() {
    if crate::backend::which("chafa").is_none() { return; }
    // 48x64 portrait source, same 200x150 box: image v > s, s<=200, v<=150.
}
```

Parse `s=`/`v=` dims in the test with a small local helper (find `,s=`, read digits, then `,v=`, read digits). Update the `opts()` test helper with `cell_px_w: 10, cell_px_h: 15` defaults and every `RenderOptions` literal in tests; update `frames.rs` test `request()` helper likewise.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test pixels 2>&1 | tail -20`
Expected: compile errors (`cell_px`, `pixels_args`, missing fields).

- [ ] **Step 3: Implement**

tty::cell_px + FALLBACK const; RenderOptions/RenderRequest fields + plumbing (main playback: `let (cpw, cph) = tty::cell_px(1);` — stdout fd; strip/pin same); ffmpeg_args branch before the existing scale match (keep Still `-vframes 1` tail); pixels_size/pixels_args per spike; fingerprint Pixels arm; render_into dispatch arm.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test`
Expected: all green; pixels render tests run (chafa present on dev host) and assert image-in-box.

- [ ] **Step 5: Gates + commit**

Run: `cargo fmt --check && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add src/tty.rs src/render.rs src/frames.rs src/main.rs src/strip/mod.rs src/strip/pin.rs
git commit -m "feat: render pixels frames at the terminal pixel box"
```

---

### Task 4: Pixels playback (compat still + full, info below image)

**Files:**
- Modify: `src/backend/mod.rs` (RunOpts.pixels, still branch, animated paint branch, blob write helper)
- Modify: `src/main.rs` (`run_playback`: force Compat when Pixels, set RunOpts field)
- Test: `tests/pty.rs`

**Interfaces:**
- Consumes: Task 3 frame blobs (`frames/%06d.ansi` containing one kitty blob); spike paint strategy (natural flow CONFIRMED: cursor lands below image in Ghostty).
- Produces:
  - `RunOpts { ..., pub pixels: bool }`.
  - Still paint (Compat, `manifest.fps == 0.0` branch, when `opts.pixels`): `compose_ready()`, write blob bytes verbatim (new `read_frame_bytes` helper beside `read_frame`; append `\n` if the blob doesn't end with one), then info lines below via existing `write_lines(&info)` (skip when `no_fetch`), return.
  - Animated paint (inside `run_compat_animated` loop, when `opts.pixels`): after info refresh, `compose_ready()` (home+clear, already per-tick), write blob bytes (+ trailing `\n` if missing), then `write_lines(&info)`. No CUP/row math — spike-verified natural flow. No-fetch → info stays empty as today.
  - `run_playback` backend choice: `let choice = if args.no_fetch || matches!(renderer, render::Renderer::Pixels) { Compat } else { args.backend };`

- [ ] **Step 1: Write failing tests**

PTY tests (harness fixture is an animated GIF; generate a PNG still with ffmpeg lavfi into a tempdir for the still test, following the render-test pattern):

```rust
#[test]
fn a_pixels_still_prints_a_kitty_blob() {
    // chafa present on dev host; skip-guard via PATH check if harness allows.
    // Run: BIN <png> --pixels ; assert output contains "\x1b_Ga=T" and exit 0.
}

#[test]
fn a_pixels_full_run_plays_and_restores() {
    // h.run_line(line_for(&["--full", "--pixels", "--loop", "1"]), ...)
    // assert exit 0 (or 130-style completion per frame_at), output contains
    // "\x1b_Ga=T" (image painted) and "\x1b[?25h" (cursor restored on exit).
}

#[test]
fn a_pixels_request_without_chafa_exits_one_with_a_hint() {
    // PATH=/nonexistent BIN <fixture> --pixels --full -> exit 1, stderr
    // contains "install chafa". (Extends the symbol-chafa preflight test shape.)
}
```

Note: the pty has `ws_xpixel=0`, exercising the 10×20 fallback (Review Focus 3); blob bytes still flow.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --test pty pixels 2>&1 | tail -20`
Expected: failures (no pixels paint path; output lacks kitty APC intro).

- [ ] **Step 3: Implement**

RunOpts field + construction in main; forced-compat choice; `read_frame_bytes`; still branch; animated branch paint (natural flow). Keep non-pixels paths byte-identical (branch on `opts.pixels` only).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test`
Expected: all green incl. new pty tests; existing 30 pty tests unchanged.

- [ ] **Step 5: Gates + commit**

Run: `cargo fmt --check && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add src/backend/mod.rs src/main.rs tests/pty.rs
git commit -m "feat: play pixels frames with info below the image"
```

---

### Task 5: README, release verification in Ghostty, spec status

**Files:**
- Modify: `README.md`
- Modify: `docs/superpowers/specs/2026-12-10-sixel-pixels-design.md` (Status → implemented, only after manual checks pass)

**Interfaces:**
- Consumes: Tasks 2–4 behavior.
- Produces: documented `--pixels` matching behavior; manual evidence recorded in this plan's commit message or spec addendum.

- [ ] **Step 1: Document**

README: `--pixels` row in the flag table; a short "Pixels pixels (optional)" section — Ghostty (and other pixels terminals) requirement, chafa required for this mode only, stills + `--full` only (pinned/strip exit 2), info below the image, tmux passthrough caveat from spike findings, tested chafa version. Requirements section: chafa already mentioned as optional; extend the sentence to cover `--pixels`. Exit-code table unchanged (already accurate).

- [ ] **Step 2: Build release and verify in Ghostty (USER runs in Ghostty)**

```bash
cargo build --release
target/release/asciifetch photo.png --pixels
target/release/asciifetch clip.mp4 --pixels --full --loop 1
target/release/asciifetch clip.mp4 --pixels          # expect exit 2 guidance
target/release/asciifetch clip.mp4 --full --loop 1  # default path unchanged
```

In tmux pane: repeat the still; record whether passthrough settings were needed. Ctrl-C during `--full --pixels --loop 0`: terminal restored (cursor visible, prompt usable).

Expected: image renders at expected size in Ghostty direct; tmux result recorded honestly either way (README caveat updated to match reality if it differs).

- [ ] **Step 3: Gates**

Run: `cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings`
Expected: all green.

- [ ] **Step 4: Mark spec implemented and commit**

Change `Status: proposed` → `Status: implemented` in the spec. Fix any README instruction the manual checks proved wrong, in the same commit.

```bash
git add README.md docs/superpowers/specs/2026-12-10-sixel-pixels-design.md
git commit -m "docs: document --pixels and mark the spec implemented"
```

---

## Self-Review Notes

- **Spec coverage:** CLI/conflicts (Task 2), preflight + hint (Task 2), mode scope + exit precedence (Task 2), pixel box + ffmpeg (Task 3), chafa argv (Tasks 1+3), fingerprint/manifest (Task 3), playback compat-forced + info-below (Task 4), README + manual Ghostty verification (Task 5), spike gate (Task 1). Anti-goals: no new crates (Task 3 uses chafa only), default path untouched (golden test + Task 5 default run), no silent fallback (Task 2 exit codes).
- **Ordering contradiction resolved:** builder review caught before-probe vs post-probe; design now says post-probe with explicit precedence, pinned by Task 2's corrupt-input test.
- **Type consistency:** `Renderer::Pixels`, `resolve_renderer(..., pixels: bool)`, `pixels_args/pixels_size`, `tty::cell_px`, `FALLBACK_CELL_PX`, `RenderOptions.cell_px_w/cell_px_h`, `RenderRequest.cell_px_w/cell_px_h`, `RunOpts.pixels` — names fixed here, used identically in every task.
- **Spike-dependent details are isolated:** exact chafa argv (Task 3) and paint strategy (Task 4) are the only spike outputs; both tasks name the fallback if the spike surprises (cells-from-chafa fingerprint, art-only full).
- **Test hermeticity:** pty harness pins `XDG_CONFIG_HOME`; pixels pty tests run under the pty's zero pixel size (fallback path), bytes-only assertions.
