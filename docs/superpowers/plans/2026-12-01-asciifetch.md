# asciifetch Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `asciifetch <video|gif|image>` renders the media as ANSI art beside fastfetch's system info, animated in the terminal, backed by a small fork of fastfetch.

**Architecture:** A resident Rust supervisor owns the CLI, media probing, ffmpeg extraction, `ascii-image-converter` rendering, the cache, raw mode, keys, and signals. It either spawns the forked `fastfetch-anim` (native backend) or composites beside stock `fastfetch -l none` (compat backend). The fastfetch patch only selects and prints the next pre-rendered frame.

**Tech Stack:** Rust (stable), clap, crossterm, rayon, blake3, serde_json, signal-hook; C (CMake) for the fastfetch patch; ffmpeg, ascii-image-converter 1.13.1, fastfetch 2.72.0.

**Spec:** `docs/superpowers/specs/2026-12-01-asciifetch-design.md`

## Global Constraints

- Linux only in v1. Character-cell ANSI only (no sixel/kitty/iTerm protocols).
- Single Rust binary; no Python, no runtime interpreter.
- `ascii-image-converter` v1.13.1 is the only ASCII renderer; never reimplement conversion.
- Frames must be files on disk — the converter rejects piped input.
- ffmpeg resamples to the target fps at extraction; manifest is the single source of truth.
- fastfetch is vendored as a submodule, pinned to tag `2.72.0`; patch kept as `patches/0001-ascii-anim-logo.patch`.
- Patched binary is named `fastfetch-anim` and must never shadow `fastfetch`.
- Renderer resolution order: `$ASCIIFETCH_FASTFETCH` → `fastfetch-anim` → `fastfetch` with `ascii-anim` in `--list-features` → Rust compat.
- Auto width: `clamp(round_to_5(cols - 40), 20, 100)`; depends on terminal only.
- Cache root: `$XDG_CACHE_HOME/asciifetch`, else `~/.cache/asciifetch`; LRU cap 2 GB default.
- Exit codes: `0` normal / loops done / keypress, `130` SIGINT, `1` any failure.
- All child processes are spawned with `std::process::Command` directly — no shell string interpolation.
- Never leave the terminal in raw mode or with a hidden cursor on any exit path.

## Review Focus

Inputs/conditions the spec implies but does not spell out. Each has a test added to its owning task.

1. **GIF with transparency or subimages** — the converter errors on these; ffmpeg must normalise first. (Task 3)
2. **Keypress or Ctrl-C during the first render**, before any frame is shown — terminal must be restored and exit code correct. (Task 4)
3. **Paths containing spaces or UTF-8** — must reach children as one argv entry. (Task 3)
4. **Terminal without truecolor** (`NO_COLOR`, `TERM=dumb`) — output must stay readable, not raw SGR soup. (Task 5)
5. **Corrupt or unsupported input** — one-line error, exit 1, terminal never left raw. (Task 9)

---

## File Structure

```
Cargo.toml                 crate metadata, deps, release profile
.gitignore
README.md
patches/0001-ascii-anim-logo.patch
vendor/fastfetch/          git submodule, tag 2.72.0
packaging/PKGBUILD
src/main.rs                wiring, exit codes
src/cli.rs                 clap types, auto_width
src/probe.rs               ffprobe JSON → MediaInfo
src/render.rs              ffmpeg + ascii-image-converter orchestration
src/cache.rs               key, manifest, commit, LRU sweep
src/manifest.rs            serde Manifest
src/ansi.rs                visible width, padding, SGR strip
src/term.rs                raw mode, key polling, signal flag, restore
src/backend/mod.rs         selection + child supervision
src/backend/native.rs      fastfetch-anim argv + spawn
src/backend/compat.rs      side-by-side compositor
tests/cli.rs               integration tests for the binary
```

---

### Task 0: Scaffold the repo and prove the layout

**Files:**
- Create: `Cargo.toml`, `.gitignore`, `README.md`, `src/main.rs`
- Create: `vendor/fastfetch` (submodule)

**Interfaces:**
- Produces: a building crate named `asciifetch`, and a verified visual spike.

- [ ] **Step 1: Initialise git and the crate**

```bash
cd /home/sam/sam/asciifetch
git init
cargo init --name asciifetch --vcs none .
```

- [ ] **Step 2: Add dependencies**

```bash
cargo add clap --features derive
cargo add crossterm rayon blake3 serde --features serde/derive
cargo add serde_json anyhow thiserror dirs tempfile signal-hook
cargo add --dev tempfile filetime
```

`tempfile` appears in both lists so integration tests (`tests/`) can use it; Cargo resolves it once.

- [ ] **Step 3: Add the vendored fork, pinned**

```bash
git submodule add https://github.com/fastfetch-cli/fastfetch.git vendor/fastfetch
git -C vendor/fastfetch checkout 2.72.0
```

- [ ] **Step 4: Verify the layout by hand (spike)**

```bash
ffmpeg -v error -i example.mp4 -vframes 1 -vf scale=400:-1 /tmp/spike.png -y
ascii-image-converter -W 40 -C /tmp/spike.png > /tmp/spike.txt
fastfetch --file-raw /tmp/spike.txt
```

Expected: colour ANSI art of the video's first frame at the left, system info on the right, aligned. If it is not aligned, stop and report before continuing.

- [ ] **Step 5: Write `.gitignore`**

```
/target
/build
*.tmp
```

- [ ] **Step 6: Commit**

```bash
git add -A
git commit -m "chore: scaffold asciifetch crate and vendor fastfetch"
```

---

### Task 1: Media probing

**Files:**
- Create: `src/probe.rs`
- Modify: `src/main.rs`
- Test: inline `#[cfg(test)]` in `src/probe.rs`

**Interfaces:**
- Produces:
  ```rust
  pub enum MediaKind { Still, Animated }   // derive Debug, PartialEq, Eq, Clone, Copy
  pub struct MediaInfo { pub kind: MediaKind, pub width: u32, pub height: u32, pub fps: f32, pub duration_ms: u64 }   // derive Debug, PartialEq
  pub fn parse_ffprobe_json(json: &str) -> anyhow::Result<MediaInfo>
  pub fn probe(path: &std::path::Path) -> anyhow::Result<MediaInfo>
  ```
- `fps` is `0.0` for stills. `parse_ffprobe_json` is pure so it needs no ffprobe.

- [ ] **Step 1: Write the failing test**

```rust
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
fn a_single_frame_png_is_still() {
    // Real ffprobe 9.1 output for a PNG: avg_frame_rate is 25/1, with no nb_frames and no duration.
    let json = r#"{"streams":[{"codec_type":"video","codec_name":"png","width":800,"height":600,"avg_frame_rate":"25/1"}],"format":{"format_name":"png_pipe"}}"#;
    let m = parse_ffprobe_json(json).unwrap();
    assert_eq!(m.kind, MediaKind::Still);
    assert_eq!(m.fps, 0.0);
}

#[test]
fn a_gif_with_duration_is_animated_even_without_nb_frames() {
    let json = r#"{"streams":[{"codec_type":"video","codec_name":"gif","width":64,"height":48,"avg_frame_rate":"10/1","duration":"0.400000"}],"format":{"duration":"0.400000"}}"#;
    let m = parse_ffprobe_json(json).unwrap();
    assert_eq!(m.kind, MediaKind::Animated);
    assert_eq!(m.fps, 10.0);
}
```

