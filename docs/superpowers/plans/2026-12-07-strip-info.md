# Fetch Info Beside the Live Strip — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Draw the captured fetch info beside the animation inside the live strip, and keep the animation running when asciifetch is launched through a forking wrapper.

**Architecture:** The parent captures the info column once with the same fastfetch binary `--full` uses, clips it to a width budget, writes it to a per-tty file, and renders the art narrower. The painter reads that file once at startup and merges the art line with the stored info block on every frame; the render cache stays art-only.

**Tech Stack:** Rust, existing `libc`/`serde_json`/`tempfile` deps, `ascii-image-converter`, `ffmpeg`, stock `fastfetch`.

**Spec:** `docs/superpowers/specs/2026-12-07-strip-info-design.md` (and the strip spec it amends, `docs/superpowers/specs/2026-12-06-asciifetch-strip-design.md`).

## Global Constraints

- No new crates. Reuse `backend::compat::compose`, `backend::capture_info`, `ansi::clip_visible`/`pad_right`/`visible_width`.
- The painter never reads stdin, never changes termios, and never addresses a row above the strip.
- Frames stay art-only in the cache; the info block is a run artifact, never cached.
- `--full` playback and stills are unchanged.
- Strip mode must keep working when the info does not fit: clip, then drop, never wrap.
- Every task ends with `cargo fmt --check`, `cargo test`, and `cargo clippy --all-targets -- -D warnings` green.

## Review Focus

- Launching through a forking wrapper (`sh -c '…; true'`, `nix run`, a shell script): the animation must keep painting after the wrapper exits, not freeze.
- `fastfetch` missing or failing at launch: a clear error with a `--no-fetch` hint, before any terminal bytes are written.
- A narrow terminal (20–46 columns): the info is capped or dropped, and no composed line wraps past the right edge.
- Info taller than the strip: extra rows are clipped and one warning names `--strip-rows`; nothing outside the strip is addressed.
- Wide glyphs and SGR in the info: clipping never splits a wide glyph and keeps the escape sequences intact.

---

### Task 1: A forking wrapper must not freeze the strip

**Files:**
- Modify: `src/tty.rs:59-77` (`parent_process_group`)
- Test: `src/tty.rs` (unit tests), `tests/pty.rs`

**Interfaces:**
- Consumes: existing `tty::process_group() -> i32`.
- Produces: `pub fn shell_group(our_pgrp: i32, parent_pgrp: i32) -> Option<i32>`, and `parent_process_group() -> Option<i32>` with its current signature.

**Root cause:** the parent reports `getpgid(getppid())`. When a wrapper sits in the same process group as asciifetch, that is the wrapper's group, not the shell's, so after the wrapper exits the painter compares the tty's foreground group against the dead job's group and pauses forever.

- [ ] **Step 1: Write the failing pty regression test**

```rust
#[test]
fn a_forking_wrapper_keeps_the_strip_alive() {
    let h = Harness::new();
    let line = format!(
        "sh -c '\"$@\"; true' _ {}",
        h.line_for(&["--fps", "4", "--loop", "0"])
    );
    let (_bytes, status) = h.run_line(&line, Duration::from_millis(600));
    assert_eq!(status.code(), Some(0));
    // The wrapper has exited and the shell owns the tty again. The painter must
    // have adopted the shell instead of pausing forever on the wrapper's group.
    let more = h.drain(Duration::from_millis(600));
    assert!(
        contains(&more, b"\x1b7"),
        "no frames after the wrapper exited:\n{}",
        String::from_utf8_lossy(&more)
    );
}
```

- [ ] **Step 2: Run it and watch it fail**

Run: `cargo test --test pty a_forking_wrapper -- --test-threads=1`
Expected: FAIL with "no frames after the wrapper exited".

- [ ] **Step 3: Write the failing unit test**

