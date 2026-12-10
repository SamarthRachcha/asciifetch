# Pixels: show the media itself, pixel for pixel

Date: 2026-12-10
Status: proposed

## Intent

Today every mode turns the media into glyph art. The user wants an option
where the media is shown *as itself* — real pixels, the whole frame, nothing
converted to ASCII — but still driven through asciifetch commands in the
terminal:

```console
$ asciifetch clip.mp4 --pixels --full    # the video, as pixels (Ghostty)
$ asciifetch photo.png --pixels           # the photo itself (stills print once)
```

The chosen mechanism (see Approaches, as pivoted by the spike) is
kitty-graphics output produced by the optional `chafa` binary, played
back and cached by asciifetch exactly like the existing symbol/chafa
paths. The user's daily terminal is **Ghostty**; other kitty-graphics
terminals (kitty, wezterm) are best-effort.

"1:1" in the original request meant *unaltered*, not a square aspect:
no crop, no stretch, no glyph substitution. The frame is fit into the
requested cell box preserving aspect, at the terminal's real pixel
resolution.

## Goals

- `--pixels` renders frames as chafa kitty-graphics blobs and plays them back as
  images in still and `--full` modes, in Ghostty.
- The whole frame is shown: aspect preserved, fit into the cell box
  (width from `-W`/terminal like today; height from the same budgets the
  symbol paths use), never distorted, never cropped.
- Frames go through the existing pipeline: ffmpeg extraction, per-frame
  render, cache on disk, replay. A cached pixels run replays without
  re-rendering.
- chafa stays opt-in: only `--pixels` (and the existing symbol-chafa paths)
  require it. Missing chafa → exit 1 with the install hint, before probe,
  cache lookup, or painting — never stale frames.
- Exit codes follow the existing split: 2 for usage/conflicts, 1 for
  tool/render/environment failures.
- README documents the flag, Ghostty/pixels requirements, mode scope, and
  the tmux caveat.

## Non-goals

- Pinned and `--strip` modes in v1. A pixels frame is a pixel-height blob,
  not text lines, so the pinned block / live strip compositors (art beside
  info in cells) do not apply yet. `--pixels` with pinned or strip → exit 2
  naming the fix (`--full`, or a still). This is a deliberate v1 boundary,
  revisitable once cursor-after-pixels behaviour is understood (see
  Left to the builder).
- The kitty graphics protocol and iTerm2 inline images (deferred; chafa
  also emits `kitty` format, so a future renderer variant can reuse the
  chafa dependency).
- Audio-only inputs (nothing to draw).
- Terminal capability detection in v1. If the terminal cannot do pixels,
  the output is ignored or garbled by the terminal; asciifetch documents
  supported terminals instead of probing. (Ghostty is the target;
  foot/wezterm/contour are best-effort.)
- Pixels through the native `fastfetch-anim` backend: it consumes text
  frame files, so `--pixels` forces the compat backend for `--full`
  (same approach `--no-fetch` already uses).

## Anti-goals

- No new Rust crates. Pixels encoding stays inside chafa; asciifetch gains
  no image codec.
- The default path must not change: no flags → byte-identical frames and
  behaviour, golden test still pins it.
- No silent fallback: `--pixels` in an unsupported mode or without chafa
  fails loudly (exit 2 / exit 1), never degrades to glyph art.

## Constraints

- Existing deps and tools only: ffmpeg/ffprobe extraction (unchanged),
  chafa (already optional), rayon's parallel per-frame render.