- [ ] **Step 2: Run it and watch it fail**

Run: `cargo test probe:: -- --nocapture`
Expected: FAIL — `parse_ffprobe_json` not found.

- [ ] **Step 3: Implement `parse_ffprobe_json` and `probe`**

`probe` runs `ffprobe -v error -print_format json -show_streams -show_format <path>` and passes stdout to the parser.

Classification and rate: parse `avg_frame_rate` `"n/d"`, tolerating unparsable values and `d == 0` (fps `0.0`). Compute `duration_ms` from stream `duration`, falling back to format `duration`, defaulting to `0`.

`kind` is `Animated` when the video stream's integer `nb_frames` parses and is greater than `1`, **or** when `nb_frames` is absent and both `duration_ms > 0` and `fps > 0`. Otherwise `Still`. Real ffprobe reports `avg_frame_rate: "25/1"` for PNG and JPEG with no duration, so frame-rate alone cannot distinguish a still; do not use it as the sole test.

Stills report `fps == 0.0` in `MediaInfo` (even though ffprobe reported a nominal rate).

- [ ] **Step 4: Run tests**

Run: `cargo test probe::`
Expected: PASS (3 unit tests; plus the end-to-end `probe` test).

- [ ] **Step 5: Commit**

```bash
git add src/probe.rs src/main.rs
git commit -m "feat: probe media with ffprobe"
```

---

### Task 2: Cache key, manifest, and LRU sweep

**Files:**
- Create: `src/manifest.rs`, `src/cache.rs`
- Modify: `src/main.rs`
- Test: inline `#[cfg(test)]` in `src/cache.rs`

**Interfaces:**
- Produces:
  ```rust
  // manifest.rs
  #[derive(serde::Serialize, serde::Deserialize)]
  pub struct Manifest {
      pub schema: u32, pub frame_count: u32, pub fps: f32,
      pub cols: u16, pub rows: u16,
      pub source: String, pub converter: String, pub ffmpeg: String,
      pub last_used_unix: u64,
  }
  // cache.rs
  pub fn root() -> std::path::PathBuf
  pub fn key(path: &std::path::Path, opts: &str) -> anyhow::Result<String>
  pub fn entry_dir(key: &str) -> std::path::PathBuf
  pub fn lookup(key: &str) -> anyhow::Result<Option<Manifest>>
  pub fn commit(key: &str, staging: &std::path::Path, manifest: &Manifest) -> anyhow::Result<()>
  pub fn touch(key: &str) -> anyhow::Result<()>
  pub fn sweep(max_bytes: u64) -> anyhow::Result<u64>
  pub fn clear() -> anyhow::Result<()>
  ```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn key_is_stable_and_changes_with_options() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("a.mp4");
    std::fs::write(&f, b"x").unwrap();
    let a = key(&f, "w=40").unwrap();
    let b = key(&f, "w=40").unwrap();
    let c = key(&f, "w=60").unwrap();
    assert_eq!(a, b);
    assert_ne!(a, c);
}

#[test]
fn sweep_removes_least_recently_used() {
    let dir = tempfile::tempdir().unwrap();
    for (name, size) in [("old", 4096u64), ("new", 4096u64)] {
        let p = entry_dir_at(dir.path(), name);
        std::fs::create_dir_all(p.join("frames")).unwrap();
        std::fs::write(p.join("frames/000001.ansi"), vec![b'x'; size as usize]).unwrap();
        std::fs::write(p.join("manifest.json"), b"{}").unwrap();
    }
    // make `old` older
    let old = entry_dir_at(dir.path(), "old").join("manifest.json");
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    filetime::set_file_mtime(&old, filetime::FileTime::from_system_time(t)).unwrap();

    let removed = sweep_at(dir.path(), 7000).unwrap();
    assert_eq!(removed, 1);
    assert!(!entry_dir_at(dir.path(), "old").exists());
    assert!(entry_dir_at(dir.path(), "new").exists());
}
```

`root()` is read from the environment, so tests use the `_at(&Path, ...)` variants and never mutate process env.

- [ ] **Step 2: Run and watch them fail**

Run: `cargo test cache:: -- --nocapture`
Expected: FAIL — `key` not found.

- [ ] **Step 3: Implement**

```rust
pub fn root() -> PathBuf
pub fn entry_dir(key: &str) -> PathBuf            // = root().join(key)
pub fn entry_dir_at(root: &Path, key: &str) -> PathBuf
pub fn sweep(max_bytes: u64) -> anyhow::Result<u64>      // = sweep_at(&root(), max_bytes)
pub fn sweep_at(root: &Path, max_bytes: u64) -> anyhow::Result<u64>
```

`key` = `blake3::hash` over `path.to_string_lossy()`, file length, mtime nanos, and `opts`, returned as hex. `lookup` reads `manifest.json` (parse errors ⇒ `None`, and delete the entry). `commit` renames `staging` to `entry_dir(key)` (remove an existing target first). `touch` rewrites `last_used_unix` in the manifest. `sweep_at` sums file sizes per entry, sorts by `manifest.json` mtime ascending, deletes until under `max_bytes`, returns bytes freed.

- [ ] **Step 4: Run tests**

Run: `cargo test cache::`
Expected: PASS (2 tests).

- [ ] **Step 5: Commit**

```bash
git add src/cache.rs src/manifest.rs Cargo.toml
git commit -m "feat: content-addressed render cache with LRU sweep"
```

---

### Task 3: Render pipeline

**Files:**
- Create: `src/render.rs`
- Modify: `src/main.rs`
- Test: inline `#[cfg(test)]` in `src/render.rs`

**Interfaces:**
- Consumes: `MediaInfo` (Task 1), `Manifest` (Task 2).
- Produces:
  ```rust
  pub struct RenderOptions {
      pub cols: u16, pub rows: Option<u16>, pub fps: f32,
      pub color: bool, pub grayscale: bool, pub braille: bool,
      pub map: Option<String>,
  }
  impl RenderOptions { pub fn fingerprint(&self) -> String }
  pub fn ffmpeg_args(input: &std::path::Path, out_pattern: &std::path::Path, media: &MediaInfo, opts: &RenderOptions) -> Vec<String>
  pub fn converter_args(frame: &std::path::Path, opts: &RenderOptions) -> Vec<String>
  pub fn render_into(input: &std::path::Path, media: &MediaInfo, opts: &RenderOptions, staging: &std::path::Path) -> anyhow::Result<Manifest>
  pub const PIXELS_PER_CELL: u16 = 4;
  ```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn ffmpeg_resamples_and_scales() {
    let a = ffmpeg_args(Path::new("/v.mp4"), Path::new("/o/%06d.png"), &animated_info(30.0), &opts(40));
    let s = a.join(" ");
    // Scale target is 4 px per character cell: enough detail for braille and colour,
    // while keeping intermediates ~100x smaller and conversion ~30x faster than full res.
    assert!(s.contains("-vf fps=30,scale=160:-1"));
    assert!(a.iter().any(|x| x == "-i"));
}

#[test]
fn converter_flags_follow_options() {
    let mut o = opts(40);
    o.color = true;
    let c = converter_args(Path::new("/f.png"), &o).join(" ");
    assert!(c.contains("-W 40") && c.contains("-C"));
    o.color = false;
    o.grayscale = true;
    assert!(converter_args(Path::new("/f.png"), &o).join(" ").contains("-g"));
    o.grayscale = false;
    o.map = Some(" .:-=#@".into());
    assert!(converter_args(Path::new("/f.png"), &o).join(" ").contains("-m"));
    o.braille = true;
    assert!(converter_args(Path::new("/f.png"), &o).join(" ").contains("-b"));
}

