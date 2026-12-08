# Pinned Fetch Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make `asciifetch clip.mp4` draw the fetch below the command and pin it there, so the shell prompt appears underneath and the terminal stays usable while the animation loops until `--stop`.

**Architecture:** The parent paints frame 0 at the cursor row, reads the row with a DSR query, scrolls only if the block would leave the shell less than `MIN_SHELL` rows, and installs a DECSTBM region below the block. It then spawns the existing detached painter in a new "pinned" geometry, which repaints the block by absolute position. `--strip` keeps the bottom strip; `--full` and stills are untouched.

**Tech Stack:** Rust 2024, `anyhow`, `clap`, `crossterm`, `libc`, `serde`, existing painter/registry/escape machinery. No new crates.

**Spec:** [docs/superpowers/specs/2026-12-08-pinned-fetch-design.md](../specs/2026-12-08-pinned-fetch-design.md)

## Global Constraints

- `MIN_SHELL = 6` rows; `MIN_BLOCK = 3`; screens shorter than `MIN_SHELL + MIN_BLOCK` are refused with a hint to use `--full`.
- The DSR read timeout is 300 ms; no answer means the play-once fallback.
- The pinned path uses the compat compositor only; `--backend`, `--no-key-exit`, and `--info-interval` have no effect there.
- `--no-cache` is refused in pinned and strip modes with exit 2 and the message `asciifetch: --no-cache needs --full`.
- Animated `--loop` defaults to `0` (infinite) in pinned, strip, and full modes; stills always print once.
- Every task ends with `cargo fmt --check`, `cargo test`, `cargo clippy --all-targets -- -D warnings` all green, then a commit.
- No new dependencies. Version stays 0.2.0.

## Review Focus

- **A terminal that never answers `ESC[6n`:** must fall back to play-once, not hang, pin at row 0, or leave a half-installed region.
- **A fetch taller than `rows - MIN_SHELL`:** must clip trailing rows with a warning naming `--no-fetch`/`--fastfetch-args`, never overflow into the shell rows.
- **A previous painter on the same tty (strip or pinned):** must be stopped and reaped before the cursor read or any paint, or its teardown resets the new region.
- **A foreground program while pinned:** `vim`/`less` take the tty; the painter pauses, never releases the region, and re-asserts it on resume.
- **Resize, `--stop`, and a SIGKILLed painter:** margins must end full-screen, the registry cleaned, and the last frame left as ordinary history.

---

### Task 1: Cursor-row query

**Files:**
- Create: `src/dsr.rs`
- Modify: `src/main.rs` (add `mod dsr;`)

**Interfaces:**
- Produces: `dsr::cursor_row() -> Option<u16>` — the 1-based row of the controlling terminal's cursor, or `None` when there is no `/dev/tty`, raw mode fails, or no reply arrives in 300 ms.
- Produces: `dsr::parse_reply(&[u8]) -> Option<u16>` and `dsr::read_reply(RawFd, Duration) -> Option<u16>` (crate-visible, unit-tested).

- [ ] **Step 1: Write the failing parser and pipe tests**

```rust
// src/dsr.rs
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_dsr_reply_yields_its_row() {
        assert_eq!(parse_reply(b"\x1b[12;1R"), Some(12));
        assert_eq!(parse_reply(b"junk\x1b[3;40R"), Some(3));
        assert_eq!(parse_reply(b"\x1b[0;1R"), None);
        assert_eq!(parse_reply(b"\x1b[12R"), None);
        assert_eq!(parse_reply(b"nope"), None);
    }

    #[test]
    fn a_reply_over_a_pipe_is_read() {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: the array is ours and `pipe` fills both ends.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: the write end is open and the slice is a valid buffer.
        let n = unsafe { libc::write(fds[1], b"\x1b[12;1R".as_ptr().cast(), 8) };
        assert_eq!(n, 8);
        assert_eq!(read_reply(fds[0], Duration::from_millis(200)), Some(12));
        // SAFETY: these descriptors came from `pipe` and are closed once.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }

    #[test]
    fn silence_times_out() {
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        assert_eq!(read_reply(fds[0], Duration::from_millis(50)), None);
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test dsr::`
Expected: FAIL with "cannot find function `parse_reply`".