```rust
#[test]
fn the_shell_group_is_the_first_ancestor_outside_our_group() {
    assert_eq!(shell_group(100, 200), Some(200));
    assert_eq!(shell_group(100, 100), None);
    assert_eq!(shell_group(100, 0), None);
    assert_eq!(shell_group(100, -1), None);
}
```

- [ ] **Step 4: Run it and watch it fail**

Run: `cargo test --bins tty::tests::the_shell_group`
Expected: FAIL to compile — `shell_group` not found.

- [ ] **Step 5: Implement the pure predicate and use it**

In `src/tty.rs`, replace the body of `parent_process_group` with a call to the new predicate:

```rust
/// The shell's process group, or `None` when the parent is in our own group.
///
/// A wrapper (`cargo`-style `exec` excepted) sits in the same group as us, so
/// its group is not the one the tty returns to. Returning `None` makes the
/// painter adopt the group that takes the tty back instead of pausing forever.
pub fn shell_group(our_pgrp: i32, parent_pgrp: i32) -> Option<i32> {
    (parent_pgrp > 0 && parent_pgrp != our_pgrp).then_some(parent_pgrp)
}

pub fn parent_process_group() -> Option<i32> {
    // SAFETY: `getppid` and `getpgid` only read kernel state.
    let parent = unsafe { libc::getppid() };
    if parent <= 0 {
        return None;
    }
    shell_group(process_group(), unsafe { libc::getpgid(parent) })
}
```

- [ ] **Step 6: Run both tests and the full suite**

Run: `cargo test --bins tty::tests` then `cargo test --test pty a_forking_wrapper -- --test-threads=1`
Expected: PASS both.

- [ ] **Step 7: Commit**

```bash
git add src/tty.rs tests/pty.rs
git commit -m "fix: do not treat a wrapper's process group as the shell"
```

---

### Task 2: Split the strip between art and info

**Files:**
- Modify: `src/strip/geometry.rs`
- Test: `src/strip/geometry.rs`

**Interfaces:**
- Consumes: nothing.
- Produces:
  - `pub const INFO_GAP: u16 = 2;`
  - `pub const MIN_INFO: u16 = 8;`
  - `pub const MIN_ART: u16 = 20;`
  - `pub fn widths(available: u16, natural_info: u16, explicit_art: Option<u16>) -> (u16, u16)` returning `(art_cols, info_cols)`.

**Rules:** info is capped at half of `available`; art never drops below `MIN_ART` when info is kept; if the info would get fewer than `MIN_INFO` cells it is dropped and the art takes the whole width; an explicit art width wins, and the info takes what is left after it.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn the_strip_width_splits_between_art_and_info() {
    assert_eq!(widths(75, 0, None), (75, 0));
    assert_eq!(widths(75, 20, None), (53, 20));
    assert_eq!(widths(75, 60, None), (36, 37)); // info capped at half
    assert_eq!(widths(30, 60, None), (30, 0)); // no room: art only
    assert_eq!(widths(75, 60, Some(40)), (40, 33)); // explicit width wins
    assert_eq!(widths(75, 60, Some(70)), (70, 0)); // leftover too narrow
}
```

- [ ] **Step 2: Run it and watch it fail**

Run: `cargo test --bins strip::geometry::tests::the_strip_width_splits`
Expected: FAIL to compile — `widths` not found.

- [ ] **Step 3: Implement `widths`**

Place it beside `strip_cols`:

```rust
pub const INFO_GAP: u16 = 2;
pub const MIN_INFO: u16 = 8;
pub const MIN_ART: u16 = 20;