#[test]
fn gif_with_transparency_is_normalised_first() {
    // Review Focus 1: the converter rejects subimage/transparency GIFs, so we must go through ffmpeg.
    let dir = tempfile::tempdir().unwrap();
    let gif = dir.path().join("t.gif");
    let status = std::process::Command::new("ffmpeg")
        .args(["-v","error","-f","lavfi","-i","testsrc=size=64x48:rate=10:duration=0.3",
               "-vf","format=rgba,geq=r='r(X,Y)':a='if(gt(X,32),0,255)'","-y"])
        .arg(&gif).status().unwrap();
    assert!(status.success());
    let staging = dir.path().join("out");
    std::fs::create_dir_all(&staging).unwrap();
    let m = render_into(&gif, &MediaInfo{kind:MediaKind::Animated,width:64,height:48,fps:10.0,duration_ms:300},
                        &opts(20), &staging).unwrap();
    assert!(m.frame_count >= 3, "expected at least 3 frames, got {}", m.frame_count);
}

#[test]
fn paths_with_spaces_are_single_arguments() {
    // Review Focus 3
    let p = Path::new("/tmp/my video file.mp4");
    let a = ffmpeg_args(p, Path::new("/o/%06d.png"), &animated_info(30.0), &opts(40));
    assert!(a.contains(&"/tmp/my video file.mp4".to_string()));
}

#[test]
fn fingerprint_changes_with_every_render_setting() {
    let base = opts(40).fingerprint();
    assert_eq!(base, opts(40).fingerprint());
    assert_ne!(base, opts(60).fingerprint());
    let mut o = opts(40);
    o.fps = 24.0;
    assert_ne!(base, o.fingerprint());
    let mut o = opts(40);
    o.braille = true;
    o.color = false;
    assert_ne!(base, o.fingerprint());
    let mut o = opts(40);
    o.rows = Some(20);
    assert_ne!(base, o.fingerprint());
    let mut o = opts(40);
    o.map = Some(" .#@".into());
    assert_ne!(base, o.fingerprint());
}

#[test]
fn a_still_renders_exactly_one_frame() {
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("s.png");
    let status = std::process::Command::new("ffmpeg")
        .args(["-v","error","-f","lavfi","-i","testsrc=size=64x48","-vframes","1","-y"])
        .arg(&png).status().unwrap();
    assert!(status.success());
    let staging = dir.path().join("out");
    std::fs::create_dir_all(&staging).unwrap();
    let m = render_into(&png, &MediaInfo{kind:MediaKind::Still,width:64,height:48,fps:0.0,duration_ms:0},
                        &opts(20), &staging).unwrap();
    assert_eq!(m.frame_count, 1);
    assert_eq!(m.fps, 0.0);
    assert!(staging.join("frames/000001.ansi").exists());
}
```

- [ ] **Step 2: Run and watch them fail**

Run: `cargo test render:: -- --nocapture`
Expected: FAIL — `ffmpeg_args` not found.

Test helpers (in the test module): `opts(cols)` returns a `RenderOptions` with `color = true`, `fps = 30.0`, everything else false/`None`; `animated_info(fps)` returns `MediaInfo { kind: MediaKind::Animated, width: 64, height: 48, fps, duration_ms: 300 }`.

- [ ] **Step 3: Implement**

`ffmpeg_args` returns, in order: `-y -v error -i <input> -vf fps=<fps>,scale=<cols*4>:-1 -start_number 1 <out_pattern>`; for stills the filter is `scale=<cols*4>:-1` plus `-vframes 1`. Scaling to 4 px per character cell keeps every mode (braille needs 2 px per cell horizontally, 4 vertically) sharp while making PNG intermediates ~100x smaller and conversion ~30x faster than feeding native resolution.

`<fps>` is rendered as an integer when whole (`30`), otherwise with up to three decimals (`29.97`), so cache fingerprints and test expectations are stable. For stills there is no `fps=` term at all.

`converter_args` returns `-W <cols>` (or `-d <cols>,<rows>` when `rows` is set), then at most one art mode in this precedence: `-b` (braille), `-m <map>`, `-g` (grayscale), `-C` (colour); no flag means the converter's default ASCII art. Then the frame path.

`render_into`: remove and recreate `staging/png` (a killed earlier run must not leave stale frames), create `staging/frames`, run ffmpeg (staging PNGs into `staging/png`), list `*.png` sorted by name, convert them with a `rayon` `par_iter` writing `frames/%06d.ansi` with indices preserving that order, delete the PNG directory, then write `manifest.json` with `schema = SCHEMA`, the effective `fps`, `cols`, `rows` (`0` when unset), `source`, tool versions taken from the first line of `ascii-image-converter --version` and `ffmpeg -version` (trimmed), and `last_used_unix` from the system clock. `frame_count` is the number of `.ansi` files actually written. A non-zero exit from either tool is an error carrying the tool's stderr, and no manifest is written.

- [ ] **Step 4: Run tests**

Run: `cargo test render::`
Expected: PASS (6 tests).

- [ ] **Step 5: Commit**

```bash
git add src/render.rs
git commit -m "feat: render media frames to cached ANSI"
```

---

### Task 4: Terminal supervisor

**Files:**
- Create: `src/term.rs`
- Modify: `src/main.rs`
- Test: inline `#[cfg(test)]` in `src/term.rs`

**Interfaces:**
- Produces:
  ```rust
  pub struct Terminal { /* ... */ }
  impl Terminal {
      pub fn enter() -> anyhow::Result<Terminal>;   // raw mode, hide cursor, SIGINT flag
      pub fn size(&self) -> (u16, u16);
      pub fn should_quit(&mut self) -> anyhow::Result<bool>;
      pub fn interrupted(&self) -> bool;
      pub fn compose_ready(&mut self) -> anyhow::Result<()>; // move to home, clear to end
  }
  impl Drop for Terminal { /* restore */ }
  pub fn auto_width(cols: u16) -> u16
  ```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn auto_width_is_deterministic_and_clamped() {
    assert_eq!(auto_width(200), 100);  // 160 rounded -> 100 cap
    assert_eq!(auto_width(141), 100);  // 101 -> cap
    assert_eq!(auto_width(120), 80);
    assert_eq!(auto_width(80), 40);
    assert_eq!(auto_width(50), 20);    // 10 -> floor
    assert_eq!(auto_width(45), 20);
}

#[test]
fn should_quit_reads_the_injected_source() {
    let mut t = Terminal::with_source(Box::new(FakeKeys::new(vec![None, Some(Key::Char('q'))])));
    assert!(!t.should_quit().unwrap());
    assert!(t.should_quit().unwrap());
}

#[test]
fn should_quit_honours_the_signal_flag() {
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut t = Terminal::with_source_and_flag(Box::new(FakeKeys::new(vec![None])), flag.clone());
    assert!(!t.should_quit().unwrap());
    flag.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(t.should_quit().unwrap());
    assert!(t.interrupted());
}
```

`Terminal::with_source` is `#[cfg(test)]`-only and takes `Box<dyn KeySource>`; `with_source_and_flag` is the same plus an injected `Arc<AtomicBool>`. Production `enter()` uses the crossterm source and a fresh flag. `round_to_5` is `(n + 2) / 5 * 5`.

