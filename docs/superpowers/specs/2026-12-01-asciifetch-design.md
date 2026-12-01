# asciifetch — Design

Date: 2026-12-01
Status: proposed (awaiting approval)

## Intent

`asciifetch` is a Linux terminal fetch tool in the spirit of `fastfetch`/`neofetch`,
but the distro logo is replaced by animated ASCII rendered from a **video, GIF, or
still image** that the user supplies:

```bash
asciifetch example.mp4      # animated
asciifetch wallpaper.png    # still
asciifetch loop.gif         # animated
```

The ASCII art sits to the left of fastfetch's system-info block, exactly where a
logo normally goes. Reference behaviour: **anifetch** (Notenlish) — ffmpeg frames
→ ASCII renderer → fastfetch info, cached, keypress to stop.

## Why

Usable-as-a-daily-driver terminal rice. The user wants their own media, not a
distro logo, and wants it distributable rather than a one-off script.

## Goals

- One command, one file argument, animated or still, correct side-by-side layout.
- Real fork of fastfetch that renders the animation natively.
- **The animation engine is written in Rust**, shipped as a single static binary.
- Distributable: `cargo install`, a release binary, and an Arch (AUR) package; no root.
- Fast after first run (disk cache), correct colour and wide-character handling.
- Stock-fastfetch systems still work via the Rust fallback compositor.

## Non-goals (v1)

- Windows/macOS packaging (code is portable, packaging is not v1).
- Audio playback, seeking, streaming URLs, subtitles.
- Sixel / kitty / iTerm image protocols — character-cell ANSI only.
- Reimplementing any system-info detection. fastfetch owns that.
- Reimplementing ASCII conversion. `ascii-image-converter` stays the renderer.

## Anti-goals

- A multi-week rewrite of fastfetch internals.
- Requiring a patched fastfetch to be *usable* (fallback must exist).
- Writing arbitrary-size caches or re-rendering when nothing changed.
- Touching fastfetch's detection, module, or display code beyond the logo hook.
- Moving media work, input handling, or process supervision into C. The fork only
  picks and prints the next already-rendered frame.

## Constraints

- `ascii-image-converter` v1.13.1 is the required ASCII renderer. It is a
  character-cell renderer only: it cannot animate a GIF in-terminal, it **errors on
  GIFs with subimages/transparency**, and — verified — it **rejects piped frames**
  ("Need at least 1 input path/url or piped input") despite what its help says.
  So every frame must exist as a file on disk first.
- `ffmpeg` does frame extraction and GIF normalisation.
- `fastfetch` is C (CMake). Its logo pipeline already:
  - parses ANSI SGR and measures wide characters in `logoLineCacheBuild`
    (`src/logo/logo.c`),
  - caches per-line art in `instance.state.logoLineCache`,
  - has a tick model for the animated spin logo (`src/logo/spin/`, `ffSpinTick`),
  - has a `--dynamic-interval` redraw loop in `src/fastfetch.c`.
- Measured on the target machine: `ascii-image-converter` ≈ 3.7 ms/frame
  (10 frames in 37 ms); `ffmpeg` extracts 104 frames in 0.76 s; a colour
  W=60 frame is ≈ 14 KB of ANSI, grayscale ≈ 0.7 KB.
- Input `example.mp4`: 2560×1080, 30 fps, 10.4 s.
- No Rust toolchain is installed yet; setup adds `rustup` (stable).

## Approaches considered

**A. Rust animation engine + thin fastfetch fork (chosen).**
A Rust binary owns input probing, ffmpeg extraction, `ascii-image-converter`
rendering, caching, the CLI, and the compat compositor. The fastfetch fork adds a
small C logo type that reads a directory of pre-rendered ANSI frames and advances
one per refresh — the same shape as the existing spin logo, and nothing more.
Both asks stay true: the animation feature is Rust, and fastfetch is genuinely
forked. The C layer only decides *which already-rendered frame to show*.

**B. Python animation engine + same fork.** The original proposal. Faster to write
but ships a runtime, slower startup, and weaker distribution (wheel + interpreter).

**C. Pure Rust, no fastfetch patch.** Compose beside `fastfetch -l none` entirely in
Rust. Simplest build, but the "fork" collapses into vendoring fastfetch for its info
output, and we reimplement layout, colour carry-over, and wide-character handling
that fastfetch already does correctly.

A was chosen: it keeps the fork meaningful while putting all animation logic in a
single distributable Rust binary. B is dropped (Rust strictly better here). C is
retained only as the **compat backend** so the tool works without the patched binary.

## Architecture