/// Split `available` cells between art and info.
///
/// The info is capped at half the strip so the animation keeps at least half;
/// the art never drops below `MIN_ART`; a leftover info column narrower than
/// `MIN_INFO` is dropped and the art takes the whole width.
pub fn widths(available: u16, natural_info: u16, explicit_art: Option<u16>) -> (u16, u16) {
    if natural_info == 0 {
        return (explicit_art.unwrap_or(available), 0);
    }
    if let Some(art) = explicit_art {
        let info = available
            .saturating_sub(art.saturating_add(INFO_GAP))
            .min(natural_info);
        return (art, if info < MIN_INFO { 0 } else { info });
    }
    let info = natural_info.min(available / 2);
    let art = available.saturating_sub(INFO_GAP + info);
    if art >= MIN_ART {
        (art, info)
    } else {
        (available, 0)
    }
}
```

- [ ] **Step 4: Run the test**

Run: `cargo test --bins strip::geometry`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/strip/geometry.rs
git commit -m "feat: split the strip width between art and info"
```

---

### Task 3: Draw the info beside the art

**Files:**
- Modify: `src/backend/mod.rs` (`capture_info` visibility, `Backend::binary`)
- Modify: `src/cli.rs` (passthrough helper)
- Modify: `src/main.rs:124-135` (use the helper)
- Modify: `src/strip/registry.rs` (`info_path`, `write_info`)
- Modify: `src/strip/mod.rs` (`PainterArgs.info`, capture/write/budget in `run`, argv)
- Modify: `src/strip/painter.rs` (`Args.info`, `parse`, `LoadArgs`, info load, `composed`, `frame_bytes`)
- Test: `tests/pty.rs`, `src/strip/registry.rs`, `src/strip/painter.rs`

**Interfaces:**
- Consumes: `geometry::widths`, `geometry::INFO_GAP`, `compat::compose(art, info, gap) -> Vec<String>`, `capture_info(&Path, &[String])`, `ansi::clip_visible`/`pad_right`/`visible_width`, `frames::split_lines`.
- Produces:
  - `backend::Backend::binary(&self) -> &Path`
  - `pub(crate) fn capture_info(fastfetch: &Path, passthrough: &[String]) -> anyhow::Result<Vec<String>>`
  - `cli::Args::fastfetch_passthrough(&self) -> Vec<String>`
  - `registry::info_path(tty: &Path) -> PathBuf`
  - `registry::write_info(tty: &Path, lines: &[String]) -> anyhow::Result<PathBuf>`
  - `painter::LoadArgs<'a>` with `entry, info, strip, rows, cols, start_pgrp, shell_pgrp, loops`
  - `Painter::load(args: LoadArgs<'_>) -> anyhow::Result<Painter>` (replaces the eight positional parameters)
  - painter argv becomes `__painter entry strip rows cols start_pgrp shell_pgrp loops registry info`

- [ ] **Step 1: Make the pty harness hermetic**

In `tests/pty.rs`, `Harness::new` writes a fake fastfetch into the temp root and exports it, so no test depends on the host's fastfetch:

```rust
let fake_ff = root.path().join("fake-fastfetch");
std::fs::write(
    &fake_ff,
    "#!/bin/sh\ni=0\nn=${FAKE_INFO_ROWS:-2}\nwhile [ \"$i\" -lt \"$n\" ]; do\n  printf 'FAKE_OS: TestOS %s\\n' \"$i\"\n  i=$((i + 1))\ndone\n",
)
.unwrap();
std::fs::set_permissions(&fake_ff, std::fs::Permissions::from_mode(0o755)).unwrap();
```

Add `.env("ASCIIFETCH_FASTFETCH", &fake_ff)` to the session leader's `Command`, and store `fake_ff` in the harness (field `fake_fastfetch: PathBuf`) for tests that need it.

- [ ] **Step 2: Write the failing pty tests**