```rust
pub enum Key { Char(char), Esc, CtrlC, Other }
pub trait KeySource { fn poll(&mut self, timeout_ms: u64) -> anyhow::Result<Option<Key>>; }
```

`Key::Other` covers every non-character key (Enter, Tab, Backspace, arrows, Home/End, PgUp/PgDn, F-keys). Without it, "any key exits" is false for half a keyboard.

Test-only `FakeKeys` implements `KeySource` and yields its `Vec<Option<Key>>` in order, returning `None` once exhausted; it records the last `timeout_ms` so a test can assert `should_quit` polls with 0.

The production mapping is a pure function so it can be tested without a tty:

```rust
fn map_key(code: KeyCode, mods: KeyModifiers) -> Option<Key>
```

Ctrl-C (`Char('c')` + `CONTROL`) is matched before the generic char arm; `Esc`, then any other `KeyCode` → `Key::Other`.

- [ ] **Step 2: Run and watch they fail**

Run: `cargo test term:: -- --nocapture`
Expected: FAIL — `auto_width` not found.

- [ ] **Step 3: Implement**

`enter()`:
1. Reject non-interactive use before touching the terminal: if `!std::io::stdout().is_terminal()`, return an error like `asciifetch needs an interactive terminal (stdout is not a tty)`. This also keeps the binary safe under redirection.
2. Install the `signal_hook::flag::register` handlers for `SIGINT` and `SIGTERM` with one shared `Arc<AtomicBool>` (use the direct `signal-hook` 0.4 dependency; do not mix it with the 0.3 copy crossterm pulls in).
3. `crossterm::terminal::enable_raw_mode()`, then write `Hide` and flush. If any step fails, undo whatever succeeded (disable raw mode, show the cursor) and return the error — never leak a half-entered state.

`KeySource` for production polls crossterm events with a 0 ms timeout and maps via `map_key`. `should_quit` = signal flag OR a key event (any key exits). `interrupted()` returns only the signal flag. `compose_ready()` writes `\e[H\e[J` and flushes.

**Exit codes (controller ruling).** Because raw mode clears `ISIG`, Ctrl-C arrives as `Key::CtrlC` and is a *normal quit* → exit 0. `interrupted()` is true only for a real `SIGINT`/`SIGTERM`, which both map to exit **130** (the shared flag cannot distinguish them; 143 for SIGTERM is not worth a second flag). Document this on `interrupted()`.

**Signal handlers are deliberately not unregistered.** `signal-hook-registry` cannot restore default dispositions, so `restore()` leaves them installed; the process must exit promptly after the guard drops. Say so in `enter()`'s doc comment rather than pretending the rollback is complete.

`Drop` restores: show cursor, disable raw mode, `\e[J`, flush — each step best-effort so one failure cannot skip the rest. Track `raw`/`hidden` booleans so Drop is idempotent and safe after a partial `enter()`.

`size()` returns `crossterm::terminal::size()` or `(80, 24)` when it fails. `auto_width(cols)` = `clamp(round_to_5(cols.saturating_sub(40)), 20, 100)`.

- [ ] **Step 4: Run tests**

Run: `cargo test term::`
Expected: PASS (7 tests): `auto_width_is_deterministic_and_clamped` (include `auto_width(65535) == 100`), `should_quit_reads_the_injected_source` (also assert `!t.interrupted()` and that the last poll used `timeout_ms == 0`), `should_quit_honours_the_signal_flag`, `other_keys_quit`, `map_key_maps_the_whole_keyboard`, `map_key_prefers_ctrl_c`, `compose_ready_orders_home_then_clear` if the writer is injectable (otherwise skip that last one and say so).

- [ ] **Step 5: Manual check of Review Focus 2**

During a long render (before playback), press a key and Ctrl-C separately. Expected: the prompt returns with a visible cursor and no raw-mode echo loss. Fix by ensuring the guard is created before any rendering starts.

- [ ] **Step 6: Commit**

```bash
git add src/term.rs
git commit -m "feat: terminal supervisor with raw mode and key handling"
```

---

### Task 5: ANSI utilities and the compat compositor

**Files:**
- Create: `src/ansi.rs`, `src/backend/compat.rs`, `src/backend/mod.rs`
- Modify: `src/main.rs`, `Cargo.toml`
- Test: inline `#[cfg(test)]` in `src/ansi.rs` and `src/backend/compat.rs`

**Interfaces:**
- Produces:
  ```rust
  // ansi.rs
  pub fn visible_width(s: &str) -> usize
  pub fn pad_right(s: &str, width: usize) -> String
  // backend/compat.rs
  pub fn compose(art: &[String], info: &[String], gap: usize) -> Vec<String>
  pub fn info_command(fastfetch: &std::path::Path, color: bool) -> std::process::Command
  pub fn color_enabled() -> bool
  ```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn sgr_escapes_and_wide_chars_do_not_count() {
    assert_eq!(visible_width("\x1b[38;2;1;2;3mab\x1b[0m"), 2);
    assert_eq!(visible_width("a漢b"), 4); // 1 + 2 + 1 cells
}

#[test]
fn padding_measures_visible_width() {
    let s = pad_right("\x1b[31mx\x1b[0m", 3);
    assert_eq!(visible_width(&s), 3);
}

#[test]
fn compose_pads_the_shorter_side() {
    let art = vec!["AA".into(), "BB".into()];
    let info = vec!["i1".into(), "i2".into(), "i3".into()];
    let out = compose(&art, &info, 2);
    assert_eq!(out.len(), 3);
    assert!(out[2].starts_with("    "));
    assert!(out[0].ends_with("i1"));
}

#[test]
fn ragged_art_is_padded_to_one_column_width() {
    let art = vec!["AA".into(), "B".into()];
    let info = vec!["x".into(), "y".into()];
    let out = compose(&art, &info, 2);
    assert_eq!(out[1], "B   y"); // "B" -> 2 cells, then 2-cell gap
}

#[test]
fn no_color_terminal_still_composes() {
    assert_eq!(visible_width("\x1b[0mplain"), 5);
}