- Cache discipline unchanged: fingerprint + tool versions form the key;
  manifest schema stays 1, `converter` field stores the active renderer's
  version (chafa's, for pixels).
- Graphics frame files are escape blobs, not lines of text. Chafa 1.18.3
  emits one blob per frame: `ESC[?25l` (hide cursor), kitty APC image
  (`a=T,f=32,s={W},v={H},c={cols},r={rows}`, base64 RGBA chunks, `ESC \` ST),
  `ESC[?25h` (show cursor), trailing newline. Playback treats the blob as
  one opaque frame and never splits it into lines. The spike verified the
  cursor lands below the image in Ghostty, so info follows naturally.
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

### B. Kitty graphics via chafa (chosen, after spike pivot)

`chafa -f kitty` per extracted frame; asciifetch caches and replays the
blobs like symbol frames. *Tradeoffs:* chafa becomes required for this
mode only (already the rule for symbol chafa), one process spawn per
frame inside the existing rayon render. The spike settled the format:
chafa sixel rendered *nothing* in Ghostty direct (original Approach B),
while `chafa -f kitty` rendered with the cursor landing below the image.
Cost of the pivot: chafa kitty sends raw RGBA (~650 KB/frame vs ~70 KB
sixel at 40×20 cells), so cached animations are chunky; direct kitty PNG
transmit (Approach A) remains the future optimization if that bites.

### C. Both protocols, auto-detected

Query the terminal at startup, kitty graphics where answered, sixel
otherwise. *Tradeoffs:* most robust, roughly double the rendering and
testing surface, and detection through tmux (which answers for the outer
terminal) creates edge cases that eat the savings. Deferred until a
second target terminal actually demands it.

## The design

### CLI surface

- `--pixels` (bool). Implies the chafa pixels renderer.
- Conflicts (exit 2, clap): `--chars`, `-m/--map`, `--symbols`, `-b/--braille`.
  `--renderer converter` + `--pixels` → exit 2 from renderer resolution,
  same pattern as today's symbol conflicts. `--renderer chafa` +
  `--pixels` is accepted (redundant, same result). `-g`/`-C` are accepted
  and have no effect on pixels output (documented).
- `--pixels` with an animated input in pinned or strip mode → exit 2 with
  the fix (`--full`). Stills need no `--full` (they always print once).
  *Builder's call, from review:* animated-vs-still is only known after
  `probe`, so this check lands after probe, beside the existing
  `--no-cache` mode check and before any `--clear-cache` side effects.
  Exit-code precedence is therefore: chafa preflight (1, before probe) →
  probe failure (1) → pixels mode rejection (2). `--no-cache` rules unchanged.

### Renderer resolution and preflight (`main::run`)

One `Renderer::Pixels` variant alongside `Converter` / `Chafa{symbols}`.
Resolution mirrors `resolve_renderer`: pixels requested → `Pixels` (after
the conflict checks above); a ramp/braille/symbols request → today's
resolutions unchanged. Preflight mirrors symbol chafa: if the resolved
renderer needs chafa (`Chafa` or `Pixels`) and `backend::which("chafa")`
is `None`, print the install hint and exit 1 **before** `probe`, cache
lookup, or paint. The hint text grows to mention `--pixels`:
`chafa is required for --symbols/--renderer chafa/--pixels (install chafa, or drop the flag)`.

### Frame extraction: pixels, not cells-per-column

Symbol rendering scales PNGs to `cols * PIXELS_PER_CELL` px wide. Pixels
needs the terminal's real pixels:

- `main` queries cell pixel size (`TIOCGWINSZ` `ws_xpixel`/`ws_ypixel`
  divided by cols/rows) alongside the existing size query. Zero/missing
  (pty tests, some tmux panes) → fallback cell 10×20 px — the same
  fallback chafa itself uses off-tty (verified: chafa `--size 40x20`
  off-tty emits a 400×300 raster).
- `RenderOptions` gains the pixel box: `px_w = cols * cell_px_w`,
  `px_h = rows_budget * cell_px_h` (rows budget = explicit `-H`, else the
  mode's max rows, exactly as `max_rows` works today for chafa sizing).
- ffmpeg scales intermediates to the pixel box preserving aspect, then
  transparent-pads to the *exact* pixel box:
  `scale={px_w}:{px_h}:force_original_aspect_ratio=decrease,format=rgba,pad={px_w}:{px_h}:(ow-iw)/2:(oh-ih)/2:color=black@0.0`.
  (Spike finding: chafa canvases whole cells and stretches ≤½ row to fit;
  padding the PNG to the exact box makes canvas aspect == image aspect,
  so there is zero distortion.) This replaces today's width-only scale
  for the pixels renderer. Non-pixels paths are untouched.

### chafa invocation (per PNG frame)

Frame path first is *not* required by chafa (unlike the verified symbol
invocation shape); keep a pinned, testable argv:

```
chafa <frame.png> -f kitty -O 0 --probe off --animate off --relative off
      --polite on --margin-bottom 0 --margin-right 0
      --size {cols}x{rows} --view-size {cols}x{rows} --scale max
```

Pixel determinism (spike-verified): chafa takes its cell pixel size from
a tty on stdin or stdout (both verified), falling back to 10×20 off-tty.
asciifetch spawns chafa with stdin = `/dev/tty` when it can be opened
(else null), so chafa sees the real terminal's pixel winsize; the
exact-box padded PNG makes the emitted `s={px_w},v={px_h}` match the
fingerprint's pixel box. The unit test pins the full argv and an
end-to-end test asserts the emitted dimensions fit the requested pixel
box. `--polite on` keeps chafa's hide/show cursor pair; asciifetch's own
cursor handling stays authoritative outside playback.

### Cache fingerprint and manifest

Base stays `asciifetch-render-v2`; pixels appends
`renderer=pixels;size={cols}x{rows};px={px_w}x{px_h}`. `manifest.converter`
stores chafa's version banner (active renderer), `tool_versions(&Renderer::Pixels)`
returns chafa + ffmpeg with the install-hint wrapping. Symbol and
converter entries are unaffected.

### Playback

- Forced compat backend whenever the renderer is pixels (native
  fastfetch-anim cannot consume pixels blobs).
- Still: print the blob, then the info lines *below* the image (no
  side-by-side composition — text appended to a graphics blob would land
  at a terminal-defined cursor position).
- `--full` animated: repaint in place — `compose_ready` (home + clear)
  already runs every tick, so: clear, print blob, print info below
  (refreshed at the existing info interval). `--no-fetch` suppresses the
  below-image info as today.
- Spike-confirmed cursor behaviour: after blob + trailing newline the
  Ghostty cursor sits below the image, so no CUP-down row math is needed
  in v1. (If a future chafa/terminal stops doing that, the `r=` cell
  count in the first APC chunk is the fallback source of truth.)
- Keypress/Ctrl-C quit, loop counts, fps pacing, and terminal restore
  reuse the compat loop unchanged.

### Exiting and errors

- Exit 2: `--pixels` with `--chars`/`-m`/`--symbols`/`-b`, with
  `--renderer converter`, or in pinned/strip mode for animations.
- Exit 1: chafa missing (preflight), chafa render failure (tool name +
  stderr, existing pattern), probe/render failures as today.

## Left to the builder

Resolved during implementation, in this order:

1. **Spike (first task):** push one chafa pixels frame to the user's
   Ghostty, directly and inside tmux. Establish: does it render at the
   expected size; where does the cursor land after blob + newline; how
   many terminal rows does it occupy vs `ceil(H/cell_px_h)`; does tmux
   pass it through (and under what settings)? If Ghostty won't render
   chafa pixels at all, stop: approach B is dead, revisit A.
2. Exact chafa pixels argv for deterministic pixel sizing when stdout is
   a pipe/file (chafa's tty cell query vs explicit pixel size; `--scale`
   interaction). Pin the winner in unit tests.
3. Row-math details for repaint (raster-header parsing, rounding,
   trailing-newline handling) from spike evidence.
4. Cell-pixel fallback when `ws_xpixel`/`ws_ypixel` are zero (tests,
   tmux without pixel reporting): 10×20 unless spike evidence says
   otherwise; the fallback actually used goes into the fingerprint.
5. Whether below-image info survives the spike; art-only fallback noted
   above.

## Testing

- Unit: pixels argv exact-match; fingerprint distinguishes pixels/px size;
  `resolve_renderer` pixels combinations incl. converter conflict;
  raster-header parsing; ffmpeg args carry the pixel box.
- Render (gated on chafa presence, like today's chafa tests): a 64×48
  PNG renders a blob starting `ESC[?25l ESC P`, containing raster
  attributes within the requested pixel box, exactly one trailing
  newline, no `\n` inside the DCS.
- CLI (exit codes): `--pixels --chars kanji` → 2; `--pixels -m x` → 2;
  `--pixels --renderer converter` → 2; `--pixels` on an animated fixture
  without `--full` → 2. The mode rejection runs after probe, so its test
  needs a probeable animated fixture (the repo's `example.mp4` or the pty
  harness's generated GIF) — builder's choice; the flag-conflict tests
  stay hermetic with a nonexistent path as today.
- PTY: `--pixels` still contains a DCS intro in captured output; a short
  `--full --loop 1` pixels run exits 0; `PATH` without chafa +
  `--pixels --full` exits 1 with the hint (existing preflight test shape).
  The pty cannot render pixels — bytes only; pixels are the spike's job.
- Gates per task: `cargo fmt --check`, full `cargo test`,
  `cargo clippy --all-targets -- -D warnings`.
- Manual (plan's final task): release binary in Ghostty — still image,
  `--full` loop, `--loop 1` exit, Ctrl-C restore — directly and in tmux;
  default (no-flag) run unchanged.

## Spike findings (2026-12-10)

Run in the user's Ghostty (direct, not tmux) with chafa 1.18.3:

- **Sixel renders nothing in Ghostty.** `chafa -f sixels --size 40x20`
  produced no visible image. Approach B pivots to `chafa -f kitty`
  (flag `--pixels`); the rest of the design is unchanged.
- **Kitty renders; cursor lands below the image.** `chafa -f kitty
  --size 40x20` displayed correctly and the following `echo` text
  appeared below the image — no CUP-down row math needed for
  info-below placement in v1.
- **Chafa sizing (agent-side experiments):** off-tty, chafa falls back
  to 10×20 px cells (40×20 → 400×300 raster). With a tty on stdin *or*
  stdout carrying real `ws_xpixel`/`ws_ypixel`, chafa uses that cell
  size (both orientations verified identical). Chafa always canvases
  whole cells (`c×r`), rounding rows and stretching ≤½ row; padding the
  extracted PNG to the exact pixel box makes the canvas match exactly
  (verified raster = full box, zero distortion).
- **Blob shape (kitty):** `ESC[?25l`, APC `a=T,f=32,s=W,v=H,c=C,r=R`
  base64 RGBA chunks, ST, `ESC[?25h`, single trailing newline. Raw RGBA
  is ~9× the sixel byte size (648 KB vs 70 KB at 400×300) — accepted
  cache cost for v1.
- **tmux: not tested in spike.** Task 5's manual verification owns it
  (expect `allow-passthrough` may be required).