```rust
#[test]
fn the_strip_shows_the_info_beside_the_art() {
    let h = Harness::new();
    let run = h.start(&["--fps", "2"]);
    let text = String::from_utf8_lossy(&run.bytes);
    assert!(text.contains("FAKE_OS: TestOS 0"), "info missing:\n{text}");
    assert!(text.contains("FAKE_OS: TestOS 1"), "second info row missing:\n{text}");
    let hits = run
        .bytes
        .windows(b"FAKE_OS: TestOS 0".len())
        .filter(|w| *w == b"FAKE_OS: TestOS 0")
        .count();
    assert!(hits >= 2, "the info must stay on screen across frames (found {hits})");
}

#[test]
fn no_fetch_keeps_the_strip_art_only() {
    let h = Harness::new();
    let run = h.start(&["--fps", "2", "--no-fetch"]);
    assert!(!String::from_utf8_lossy(&run.bytes).contains("FAKE_OS"));
}

#[test]
fn a_broken_fastfetch_is_refused_with_a_hint() {
    let h = Harness::new();
    let line = format!(
        "ASCIIFETCH_FASTFETCH=/bin/false {}",
        h.line_for(&["--loop", "0"])
    );
    let (bytes, status) = h.run_line(&line, Duration::from_millis(300));
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(status.code(), Some(1), "expected a refusal:\n{text}");
    assert!(text.contains("--no-fetch"), "expected a hint:\n{text}");
    assert!(
        !contains(&bytes, b"\x1b[1;"),
        "nothing may be drawn before the failure:\n{text}"
    );
}
```

- [ ] **Step 3: Run them and watch the info test fail**

Run: `cargo test --test pty the_strip_shows_the_info -- --test-threads=1`
Expected: FAIL with "info missing". (`--no-fetch` and the broken-fastfetch test also need the implementation; the latter currently runs the strip instead of failing.)

- [ ] **Step 4: Expose the shared pieces**

`src/backend/mod.rs`:

```rust
impl Backend {
    /// The fastfetch binary this backend drives; strip mode captures its info.
    pub fn binary(&self) -> &Path {
        match self {
            Backend::Native { fastfetch_anim } => fastfetch_anim,
            Backend::Compat { fastfetch } => fastfetch,
        }
    }
}

pub(crate) fn capture_info(fastfetch: &Path, passthrough: &[String]) -> anyhow::Result<Vec<String>> { /* unchanged body */ }
```

`src/cli.rs`:

```rust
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
```

`src/main.rs`: replace the inline `passthrough` expression in `RunOpts` with `passthrough: args.fastfetch_passthrough(),`.

`src/strip/registry.rs`:

```rust
/// The info column the painter for `tty` will draw.
pub fn info_path(tty: &Path) -> PathBuf {
    path(tty).with_extension("info")
}

/// Write the info column, creating the `0700` runtime directory.
pub fn write_info(tty: &Path, lines: &[String]) -> anyhow::Result<PathBuf> {
    let path = info_path(tty);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
        let mut perms = std::fs::metadata(parent)?.permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(parent, perms)?;
    }
    let mut text = lines.join("\n");
    text.push('\n');
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}
```

- [ ] **Step 5: Capture and budget in the parent**

In `src/strip/mod.rs::run`, after `strip_rows` and before `render_options`:

```rust
let tty_path = tty::name(1)?;
let available = geometry::strip_cols(cols);
let mut info = if args.no_fetch {
    Vec::new()
} else {
    let env = std::env::var("ASCIIFETCH_FASTFETCH").ok();
    let backend = crate::backend::resolve(
        args.backend,
        env.as_deref(),
        crate::backend::which,
        crate::backend::probe_features,
    );
    let mut lines = crate::backend::capture_info(backend.binary(), &args.fastfetch_passthrough())
        .context("failed to capture the system info column (use --no-fetch to omit it)")?;
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    lines
};
let natural = info
    .iter()
    .map(|line| ansi::visible_width(line))
    .max()
    .unwrap_or(0);
let natural = u16::try_from(natural).unwrap_or(u16::MAX);
let (width, info_w) = geometry::widths(available, natural, args.width);
if info_w == 0 {
    info.clear();
} else {
    for line in &mut info {
        *line = ansi::clip_visible(line, usize::from(info_w));
    }
}
if info.len() > usize::from(strip) {
    eprintln!(
        "asciifetch: the info is {} rows but the strip is {strip}; extra rows are hidden (try --strip-rows {})",
        info.len(),
        info.len()
    );
}
```