- [ ] **Step 3: Implement the module**

`parse_reply` finds the last `R`, the `ESC[` before it, and parses `<row>;<col>` between them; both must be non-zero. `read_reply` polls the fd until the deadline, appends chunks, and returns as soon as `parse_reply` matches; it caps the buffer at 4096 bytes. `cursor_row` opens `/dev/tty` read-write, saves and raws its termios with `libc::tcgetattr`/`cfmakeraw`/`tcsetattr`, writes `b"\x1b[6n"`, calls `read_reply(fd, Duration::from_millis(300))`, and always restores the termios. `main.rs` gains `mod dsr;`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test dsr::`
Expected: PASS (3 tests).

- [ ] **Step 5: Gates and commit**

```bash
cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings
git add src/dsr.rs src/main.rs
git commit -m "feat: query the terminal cursor row for source"
```

---

### Task 2: Pinned geometry

**Files:**
- Modify: `src/strip/geometry.rs`

**Interfaces:**
- Produces: `geometry::MIN_SHELL: u16 = 6`, `geometry::MIN_BLOCK: u16 = 3`.
- Produces: `geometry::pin_block_rows(rows: u16) -> anyhow::Result<u16>` — the usable block height (`rows - MIN_SHELL`), or an error naming `--full` on a short screen.
- Produces: `geometry::PinLayout { pub top: u16, pub height: u16, pub scroll: u16 }` with `fn shell_top(&self) -> u16`.
- Produces: `geometry::pin_layout(rows: u16, cursor_row: u16, height: u16) -> PinLayout`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn the_block_leaves_six_shell_rows_and_refuses_short_screens() {
    assert_eq!(pin_block_rows(24).unwrap(), 18);
    assert_eq!(pin_block_rows(9).unwrap(), 3);
    assert!(pin_block_rows(8).is_err());
    assert!(pin_block_rows(7).is_err());
}

#[test]
fn a_block_that_fits_keeps_its_row_and_scrolls_nothing() {
    let l = pin_layout(24, 3, 12);
    assert_eq!(l, PinLayout { top: 3, height: 12, scroll: 0 });
    assert_eq!(l.shell_top(), 15);
}

#[test]
fn a_low_block_scrolls_up_to_leave_six_shell_rows() {
    let l = pin_layout(24, 20, 12);
    assert_eq!(l, PinLayout { top: 7, height: 12, scroll: 13 });
    assert_eq!(l.shell_top(), 19);
}

#[test]
fn a_tall_block_is_capped_and_scrolled_into_place() {
    assert_eq!(
        pin_layout(24, 5, 30),
        PinLayout { top: 1, height: 18, scroll: 4 }
    );
    assert_eq!(pin_layout(24, 24, 18).shell_top(), 19);
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test geometry::`
Expected: FAIL — `pin_block_rows` and `pin_layout` are not found.

- [ ] **Step 3: Implement the geometry**