```
asciifetch <file> [flags]
   │
   ├─ input probe (ffprobe) ──► still | animated
   ├─ cache lookup  (~/.cache/asciifetch/<key>/)  ── hit ──► run
   ├─ ffmpeg  : normalise + scale + fps  ──► frames/%06d.png
   ├─ ascii-image-converter (rayon pool) ──► frames/%06d.ansi
   ├─ manifest.json
   └─ renderer
        ├─ native : fastfetch --ascii-anim <dir> ...   (preferred)
        └─ compat : Rust compositor beside `fastfetch -l none`
```

### Process model (who owns the terminal)

`asciifetch` is **always the resident foreground supervisor**, for both backends:

1. It saves terminal state, enters raw mode, hides the cursor, and installs
   `SIGINT`/`SIGTERM`/`SIGWINCH` handlers (via `signal-hook`).
2. It spawns the renderer as a child (`fastfetch-anim` in native mode, or its own
   compositor loop in compat mode) and waits.
3. It polls the keyboard. A keypress terminates the child, reaps it, restores the
   terminal, and exits 0. `SIGINT` does the same and exits 130. A cleanup guard
   restores the terminal on every path, including panics.

This is required, not stylistic: stock fastfetch's `--dynamic-interval` loop
**reads no keys** and never terminates on its own (verified in `src/fastfetch.c`).
Putting input handling in the C patch would make the fork own termios, restore-on-
exit, and panics; keeping it in Rust leaves the patch at "which frame is next".
The child inherits the tty but never reads it.

### Crate layout

```
Cargo.toml
src/
  main.rs            # arg parsing, dispatch, exit codes
  cli.rs             # clap derive types, validation
  probe.rs           # ffprobe media info, kind detection, fps/duration
  cache.rs           # key hashing, manifest, lookup/eviction
  render.rs          # ffmpeg + ascii-image-converter orchestration (rayon)
  backend/
    mod.rs           # backend selection, feature detection
    native.rs        # exec forked fastfetch
    compat.rs        # ANSI-aware side-by-side compositor
  term.rs            # raw mode, keypress, cursor save/restore, SIGINT
  manifest.rs        # serde types, version stamping
```

Key crates: `clap` (derive), `crossterm` (term control, non-blocking key events),
`rayon` (parallel frame conversion), `anyhow` + `thiserror` (errors), `blake3`
(cache keys), `serde`/`serde_json` (manifest), `dirs` (XDG paths),
`tempfile`, `nix` or `libc` only if crossterm is insufficient.

### Cache layout

```
~/.cache/asciifetch/<key>/
  manifest.json      # key inputs, fps, count, cols, rows, tool versions
  frames/000001.ansi # one rendered frame each
```

Key = blake3 of: absolute path, size, mtime_ns, render options (width, height,
colour mode, char map, braille, aspect), and the versions of `ascii-image-converter`
and `ffmpeg`. mtime+size catches changed contents; `--no-cache` bypasses;
`--clear-cache` removes the tree. PNG intermediates live in a temp dir and are
deleted after conversion; only `.ansi` frames are kept.

**Geometry policy (keeps the key stable).** Auto width is a pure function of the
terminal, never of the info block: `W = clamp(round_to_5(cols - 40), 20, 100)`.
Two runs on the same terminal therefore hit the same key even if the hostname or
uptime changes. Resizing mid-playback is ignored in v1 (the image is simply
redrawn at the old width); the next run re-renders for the new bucket. Explicit
`-W`/`-H` values are used verbatim and keyed verbatim. The renderer keeps no
master copy — one `.ansi` set per key is small enough that cropping is not worth it.

**Eviction.** `cache.rs` records last use by touching `manifest.json` on a hit and
sweeps at startup: delete least-recently-used entries until the tree is under
`--cache-max-size` (default 2 GB), skipping the entry being used. Temp PNG dirs are
always removed, including on error.

### Timing (one rate, no drift)

- **ffmpeg resamples** at extraction with `-vf fps=<target>`; frame count is then
  exactly `duration × target`. Source frames are never kept.
- `target = --fps`, else `min(source_fps, 30)`.
- `manifest.json` records the target. Rust always passes both `--ascii-anim-fps
  <target>` and `--dynamic-interval ceil(1000/target)` to the child, so the fork's
  24 fps default is never in play when driven by asciifetch.
- The C tick advances by **monotonic elapsed time**, not by loop count:
  `frame = floor(elapsed_ms * fps / 1000) % count`. A slow refresh drops frames
  instead of slowing the video down; playback speed cannot desync.

### Fork patch scope

New `src/logo/anim/anim.{c,h}`:

- `ffAsciiAnimPrint()` — called from `ffLogoPrint()`; loads `manifest.json`
  (count/fps/cols/rows), reads the current frame file, calls
  `ffLogoPrintChars(frame, false)`.
