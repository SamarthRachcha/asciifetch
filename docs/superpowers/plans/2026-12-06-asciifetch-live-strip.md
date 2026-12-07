# Live Strip Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make `asciifetch clip.mp4` play the animation in a reserved bottom strip while the user keeps using the same terminal.

**Architecture:** The parent renders/looks up frames with no raw mode, scrolls the screen, sets a DECSTBM scroll region above a bottom strip, spawns the same binary as a detached painter (`__painter`), and exits. The painter owns no input, repaints the strip from cached `.ansi` frames, pauses when the foreground process group is not the shell, and restores the region on stop.

**Tech Stack:** Rust 2024, `libc` (already a unix dependency), `serde_json`, existing `cache`/`render`/`ansi` modules. No new crates.

**Spec:** `docs/superpowers/specs/2026-12-06-asciifetch-strip-design.md`

## Global Constraints

- Linux/unix only; single binary; **no new crates**.
- Strip mode never enables raw mode, never enters the alternate screen, and the painter **never reads stdin** (`Stdio::null()`).
- Default strip height `max(4, rows/2)`, clamped `3..=rows-2`; refuse when `rows < 5`.
- Strip width `clamp(round5(cols - 4), 20, 160).min(cols)`; art preserves aspect and is centred. Explicit `-W` wins; explicit `-H h` becomes the height cap clamped to the strip. Art taller/wider than the strip is cropped, never stretched.
- Art lines are clipped with `ansi::clip_visible` so an over-wide render can never wrap out of the strip.
- Scroll region is rows `1..rows-k`; strip is `rows-k+1..rows`.
- Painter args: `__painter <entry> <strip> <rows> <cols> <start_pgrp> <loops> <registry>` (positional, hidden). `start_pgrp` is the parent's process group; the painter adopts the shell's group when the foreground group first changes.
- Registry: `$XDG_RUNTIME_DIR/asciifetch/painters/<sanitized-tty>.json`, fallback `/tmp/asciifetch-<uid>/painters/`, mode `0700`.
- Exit codes: success 0, runtime error 1, CLI usage 2.
- Every task ends with `cargo fmt`, `cargo test`, `cargo clippy --all-targets -- -D warnings` green and a commit.
- Existing behaviour (`--full`, stills, cache format, native/compat backends) is unchanged.

## Review Focus

1. **`Ctrl-L`/`clear` while playing** — the prompt must stay usable. The painter must only ever address rows inside the strip, never `ESC[H`/`ESC[2J`. Pinned in Task 11.
2. **Input is never consumed** — typing, `Ctrl-C`, and tab completion belong to the shell. Painter stdin must be `/dev/null`; pinned in Task 11.
3. **`kill -9` of the painter** — `asciifetch --stop` must repair the region and remove the registry. Pinned in Task 11.
4. **Cache sweep/clear with a live painter** — frames in use must not be evicted; `--clear-cache` stops painters first. Pinned in Task 6 (multi-key protection) and Task 10 (`--clear-cache` calls `stop_all` before `clear`).
5. **Terminal resize mid-playback** — painter exits cleanly and resets margins instead of painting garbage. Pinned in Tasks 8 and 11.
6. **Refusals** — non-tty, `TERM=dumb`, tiny terminal, background invocation, and `--no-cache` in strip mode. Pinned in Tasks 9, 10, 11.

---

### Task 1: TTY helpers

**Files:**
- Create: `src/tty.rs`
- Modify: `src/main.rs` (add `mod tty;`)

**Interfaces:**
- Produces: `tty::is_tty(fd: i32) -> bool`, `tty::size(fd: i32) -> anyhow::Result<(u16, u16)>` (cols, rows), `tty::name(fd: i32) -> anyhow::Result<PathBuf>`, `tty::foreground_pgrp(fd: i32) -> anyhow::Result<i32>`, `tty::process_group() -> i32`.

