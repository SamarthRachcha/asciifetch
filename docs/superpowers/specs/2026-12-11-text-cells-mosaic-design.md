# Text-cell mosaic (`--mosaic`) — design

**Date:** 2026-12-11
**Status:** awaiting approval
**Related:** `2026-12-10-sixel-pixels-design.md` (real-pixel `--pixels`)

## Intent

Give asciifetch a deliberately chunky, mosaic look — the "pixelated" effect —
as its own mode, not a modifier on `--pixels`. The user compared a real-image
mosaic against a text-cell mosaic on `triforce-ocarina-of-time.gif` and chose
**text cells**, because it works in every terminal, in pinned mode, in
`--full`, and in stills, instead of requiring Ghostty/kitty.

The look: one terminal cell (or half cell) is one flat tile, with hard edges
and no smooth shading. Four levels (`8`, `16`, `32`, `64`) are offered; the
number is the fidelity tier: chunkier and fewer colours at 8, finer and full
colour at 64.

## Goals

- `--mosaic 8|16|32|64` as a standalone renderer that produces ordinary
  ANSI frames, so it reuses the existing cache, replay, pinned, strip and
  `--full` paths unchanged.
- Visibly blocky at every level: uniform rectangular tiles, no partial-glyph
  dithering, no soft gradients.
- Faithful colours. No fixed 16/256-colour ANSI palette (the distortion the
  user rejected), no magenta/grey blotches.
- Deterministic output: same input + settings + chafa version → identical
  frames, so the cache fingerprint is honest.
- Reuse the current tool set: ffmpeg + chafa. No new Rust crates.

## Non-goals

- Real-pixel rendering (that is `--pixels`).
- Sixel/iTerm output.
- Matching literal 8/16/64-bit colour science. Terminals are true-colour
  devices; 64-bit is a label for "full colour, finest grid".
- Changing the default look of any existing mode.

## Anti-goals

- A look that is indistinguishable between levels.
- Quantisation artefacts (fixed-palette banding, dither shimmer between
  frames).
- A separate cache schema, or invalidating existing cached drawings.

## Constraints

- No new crates (`Cargo.toml` unchanged).
- chafa stays optional, required only when a chafa-backed mode is used.
  Missing chafa exits 1 with the install hint, before probe/paint.