- `ffAsciiAnimTick()` — called once per dynamic-loop refresh; advances the frame
  when its display time has elapsed. Returns an enum:
  `FF_ASCII_ANIM_REDRAW`, `FF_ASCII_ANIM_IDLE`, or `FF_ASCII_ANIM_DONE`.
  Mirrors `ffSpinTick()`, but is the only tick that can stop the loop.

The patch reads **no input and runs no timer of its own**; it is advanced by the
existing `--dynamic-interval` loop and killed by its supervisor. All keys, signals,
and terminal modes belong to Rust.

Options (in `src/options/logo.c`):

| flag | meaning | default |
|---|---|---|
| `--ascii-anim <dir>` | enable, frames directory | — |
| `--ascii-anim-fps <n>` | frame rate | 24 |
| `--ascii-anim-loop <n>` | loops, 0 = infinite | 0 |
| `--ascii-anim-info-interval <ms>` | system-info refresh period | 1000 |

`src/fastfetch.c` dynamic loop becomes:

```c
FFAsciiAnimTick anim = ffAsciiAnimTick();
if (anim == FF_ASCII_ANIM_DONE) {
    ffLogoPrintRemaining();
    fputs("\e[J", stdout);
    fflush(stdout);
    exit(0);                 // the Rust supervisor restores the terminal
}
if (anim == FF_ASCII_ANIM_REDRAW || ffSpinTick()) ffLogoPrint();
```

A finite `--ascii-anim-loop N` makes the tick return `DONE` after N complete loops
and the child exits 0; `0` never returns `DONE` and runs until the supervisor kills
it. `ffCacheInvalidateAll()` runs only when the info interval is due, not on every
animation frame (otherwise a 30 fps video would re-detect RAM/CPU/disks 30×/s).
When none of the new options are used, behaviour is byte-identical to upstream.

Patch is kept as `patches/0001-ascii-anim-logo.patch` against a pinned fastfetch
tag, vendored as a git submodule (`vendor/fastfetch`). This keeps rebases explicit.

### Compat backend (no patched fastfetch)

- Rust spawns `fastfetch -l none --pipe false` once per info interval, captures ANSI.
- Render loop: hide cursor → `\e[H` → for each row print `art[i] + pad + info[i]`
  → `\e[J`. Pad by *visible* width (skip SGR for measurement; fastfetch output
  contains SGR only, no cursor motion).
- Restore cursor and terminal mode on exit, SIGINT, and keypress.
- Selected when `fastfetch --list-features` lacks `ascii-anim`, or forced with
  `--backend compat`.

## CLI surface

```
asciifetch <file> [options]

  -W, --width N          art width in character cells (default: auto, deterministic)
  -H, --height N         art height in character cells
      --fps N            playback fps (default: source fps, capped at 30)
      --loop N           loops; 0 = infinite (default 0; images print once)
  -C, --color            truecolor output (default)
  -g, --grayscale
  -m, --map STR          custom character ramp
  -b, --braille          braille renderer
      --info-interval MS system-info refresh period (default 1000)
      --fastfetch-args S passthrough to fastfetch
      --backend native|compat|auto
      --no-key-exit      ignore keypress (Ctrl-C still works)
      --no-cache / --clear-cache
      --cache-max-size SIZE  LRU cache cap, e.g. 2G (default 2G)
      --no-fetch         animation only
  -h, --help / -v, --version
```

Still images print one frame and exit 0 (no loop) unless `--loop` is given.
Finite `--loop N` plays N complete loops, then exits 0. `--loop 0` (the default for
video/GIF) runs until a keypress or Ctrl-C. The info block keeps refreshing on its
own interval for the whole run.

## Distribution

- **Primary:** single release binary per target (x86_64-linux, aarch64-linux), plus
  `cargo install asciifetch`. Runtime deps: `ffmpeg`, `ascii-image-converter`,
  `fastfetch`.
- **Arch:** AUR `asciifetch` (or `-git`) PKGBUILD: `makedepends=(cargo)`, builds the
  Rust binary **and** the vendored patched fastfetch, installed as a separate binary
  named `fastfetch-anim` (it does **not** replace, provide, or conflict with the
  distro `fastfetch`). Depends on `ffmpeg`, `ascii-image-converter`.
- **Other distros:** install the Rust binary alone; compat backend works with the
  distro's stock fastfetch. Native backend is opt-in.
- **Renderer resolution order** (`--backend auto`): `$ASCIIFETCH_FASTFETCH` →
  `fastfetch-anim` on `PATH` → `fastfetch` on `PATH` if `--list-features` advertises
  `ascii-anim` → Rust compat compositor. `--backend native|compat` overrides.
  This keeps stock and patched fastfetch side by side on one machine.