`pin_block_rows` bails with `"the terminal is too short for a pinned fetch (needs at least 9 rows; use --full)"` when `rows < MIN_SHELL + MIN_BLOCK`, else returns `rows - MIN_SHELL`. `pin_layout` clamps `height` to `1..=rows - MIN_SHELL`, clamps `cursor_row` to `1..=rows`, computes `end = cursor + height - 1` and `deficit = end.saturating_sub(rows - MIN_SHELL)`, then `top = cursor.saturating_sub(deficit).max(1)` and returns `scroll = cursor - top`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test geometry::`
Expected: PASS.

- [ ] **Step 5: Gates and commit**

```bash
cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings
git add src/strip/geometry.rs
git commit -m "feat: compute the pinned block layout"
```

---

### Task 3: Pinned escape sequences

**Files:**
- Modify: `src/strip/escape.rs`

**Interfaces:**
- Produces: `escape::pin_preamble(scroll: u16) -> Vec<u8>` — `ESC[r` plus `ESC[<scroll>S` when non-zero.
- Produces: `escape::pin_frame(rows: u16, top: u16, height: u16, lines: &[&str]) -> Vec<u8>` — save cursor, re-assert `ESC[<top+height>;<rows>r`, clear and draw rows `top..top+height`, restore cursor.
- Produces: `escape::pin_finish(rows: u16, top: u16, height: u16) -> Vec<u8>` — `ESC[<top+height>;1H`.
- Produces: `escape::pin_teardown() -> &'static [u8]` — `ESC7 ESC[r ESC8`.

- [ ] **Step 1: Write the failing exact-bytes tests**

```rust
#[test]
fn a_pinned_preamble_resets_margins_and_maybe_scrolls() {
    assert_eq!(pin_preamble(0), b"\x1b[r".to_vec());
    assert_eq!(pin_preamble(13), b"\x1b[r\x1b[13S".to_vec());
}

#[test]
fn a_pinned_frame_only_touches_its_rows_and_restores_the_cursor() {
    let bytes = pin_frame(24, 3, 2, &["ab", "cd"]);
    assert_eq!(
        bytes,
        b"\x1b7\x1b[5;24r\
          \x1b[3;1H\x1b[2Kab\x1b[0m\
          \x1b[4;1H\x1b[2Kcd\x1b[0m\
          \x1b8"
            .to_vec()
    );
    assert_eq!(pin_finish(24, 3, 2), b"\x1b[5;1H".to_vec());
}

#[test]
fn a_pinned_frame_ignores_lines_past_its_height() {
    let bytes = pin_frame(24, 3, 1, &["a", "b", "c"]);
    assert!(bytes.contains(&b'a'));
    assert!(!bytes.contains(&b'b') && !bytes.contains(&b'c'));
}

#[test]
fn the_pinned_teardown_only_resets_margins() {
    assert_eq!(pin_teardown(), b"\x1b7\x1b[r\x1b8");
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test escape::`
Expected: FAIL — the four functions are missing.

- [ ] **Step 3: Implement the sequences**

Follow the existing `frame`/`teardown` style. `pin_frame` writes `ESC7`, the region with `top + height` clamped to `rows`, then for `i in 0..height` writes `ESC[{top+i};1H ESC[2K`, the optional line, and `ESC[0m` per drawn line; it ends with `ESC8`. `pin_teardown` returns `release()`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test escape::`
Expected: PASS (7 tests).

- [ ] **Step 5: Gates and commit**

```bash
cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings
git add src/strip/escape.rs
git commit -m "feat: add pinned-fetch escape sequences"
```

---

### Task 4: Registry mode, painter ordering, and stop-and-wait

**Files:**
- Modify: `src/strip/registry.rs`
- Modify: `src/strip/painter.rs`
- Modify: `src/strip/mod.rs`

**Interfaces:**
- Produces: `registry::Mode { Bottom, Pin }` (serde lowercase, `Default = Bottom`).
- Produces: `registry::Entry` gains `#[serde(default)] pub mode: Mode` and `#[serde(default)] pub top: u16`.
- Produces: `strip::stop_this_tty_and_wait() -> anyhow::Result<()>` — stops this tty's painter and waits up to 2 s for the pid to die, bailing if it will not.
- Produces: `registry::teardown_bytes(entry: &Entry, rows: u16, strip: u16) -> Vec<u8>` (crate-visible, unit-tested).

- [ ] **Step 1: Write the failing registry tests**

```rust
#[test]
fn a_legacy_entry_without_a_mode_is_a_bottom_strip() {
    let json = br#"{"pid":1,"key":"k","entry":"/e","tty":"/dev/pts/3","rows":24,
                   "strip":12,"started_unix":0}"#;
    let entry: Entry = serde_json::from_slice(json).unwrap();
    assert_eq!(entry.mode, Mode::Bottom);
    assert_eq!(entry.top, 0);
}

#[test]
fn a_pinned_entry_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.json");
    let entry = Entry {
        mode: Mode::Pin,
        top: 7,
        ..fixture(4242)
    };
    write(&entry, &path).unwrap();
    assert_eq!(read(&path).unwrap(), Some(entry));
}

#[test]
fn teardown_branches_on_the_mode() {
    let bottom = Entry { mode: Mode::Bottom, ..fixture(1) };
    assert_eq!(
        teardown_bytes(&bottom, 24, 12),
        escape::teardown(24, 12)
    );
    let pin = Entry { mode: Mode::Pin, top: 7, ..fixture(1) };
    assert_eq!(teardown_bytes(&pin, 24, 12), escape::pin_teardown().to_vec());
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test registry::`
Expected: FAIL — `Mode` and `teardown_bytes` are missing.

- [ ] **Step 3: Implement the registry and ordering changes**

Add `#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)] #[serde(rename_all = "lowercase")] pub enum Mode { #[default] Bottom, Pin }` and the two `Entry` fields (`#[serde(default)] pub mode: Mode`, `#[serde(default)] pub top: u16`). `strip` keeps its meaning as the block height in both modes. Extract `teardown_bytes(entry: &Entry, rows: u16, strip: u16) -> Vec<u8>` from `write_teardown` (bottom → `escape::teardown(rows, strip)`, pin → `escape::pin_teardown().to_vec()`) and use it there.

Add `stop_this_tty_and_wait` to `strip/mod.rs`:

1. Read the entry and record its pid only when `registry::is_live_painter(&entry, &path)` is true, so a crashed painter's recycled pid cannot stall the wait.
2. Call `stop_this_tty(false)`.
3. If a pid was recorded, poll `registry::alive(pid)` every 20 ms for up to 2 s and bail with `"a previous painter did not exit"` if it is still alive.

Replace the `stop_this_tty(false)?` call in `strip::run` with `stop_this_tty_and_wait()?` in the same place. In `painter::run`, write the tail, then remove the info file **before** removing the registry entry.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test registry:: && cargo test --test pty -- --test-threads=1 stopping_the_strip_removes_the_info_file`
Expected: PASS.

- [ ] **Step 5: Gates and commit**

```bash
cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings
git add src/strip/registry.rs src/strip/painter.rs src/strip/mod.rs
git commit -m "feat: record the live geometry in the painter registry"
```

---

### Task 5: Painter geometry

**Files:**
- Modify: `src/strip/painter.rs`
- Modify: `src/strip/mod.rs` (`PainterArgs`, `painter_argv`, `strip::run` call site)

**Interfaces:**
- Produces: `painter::Geometry { Bottom { strip: u16 }, Pin { top: u16, height: u16 } }`.
- `painter::Args` replaces `strip` with `geometry: Geometry`; every earlier field keeps its name and type.
- `strip::PainterArgs` gains `geometry: Geometry` and drops `strip`.
- Painter argv becomes `__painter <geometry> <entry> <info> <art_width> <block> <top> <rows> <cols> <start_pgrp> <shell_pgrp> <loops> <registry>` where `<geometry>` is `bottom` or `pin`, `<block>` is the strip or pin height, and `<top>` is 0 for bottom.
- Produces: `painter::teardown_bytes(geometry: Geometry, rows: u16, resized: bool) -> Vec<u8>` (unit-tested).

- [ ] **Step 1: Write the failing painter tests**

```rust
// src/strip/mod.rs tests — the updated argv test.
#[test]
fn the_argv_names_the_geometry_and_omits_nothing() {
    fn text(geometry: painter::Geometry) -> Vec<String> {
        painter_argv(PainterArgs {
            geometry,
            entry: Path::new("/e"),
            info: Path::new("/r/x.info"),
            art_width: 44,
            rows: 24,
            cols: 80,
            start_pgrp: 777,
            shell_pgrp: 778,
            loops: 0,
            registry: Path::new("/r/x.json"),
        })
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
    }
    let bottom = text(painter::Geometry::Bottom { strip: 12 });
    assert_eq!(bottom[..3], ["__painter", "bottom", "/e"]);
    assert_eq!(bottom[5..8], ["12", "0", "24"]);

    let pin = text(painter::Geometry::Pin { top: 7, height: 12 });
    assert_eq!(pin[1..3], ["pin", "/e"]);
    assert_eq!(pin[5..8], ["12", "7", "24"]);
}

// src/strip/painter.rs tests.
#[test]
fn a_pinned_frame_only_addresses_the_block_rows() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(dir.path());
    let mut p = Painter::load(LoadArgs {
        entry: dir.path(),
        info: Path::new(""),
        art_width: 2,
        geometry: Geometry::Pin { top: 3, height: 2 },
        rows: 24,
        cols: 80,
        start_pgrp: 100,
        shell_pgrp: 0,
        loops: 0,
    })
    .unwrap();
    match p.tick(0, 100, (24, 80)).as_slice() {
        [Action::Write(bytes)] => assert_eq!(
            bytes,
            b"\x1b7\x1b[5;24r\x1b[3;1H\x1b[2Kaa\x1b[0m\
              \x1b[4;1H\x1b[2Kaa\x1b[0m\x1b8"
                .to_vec()
        ),
        other => panic!("expected one frame, got {other:?}"),
    }
}

#[test]
fn a_pinned_teardown_leaves_the_frame_and_a_bottom_one_clears_it() {
    assert_eq!(
        teardown_bytes(Geometry::Pin { top: 7, height: 12 }, 24, false),
        escape::pin_teardown().to_vec()
    );
    assert_eq!(
        teardown_bytes(Geometry::Bottom { strip: 12 }, 24, false),
        escape::teardown(24, 12)
    );
    assert_eq!(
        teardown_bytes(Geometry::Pin { top: 7, height: 12 }, 24, true),
        escape::release().to_vec()
    );
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test painter::`
Expected: FAIL — `Geometry` and `teardown_bytes` are missing.

- [ ] **Step 3: Implement the painter mode**

Add `Geometry` with `Copy`, `PartialEq`, `Debug`. `parse` reads 12 arguments after `__painter` and maps `"bottom"`/`"pin"` to `Geometry`. `Painter::load` keeps `layout` for bottom mode and uses `Layout { top: 0, left: 0 }` for pin. `frame_bytes` clips to `cols` and picks `escape::frame` or `escape::pin_frame(rows, top, height, &refs)`. `run` builds its tail with `teardown_bytes`. Update `strip::run` and the `painter_argv` unit test for the new block/top slots. The existing painter test helpers `load`, `painter`, and `with_info` switch from `strip: N` to `geometry: Geometry::Bottom { strip: N }`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test painter::`
Expected: PASS.

- [ ] **Step 5: Gates and commit**

```bash
cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings
git add src/strip/painter.rs src/strip/mod.rs
git commit -m "feat: teach the painter to own a pinned block"
```

---

### Task 6: Pinned parent, default dispatch, and end-to-end tests

**Files:**
- Create: `src/strip/pin.rs`
- Modify: `src/strip/mod.rs` (`pub mod pin;`)
- Modify: `src/main.rs`
- Modify: `src/cli.rs` (help strings only)
- Modify: `src/backend/mod.rs` (keep `play_inline` as the fallback)
- Modify: `tests/pty.rs`
- Modify: `tests/cli.rs`

**Interfaces:**
- Consumes: `dsr::cursor_row`, `geometry::{pin_block_rows, pin_layout, inline_widths, fit, INFO_GAP, MIN_SHELL}`, `escape::{pin_preamble, pin_frame, pin_finish, pin_teardown}`, `painter::Geometry`, `strip::{stop_this_tty_and_wait, painter_argv, PainterArgs, check_foreground, spawn, write_teardown, now_unix}`, `registry::{Entry, Mode, write_info, path}`.
- Produces: `pin::compose_lines(art: &[String], info: &[String], art_width: u16, cols: u16, max_rows: u16) -> Vec<String>` (unit-tested).
- Produces: `pin::run(args: &cli::Args, input: &Path, media: &MediaInfo) -> anyhow::Result<()>`.

- [ ] **Step 1: Write the failing `compose_lines` tests and the new pty tests**

```rust
#[test]
fn pinned_lines_put_the_info_beside_the_art_and_clip_to_the_terminal() {
    let art = vec!["AAAA".to_string()];
    let info = vec!["B".repeat(40)];
    let lines = compose_lines(&art, &info, 4, 12, 18);
    assert_eq!(lines.len(), 1);
    assert!(crate::ansi::visible_width(&lines[0]) <= 12);
    assert!(lines[0].starts_with("AAAA  "));
}

#[test]
fn pinned_lines_truncate_to_the_usable_rows() {
    let art: Vec<String> = (0..30).map(|i| format!("row{i}")).collect();
    let lines = compose_lines(&art, &[], 10, 80, 18);
    assert_eq!(lines.len(), 18);
    assert_eq!(lines[17], "row17");
}
```

Pty tests in `tests/pty.rs` (harness changes in the same step):

```rust
#[test]
fn the_default_pins_the_fetch_above_the_prompt() {
    let h = Harness::new();
    let (bytes, status) = h.run_line(&h.line_for(&["--fps", "2"]), Duration::from_millis(400));
    assert_eq!(status.code(), Some(0), "{}", String::from_utf8_lossy(&bytes));
    // A region below the block, never the bottom strip's ESC[1;12r.
    assert!(!contains(&bytes, b"\x1b[1;12r"));
    let regions = regions(&bytes);
    // The pinned region ends at the last row; the bottom strip's ends above it.
    assert!(
        regions.iter().any(|(_, bottom)| *bottom == 24),
        "no pinned region in {regions:?}:\n{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(String::from_utf8_lossy(&bytes).contains("FAKE_OS: TestOS 0"));
    let (after, _) = h.run_line("echo AFTER_PROMPT", Duration::from_millis(200));
    let mut all = bytes;
    all.extend_from_slice(&after);
    let text = String::from_utf8_lossy(&all);
    assert!(text.find("FAKE_OS").unwrap() < text.find("AFTER_PROMPT").unwrap());
}

#[test]
fn the_default_keeps_its_painter_alive() {
    let _run = h.start_pin(&["--fps", "4"]);
    assert!(pid_alive(h.read_pid()));
    let more = h.drain(Duration::from_millis(600));
    assert!(contains(&more, b"\x1b7"), "painter stopped");
}

#[test]
fn stopping_a_pinned_fetch_restores_the_region() {
    let _run = h.start_pin(&["--fps", "2"]);
    let stop = h.stop();
    assert!(contains(&stop, b"\x1b[r"));
    assert!(!h.registry().exists());
}

#[test]
fn a_terminal_that_never_answers_the_cursor_query_plays_once() {
    let h = Harness::new_without_dsr();
    let (bytes, status) = h.run_line(&h.line_for(&["--fps", "20"]), Duration::from_millis(300));
    assert_eq!(status.code(), Some(0));
    assert!(String::from_utf8_lossy(&bytes).contains("FAKE_OS"));
    assert!(!regions(&bytes).iter().any(|(_, bottom)| *bottom == 24));
    assert!(!cursor_ups(&bytes).is_empty(), "fallback did not repaint in place");
}

#[test]
fn a_tall_fetch_warns_about_the_rows_that_do_not_fit() {
    let h = Harness::new();
    let line = format!("FAKE_INFO_ROWS=30 {}", h.line_for(&["--fps", "2"]));
    let (bytes, status) = h.run_line(&line, Duration::from_millis(400));
    assert_eq!(status.code(), Some(0));
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("fit above the prompt"), "{text}");
    assert!(text.contains("--no-fetch"), "{text}");
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test pin:: && cargo test --test pty -- --test-threads=1 the_default_pins`
Expected: FAIL — `pin` module missing, default still plays once.

- [ ] **Step 3: Implement the parent and dispatch**

`pin::compose_lines` pads art to `art_width` when info is present, calls `compat::compose`, clips every line to `cols`, and truncates to `max_rows`; with no info it clips the art alone. `pin::run` follows the spec's eight steps:

1. tty/TERM/foreground checks; `(cols, rows) = tty::size(1)`; `max_block = pin_block_rows(rows)?`.
2. `stop_this_tty_and_wait()?`.
3. Capture info (trim trailing blanks), truncate to `max_block` with `eprintln!("asciifetch: the fetch is {} rows but only {max_block} fit above the prompt; extra rows are hidden (try --no-fetch or --fastfetch-args)")`, then `inline_widths(cols.min(160), natural, args.width)` and clip each info line to `info_w` (drop the column below `MIN_INFO`).
4. Height cap: `args.height.map(|h| h.min(max_block))`, else `None` when `args.width.is_some()`, else `fit(...)` against `max_block`; `render_options(args, art_width, None, cap, fps)`; `prepare(...)`.
5. `let cursor = dsr::cursor_row()`; on `None`, enter `Terminal` and call `backend::play_inline(&prepared.dir, &prepared.manifest, &run_opts, &info, &mut term)` with `RunOpts { info_interval_ms: u64::from(args.info_interval_ms.max(1)), passthrough: args.fastfetch_passthrough(), no_fetch: args.no_fetch, no_key_exit: false, loops: 1 }`, then return. Reuse the frames and info already prepared rather than re-rendering.
6. Compose frame 0 with `compose_lines`, `layout = pin_layout(rows, cursor, height)`.
7. Write `pin_preamble(layout.scroll)`, `pin_frame(rows, layout.top, layout.height, &refs)`, `pin_finish(...)`, flush.
8. Write the info file, spawn with `Geometry::Pin { top: layout.top, height: layout.height }`, register `Entry { mode: Mode::Pin, top: layout.top, strip: layout.height, .. }`, exit. Any failure from step 6 on removes the info file and writes `pin_teardown()`.

`main.rs`: `let pinned = animated && !args.full && !args.strip;`; refuse `--no-cache` when `pinned || strip_mode`; call `strip::pin::run` for pinned, `strip::run` for strip, else the existing `Terminal` path. Simplify `run_playback` to the still/full path (drop its `inline` parameter and info capture; animated loops default to `0`). Update `cli.rs` help: `--full` says "instead of a pinned fetch", `--loop` says "default: infinite; stills print once", `--stop` says "Stop the live painter (strip or pinned)".

Harness changes:

- Add `const DSR_ROW: u16 = 3;`.
- Add a `regions()` parser:

```rust
/// Every `ESC[<top>;<bottom>r` scroll region, in order.
fn regions(bytes: &[u8]) -> Vec<(u16, u16)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] != 0x1b || bytes[i + 1] != b'[' {
            i += 1;
            continue;
        }
        let start = i + 2;
        let mut j = start;
        while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b';') {
            j += 1;
        }
        if j < bytes.len() && bytes[j] == b'r' {
            let parts: Vec<&[u8]> = bytes[start..j].split(|b| *b == b';').collect();
            if let [top, bottom] = parts[..]
                && let (Ok(top), Ok(bottom)) = (
                    std::str::from_utf8(top).unwrap_or("").parse(),
                    std::str::from_utf8(bottom).unwrap_or("").parse(),
                )
            {
                out.push((top, bottom));
            }
        }
        i = j + 1;
    }
    out
}
```

- Answer the query: `read_available` takes `answer_dsr: bool`; after appending a chunk, if `answer_dsr` and the *new* bytes contain `b"\x1b[6n"`, `libc::write` `b"\x1b[3;1R"` back to the same fd. Thread the flag through `read_step`/`read_for`, and have `drain`, `start`, `run_line`, and `stop` pass `self.answer_dsr`. Add `Harness::new_without_dsr()` (false); `new()` is true.
- Add `Harness::start_pin(&self, extra: &[&str]) -> Run<'_>`, which runs `self.line_for(extra)` (no `--strip`, no `--loop`) and waits like `start`.

Replace the old `the_default_plays_once_and_returns_to_the_shell`, `the_default_leaves_the_fetch_above_the_next_prompt`, `the_strip_is_opt_in`, and `inline_play_refuses_a_broken_fastfetch_with_a_hint` tests with the pinned equivalents (including a `--strip` case still reserving `ESC[1;12r`, and the broken-fastfetch hint). In `tests/cli.rs`, add `no_cache_with_the_default_is_a_usage_error_for_animations` asserting exit 2 for `example.mp4 --no-cache`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test --test pty -- --test-threads=1 && cargo test --test cli`
Expected: PASS.

- [ ] **Step 5: Gates and commit**

```bash
cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings
git add src/strip/pin.rs src/strip/mod.rs src/main.rs src/cli.rs src/backend/mod.rs tests/pty.rs tests/cli.rs
git commit -m "feat: pin the fetch above a live shell by default"
```

---

### Task 7: Docs and real-terminal verification

**Files:**
- Modify: `README.md`
- Modify: `docs/superpowers/specs/2026-12-08-in-place-default-design.md` (header note)
- Modify: `docs/superpowers/specs/2026-12-06-asciifetch-strip-design.md` (default note)
- Add: `docs/superpowers/specs/2026-12-08-pinned-fetch-design.md` (already written; commit it)

**Interfaces:** none.

- [ ] **Step 1: Update the README**

Replace the "play once in place" default with the pinned fetch: the block below the command, prompt underneath, terminal usable, `--loop` infinite until `--stop`; `--strip` is the bottom strip; `--full` unchanged; `--no-cache` refused in pinned/strip; update the examples, exit-code table, and rendering-width paragraph. Add the accepted limitations (no scrollback below the block while pinned, `Ctrl-L`, tall fetches, `--no-fetch`/`--fastfetch-args` for room).

- [ ] **Step 2: Cross-link the specs**

Mark the playback section of `2026-12-08-in-place-default-design.md` as superseded by the pinned design, and update the strip design's "default changed" note to say the default is pinned (strip is `--strip`).

- [ ] **Step 3: Verify on a real terminal**

```bash
cargo build --release
tmux -L pincheck kill-server 2>/dev/null; tmux -L pincheck new-session -d -s s -x 100 -y 30 "bash --norc -i"
sleep 0.5
tmux -L pincheck send-keys -t s "PS1='P> '; clear; ./target/release/asciifetch example.mp4 --fps 30" Enter
sleep 2
tmux -L pincheck capture-pane -p -t s | head -20
tmux -L pincheck send-keys -t s "echo TYPED_WHILE_PLAYING" Enter
sleep 1
tmux -L pincheck capture-pane -p -t s | tail -12
tmux -L pincheck send-keys -t s "./target/release/asciifetch --stop" Enter
sleep 1
tmux -L pincheck capture-pane -p -t s | tail -12
tmux -L pincheck kill-server 2>/dev/null
```

Expected: the block stays fixed, `TYPED_WHILE_PLAYING` and its output scroll below it, and `--stop` leaves the final frame with the prompt below it.

- [ ] **Step 4: Gates and commit**

```bash
cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings && cargo build --release
git add README.md docs/superpowers/specs
git commit -m "docs: describe the pinned fetch default"
```