Keep the existing `cap` block, but use the new `width` (delete the old `let width = ...` line). After `stop_this_tty(false)?`, write the file:

```rust
let info_file = if info.is_empty() {
    PathBuf::new()
} else {
    registry::write_info(&tty_path, &info)?
};
```

Pass `info: &info_file` through `PainterArgs`, append it to the argv after `registry`, and remove the file on the spawn/registry-write failure paths (`let _ = std::fs::remove_file(&info_file);` when it is non-empty). Delete the later `let tty_path = tty::name(1)?;` duplicate.

- [ ] **Step 6: Read and compose in the painter**

`src/strip/painter.rs`: add `pub info: PathBuf` to `Args`; `parse` destructures nine values (`bail!("the painter expects 9 positional arguments")`) and sets `info: PathBuf::from(info)`. Replace `Painter::load`'s parameter list with `LoadArgs` (fields above) and update `run`.

Add to `Painter`: `info: Vec<String>` and `art_width: u16`. In `load`:

```rust
let info = read_info(args.info);
let info_rows = u16::try_from(info.len()).unwrap_or(u16::MAX);
let info_cols = u16::try_from(
    info.iter().map(|line| ansi::visible_width(line)).max().unwrap_or(0),
)
.unwrap_or(u16::MAX);
let block_rows = art_rows.max(info_rows);
let block_cols = if info.is_empty() {
    art_cols
} else {
    art_cols + geometry::INFO_GAP + info_cols
};
```

Store `art_width: art_cols`, `info`, and `layout: geometry::layout(strip, cols, block_rows, block_cols)`.

```rust
fn read_info(path: &Path) -> Vec<String> {
    if path.as_os_str().is_empty() {
        return Vec::new();
    }
    std::fs::read_to_string(path)
        .map(|text| frames::split_lines(&text))
        .unwrap_or_default()
}

/// Pad every art line to one width so the info column never moves, then merge.
fn composed(&self, art: &[String]) -> Vec<String> {
    if self.info.is_empty() {
        return art.to_vec();
    }
    let width = usize::from(self.art_width);
    let padded: Vec<String> = art
        .iter()
        .map(|line| ansi::clip_visible(&ansi::pad_right(line, width), width))
        .collect();
    crate::backend::compat::compose(&padded, &self.info, usize::from(geometry::INFO_GAP))
}
```

In `frame_bytes`, replace the direct `lines` use with `let composed = self.composed(&lines);` and clip the composed lines to `cols - layout.left` as today.

- [ ] **Step 7: Run the pty tests**

Run: `cargo test --test pty the_strip_shows_the_info no_fetch a_broken_fastfetch -- --test-threads=1`
Expected: PASS all three.

- [ ] **Step 8: Write the painter and registry unit tests**

```rust
#[test]
fn the_info_is_composed_beside_every_frame() {
    // fixture frames "aa\n" and "bb\n"; info file "INFO1\nINFO2\n"
    // assert composed(&["aa"]) contains "INFO1" after the art and a gap
}

#[test]
fn the_info_column_does_not_move_between_frames() {
    // p.art_width == 2; composed(&["b"]) and composed(&["aaaa"]) must both put
    // INFO1 at visible width 2 + INFO_GAP
}

#[test]
fn a_missing_info_file_keeps_the_art_centred() {
    // load with Path::new(""); layout == geometry::layout(2, 80, 2, 2)
}

#[test]
fn a_wide_glyph_at_the_info_edge_is_not_split() {
    // info line "日本語"; clip to 4 cells keeps a whole glyph or none of it
}
```