#[test]
fn info_command_forces_colour_only_when_asked() {
    let ff = std::path::Path::new("/usr/bin/fastfetch");
    let colour = info_command(ff, true);
    assert!(colour.get_args().any(|a| a == "--pipe"));
    let plain = info_command(ff, false);
    assert!(!plain.get_args().any(|a| a == "--pipe"));
}
```

- [ ] **Step 2: Run and watch them fail**

Run: `cargo test ansi:: compat:: -- --nocapture`
Expected: FAIL — `visible_width` not found.

- [ ] **Step 3: Implement**

`visible_width` walks the string: it skips CSI sequences (`ESC [ ... final byte 0x40..=0x7e`) and counts the rest with `unicode-width` (`cargo add unicode-width`), so CJK and emoji occupy 2 cells. Other escape sequences are skipped conservatively rather than counted as glyphs.

`pad_right` appends spaces until `visible_width` reaches the target; a string already wider is returned unchanged.

`compose` produces `max(art.len(), info.len())` lines. The art column width is the **maximum** visible width across all art lines (not per line), so ragged art stays aligned; each art line is `pad_right`-ed to that width, then `gap` spaces, then the info line (missing lines are empty). No trailing truncation of info.

`info_command` builds `fastfetch -l none`, and when `color` is true appends `--pipe false`: fastfetch disables colour when stdout is a pipe, and `--pipe false` is the documented way to keep it, which is what makes compat-mode info match colour art. `color_enabled()` returns `false` when `NO_COLOR` is set or `TERM=dumb`, else true. Verified locally: `--pipe false` emits SGR even when piped, `NO_COLOR` alone does **not** override it, so the flag must be omitted rather than relying on env.

Capture stdout; split into lines and drop the trailing empty line.

- [ ] **Step 4: Run tests**

Run: `cargo test ansi:: compat::`
Expected: PASS (8 tests): the six above plus `csi_boundary_terminates_on_at_sign` (`visible_width("\x1b[1@AB") == 2`, truncated `"\x1b[12"` → 0) and exact-argv assertions in `info_command_forces_colour_only_when_asked` (`["-l", "none", "--pipe", "false"]` vs `["-l", "none"]`). A bare `ESC \\` (ST) must measure 0, not 1.

- [ ] **Step 5: Commit**

```bash
git add src/ansi.rs src/backend Cargo.toml
git commit -m "feat: ANSI-aware side-by-side compositor"
```

---

### Task 6: Backend selection and the native renderer

**Files:**
- Create: `src/backend/native.rs`
- Modify: `src/backend/mod.rs`, `src/main.rs`
- Test: inline `#[cfg(test)]` in `src/backend/mod.rs` and `src/backend/compat.rs`

**Interfaces:**
- Produces:
  ```rust
  pub enum BackendChoice { Auto, Native, Compat }   // lives here; cli.rs re-uses it
  pub enum Backend { Native { fastfetch_anim: PathBuf }, Compat { fastfetch: PathBuf } }
  pub struct RunOpts {
      pub info_interval_ms: u64,
      pub passthrough: Vec<String>,
      pub no_fetch: bool,
      pub no_key_exit: bool,
      pub loops: u32,
  }
  impl Backend {
      pub fn run(&self, dir: &Path, manifest: &Manifest, opts: &RunOpts, term: &mut Terminal) -> anyhow::Result<()>;
  }
  pub fn resolve(choice: BackendChoice, env: Option<&str>, which: impl Fn(&str) -> Option<PathBuf>, features: impl Fn(&Path) -> bool) -> Backend
  pub fn supervise(child: std::process::Child, term: &mut Terminal, quit_on_key: bool) -> anyhow::Result<ExitStatus>
  // native.rs
  pub fn args(dir: &Path, manifest: &Manifest, info_interval_ms: u64, loops: u32, passthrough: &[String]) -> Vec<String>
  // compat.rs (adds to Task 5)
  pub fn frame_at(elapsed_ms: u64, fps: f32, count: u32, loops: u32) -> Option<u32>
  ```
- Consumes: `Manifest` (Task 2), `Terminal` + `compose_ready` (Task 4), `compat::{compose, info_command, color_enabled}` (Task 5).

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn resolution_prefers_env_then_anim_then_feature_probe() {
    let want = std::path::PathBuf::from("/env/ff");
    let b = resolve(BackendChoice::Auto, Some("/env/ff"), |_| None, |_| false);
    assert!(matches!(b, Backend::Native{fastfetch_anim} if fastfetch_anim == want));

    let b = resolve(BackendChoice::Auto, None, |n| (n == "fastfetch-anim").then(|| "/usr/bin/fastfetch-anim".into()), |_| false);
    assert!(matches!(b, Backend::Native{..}));

    let b = resolve(BackendChoice::Auto, None, |n| (n == "fastfetch").then(|| "/usr/bin/fastfetch".into()), |_| true);
    assert!(matches!(b, Backend::Native{..}));

    let b = resolve(BackendChoice::Auto, None, |n| (n == "fastfetch").then(|| "/usr/bin/fastfetch".into()), |_| false);
    assert!(matches!(b, Backend::Compat{..}));

    let b = resolve(BackendChoice::Compat, Some("/env/ff"), |_| None, |_| true);
    assert!(matches!(b, Backend::Compat{..}));

    // An explicit env override that does not exist must not become a broken Native.
    let b = resolve(BackendChoice::Auto, Some("/missing/ff"), |n| (n == "fastfetch").then(|| "/usr/bin/fastfetch".into()), |_| false);
    assert!(matches!(b, Backend::Compat{..}));
}

#[test]
fn native_args_pass_the_effective_rate() {
    let m = Manifest { schema: 1, frame_count: 30, fps: 20.0, cols: 40, rows: 20,
        source: "x".into(), converter: "1.13.1".into(), ffmpeg: "8".into(), last_used_unix: 0 };
    let a = args(Path::new("/cache/k"), &m, 1000, 0, &["--pipe".into(), "false".into()]);
    let s = a.join(" ");
    assert!(s.contains("--logo-ascii-anim /cache/k"));
    assert!(s.contains("--logo-ascii-anim-fps 20"));
    assert!(s.contains("--dynamic-interval 50"));
    assert!(s.contains("--logo-ascii-anim-info-interval 1000"));
    assert!(s.ends_with("--pipe false"));
}

#[test]
fn native_args_include_finite_loops_only_when_set() {
    let m = Manifest { schema: 1, frame_count: 3, fps: 10.0, cols: 40, rows: 0,
        source: "x".into(), converter: "c".into(), ffmpeg: "f".into(), last_used_unix: 0 };
    let s = args(Path::new("/k"), &m, 1000, 2, &[]).join(" ");
    assert!(s.contains("--logo-ascii-anim-loop 2"));
    let s = args(Path::new("/k"), &m, 1000, 0, &[]).join(" ");
    assert!(!s.contains("--logo-ascii-anim-loop"));
}

#[test]
fn frame_at_matches_the_c_implementation() {
    assert_eq!(frame_at(0,    10.0, 3, 0), Some(0));
    assert_eq!(frame_at(99,   10.0, 3, 0), Some(0));
    assert_eq!(frame_at(100,  10.0, 3, 0), Some(1));
    assert_eq!(frame_at(299,  10.0, 3, 0), Some(2));
    assert_eq!(frame_at(300,  10.0, 3, 0), Some(0));
    assert_eq!(frame_at(299,  10.0, 3, 1), Some(2));
    assert_eq!(frame_at(300,  10.0, 3, 1), None);
    assert_eq!(frame_at(99999, 10.0, 3, 0), Some(0));
    assert_eq!(frame_at(5000,  0.0, 1, 0), Some(0));
}
```

- [ ] **Step 2: Run and watch them fail**

Run: `cargo test backend:: -- --nocapture`
Expected: FAIL — `resolve` not found.

- [ ] **Step 3: Implement**

`resolve` follows the Global Constraints order: an explicit `$ASCIIFETCH_FASTFETCH` is used as Native only when the path exists; then `fastfetch-anim` on PATH is Native; then `fastfetch` on PATH is Native **iff** `features(bin)` is true; else Compat with the resolved `fastfetch` (or the literal `fastfetch` when not found on PATH). `BackendChoice::Compat` skips all probes except `which("fastfetch")`. The production `features` closure runs `<bin> --list-features` and looks for a line exactly equal to `ascii-anim`; the production `which` walks `$PATH`.

`native::args`: `--logo-ascii-anim <dir>`, `--logo-ascii-anim-fps <fps>` (same integer/3-decimal formatting as the renderer), `--dynamic-interval <max(16, round(1000/fps))>`, `--logo-ascii-anim-info-interval <ms>`, `--logo-ascii-anim-loop <n>` only when `n > 0`, then the passthrough args verbatim. For a still (`fps == 0`) emit **no** `--dynamic-interval` and no loop, so fastfetch prints one frame and exits.

`supervise` polls `term.should_quit()` (or only `term.interrupted()` when `quit_on_key` is false) every 16 ms; on quit it kills the child, then waits and returns the status. It must reap the child on every path, including an error.

`compat::frame_at` mirrors the C tick exactly: `total = floor(elapsed_ms * fps / 1000)`; if `fps <= 0` or `count == 0` return `Some(0)`; `index = total % count`; `None` when `loops > 0 && total >= count * loops`, else `Some(index)`.

`Backend::run` arms:
- **Native:** build argv; spawn with stdout/stderr/stdin inherited (fastfetch never reads stdin, but inheriting keeps its terminal assumptions intact); `supervise`.
- **Compat:** if `manifest.fps == 0.0`, compose one frame, write it, flush, return. Otherwise loop from `Instant::now()`: check quit; `frame_at` → `None` means done (return); `term.compose_ready()`; refresh info only when `info_interval_ms` elapsed (or `no_fetch`); read `frames/%06u.ansi`, split into lines, drop the trailing empty line; `compose(&art, &info, 2)`; write each line followed by `\r\n` (raw mode does not return the carriage); flush; sleep the remainder of `1e9/fps` ns, never below 1 ms, measuring loop elapsed so time dropped frames do not drift.

- [ ] **Step 4: Run tests**

Run: `cargo test backend::`
Expected: PASS (4 tests).

- [ ] **Step 5: Commit**

```bash
git add src/backend
git commit -m "feat: backend resolution and native fastfetch renderer"
```

---

### Task 7: Fork — logo type, options, and the anim module

**Verified against tag `2.72.0`**, not the `dev` tree the rest of this plan was drafted from. The shapes below are the tag's shapes; follow them even where earlier text differs.

**Files:**
- Modify: `vendor/fastfetch/src/options/logo.h`, `vendor/fastfetch/src/options/logo.c`
- Create: `vendor/fastfetch/src/logo/anim/anim.h`, `vendor/fastfetch/src/logo/anim/anim.c`
- Modify: `vendor/fastfetch/src/logo/logo.c`, `vendor/fastfetch/CMakeLists.txt`
- Test: `vendor/fastfetch/tests/anim.c`

**Interfaces:**
- Produces:
  ```c
  typedef enum FFAsciiAnimTick { FF_ASCII_ANIM_IDLE = 0, FF_ASCII_ANIM_REDRAW, FF_ASCII_ANIM_DONE } FFAsciiAnimTick;
  typedef struct FFAsciiAnimFrame { uint32_t index; bool done; } FFAsciiAnimFrame;

  FFAsciiAnimFrame ffAsciiAnimFrameAt(double elapsedMs, double fps, uint32_t count, uint32_t loops);
  void ffAsciiAnimPrint(void);
  FFAsciiAnimTick ffAsciiAnimTick(void);
  ```
- On `FFOptionsLogo`: add a nested `FFOptionsLogoAsciiAnim anim;` with `double fps; uint32_t loops; uint32_t infoIntervalMs;` — the same style as `FFOptionsLogoSpin`.
- New enum value in `FFLogoType`: `FF_LOGO_TYPE_ASCII_ANIM`.
- **Flag names are `--logo-…`**, because `ffOptionsParseLogoCommandLine` only sees keys matching the `logo` prefix. Do **not** introduce top-level `--ascii-anim*` keys; that would require touching the global parser in `src/fastfetch.c`.
  - `--logo-ascii-anim <dir>` → sets `source` and `type`
  - `--logo-ascii-anim-fps <float>`
  - `--logo-ascii-anim-loop <uint>`
  - `--logo-ascii-anim-info-interval <ms>`

- [ ] **Step 1: Write the failing C test**

```c
#include "fastfetch.h"
#include "logo/anim/anim.h"
#include <stdio.h>
#include <stdlib.h>

#define VERIFY(e) do { if (!(e)) { fprintf(stderr, "anim test failed [%d]: %s\n", __LINE__, #e); exit(1); } } while (0)

static void testFrameAt(void) {
    // 10 fps, 3 frames: 0ms->0, 99ms->0, 100ms->1, 299ms->2
    VERIFY(ffAsciiAnimFrameAt(0,   10.0, 3, 0).index == 0);
    VERIFY(ffAsciiAnimFrameAt(99,  10.0, 3, 0).index == 0);
    VERIFY(ffAsciiAnimFrameAt(100, 10.0, 3, 0).index == 1);
    VERIFY(ffAsciiAnimFrameAt(299, 10.0, 3, 0).index == 2);
    // wraps at 300ms
    VERIFY(ffAsciiAnimFrameAt(300, 10.0, 3, 0).index == 0);
    // 1 loop ends at 300ms
    VERIFY(ffAsciiAnimFrameAt(299, 10.0, 3, 1).done == false);
    VERIFY(ffAsciiAnimFrameAt(300, 10.0, 3, 1).done == true);
    // 0 loops never ends
    VERIFY(ffAsciiAnimFrameAt(99999, 10.0, 3, 0).done == false);
    // fps 0 is a still: frame 0 forever
    VERIFY(ffAsciiAnimFrameAt(5000, 0.0, 1, 0).index == 0);
    // count 0 must not divide by zero
    VERIFY(ffAsciiAnimFrameAt(100, 10.0, 0, 0).index == 0);
}

int main(void) {
    testFrameAt();
    puts("anim: ok");
    return 0;
}
```

- [ ] **Step 2: Add the CMake target and run it (expect a compile/link failure)**

Mirror the existing spin test target in `CMakeLists.txt` (it lives in the same `if` block as `fastfetch-test-spin`):

```cmake
    add_executable(fastfetch-test-anim
        tests/anim.c
    )
    target_link_libraries(fastfetch-test-anim
        PRIVATE libfastfetch
    )
```

Run: `cmake -S vendor/fastfetch -B vendor/fastfetch/build -DCMAKE_BUILD_TYPE=Release -DBUILD_TESTS=ON -DENABLE_VULKAN=OFF -DENABLE_OPENCL=OFF && cmake --build vendor/fastfetch/build --target fastfetch-test-anim -j`
Expected: FAIL — `logo/anim/anim.h` not found.

The two `ENABLE_*` flags are required on this machine: `libvulkan`/`libOpenCL` are installed without their headers, so CMake detects the features and then the build fails on `vulkan/vulkan.h` / `CL/cl.h`. Disabling them only removes Vulkan/OpenCL GPU probes; the other GPU backends remain. The build tree is already warm with these flags.

- [ ] **Step 3: Implement the enum, options, and `ffAsciiAnimFrameAt`**

First detach-proof the submodule: `git -C vendor/fastfetch switch -c asciifetch-impl` (the tag checkout is detached and the later patch needs commits).

Add `FF_LOGO_TYPE_ASCII_ANIM` after `FF_LOGO_TYPE_SPIN`; init defaults `anim.fps = 24.0`, `anim.loops = 0`, `anim.infoIntervalMs = 1000`. In the `subKey` chain of `ffOptionsParseLogoCommandLine`, before the final `else { return false; }`:

```c
} else if (ffStrEqualsIgnCase(subKey, "ascii-anim")) {
    ffOptionParseString(key, value, &options->source);
    options->type = FF_LOGO_TYPE_ASCII_ANIM;
} else if (ffStrEqualsIgnCase(subKey, "ascii-anim-fps")) {
    options->anim.fps = logoParseFloat(key, value, 0.0f, 240.0f);
} else if (ffStrEqualsIgnCase(subKey, "ascii-anim-loop")) {
    options->anim.loops = ffOptionParseUInt32(key, value);
} else if (ffStrEqualsIgnCase(subKey, "ascii-anim-info-interval")) {
    options->anim.infoIntervalMs = ffOptionParseUInt32(key, value);
}
```

Add `{ "ascii-anim", FF_LOGO_TYPE_ASCII_ANIM }` to the `--logo-type` enum table next to `spin`.

`ffAsciiAnimFrameAt` is pure: if `fps <= 0` or `count == 0` return `{0, false}`; `total = floor(elapsedMs * fps / 1000)`; `index = total % count`; `done = loops > 0 && total >= (uint64_t) count * loops`.

- [ ] **Step 4: Run the test**

Run: `cmake --build vendor/fastfetch/build --target fastfetch-test-anim -j && ./vendor/fastfetch/build/fastfetch-test-anim`
Expected: `anim: ok`.

- [ ] **Step 5: Implement `ffAsciiAnimPrint` and dispatch it**

`ffAsciiAnimPrint` reads `<source>/manifest.json` (yyjson is already available through `common/FFStrbuf.h`; use `yyjson_read_file(path, YYJSON_READ_NOFLAG, nullptr, nullptr)` then `yyjson_get_uint(yyjson_obj_get(root, "frame_count"))`), and builds `<source>/frames/%06u.ansi` with the 1-based frame index. Read the file, trim **exactly one** trailing newline (the line-cache builder turns a trailing `\n` into an extra empty line, which would add a row), and call `ffLogoPrintChars(buf, false)`. `false` keeps the art's own SGR; the builder sets `instance.state.logoWidth/logoHeight` from the content, so do not size it by hand.

Cache `frame_count` in a static keyed by the source path (`FFstrbuf` + `uint32_t`) so a `--watch` run does not re-read the manifest every tick. When the manifest or a frame is missing, print a one-line error to stderr and return instead of aborting, so the info column still renders.

Hook into `ffLogoPrint` exactly like spin:

```c
if (options->type == FF_LOGO_TYPE_ASCII_ANIM) {
    ffAsciiAnimPrint();
    return;
}
```

Skipping the redraw on an unchanged frame is safe: `ffLogoPrintLine` still offsets the info column by `instance.state.logoWidth` (`\e[<n>C`) and clears the rest of the line, so the previous frame stays visible without flicker.

Add `src/logo/anim/anim.c` to the `LIBFASTFETCH_SRC` list in `CMakeLists.txt` next to `src/logo/spin/spin.c`.

- [ ] **Step 6: Build and smoke-test a still frame**

```bash
cmake --build vendor/fastfetch/build -j
./vendor/fastfetch/build/fastfetch --logo-type ascii-anim --logo-ascii-anim /tmp/animfixture
```
(with `/tmp/animfixture` containing `manifest.json` and `frames/000001.ansi` produced by the Rust renderer, or copied from the spike)
Expected: the frame appears beside system info. If not, stop and report.

- [ ] **Step 7: Commit**

```bash
git -C vendor/fastfetch add -A
git -C vendor/fastfetch commit -m "feat: ascii-anim logo type"
git -C vendor/fastfetch diff 2.72.0 asciifetch-impl > patches/0001-ascii-anim-logo.patch
git add vendor/fastfetch patches/0001-ascii-anim-logo.patch
git commit -m "feat(fastfetch): ascii-anim logo type"
```

---

### Task 8: Fork — dynamic loop integration and feature flag

**Files:**
- Modify: `vendor/fastfetch/src/fastfetch.c`
- Modify: `vendor/fastfetch/src/common/impl/init.c`
- Modify: `vendor/fastfetch/src/logo/anim/anim.c`

**Interfaces:**
- Consumes: `ffAsciiAnimTick` (Task 7).
- Produces: `ascii-anim` in `--list-features`; `DONE` exits the dynamic loop with 0.

- [ ] **Step 1: Implement `ffAsciiAnimTick`**

Static state: `startMs`, `lastDrawnIndex`, and a `bool started` (`printed` is unnecessary: the initial frame is printed before the loop, and `loops >= 1 && count >= 1` implies DONE cannot precede a drawn frame). **Return `IDLE` immediately unless `instance.config.logo.type == FF_LOGO_TYPE_ASCII_ANIM`** — the dynamic loop calls this unconditionally, and without the guard it would take over `ffSpinTick`'s refresh cadence. Otherwise, start the clock (`startMs = ffTimeGetTick()`) on the **first `ffAsciiAnimPrint`**, with the first tick as a fallback if no print happened, so the pre-loop frame 1 gets one full frame period (declared `static inline` in `common/time.h`, milliseconds). Compute `ffAsciiAnimFrameAt(now - startMs, instance.config.logo.anim.fps, count, loops)` where `count` comes from the same cached manifest read as `ffAsciiAnimPrint`. Return `DONE` on `.done`; `REDRAW` when `.index != lastDrawnIndex` (store it); else `IDLE`.

- [ ] **Step 2: Wire the dynamic loop**

In `run()` (`src/fastfetch.c`) the tail of the `instance.state.dynamicInterval > 0` branch is currently:

```c
if (ffSpinTick()) {
    ffLogoPrint();
}
```

Replace with:

```c
FFAsciiAnimTick anim = ffAsciiAnimTick();
if (anim == FF_ASCII_ANIM_DONE) {
    ffLogoPrintRemaining();
    ffFinish();
    exit(0);
}
if (anim == FF_ASCII_ANIM_REDRAW || ffSpinTick()) {
    ffLogoPrint();
}
```

Gate the hardware re-detection above it so a 30 fps animation does not re-probe hardware every frame:

```c
static double lastInfoMs = 0;
const double nowMs = ffTimeGetTick();
if (instance.config.logo.type != FF_LOGO_TYPE_ASCII_ANIM ||
    nowMs - lastInfoMs >= instance.config.logo.anim.infoIntervalMs)
{
    ffCacheInvalidateAll();
    lastInfoMs = nowMs;
}
```

(`lastInfoMs` can be a file-static in `fastfetch.c`; keep the existing `ffCacheInvalidateAll()` for every other logo type.)

- [ ] **Step 3: Append the feature string**

In `ffListFeatures` (`src/common/impl/init.c`) add `"ascii-anim\n"` unconditionally at the end of the `fputs` block.

- [ ] **Step 4: Build and verify the probe**

```bash
cmake --build vendor/fastfetch/build -j
./vendor/fastfetch/build/fastfetch --list-features | grep -x ascii-anim
```

Configure first with the same flags if the build dir is fresh: `cmake -S vendor/fastfetch -B vendor/fastfetch/build -DCMAKE_BUILD_TYPE=Release -DBUILD_TESTS=ON -DENABLE_VULKAN=OFF -DENABLE_OPENCL=OFF`.
Expected: prints `ascii-anim`.

- [ ] **Step 5: Verify finite loops exit**

Create a 3-frame fixture and run:

```bash
timeout 10 ./vendor/fastfetch/build/fastfetch \
  --logo-type ascii-anim --logo-ascii-anim /tmp/animfixture \
  --logo-ascii-anim-fps 10 --logo-ascii-anim-loop 1 \
  --dynamic-interval 20 --pipe false
echo "exit=$?"
```
Expected: plays once, prints `exit=0`, terminal not left broken.

- [ ] **Step 6: Capture the patch and commit**

```bash
git -C vendor/fastfetch add -A
git -C vendor/fastfetch commit -m "feat: animate ascii logo in the dynamic loop"
git -C vendor/fastfetch diff 2.72.0 asciifetch-impl > patches/0001-ascii-anim-logo.patch
git add vendor/fastfetch patches/0001-ascii-anim-logo.patch
git commit -m "feat(fastfetch): animate ascii logo in the dynamic loop"
```

---

### Task 9: Wire the CLI and main flow

**Files:**
- Create: `src/cli.rs`
- Modify: `src/main.rs`
- Test: `tests/cli.rs`

**Interfaces:**
- Consumes: everything above.
- Produces: `Args` (clap) and a `run(args)` that returns `anyhow::Result<i32>`.

- [ ] **Step 1: Write the failing integration tests**

```rust
use std::process::Command;

#[test]
fn help_lists_the_input_argument() {
    let out = Command::new(env!("CARGO_BIN_EXE_asciifetch")).arg("--help").output().unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("INPUT"));
    assert!(s.contains("--backend"));
}