- Exit 2 for flag conflicts and invalid level values (clap).
- Manifest schema stays 1; the `converter` field records the mosaic encoder
  version (and chafa's version stays in `tool_versions`).
- Gates: `cargo fmt --check`, full `cargo test`,
  `cargo clippy --all-targets -- -D warnings`.
- Visual verification in a real Ghostty and a real kitty window.

## Approaches considered

**A. Resolution-only tiers, always true colour.** The number would only pick
how many columns to use. Cheapest (no filters), but "8-bit" and "16-bit"
would claim a colour depth they never use, and only the grid would differ.

**B. Colour budget + resolution tier — chosen.** The number picks both a
column fraction and a colour budget, implemented with ffmpeg filters
(a frame-derived 256-colour palette for 8, RGB565 for 16, true colour above).
This is exactly the ladder the user approved in `ladder-text3.png` and the
fair-comparison video, and it makes every level distinct: colour carries the
low end, grid density carries the high end, without introducing a Rust
quantiser.

**C. One solid block per cell (`--symbols solid`).** The purest tiles, but
it throws away the second colour sample in each cell, so low levels become
unreadable. Rejected as the default; could be a later toggle.

**D. Quantise and emit ANSI in Rust.** Would duplicate chafa, need a colour
quantiser and a glyph chooser, and risks new crates. Rejected.

### On the 32 → 64 step

The grid step is large and visible (¾ width → full width). The *colour* step
(65k → true colour) is not perceptible on normal content; a terminal cannot
display more than true colour. 32 and 64 are therefore kept distinct by
resolution, and the colour budget above 16 is simply "as much as the terminal
can show".

## The design

### CLI

```
--mosaic <8|16|32|64>
```

- It is a renderer-selecting mode, not a modifier. It implies chafa.
- Conflicts (exit 2): `--pixels`, `--symbols`, `--chars`, `--map`,
  `--braille`, `--grayscale`, `--renderer converter`.
- Coexists with: `--width`, `--full`, `--strip`, `--no-fetch`, `--profile`,
  pinned mode, and all info flags.
- Because frames are ordinary ANSI, pinned and strip need no new code paths.

### Level ladder

Columns are a fraction of the resolved width (`--width`, else terminal
columns), clamped to a minimum so a narrow terminal still shows a picture.

| level | columns            | colour budget            | ffmpeg colour step         |
|-------|--------------------|--------------------------|----------------------------|
| 8     | ¼ width, min 16    | 256, from a frame-derived palette | `palettegen`/`paletteuse` |
| 16    | ½ width, min 20    | 65,536 (RGB565)          | `format=rgb565le,format=rgb24` |
| 32    | ¾ width, min 24    | true colour              | none                       |
| 64    | full width, min 32 | true colour              | none                       |

On an 80-column terminal this yields 20 / 40 / 60 / 80 columns, matching the
approved samples.

Rows are derived from the source aspect at a 2:1 cell aspect, then capped by
the caller's `max_rows` / `-H`:

```
rows = min(round(cols * src_h / (2 * src_w)), row_cap)
```

### Renderer

New variant `Renderer::Mosaic { level: u8 }`:

- `program()` → `chafa`; `version_args()` unchanged.
- Encoder tag `asciifetch-mosaic-v1`, recorded as the manifest `converter`
  and included in the cache fingerprint together with `level`, `cols` and
  `rows`. Bumping the tag invalidates only mosaic caches.
- `resolve_renderer` gains the mosaic argument and enforces the conflicts
  above with the same wording style as the existing chafa/pixels errors.

### ffmpeg argv

For `Renderer::Mosaic`, the extraction target is the tile raster, not the
`PIXELS_PER_CELL` art raster:

```
scale={cols}:{rows*2}:force_original_aspect_ratio=decrease,
format=rgb24,
pad={cols}:{rows*2}:(ow-iw)/2:0:color=black
```

`rgb24` rather than `rgba`: `palettegen` rejects alpha, and text cells have no
use for it. The pad is opaque black, matching what chafa would composite onto.

then the level's colour step (table above) appended to the same `-vf` chain.
For 8-bit the graph is:

```
split[a][b];[a]palettegen=max_colors=256:stats_mode=single[p];[b][p]paletteuse=dither=none
```

`stats_mode=single` means each frame gets its own palette, so no frame borrows
another frame's colours (no flicker from a drifting global palette).
Verified on a still: the graph produces a 20×20 frame with 255 colours, and
the RGB565 step produces a 20×20 frame with the expected banding.

Animated input keeps `fps=<rate>` in front of the graph; stills keep the
existing `-vframes 1` tail.

### chafa argv

Reuse `chafa_args` with three deliberate differences:

- `--symbols vhalf` — only half-blocks, so every cell is a clean rectangle
  and there is no partial-glyph dither. `vhalf` renders ▄ with
  foreground = top half, background = bottom half: two colour samples per
  cell, hard edges.
- `-c full` **without** `--fg-only`. The existing symbol path passes
  `--fg-only`, which forbids background colours and would throw away the
  second sample.
- `--size {cols}x{rows}` plus `--stretch`, because the raster is already
  padded to exactly one pixel per column and two per row.

The rest of the pinned flags (`-f symbols`, `-O 0`, `--probe off`,
`--animate off`, `--relative off`, `--polite on`, zero margins) carry over
unchanged.

### Cache, manifest, replay

- Frames are cached as ordinary `frames/*.ansi` alongside every other text
  renderer; no schema change.
- The fingerprint clause becomes, for example,
  `renderer=mosaic;level=8;size=20x20;enc=mosaic-1`.
- Replay, pinned repaint, strip painting, and `--full` looping are untouched,
  because the frames are text. This is the whole reason for the text-cell
  route.

### Errors and exit codes

| case | exit | message |
|---|---|---|
| invalid level (`--mosaic 12`) | 2 | clap value error listing 8/16/32/64 |
| conflicting flag | 2 | e.g. `--mosaic cannot be combined with --pixels` |
| chafa missing | 1 | existing chafa install hint |
| ffmpeg/chafa render failure | 1 | propagate tool name + stderr |

### Docs

Add a `--mosaic` section to `README.md`: the ladder table, the chafa
dependency, a note that it is a text mosaic (works in any terminal, including
pinned and `--strip`), and how it differs from `--pixels`.

## Testing

Unit:

- `resolve_renderer`: each level resolves to `Mosaic`; every listed
  conflict errors; missing chafa hint unchanged.
- fingerprint: changes with level, width and rows; stable across identical
  inputs; existing fingerprints unchanged.
- `chafa_args`: `--symbols vhalf`, `-c full`, no `--fg-only`, `--stretch`,
  exact `--size`.
- `ffmpeg_args`: raster is `cols × rows*2`; 8-bit graph contains
  `palettegen`/`paletteuse`; 16-bit contains `rgb565le`; 32/64 contain
  neither; `fps=` ordering for animated and `-vframes 1` for stills.
- size math: fraction + clamp per level; row cap honoured.

CLI/pty:

- `--mosaic 8` draws within the requested width and height.
- `--mosaic 8 --pixels` and `--mosaic 8 --braille` exit 2.
- `--mosaic 12` exits 2.
- pinned still: prompt stays usable after the drawing; repaint leaves no
  leftovers.

Visual:

- All four levels on the Triforce GIF in Ghostty and kitty: tiles visibly
  rectangular, colours faithful, no dither shimmer between frames.
- Pinned animation: prompt usable throughout.

## Calls left to the builder

- Exact clamps if a level's fraction would exceed the terminal width: prefer
  shrinking over overflowing.
- Whether the 8-bit palette step uses `stats_mode=single` per frame (cost) or
  a palette from the first frame (speed); single is the default for fidelity.
- Padding colour black vs terminal-background bleed at the edges.

## Amendment (2026-12-11, after shipping)

Two changes supersede parts of the design above:

- **Size no longer varies by level.** The level sets the colour budget
  only; every level draws at the default resolved size. 32 and 64 are
  therefore identical.
- **Tiles are solid `█` foreground blocks** (`--symbols solid`,
  `--fg-only`), one pixel per cell, replacing `vhalf` half-blocks at two
  pixels per cell. Reason: terminals that blend cell backgrounds (e.g.
  Ghostty `background-opacity-cells = true` at 50%) rendered the
  background half of every `▄` cell at half brightness, striping the
  picture into horizontal bands. Foreground-only tiles are immune. The
  encoder tag is `mosaic-2`.

Second amendment (same day): level 8 posterizes to a fixed RGB332 cube
(`lutrgb`) instead of an adaptive 256-colour palette, which was nearly
lossless on these small rasters and made every level look alike; 16
stays RGB565, 32/64 true colour. The grid also spans the full terminal
width (except `--strip`, where the info column needs its room) and, when
the row cap binds, shrinks its columns to fit at the source aspect
rather than padding black bars inside the frame. Encoder tag
`mosaic-3`.

Third amendment (same day): the colour ladder is re-spaced so every
level is a visible quantization step — 8 = RGB222 (64 colours),
16 = RGB332 (256), 32 = RGB565, 64 = true colour. The previous mapping
(8 = adaptive/RGB332 palette, 16 = RGB565, 32 = 64 = true colour) was
imperceptible between steps, especially on already-paletted sources
such as GIFs. Encoder tag `mosaic-5` (mosaic-4 was the raster-height
fix).

Fourth amendment (same day): levels also step the *content density*
inside the always-full-width footprint — ¼/½/¾/full of the view width,
neighbour-magnified to fill it — restoring the prototype ladder's
visible tile-size steps, with its colour mapping (adaptive 256 /
RGB565 / true / true). Colour-only steps were imperceptible on
already-paletted sources. Encoder tag `mosaic-6`.