- **Releases:** GitHub Releases publish the patch, source tarballs, and prebuilt
  patched `fastfetch-anim` binaries per platform.
- No root required for `cargo install` / binary path.

The fork goal is satisfied by the in-repo fork plus the AUR/native path that ships
it; `cargo install` users get the Rust compositor by default and a documented
upgrade path (`$ASCIIFETCH_FASTFETCH`) to native.

## Performance targets

| scenario | target |
|---|---|
| cached start, animation visible | < 150 ms |
| first render, 10.4 s @ 30 fps, W=60 | < 5 s |
| steady-state CPU, 24 fps, W=60 | under one core, no info re-detection per frame |
| RSS | < 100 MB |
| binary size | < 8 MB stripped |

## Testing

- Unit: cache-key stability and invalidation, frame-count/fps maths, ANSI visible
  width, manifest round-trip, CLI validation.
- Golden: first frame of `example.mp4` at fixed W/options → committed `.ansi`
  snapshot (small, trimmed clip).
- Fork: CI compiles fastfetch with the patch, asserts `--list-features` contains
  `ascii-anim`, and that a 3-frame fixture animates and exits cleanly.
- Integration: `asciifetch example.mp4 --loop 1` returns 0 and prints art + info;
  compat backend produces non-empty output on stock fastfetch.
- Manual: keypress exit, Ctrl-C restores cursor, resize mid-playback does not
  corrupt output (art stays at the old width in v1).

## Milestones

- **M0** — repo init, rustup, spike: ffmpeg frame → ascii-image-converter →
  `fastfetch --file-raw` still frame. Proves the layout.
- **M1** — Rust CLI + probe + cache + render + compat backend (usable end-to-end
  on stock fastfetch).
- **M2** — fastfetch fork patch (`src/logo/anim/`, options, loop tick) + native backend.
- **M3** — packaging: release profile, AUR PKGBUILD, release artifacts.
- **M4** — polish: braille/grayscale/map flags, docs, tests, performance pass.

## Decisions made by the builder (for review)

1. **Rust for the animation engine**, not Python: single static binary, no runtime,
   easy parallel conversion, strong terminal control. Confirmed by the user.
2. **C patch stays deliberately dumb**: it only reads the next `.ansi` frame file and
   asks fastfetch to redraw. No media work in C.
3. **`ascii-image-converter` is invoked per frame as a subprocess**; its 3.7 ms cost
   is acceptable and it stays the single source of ASCII truth.
4. **Frames go through disk**, because the converter rejects piped input (verified).
   PNG intermediates are temp-only; rendered ANSI is what gets cached.
5. **Vendored submodule + patch file** rather than editing a full fastfetch copy:
   makes rebases and upstreaming tractable, and keeps the fork reviewable.
6. **`--dynamic-interval` is the refresh clock**; the tick advances by monotonic
   elapsed time, so a slow frame drops rather than slows playback.
7. **Info refresh decoupled from frame rate** (default 1 s): avoids re-detecting
   hardware every frame.
8. **Compat backend is mandatory**, not a nice-to-have: it is what makes the tool
   distributable without shipping a patched fastfetch everywhere.
9. **Cache stores rendered ANSI, not pixels**: ~14 KB/frame colour, so a 10 s clip
   is a few MB, and startup needs no image decoding.

## Questions raised by the builder check, and their answers

1. **Who owns the process and the keyboard?** Rust, always. fastfetch's dynamic loop
   has no key handling upstream, so `asciifetch` supervises: raw mode, keypress,
   signals, cleanup, and child reaping are Rust. The C patch never reads input.
2. **Default width vs cache key.** Auto width is a deterministic function of the
   terminal only (`clamp(round_to_5(cols-40), 20, 100)`), so the key is stable across
   runs regardless of info text. Mid-playback resize is ignored in v1 and re-rendered
   on the next run. No master copy is kept.
3. **Single source of truth for frame rate.** ffmpeg resamples at extraction; the
   manifest is the truth; Rust always passes the effective fps and interval to the
   child; the C tick uses monotonic elapsed time and drops frames rather than drifting.
4. **End of animation.** Finite loops exit 0 via `FF_ASCII_ANIM_DONE`; infinite loops
   run until killed by the supervisor; stills exit after one frame. Info keeps
   refreshing during playback.
5. **Where the patched fastfetch lives.** Installed as `fastfetch-anim`, never
   shadowing `fastfetch`. Resolution order: env var → `fastfetch-anim` → feature-probed
   `fastfetch` → compat. `cargo install` users are compat-by-default with a documented
   native upgrade path.
6. **Cache cap.** LRU by last use, 2 GB default (`--cache-max-size`), swept at
   startup; temp PNGs always deleted.

## Open questions

None blocking.