#[test]
fn missing_file_exits_one_with_a_message() {
    let out = Command::new(env!("CARGO_BIN_EXE_asciifetch"))
        .arg("/nonexistent/nope.mp4").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("nope.mp4"));
}

#[test]
fn a_corrupt_input_fails_cleanly() {
    // Review Focus 5
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.mp4");
    std::fs::write(&bad, b"not a video").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_asciifetch")).arg(&bad).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.lines().count() <= 3, "expected a short error, got: {err}");
}
```

- [ ] **Step 2: Run and watch them fail**

Run: `cargo test --test cli -- --nocapture`
Expected: FAIL — binary has no `--help`/input handling.

- [ ] **Step 3: Implement `cli.rs` and `run`**

```rust
pub struct Args {
    pub input: std::path::PathBuf,
    pub width: Option<u16>, pub height: Option<u16>,
    pub fps: Option<f32>, pub loops: u32,
    pub color: bool, pub grayscale: bool, pub braille: bool,
    pub map: Option<String>,
    pub info_interval_ms: u64,
    pub fastfetch_args: Option<String>,
    pub backend: BackendChoice,
    pub no_key_exit: bool,
    pub no_cache: bool, pub clear_cache: bool,
    pub cache_max_size: String,
    pub no_fetch: bool,
}
```

`run`: validate the path exists → `probe` → `Terminal::enter()` (before any rendering, so the cleanup guard covers the whole run) → derive width (`args.width` or `auto_width(term.size().0)`) and fps (`args.fps` or `min(media.fps, 30.0)`; stills get `0.0` and `loops = 1`) → `cache::lookup`; on a miss `render_into` into a tempdir, `cache::commit`, then `cache::sweep` → `backend::resolve` → build `RunOpts` from `Args` → `Backend::run(&cache::entry_dir(key), &manifest, &run_opts, &mut term)`.

**Rulings (controller):**

- **Uniform tty guard.** `Terminal::enter()` runs for stills too, before rendering. `asciifetch img.png > out.txt` therefore fails with the non-tty message; piping is not a v1 feature. This keeps one code path and one cleanup guard.
- **`--no-fetch` selects Compat.** The native backend cannot suppress fastfetch's own info column, so `--no-fetch` forces `BackendChoice::Compat` (art only, no info capture). Document this in `--help`.
- **Final frame persists after native animated playback.** fastfetch's `--dynamic-interval` loop uses the alternate screen buffer, so its exit erases the art. In `Backend::run`'s Native arm, after `supervise` returns `Some(status)` (natural exit — finite `--loop`, or fastfetch ending) and `manifest.fps > 0.0`, reprint the last frame (`frames/<frame_count>.ansi`) beside freshly captured info with `compat::compose(..., 2)` and `write_lines` — **without** `compose_ready()` (do not home/clear the restored screen). Do not reprint after `None` (keypress/Ctrl-C quit). Stills never enter the alternate screen and Compat already draws in the normal screen, so neither needs this.
- **Exit before the guard drops.** Compute the exit code, drop `Terminal` explicitly (or let `run`'s scope end), and only then return/exit. Never `std::process::exit` while a `Terminal` is alive.
- **Flag behaviour.** `--no-cache` renders into a tempdir deleted on exit; `--clear-cache` clears the cache and continues; `--no-key-exit` makes `should_quit` ignore key events (SIGINT/SIGTERM still exit 130); `--fastfetch-args` is split on whitespace and appended last (no shell quoting).

Map exit codes: `Ok`/keypress ⇒ 0, interrupted ⇒ 130, `Err` ⇒ print exactly one line to stderr, `1`.

- [ ] **Step 4: Run tests**

Run: `cargo test --test cli`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add src/cli.rs src/main.rs tests/cli.rs
git commit -m "feat: CLI, main flow, and exit codes"
```