Registry: `write_info` round-trips `["a", "b"]` to `info_path(tty)` under a temp `XDG_RUNTIME_DIR` (use `path_in`'s temp-root pattern or the existing test helper).

- [ ] **Step 9: Run the full gate**

Run: `cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings`
Expected: all green.

- [ ] **Step 10: Commit**

```bash
git add src/backend/mod.rs src/cli.rs src/main.rs src/strip/mod.rs src/strip/painter.rs src/strip/registry.rs tests/pty.rs
git commit -m "feat: draw the fetch info beside the strip animation"
```

---

### Task 4: Info lifecycle, the tall-info warning, and docs

**Files:**
- Modify: `src/strip/registry.rs` (`stop` cleanup)
- Modify: `src/strip/painter.rs` (remove the file on exit)
- Modify: `tests/pty.rs`
- Modify: `README.md`, `docs/superpowers/specs/2026-12-06-asciifetch-strip-design.md`, `docs/superpowers/specs/2026-12-07-strip-info-design.md`

**Interfaces:**
- Consumes: `registry::info_path`, the painter's `Args.info`.
- Produces: no new public API.

- [ ] **Step 1: Write the failing lifecycle tests**

```rust
#[test]
fn stopping_the_strip_removes_the_info_file() {
    let h = Harness::new();
    let _run = h.start(&["--fps", "2"]);
    assert!(h.info_file().exists(), "the start should write the info file");
    h.stop();
    assert!(!h.info_file().exists(), "the info file outlived the strip");
}

#[test]
fn a_tall_info_block_warns_about_the_clipped_rows() {
    let h = Harness::new();
    let line = format!("FAKE_INFO_ROWS=30 {}", h.line_for(&["--fps", "2", "--loop", "0"]));
    let (bytes, status) = h.run_line(&line, Duration::from_millis(1200));
    assert_eq!(status.code(), Some(0));
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("extra rows are hidden"), "no warning:\n{text}");
    assert!(text.contains("--strip-rows"), "warning must name the flag:\n{text}");
}
```

Add `fn info_file(&self) -> PathBuf { self.registry().with_extension("info") }` to `Harness`.

- [ ] **Step 2: Run them and watch them fail**

Run: `cargo test --test pty stopping_the_strip_removes -- --test-threads=1`
Expected: FAIL — the info file is still there (the warning test fails with "no warning").

- [ ] **Step 3: Remove the file everywhere the strip ends**

`src/strip/registry.rs::stop`, after the painter is gone: if `read(path)?.is_none()`, remove `info_path(tty)` (guard with `let _ = std::fs::remove_file(...)`). Do the same for dead entries in `stop_all`. In `painter::run`, before returning, remove `args.info` when it is non-empty.

- [ ] **Step 4: Run the tests**

Run: `cargo test --test pty stopping_the_strip_removes a_tall_info_block -- --test-threads=1`
Expected: PASS both.

- [ ] **Step 5: Document the behaviour**

- `README.md` strip section: info sits beside the art, captured once at launch; `--fastfetch-args` selects the modules; `--no-fetch` gives the art-only full-width strip; the info is capped at half the strip and clipped, and a block taller than the strip is clipped with a warning; `--info-interval` is still ignored in strip mode.
- `docs/superpowers/specs/2026-12-06-asciifetch-strip-design.md`: remove "no info" statements, list `--fastfetch-args`/`--no-fetch` as meaningful in strip mode, and extend the painter/parent sections with the capture, width budget, and composed paint.
- `docs/superpowers/specs/2026-12-07-strip-info-design.md`: `Status: implemented`.

- [ ] **Step 6: Full verification**

Run, in this order:

```bash
cargo fmt --check
cargo test --test pty -- --test-threads=1
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
python3 /tmp/opencode/smoke.py
```

Expected: pty suite green (single-threaded), 100+ bin tests green, clippy clean, release build green, and the smoke script still reports the region, frames, `--stop` reset, and painter stdin `/dev/null`. If fastfetch is unavailable in the smoke environment, add `--no-fetch` to the smoke command and say so in the report.

- [ ] **Step 7: Commit**

```bash
git add src/strip/registry.rs src/strip/painter.rs tests/pty.rs README.md docs/superpowers/specs
git commit -m "docs: describe the info column and clean it up with the strip"
```