- [ ] **Step 1: Write the failing test** in `src/tty.rs`

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    fn a_char_device_that_is_not_a_tty_is_rejected() {
        let f = std::fs::File::open("/dev/null").unwrap();
        let fd = f.as_raw_fd();
        assert!(!is_tty(fd));
        assert!(size(fd).is_err());
        assert!(name(fd).is_err());
        assert!(foreground_pgrp(fd).is_err());
    }

    #[test]
    fn process_group_is_positive() {
        assert!(process_group() > 0);
    }
}
```

- [ ] **Step 2: Run it and watch it fail**

Run: `cargo test tty:: -- --nocapture`
Expected: compile error, functions not defined.

- [ ] **Step 3: Implement**

Use `libc::isatty`, `libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws)` with `libc::winsize`, `libc::ttyname_r` into a 128-byte buffer, `libc::tcgetpgrp`, `libc::getpgrp`. Reject `ws.ws_col == 0 || ws.ws_row == 0` and any `-1` return with `io::Error::last_os_error()`.

- [ ] **Step 4: Verify**

Run: `cargo test tty:: -v && cargo clippy --all-targets -- -D warnings`
Expected: PASS, no warnings.

- [ ] **Step 5: Commit**

```bash
git add src/tty.rs src/main.rs
git commit -m "feat: add tty size, name, and foreground helpers"
```

---

### Task 2: Strip geometry

**Files:**
- Create: `src/strip/mod.rs`, `src/strip/geometry.rs`
- Modify: `src/main.rs` (add `mod strip;`)

**Interfaces:**
- Produces:
  - `geometry::strip_rows(rows: u16, requested: Option<u16>) -> anyhow::Result<u16>`
  - `geometry::strip_cols(cols: u16) -> u16`
  - `geometry::Fit::{Width, Height { cap: u16 }}`
  - `geometry::fit(src_w: u32, src_h: u32, cols: u16, cap: u16) -> Fit`
  - `geometry::Layout { pub top: u16, pub left: u16 }`
  - `geometry::layout(strip: u16, cols: u16, art_rows: u16, art_cols: u16) -> Layout`
  - `geometry::frame_index(elapsed_ms: u64, fps: f32) -> u64`

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn strip_height_defaults_to_half_and_clamps() {
    assert_eq!(strip_rows(24, None).unwrap(), 12);
    assert_eq!(strip_rows(9, None).unwrap(), 4);
    assert_eq!(strip_rows(7, None).unwrap(), 4);
    assert_eq!(strip_rows(5, None).unwrap(), 3);
    assert!(strip_rows(4, None).is_err());
    assert_eq!(strip_rows(24, Some(20)).unwrap(), 20);
    assert_eq!(strip_rows(10, Some(50)).unwrap(), 8);
    assert!(strip_rows(24, Some(2)).is_err());
}

#[test]
fn strip_width_rounds_and_clamps() {
    assert_eq!(strip_cols(80), 75);
    assert_eq!(strip_cols(100), 95);
    assert_eq!(strip_cols(30), 25);
    assert_eq!(strip_cols(20), 20);
    assert_eq!(strip_cols(10), 10);
    assert_eq!(strip_cols(200), 160);
}

#[test]
fn fit_preserves_aspect_and_prefers_height_when_needed() {
    // 16:9 at 80 cells would be 16 rows; a 12-row strip binds.
    assert_eq!(fit(2560, 1080, 80, 12), Fit::Height { cap: 12 });
    // A wide panorama at 100 cells is only 5 rows: width binds.
    assert_eq!(fit(1000, 100, 100, 12), Fit::Width);
}

#[test]
fn layout_centres_within_the_strip() {
    assert_eq!(layout(12, 80, 6, 40), Layout { top: 3, left: 20 });
    assert_eq!(layout(12, 80, 12, 80), Layout { top: 0, left: 0 });
}

#[test]
fn frame_index_is_floor_of_elapsed_times_fps() {
    assert_eq!(frame_index(0, 30.0), 0);
    assert_eq!(frame_index(33, 30.0), 0);
    assert_eq!(frame_index(34, 30.0), 1);
    assert_eq!(frame_index(1000, 30.0), 30);
    assert_eq!(frame_index(500, 2.0), 1);
}
```

- [ ] **Step 2: Run and confirm failure**

Run: `cargo test strip::geometry -v`
Expected: compile error.

- [ ] **Step 3: Implement**

- `strip_rows`: `requested.unwrap_or(max(4, rows / 2))`; error if `requested == Some(n)` and `n < 3`; error if `rows < 5`; clamp upper to `rows - 2`.
- `strip_cols`: `((cols.saturating_sub(4) + 2) / 5 * 5).clamp(20, 160).min(cols)`. Add `assert_eq!(strip_cols(10), 10);` to the width test.
- `fit`: `natural = (u64::from(cols) * u64::from(src_h.max(1))) / (2 * u64::from(src_w.max(1)))`; `Width` when `natural <= cap`, else `Height { cap }`.
- `layout`: top `strip.saturating_sub(art_rows) / 2`, left `cols.saturating_sub(art_cols) / 2`.
- `frame_index`: `((elapsed_ms as f64 * f64::from(fps.max(0.0))) / 1000.0).floor() as u64`.

`src/strip/mod.rs` declares `pub mod geometry;` (and later modules).

- [ ] **Step 4: Verify**

Run: `cargo test strip::geometry -v`
Expected: PASS (5 tests).

- [ ] **Step 5: Commit**

```bash
git add src/strip/mod.rs src/strip/geometry.rs src/main.rs
git commit -m "feat: add strip geometry and frame timing"
```

---

### Task 3: Escape sequence builders and ANSI clipping

**Files:**
- Create: `src/strip/escape.rs`
- Modify: `src/strip/mod.rs` (`pub mod escape;`), `src/ansi.rs` (`clip_visible`)

**Interfaces:**
- Produces:
  - `escape::setup(rows: u16, strip: u16) -> Vec<u8>`
  - `escape::frame(rows: u16, strip: u16, layout: Layout, lines: &[&str]) -> Vec<u8>`
  - `escape::teardown(rows: u16, strip: u16) -> Vec<u8>`
  - `escape::release() -> &'static [u8]` (`b"\x1b7\x1b[r\x1b8"`, resets margins without moving the cursor)
  - `escape::reset_margins() -> &'static [u8]` (`b"\x1b[r"`, only for teardown/last resort)
  - `ansi::clip_visible(s: &str, width: usize) -> String` — copies escape sequences verbatim, counts visible cells, stops before a wide glyph that would straddle the edge, and appends `ESC[0m` when it cut anything.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn setup_resets_margins_scrolls_and_opens_a_prompt_line() {
    assert_eq!(
        setup(24, 12),
        b"\x1b[r\x1b[12S\x1b[1;12r\x1b[12;1H\n".to_vec()
    );
}

#[test]
fn a_frame_saves_the_cursor_clears_every_strip_row_and_restores() {
    let bytes = frame(24, 2, Layout { top: 0, left: 2 }, &["ab", "cd"]);
    assert_eq!(
        bytes,
        b"\x1b7\x1b[1;22r\
          \x1b[23;1H\x1b[2K\x1b[23;3Hab\x1b[0m\
          \x1b[24;1H\x1b[2K\x1b[24;3Hcd\x1b[0m\
          \x1b8"
            .to_vec()
    );
}

