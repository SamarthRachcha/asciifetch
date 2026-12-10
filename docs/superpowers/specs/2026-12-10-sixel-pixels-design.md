# Sixel pixels: show the media itself, pixel for pixel

Date: 2026-12-10
Status: proposed

## Intent

Today every mode turns the media into glyph art. The user wants an option
where the media is shown *as itself* — real pixels, the whole frame, nothing
converted to ASCII — but still driven through asciifetch commands in the
terminal:

```console
$ asciifetch clip.mp4 --sixel --full    # the video, as pixels (Ghostty)
$ asciifetch photo.png --sixel           # the photo itself (stills print once)
```

The chosen mechanism (see Approaches) is sixel output produced by the
optional `chafa` binary, played back and cached by asciifetch exactly like
the existing symbol/chafa paths. The user's daily terminal is **Ghostty**;
other sixel-capable terminals are best-effort.

"1:1" in the original request meant *unaltered*, not a square aspect:
no crop, no stretch, no glyph substitution. The frame is fit into the
requested cell box preserving aspect, at the terminal's real pixel
resolution.

## Goals

- `--sixel` renders frames as chafa sixel blobs and plays them back as
  images in still and `--full` modes, in Ghostty.
- The whole frame is shown: aspect preserved, fit into the cell box
  (width from `-W`/terminal like today; height from the same budgets the
  symbol paths use), never distorted, never cropped.
- Frames go through the existing pipeline: ffmpeg extraction, per-frame
  render, cache on disk, replay. A cached sixel run replays without
  re-rendering.
- chafa stays opt-in: only `--sixel` (and the existing symbol-chafa paths)
  require it. Missing chafa → exit 1 with the install hint, before probe,
  cache lookup, or painting — never stale frames.
- Exit codes follow the existing split: 2 for usage/conflicts, 1 for
  tool/render/environment failures.
- README documents the flag, Ghostty/sixel requirements, mode scope, and
  the tmux caveat.

## Non-goals

- Pinned and `--strip` modes in v1. A sixel frame is a pixel-height blob,
  not text lines, so the pinned block / live strip compositors (art beside
  info in cells) do not apply yet. `--sixel` with pinned or strip → exit 2
  naming the fix (`--full`, or a still). This is a deliberate v1 boundary,
  revisitable once cursor-after-sixel behaviour is understood (see
  Left to the builder).
- The kitty graphics protocol and iTerm2 inline images (deferred; chafa
  also emits `kitty` format, so a future renderer variant can reuse the
  chafa dependency).
- Audio-only inputs (nothing to draw).
- Terminal capability detection in v1. If the terminal cannot do sixel,
  the output is ignored or garbled by the terminal; asciifetch documents
  supported terminals instead of probing. (Ghostty is the target;
  foot/wezterm/contour are best-effort.)
- Sixel through the native `fastfetch-anim` backend: it consumes text
  frame files, so `--sixel` forces the compat backend for `--full`
  (same approach `--no-fetch` already uses).

## Anti-goals

- No new Rust crates. Sixel encoding stays inside chafa; asciifetch gains
  no image codec.
- The default path must not change: no flags → byte-identical frames and
  behaviour, golden test still pins it.
- No silent fallback: `--sixel` in an unsupported mode or without chafa
  fails loudly (exit 2 / exit 1), never degrades to glyph art.

## Constraints

- Existing deps and tools only: ffmpeg/ffprobe extraction (unchanged),
  chafa (already optional), rayon's parallel per-frame render.