---

### Task 10: Packaging and release

**Files:**
- Create: `packaging/PKGBUILD`, `README.md`
- Modify: `Cargo.toml`

**Interfaces:**
- Produces: a stripped release binary and an AUR-installable package.

- [ ] **Step 1: Add the release profile**

```toml
[profile.release]
lto = "thin"
codegen-units = 1
strip = true
panic = "abort"
```

- [ ] **Step 2: Verify size and a clean build**

```bash
cargo build --release
cargo clippy --all-targets -- -D warnings
ls -lh target/release/asciifetch
```
Expected: build succeeds, no clippy warnings, binary under 8 MB.

- [ ] **Step 3: Write the PKGBUILD**

`pkgname=asciifetch`, `makedepends=(cargo cmake)`, `depends=(ffmpeg ascii-image-converter fastfetch)`. `build()` runs `cargo build --release --locked` and builds `vendor/fastfetch` with the patch applied via `git apply`, installing the result as `fastfetch-anim`. `package()` installs both binaries and the docs. Do **not** list `fastfetch` in `conflicts`/`provides`.

- [ ] **Step 4: Verify packaging inputs exist**

```bash
grep -q "fastfetch-anim" packaging/PKGBUILD
grep -q "ascii-image-converter" packaging/PKGBUILD
test -f Cargo.lock
```
Expected: all succeed.

- [ ] **Step 5: Write the README**

Sections: one-line description, install (`cargo install --path .`, AUR), usage examples (`asciifetch example.mp4`, `-W 40`, `--loop 1`, `--backend compat`), the `fastfetch-anim` vs `fastfetch` resolution order, cache location and `--clear-cache`, requirements, license.

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock packaging README.md
git commit -m "chore: release profile, PKGBUILD, and README"
```

---

## Self-Review Notes

- Spec coverage: probing (T1), cache+LRU (T2), render+converter (T3), Rust supervisor (T4), compat (T5), native (T6), fork logo/options (T7), fork loop/feature (T8), CLI/exit codes (T9), packaging (T10). Stills are handled in T3 (`fps=0`) and T9 (`loops` forced to 1). `--no-fetch` and `--fastfetch-args` are consumed in T9's `run`.
- The C tick is pure (`ffAsciiAnimFrameAt`) specifically so it can be tested without a terminal, matching the existing spin test pattern.
- Any symbol that differs at tag 2.72.0 from the `dev` tree used for this plan: follow the tag and keep the interfaces above.