#[test]
fn missing_and_extra_art_lines_never_escape_the_strip() {
    let one = frame(24, 3, Layout { top: 1, left: 0 }, &["x"]);
    assert_eq!(one.iter().filter(|b| **b == b'K').count(), 3);
    let many = frame(24, 1, Layout { top: 0, left: 0 }, &["a", "b", "c"]);
    assert!(many.contains(&b'a'));
    assert!(!many.contains(&b'b') && !many.contains(&b'c'));
}

#[test]
fn teardown_clears_the_strip_and_restores_the_region() {
    assert_eq!(
        teardown(24, 2),
        b"\x1b7\x1b[23;1H\x1b[2K\x1b[24;1H\x1b[2K\x1b[r\x1b8".to_vec()
    );
    assert_eq!(release(), b"\x1b7\x1b[r\x1b8");
    assert_eq!(reset_margins(), b"\x1b[r");
}

#[test]
fn clipping_preserves_escapes_and_drops_a_straddling_wide_glyph() {
    assert_eq!(clip_visible("\x1b[31mab\x1b[0m", 5), "\x1b[31mab\x1b[0m");
    let cut = clip_visible("abcdef", 3);
    assert_eq!(cut, "abc\x1b[0m");
    assert_eq!(clip_visible("a漢b", 2), "a\x1b[0m");
    assert_eq!(clip_visible("a漢b", 4), "a漢b");
}
```

The last four live in `src/ansi.rs` (import `clip_visible` from `super::*`); the strip ones in `src/strip/escape.rs`.

- [ ] **Step 2: Run and confirm failure**

Run: `cargo test strip::escape -v && cargo test ansi:: -v`
Expected: compile error.

- [ ] **Step 3: Implement**

`top = rows - strip`. `setup` = `ESC[r`, `ESC[{strip}S`, `ESC[1;{top}r`, `ESC[{top};1H`, `\n`. `frame` writes `ESC7`, then `ESC[1;{top}r`, then for `i in 0..strip`: `ESC[{top+1+i};1H ESC[2K`, and when `i` is within `layout.top..layout.top + lines.len()` also `ESC[{row};{layout.left+1}H <line> ESC[0m`; finally `ESC8`. Use `write!` on a `Vec<u8>`; stop once `layout.top + j >= strip`, so extra lines are dropped.

`clip_visible` walks chars with `unicode_width::UnicodeWidthChar`, copies escape spans using the same rules as `visible_width`, and stops at the first char that would exceed `width`; if it dropped anything, append `ESC[0m`. The width passed by the painter is `cols - layout.left`.

- [ ] **Step 4: Verify**

Run: `cargo test strip::escape -v && cargo test ansi:: -v`
Expected: PASS (4 + 6 tests, existing measurement tests included).

- [ ] **Step 5: Commit**

```bash
git add src/strip/mod.rs src/strip/escape.rs src/ansi.rs
git commit -m "feat: add strip setup, paint, teardown, and ANSI clipping"
```

---

### Task 4: Painter registry and stop protocol

**Files:**
- Create: `src/strip/registry.rs`
- Modify: `src/strip/mod.rs` (`pub mod registry;`)

**Interfaces:**
- Produces:
  - `registry::Entry { pid: u32, key: String, entry: PathBuf, tty: String, rows: u16, strip: u16, started_unix: u64 }` (`Serialize`, `Deserialize`, `Debug`, `Clone`, `PartialEq`)
  - `registry::runtime_root() -> PathBuf`
  - `registry::path(tty: &Path) -> PathBuf`
  - `registry::path_in(root: &Path, tty: &Path) -> PathBuf`
  - `registry::write(entry: &Entry, path: &Path) -> anyhow::Result<()>`
  - `registry::read(path: &Path) -> anyhow::Result<Option<Entry>>`
  - `registry::remove_if_ours(path: &Path, pid: u32) -> anyhow::Result<()>`
  - `registry::alive(pid: u32) -> bool`
  - `registry::matches_cmdline(cmdline: &[u8], registry_path: &Path) -> bool`
  - `registry::is_live_painter(entry: &Entry, path: &Path) -> bool`
  - `registry::active_keys() -> anyhow::Result<Vec<String>>`
  - `registry::stop(path: &Path, tty: &Path) -> anyhow::Result<bool>`
  - `registry::stop_all() -> anyhow::Result<()>`

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn tty_paths_become_safe_file_names() {
    assert_eq!(path_in(Path::new("/run"), Path::new("/dev/pts/3")), Path::new("/run/dev-pts-3.json"));
}

#[test]
fn an_entry_round_trips_and_removal_checks_the_pid() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.json");
    let entry = fixture(4242);
    write(&entry, &path).unwrap();
    assert_eq!(read(&path).unwrap(), Some(entry));
    remove_if_ours(&path, 4243).unwrap();
    assert!(path.exists());
    remove_if_ours(&path, 4242).unwrap();
    assert!(!path.exists());
    assert_eq!(read(&path).unwrap(), None);
}

#[test]
fn the_cmdline_guard_requires_the_marker_and_our_registry() {
    let reg = Path::new("/run/asciifetch/x.json");
    let cmd = b"asciifetch\0__painter\0/e/frames\0/run/asciifetch/x.json\0";
    assert!(matches_cmdline(cmd, reg));
    assert!(!matches_cmdline(cmd, Path::new("/run/asciifetch/y.json")));
    assert!(!matches_cmdline(b"asciifetch\0other\0", reg));
}

#[test]
fn a_process_that_is_not_our_painter_is_not_live() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.json");
    let mut entry = fixture(std::process::id());
    write(&entry, &path).unwrap();
    assert!(!is_live_painter(&entry, &path));
    entry.pid = u32::MAX;
    assert!(!is_live_painter(&entry, &path));
}

#[test]
fn stopping_a_missing_entry_is_a_no_op() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!stop(&dir.path().join("none.json"), Path::new("/dev/pts/1")).unwrap());
}
```

`fixture(pid)` builds `Entry { pid, key: "k".into(), entry: "/e".into(), tty: "/dev/pts/3".into(), rows: 24, strip: 12, started_unix: 0 }`.

- [ ] **Step 2: Run and confirm failure**

Run: `cargo test strip::registry -v`
Expected: compile error.

- [ ] **Step 3: Implement**

- `runtime_root`: `$XDG_RUNTIME_DIR/asciifetch`, else `/tmp/asciifetch-<uid>/` (uid via `libc::getuid`), else `std::env::temp_dir().join("asciifetch")`.
- `path_in`: sanitize each non-alphanumeric byte of the tty path to `-`, trim `-`, append `.json`.
- `write`: create parent dirs with `0700` (`PermissionsExt`), write `manifest.json.<pid>.tmp` then `rename`.
- `read`: `NotFound` → `Ok(None)`; bad JSON → error.
- `alive`: `unsafe { libc::kill(pid as i32, 0) } == 0` (also treat `EPERM` as alive).
- `matches_cmdline`: split on `\0`, require `__painter` and the exact registry path bytes.
- `is_live_painter`: `alive(entry.pid) && matches_cmdline(std::fs::read("/proc/<pid>/cmdline"), path)`.
- `active_keys`: read the painters dir (missing → empty), keep keys from live entries, and skip unreadable or corrupt files (one bad registry must not block playback).
- `stop`: missing → `false`; not live → write `escape::teardown(entry.rows, entry.strip)` to the tty path (open it read-write, errors ignored), remove, `false`; live → `SIGTERM`, poll 100×20 ms for the file to vanish; if still there, write teardown, `SIGKILL`, remove, `true`. Writing to the tty path (not stdout) keeps the unit tests quiet and works from a different session.
- `stop_all`: iterate the dir, `SIGTERM` every live painter and remove entries whose pid is dead (no escape writes to other terminals).

`path(tty) = path_in(&runtime_root().join("painters"), tty)`; `path_in` is public so the pty tests and unit tests can point it at a temp dir.

- [ ] **Step 4: Verify**

Run: `cargo test strip::registry -v`
Expected: PASS (5 tests).

- [ ] **Step 5: Commit**

```bash
git add src/strip/mod.rs src/strip/registry.rs
git commit -m "feat: add strip painter registry and stop protocol"
```

---

### Task 5: Aspect-preserving height cap in the renderer

**Files:**
- Modify: `src/render.rs` (`RenderOptions`, `fingerprint`, `converter_args`, manifest `rows`, tests)
- Modify: every `RenderOptions { … }` literal (`rg "RenderOptions \{" src/`)

**Interfaces:**
- `RenderOptions` gains `pub height_cap: Option<u16>`.
- `converter_args` emits `-H <cap>` when `height_cap` is set, before the art-mode flags; `rows` keeps its `-d cols,rows` meaning.
- Fingerprint gains `cap={n}` (or `-`).
- Manifest `rows` = `height_cap.or(rows).unwrap_or(0)`.

- [ ] **Step 1: Write the failing tests** in `src/render.rs`

```rust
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
```

Extend the existing `opts(width)` helper with `height_cap: None`.

- [ ] **Step 2: Run and confirm failure**

Run: `cargo test render::tests::a_height_cap -v`
Expected: compile error (`no field height_cap`).

- [ ] **Step 3: Implement**

Add the field, update every literal with `height_cap: None` (main and tests), add the cap to `fingerprint`, and in `converter_args` put the `-H` branch before the `rows`/`-W` branch. Update the manifest write to use the new helper. Bump nothing else.

- [ ] **Step 4: Verify**

Run: `cargo test render:: -v`
Expected: PASS, including the existing `-d`/`-W` tests.

- [ ] **Step 5: Commit**

```bash
git add src/render.rs src/main.rs
git commit -m "feat: add an aspect-preserving height cap to renders"
```

---

### Task 6: Sweep protects several live keys

**Files:**
- Modify: `src/cache.rs` (`sweep`, `sweep_at`, tests)
- Modify: `src/main.rs` (call site)

**Interfaces:**
- `cache::sweep(max_bytes: u64, protect: &[&str]) -> Result<u64>`; `sweep_at(root, max_bytes, protect)` keeps every named key and the newest entry.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn sweep_keeps_every_protected_key() {
    // three entries; "old" and "mid" are older than "new", cap below the total
    let removed = sweep_at(dir.path(), 8000, &["old", "mid"]).unwrap();
    assert_eq!(removed, 0);
    for name in ["old", "mid", "new"] {
        assert!(entry_dir_at(dir.path(), name).exists(), "{name} was evicted");
    }
}
```

Reuse the `sweep_keeps_the_entry_about_to_be_used` fixture (add the third entry); update all existing `sweep_at(...)` calls to pass `&[]`.

- [ ] **Step 2: Run and confirm failure**

Run: `cargo test cache::tests::sweep_keeps_every -v`
Expected: compile error (wrong arity).

- [ ] **Step 3: Implement**

Replace `Option<&str>` with `&[&str]`; the skip check becomes `protect.iter().any(|key| name == OsStr::new(key))`. Update `main.rs` to `cache::sweep(args.cache_max_size, &[key.as_str()])?` (Task 7 replaces this call with the prepared set).

- [ ] **Step 4: Verify**

Run: `cargo test cache:: -v`
Expected: PASS (existing sweep tests updated).

- [ ] **Step 5: Commit**

```bash
git add src/cache.rs src/main.rs
git commit -m "feat: let the cache sweep protect several entries"
```

---

### Task 7: Shared frame preparation

**Files:**
- Create: `src/frames.rs`
- Modify: `src/main.rs` (`mod frames;`, move the cache/render block out of `run_playback`)

**Interfaces:**
- `frames::Prepared { pub key: String, pub dir: PathBuf, pub manifest: Manifest, _staging: Option<tempfile::TempDir> }`
- `frames::prepare(input: &Path, media: &MediaInfo, opts: &RenderOptions, no_cache: bool, cache_max: u64, extra_protected: &[String]) -> anyhow::Result<Prepared>`
- `frames::render_options(args: &cli::Args, cols: u16, rows: Option<u16>, height_cap: Option<u16>, fps: f32) -> RenderOptions` — the single place for the art-mode precedence (`color` only when no other mode is set) and `map` cloning.
- `frames::split_lines(text: &str) -> Vec<String>` — moved from `backend` unchanged (split on `\n`, drop one trailing empty line).
- `frames::frame_path(dir: &Path, index: u32) -> PathBuf` — `dir/frames/{:06}.ansi` with `index + 1`.

`prepare` computes the key (including `render::tool_versions()`), calls `cache::sweep(cache_max, &protected)` where `protected = extra_protected ∪ [key]`, then looks up, or renders into a temp dir and commits (`no_cache` skips lookup/sweep and keeps the temp dir alive).

- [ ] **Step 1: Refactor under the existing tests**

Move the key/lookup/render/commit code from `run_playback` into `frames.rs` unchanged, and move the `RenderOptions { … }` construction into `render_options`. Move `split_lines` from `backend/mod.rs` to `frames.rs` and have `backend` call it; add `frame_path` and use it in `backend::read_frame`. No behaviour change: `--clear-cache` stays in `main`.

- [ ] **Step 2: Verify the move**

Run: `cargo test && cargo clippy --all-targets -- -D warnings`
Expected: all 81 tests still pass (75 unit + 6 integration).

- [ ] **Step 3: Verify a cache hit end to end**

```bash
XDG_CACHE_HOME=/tmp/af-frames-check ./target/debug/asciifetch example.mp4 --width 20 --fps 4 --loop 1 --no-fetch
XDG_CACHE_HOME=/tmp/af-frames-check ./target/debug/asciifetch example.mp4 --width 20 --fps 4 --loop 1 --no-fetch
```
Expected: both exit 0; the second run starts without rendering (no ffmpeg delay).

- [ ] **Step 4: Commit**

```bash
git add src/frames.rs src/main.rs
git commit -m "refactor: share frame preparation between playback modes"
```

---

### Task 8: Painter state machine and loop

**Files:**
- Create: `src/strip/painter.rs`
- Modify: `src/strip/mod.rs` (`pub mod painter;`)

**Interfaces:**
- Produces:
  - `painter::Action::{Write(Vec<u8>), Sleep(Duration), Exit}` (`Debug`, `PartialEq`)
  - `painter::Painter::load(entry: &Path, strip: u16, rows: u16, cols: u16, start_pgrp: i32, loops: u32) -> anyhow::Result<Painter>`
  - `painter::Painter::tick(&mut self, now_ms: u64, pgrp: i32, size: (u16, u16)) -> Vec<Action>`
  - `painter::Args { pub entry: PathBuf, pub strip: u16, pub rows: u16, pub cols: u16, pub start_pgrp: i32, pub loops: u32, pub registry: PathBuf }`
  - `painter::parse(argv: &[std::ffi::OsString]) -> anyhow::Result<Args>`
  - `painter::run(args: Args) -> anyhow::Result<i32>`

`load` reads `manifest.json`, requires `frame_count > 0` and `fps > 0`, reads `frames/000001.ansi` (via `frames::frame_path` + `frames::split_lines`), records `art_rows` (line count) and `art_cols` (`ansi::visible_width` max), computes the `geometry::layout`, and stores `(rows, cols)` as the expected terminal size.

Group logic in `tick`: keep `shell_pgrp: Option<i32>`. While it is `None` the painter is active (the parent is the foreground group by construction); the first **positive** foreground group different from `start_pgrp` is adopted as the shell and the frame is repainted. Once adopted, `pgrp == shell_pgrp` is active and anything else (`pgrp <= 0` included) is a foreground app.

`tick` otherwise: size change → `Exit`; paused → first pause writes `escape::release()` then `Sleep(50ms)`, no paint; resuming repaints immediately; index from `geometry::frame_index`; `loops > 0 && index >= u64::from(frame_count) * u64::from(loops)` → `Exit`; paint when the index changes, `Sleep(min(next deadline, 33ms))`. Painting clips each line with `ansi::clip_visible(line, cols - layout.left)` before building the frame bytes. A missing frame file → `Exit`.

- [ ] **Step 1: Write the failing tests**

```rust
fn painter() -> (tempfile::TempDir, Painter) {
    let dir = tempfile::tempdir().unwrap();
    // write manifest.json (fps 2, frame_count 2) and frames/000001.ansi, 000002.ansi
    let p = Painter::load(dir.path(), 2, 24, 80, 100, 0).unwrap();
    (dir, p)
}

#[test]
fn paints_frame_zero_then_waits_for_the_next_period() {
    let (_dir, mut p) = painter();
    let first = p.tick(0, 100, (24, 80));
    assert!(matches!(first.as_slice(), [Action::Write(_)]));
    let early = p.tick(400, 100, (24, 80));
    assert!(matches!(early.as_slice(), [Action::Sleep(_)]));
    let due = p.tick(500, 100, (24, 80));
    assert!(matches!(due.as_slice(), [Action::Write(_)]));
}

#[test]
fn finite_loops_exit_after_the_last_frame() {
    let dir = tempfile::tempdir().unwrap();
    // same fixture, fps 2, frame_count 2
    let mut p = Painter::load(dir.path(), 2, 24, 80, 100, 1).unwrap();
    let _ = p.tick(0, 100, (24, 80));
    let _ = p.tick(500, 100, (24, 80));
    assert_eq!(p.tick(1000, 100, (24, 80)), vec![Action::Exit]);
}

#[test]
fn the_shell_group_is_adopted_and_apps_pause_the_painter() {
    let (_dir, mut p) = painter();
    // Parent is still the foreground group.
    let _ = p.tick(0, 100, (24, 80));
    // Parent exits; the shell reclaims the tty. Adopt 200 and repaint.
    assert!(matches!(p.tick(10, 200, (24, 80)).as_slice(), [Action::Write(_)]));
    // vim takes the foreground: pause once and reset the margins.
    assert_eq!(
        p.tick(20, 300, (24, 80)),
        vec![Action::Write(b"\x1b7\x1b[r\x1b8".to_vec()), Action::Sleep(Duration::from_millis(50))]
    );
    // Back at the shell: repaint immediately.
    assert!(matches!(p.tick(30, 200, (24, 80)).as_slice(), [Action::Write(_)]));
}

#[test]
fn a_resize_ends_the_painter() {
    let (_dir, mut p) = painter();
    assert_eq!(p.tick(0, 100, (25, 80)), vec![Action::Exit]);
}
```

- [ ] **Step 2: Run and confirm failure**

Run: `cargo test strip::painter -v`
Expected: compile error.

- [ ] **Step 3: Implement the state machine, then `run`**

`run`: install `SIGTERM`/`SIGINT`/`SIGHUP` with `signal_hook::flag`; `start = Instant::now()`; loop reading `tty::foreground_pgrp(1)` and `tty::size(1)`, execute actions against the locked `io::stdout()`, break on `Exit`, a failed write, the signal flag, or an error from either tty call; then write `escape::teardown(rows, strip)` (on resize, only `escape::release()`), `registry::remove_if_ours`, return 0.

- [ ] **Step 4: Verify**

Run: `cargo test strip::painter -v && cargo clippy --all-targets -- -D warnings`
Expected: PASS (4 tests).

- [ ] **Step 5: Commit**

```bash
git add src/strip/mod.rs src/strip/painter.rs
git commit -m "feat: add the detached strip painter"
```

---

### Task 9: Strip parent: setup, spawn, stop, dispatch

**Files:**
- Modify: `src/strip/mod.rs`

**Interfaces:**
- Produces:
  - `strip::run(args: &cli::Args, input: &Path, media: &MediaInfo) -> anyhow::Result<()>`
  - `strip::stop_this_tty(repair: bool) -> anyhow::Result<()>`
  - `strip::painter_entry(argv: Vec<std::ffi::OsString>) -> anyhow::Result<i32>`
  - `strip::check_foreground(foreground: i32, own: i32) -> anyhow::Result<()>`
  - `strip::painter_argv(entry: &Path, strip: u16, rows: u16, cols: u16, start_pgrp: i32, loops: u32, registry: &Path) -> Vec<std::ffi::OsString>`

`run`:

1. Refuse non-tty (`tty::is_tty(1)`), `TERM` empty/`dumb`, and `foreground != own` via `check_foreground(tty::foreground_pgrp(1)?, tty::process_group())`.
2. `(cols, rows) = tty::size(1)?`; `strip = geometry::strip_rows(rows, args.strip_rows)?`; `width = args.width.unwrap_or_else(|| geometry::strip_cols(cols))`.
3. Height cap: `args.height.map(|h| h.min(strip))`, else `args.width.is_some()` → `None` (explicit width wins, art may be cropped), else `match geometry::fit(media.width, media.height, width, strip) { Fit::Width => None, Fit::Height { cap } => Some(cap) }`.
4. `fps = args.fps.unwrap_or(media.fps.min(30.0)).max(0.001)`, `loops = args.loops`; `opts = frames::render_options(args, width, None, cap, fps)`; `prepared = frames::prepare(..., &registry::active_keys()?)`.
5. `stop_this_tty(false)` (tear down an existing strip on this tty).
6. Write and flush `escape::setup(rows, strip)`; spawn. A spawn error writes `escape::teardown(rows, strip)` and returns the error.
7. Write the registry entry immediately (with the child pid). A write error sends `SIGTERM` to the child, writes teardown, and returns the error — a painter `--stop` cannot find must never be left running.
8. `std::thread::sleep(30ms)`; `try_wait()` → on exit, remove the entry, write teardown, `bail!("the painter exited immediately")`.
9. Return `Ok(())`.

`spawn`: `Command::new(std::env::current_exe()?)` with `painter_argv`, `.stdin(Stdio::null())`, and a `pre_exec` that calls `libc::setpgid(0, 0)` (own background process group, same session, so the tty stays usable).

`stop_this_tty(repair)`: `let tty = tty::name(1)?; let path = registry::path(&tty);` when `repair` and `registry::read(&path)?` is `None`, write and flush `escape::release()` (this repairs a parent killed between setup and registry write); then `registry::stop(&path, &tty)?`.

`painter_entry`: `painter::parse(&argv)` then `painter::run(args)`.

- [ ] **Step 1: Write the failing unit tests**

```rust
#[test]
fn painter_argv_is_hidden_and_positional() {
    let argv = painter_argv(Path::new("/e"), 12, 24, 80, 777, 0, Path::new("/r/x.json"));
    let text: Vec<_> = argv.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    assert_eq!(text, ["__painter", "/e", "12", "24", "80", "777", "0", "/r/x.json"]);
}

#[test]
fn only_the_foreground_process_group_may_start_a_strip() {
    assert!(check_foreground(777, 777).is_ok());
    assert!(check_foreground(778, 777).is_err());
}
```

- [ ] **Step 2: Run and confirm failure**

Run: `cargo test strip::tests -v`
Expected: compile error.

- [ ] **Step 3: Implement**

`sleep 30ms` uses `std::thread::sleep`. Registry entry uses `prepared.key`, `prepared.dir`, the tty path string, `rows`, `strip`, the child pid, and `now_unix` (reuse `cache`'s helper or `SystemTime`).

- [ ] **Step 4: Verify**

Run: `cargo test strip:: -v`
Expected: PASS (all strip unit tests).

- [ ] **Step 5: Commit**

```bash
git add src/strip/mod.rs
git commit -m "feat: set up the strip, spawn the painter, and stop it"
```

---

### Task 10: CLI, main wiring, and docs

**Files:**
- Modify: `src/cli.rs`, `src/main.rs`, `Cargo.toml`, `Cargo.lock`, `README.md`

**Interfaces:**
- `Args.input` becomes `Option<PathBuf>` with `required_unless_present = "stop"`.
- New flags: `pub full: bool` (`--full`), `pub strip_rows: Option<u16>` (`--strip-rows`, `range(3..)`, `conflicts_with = "full"`), `pub stop: bool` (`--stop`).
- `main` dispatches `__painter` before clap; `run` handles `--stop`, animated-strip default, and `--no-cache` refusal.

- [ ] **Step 1: Write the failing CLI tests**

```rust
#[test]
fn stop_needs_no_input_and_full_and_strip_rows_conflict() {
    assert!(Args::try_parse_from(["asciifetch", "--stop"]).unwrap().stop);
    assert!(Args::try_parse_from(["asciifetch"]).is_err());
    assert!(Args::try_parse_from(["asciifetch", "in.mp4", "--full", "--strip-rows", "10"]).is_err());
    assert_eq!(Args::try_parse_from(["asciifetch", "in.mp4", "--strip-rows", "10"]).unwrap().strip_rows, Some(10));
}
```

Also extend `every_documented_flag_parses` with `--full`, and add `--stop` / `--strip-rows` to `help_lists_every_documented_flag` in `tests/cli.rs`. Add to `tests/cli.rs`:

```rust
#[test]
fn no_cache_without_full_is_a_usage_error_for_animations() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_asciifetch"))
        .args(["example.mp4", "--no-cache"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}
```

- [ ] **Step 2: Run and confirm failure**

Run: `cargo test cli:: -v`
Expected: compile error / assertions fail.

- [ ] **Step 3: Implement**

- `main`: collect `args_os`; if the second item is `__painter`, call `strip::painter_entry(rest)` and exit; otherwise `cli::Args::parse()`.
- `run` (order matters):
  1. `--stop` → `strip::stop_this_tty(true)` and return 0, **before** the input existence check (there may be no input).
  2. `let input = args.input.as_ref().context("missing INPUT")?`; resolve/probe exactly as today.
  3. animated and `!full` → if `--no-cache`, print `asciifetch: --no-cache needs --full` to stderr and return `Ok(2)`; if `--clear-cache`, `registry::stop_all()` then `cache::clear()`; call `strip::run(&args, input, &media)` and return 0.
  4. otherwise (still, or `--full`): if `--clear-cache`, `cache::clear()`; `Terminal::enter`, `frames::prepare`, and the existing playback.
- Bump `Cargo.toml` to `0.2.0`.
- README: new default, `--full`, `--strip-rows`, `--stop`, the `Ctrl-L`/resize/`kill -9`/`TOSTOP` caveats, `--no-cache` only with `--full`, that explicit `-W`/`-H` crop rather than stretch in strip mode, and that `--backend`/`--info-interval`/`--fastfetch-args`/`--no-fetch`/`--no-key-exit` have no effect in strip mode.

- [ ] **Step 4: Verify**

Run: `cargo test && cargo clippy --all-targets -- -D warnings`
Expected: all tests pass.

- [ ] **Step 5: Commit**

```bash
git add src/cli.rs src/main.rs Cargo.toml Cargo.lock README.md tests/cli.rs
git commit -m "feat: default animated inputs to the live strip"
```

---

### Task 11: PTY integration tests

**Files:**
- Create: `tests/pty.rs`

**Interfaces (test-only):**

```rust
struct Harness { /* pty (24x80), temp cache dir, temp runtime dir, generated fixture */ }
struct Run { child: Child, bytes: Vec<u8> }

impl Harness {
    fn new() -> Harness;                       // creates dirs + testsrc.gif fixture
    fn start(&self, extra: &[&str]) -> Run;    // spawn on this pty; waits for parent exit
    fn stop(&self) -> Vec<u8>;                 // `asciifetch --stop` on the same pty
    fn registry(&self) -> PathBuf;             // the single painters/*.json
    fn read_pid(&self) -> u32;
}
```

`Harness::start` sets `XDG_CACHE_HOME`/`XDG_RUNTIME_DIR`/`TERM=xterm-256color` to controlled values, spawns with stdio from the pty slave, and a `pre_exec` that calls `setsid()` + `ioctl(TIOCSCTTY)` so the binary is the tty's foreground group (the parent check). `stop`/`start_exit` attach the same stdio **without** claiming the tty, so they cannot steal the painter's session. `Run` keeps reading the master for ~1 s after the parent exits (painter bytes) and its `Drop` calls `Harness::stop`, so a failed assertion never leaks a painter. `registry()` scans `runtime/asciifetch/painters/` and expects exactly one file.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn the_parent_returns_and_the_painter_stays_in_the_strip() {
    let h = Harness::new();
    let run = h.start(&["--fps", "2"]);          // asserts parent exited 0
    assert!(run.bytes.windows(7).any(|w| w == b"\x1b[1;12r"), "region not set");
    assert!(run.bytes.windows(2).any(|w| w == b"\x1b7"), "no frame painted");
    // Rows the painter addresses are the ones inside its save/restore frame.
    for row in rows_inside_cursor_saves(&run.bytes) {
        assert!(row >= 13, "painter addressed row {row}, above the strip");
    }
    assert!(!run.bytes.windows(4).any(|w| w == b"\x1b[2J"), "painter cleared the screen");
    assert!(!run.bytes.windows(3).any(|w| w == b"\x1b[H"), "painter homed the cursor");
}

#[test]
fn the_painter_never_reads_input() {
    let h = Harness::new();
    let _run = h.start(&["--fps", "2"]);
    let pid = h.read_pid();
    let fd0 = std::fs::read_link(format!("/proc/{pid}/fd/0")).unwrap();
    assert_eq!(fd0, std::path::Path::new("/dev/null"));
}

#[test]
fn stop_restores_the_region_and_removes_the_entry() {
    let h = Harness::new();
    let _run = h.start(&["--fps", "2"]);
    let stop = h.stop();
    assert!(stop.windows(3).any(|w| w == b"\x1b[r"), "region not reset");
    assert!(!h.registry().exists());
}

#[test]
fn a_second_run_takes_over_from_the_first() {
    let h = Harness::new();
    let first = h.start(&["--fps", "2"]);
    let first_pid = h.read_pid();
    let _second = h.start(&["--fps", "2"]);
    assert_ne!(h.read_pid(), first_pid);
    assert!(!pid_alive(first_pid));
    drop(first);
}

#[test]
fn stop_repairs_a_sigkilled_painter() {
    let h = Harness::new();
    let _run = h.start(&["--fps", "2"]);
    let pid = h.read_pid();
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    let stop = h.stop();
    assert!(stop.windows(3).any(|w| w == b"\x1b[r"));
    assert!(!h.registry().exists());
}

#[test]
fn no_cache_in_strip_mode_is_a_usage_error() {
    let h = Harness::new();
    assert_eq!(h.start_exit(&["--no-cache"]), 2);
}

#[test]
fn piped_output_is_refused() {
    let h = Harness::new();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_asciifetch"))
        .arg(h.fixture())
        .stdout(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
}
```

`rows_inside_cursor_saves` finds each `ESC7`…`ESC8` span and records every row number in its `ESC[row;colH` sequences (the setup and the shell's own output are excluded). `pid_alive` uses `kill(pid, 0)`. `start_exit` spawns on the pty and returns the exit status without requiring 0.

- [ ] **Step 2: Run and confirm failure**

Run: `cargo test --test pty -v`
Expected: compile error (no harness) or assertion failures.

- [ ] **Step 3: Implement the harness and tests**

Read the master with `libc::poll` and a deadline; never block indefinitely. Generate the fixture once per harness into its temp dir:

```
ffmpeg -y -v error -f lavfi -i testsrc=size=64x32:rate=4 -t 0.6 <dir>/testsrc.gif
```

Pass `testsrc.gif` as an absolute path plus `--loop 0`.

- [ ] **Step 4: Verify**

Run: `cargo test --test pty -- --test-threads=1 -v`
Expected: PASS (7 tests).

- [ ] **Step 5: Commit**

```bash
git add tests/pty.rs
git commit -m "test: cover strip setup, stop, takeover, and crash recovery in a pty"
```

---

### Task 12: Packaging, docs, and full verification

**Files:**
- Modify: `packaging/PKGBUILD` (`pkgver=0.2.0`), `README.md` (link the strip design), `docs/superpowers/specs/2026-12-06-asciifetch-strip-design.md` (Status: implemented after green)
- Test: whole repo

- [ ] **Step 1: Bump the packaging version**

`pkgver=0.2.0`; leave checksums/license/tag work to the author (still pending).

- [ ] **Step 2: Run the complete verification**

```bash
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
(cd packaging && makepkg --printsrcinfo >/dev/null)
```
Expected: all green; the existing 75 unit + 6 integration tests plus every new test.

- [ ] **Step 3: Manual PTY smoke test**

```bash
./target/release/asciifetch example.mp4 --width 30 --fps 10
# in the same terminal: ls, vim, Ctrl-L, then
./target/release/asciifetch --stop
```
Expected: animation visible in the bottom strip, shell usable, `vim` gets the full screen, `--stop` clears it.

- [ ] **Step 4: Commit**

```bash
git add packaging/PKGBUILD README.md docs/superpowers/specs/2026-12-06-asciifetch-strip-design.md
git commit -m "docs: document the live strip and bump packaging"
```

---

## Self-Review Notes

- Spec coverage: geometry (T2), sequences + clipping (T3), registry/stop (T4), aspect fit (T5), cache protection (T6), preparation (T7), painter (T8), parent (T9), CLI/default (T10), PTY evidence (T11), packaging/docs (T12).
- The pgrp pause/resume path is unit-tested in T8 (the PTY harness cannot change another session's foreground group); everything a real terminal adds is covered in T11.
- `Ctrl-L` safety is pinned by the "never addresses rows above the strip / never emits `ESC[H`/`ESC[2J`" assertion rather than by emulating a terminal.
- Explicit `-W`/`-H` precedence and `TOSTOP` are documented; the strip never stretches art.