- Cache discipline unchanged: fingerprint + tool versions form the key;
  manifest schema stays 1, `converter` field stores the active renderer's
  version (chafa's, for sixel).
- Sixel frame files are escape blobs, not lines of text. Chafa 1.18.3
  emits one blob per frame: `ESC[?25l` (hide cursor), DCS sixel with
  raster attributes `"1;1;W;H`, `ESC \` (ST), `ESC[?25h` (show cursor),
  trailing newline. Playback must treat the blob as one opaque frame and
  compute occupied rows from the raster header (`H` pixels ÷ terminal
  cell pixel height), not by splitting lines.
- Pixel size is part of render identity: the same cell box at a different
  font size/zoom is a different image. The fingerprint must include the
  pixel box (and the cell-pixel fallback actually used).

## Approaches considered

### A. Kitty graphics protocol, implemented directly

asciifetch base64-encodes PNG frames itself and speaks the kitty APC
protocol. *Tradeoffs:* no chafa dependency and exact pixel control, but
asciifetch grows a second graphics-protocol implementation (chunking,
image placement/deletion, cell-size queries, placeholder cells for
scrolling text), and tmux passthrough for kitty graphics is its own
quagmire. Deferred — possibly forever, possibly as a later renderer.

### B. Sixel via chafa (chosen)

`chafa -f sixels` per extracted frame; asciifetch caches and replays the
blobs like symbol frames. *Tradeoffs:* chafa becomes required for this
mode only (already the rule for symbol chafa), one process spawn per
frame inside the existing rayon render, and pixel-size determinism
depends on chafa's cell-size handling (see Left to the builder). Least
new code, fastest to a working Ghostty result. Ghostty's sixel support
is the acceptance test (spike below) — if it fails there, this approach
dies and A is revisited.

### C. Both protocols, auto-detected

Query the terminal at startup, kitty graphics where answered, sixel
otherwise. *Tradeoffs:* most robust, roughly double the rendering and
testing surface, and detection through tmux (which answers for the outer
terminal) creates edge cases that eat the savings. Deferred until a
second target terminal actually demands it.

## The design

### CLI surface

- `--sixel` (bool). Implies the chafa sixel renderer.
- Conflicts (exit 2, clap): `--chars`, `-m/--map`, `--symbols`, `-b/--braille`.
  `--renderer converter` + `--sixel` → exit 2 from renderer resolution,
  same pattern as today's symbol conflicts. `--renderer chafa` +
  `--sixel` is accepted (redundant, same result). `-g`/`-C` are accepted
  and have no effect on sixel output (documented).
- `--sixel` with an animated input in pinned or strip mode → exit 2 with
  the fix (`--full`). Stills need no `--full` (they always print once).
  *Builder's call, from review:* animated-vs-still is only known after
  `probe`, so this check lands after probe, beside the existing
  `--no-cache` mode check and before any `--clear-cache` side effects.
  Exit-code precedence is therefore: chafa preflight (1, before probe) →
  probe failure (1) → sixel mode rejection (2). `--no-cache` rules unchanged.

### Renderer resolution and preflight (`main::run`)

One `Renderer::Sixel` variant alongside `Converter` / `Chafa{symbols}`.
Resolution mirrors `resolve_renderer`: sixel requested → `Sixel` (after
the conflict checks above); a ramp/braille/symbols request → today's
resolutions unchanged. Preflight mirrors symbol chafa: if the resolved
renderer needs chafa (`Chafa` or `Sixel`) and `backend::which("chafa")`
is `None`, print the install hint and exit 1 **before** `probe`, cache
lookup, or paint. The hint text grows to mention `--sixel`:
`chafa is required for --symbols/--renderer chafa/--sixel (install chafa, or drop the flag)`.

### Frame extraction: pixels, not cells-per-column

Symbol rendering scales PNGs to `cols * PIXELS_PER_CELL` px wide. Sixel
needs the terminal's real pixels:

- `main` queries cell pixel size (`TIOCGWINSZ` `ws_xpixel`/`ws_ypixel`
  divided by cols/rows) alongside the existing size query. Zero/missing
  (pty tests, some tmux panes) → fallback cell 10×15 px — the same
  fallback chafa itself uses off-tty (verified: chafa `--size 40x20`
  off-tty emits a 400×300 raster).
- `RenderOptions` gains the pixel box: `px_w = cols * cell_px_w`,
  `px_h = rows_budget * cell_px_h` (rows budget = explicit `-H`, else the
  mode's max rows, exactly as `max_rows` works today for chafa sizing).
- ffmpeg scales intermediates to the pixel box preserving aspect
  (`scale={px_w}:{px_h}` with `force_original_aspect_ratio=decrease` or
  equivalent), replacing today's width-only scale for the sixel
  renderer. Non-sixel paths are untouched.

### chafa invocation (per PNG frame)

Frame path first is *not* required by chafa (unlike the verified symbol
invocation shape); keep a pinned, testable argv:

```
chafa <frame.png> -f sixels -O 0 --probe off --animate off --relative off
      --polite on --margin-bottom 0 --margin-right 0
      --size {cols}x{rows} --view-size {cols}x{rows} --scale max
```

Exact pixel determinism is the spike's job (Left to the builder):
candidates are `--size` in cells with chafa querying the tty, or an
explicit pixels form if chafa accepts one. Whichever wins, the unit test
pins the full argv and an end-to-end test asserts the emitted raster
fits the requested pixel box. `--polite on` keeps chafa's hide/show
cursor pair; asciifetch's own cursor handling stays authoritative
outside playback.

### Cache fingerprint and manifest

Base stays `asciifetch-render-v2`; sixel appends
`renderer=sixel;size={cols}x{rows};px={px_w}x{px_h}`. `manifest.converter`
stores chafa's version banner (active renderer), `tool_versions(&Renderer::Sixel)`
returns chafa + ffmpeg with the install-hint wrapping. Symbol and
converter entries are unaffected.

### Playback

- Forced compat backend whenever the renderer is sixel (native
  fastfetch-anim cannot consume sixel blobs).
- Still: print the blob, then the info lines *below* the image (no
  side-by-side composition — text appended to a sixel blob would land at
  a terminal-defined cursor position).
- `--full` animated: repaint in place. Row math comes from each blob's
  raster header (`"1;1;W;H` → `ceil(H / cell_px_h)` rows, +1 for the
  trailing newline), cursor-up by the previous frame's row count,
  reprint blob, then info below refreshed at the existing info interval.
  `--no-fetch` suppresses the below-image info as today.
- The spike (below) confirms Ghostty's cursor position after a sixel
  blob + newline; if row math disagrees there, the fallback is
  art-only full playback (no info) for v1 — still correct, just plainer.
  Decide from spike evidence, not preference.
- Keypress/Ctrl-C quit, loop counts, fps pacing, and terminal restore
  reuse the compat loop unchanged.

### Exiting and errors

- Exit 2: `--sixel` with `--chars`/`-m`/`--symbols`/`-b`, with
  `--renderer converter`, or in pinned/strip mode for animations.
- Exit 1: chafa missing (preflight), chafa render failure (tool name +
  stderr, existing pattern), probe/render failures as today.

## Left to the builder

Resolved during implementation, in this order:

1. **Spike (first task):** push one chafa sixel frame to the user's
   Ghostty, directly and inside tmux. Establish: does it render at the
   expected size; where does the cursor land after blob + newline; how
   many terminal rows does it occupy vs `ceil(H/cell_px_h)`; does tmux
   pass it through (and under what settings)? If Ghostty won't render
   chafa sixel at all, stop: approach B is dead, revisit A.
2. Exact chafa sixel argv for deterministic pixel sizing when stdout is
   a pipe/file (chafa's tty cell query vs explicit pixel size; `--scale`
   interaction). Pin the winner in unit tests.
3. Row-math details for repaint (raster-header parsing, rounding,
   trailing-newline handling) from spike evidence.
4. Cell-pixel fallback when `ws_xpixel`/`ws_ypixel` are zero (tests,
   tmux without pixel reporting): 10×15 unless spike evidence says
   otherwise; the fallback actually used goes into the fingerprint.
5. Whether below-image info survives the spike; art-only fallback noted
   above.

## Testing

- Unit: sixel argv exact-match; fingerprint distinguishes sixel/px size;
  `resolve_renderer` sixel combinations incl. converter conflict;
  raster-header parsing; ffmpeg args carry the pixel box.
- Render (gated on chafa presence, like today's chafa tests): a 64×48
  PNG renders a blob starting `ESC[?25l ESC P`, containing raster
  attributes within the requested pixel box, exactly one trailing
  newline, no `\n` inside the DCS.
- CLI (exit codes): `--sixel --chars kanji` → 2; `--sixel -m x` → 2;
  `--sixel --renderer converter` → 2; `--sixel` on an animated fixture
  without `--full` → 2. The mode rejection runs after probe, so its test
  needs a probeable animated fixture (the repo's `example.mp4` or the pty
  harness's generated GIF) — builder's choice; the flag-conflict tests
  stay hermetic with a nonexistent path as today.
- PTY: `--sixel` still contains a DCS intro in captured output; a short
  `--full --loop 1` sixel run exits 0; `PATH` without chafa +
  `--sixel --full` exits 1 with the hint (existing preflight test shape).
  The pty cannot render sixel — bytes only; pixels are the spike's job.
- Gates per task: `cargo fmt --check`, full `cargo test`,
  `cargo clippy --all-targets -- -D warnings`.
- Manual (plan's final task): release binary in Ghostty — still image,
  `--full` loop, `--loop 1` exit, Ctrl-C restore — directly and in tmux;
  default (no-flag) run unchanged.
