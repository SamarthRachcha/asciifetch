# asciifetch

Play ASCII art — animated or still — from a video, GIF, or image beside your
system information, fastfetch-style.

```console
$ asciifetch example.mp4
```

`asciifetch` probes the input with `ffprobe`, renders frames with
[`ascii-image-converter`](https://github.com/TheZoraiz/ascii-image-converter),
caches the ANSI frames, then plays them. Animated inputs **pin the fetch**:
the art and the output of
[fastfetch](https://github.com/fastfetch-cli/fastfetch) are drawn where the
command left the cursor and stay put, with your prompt directly below and the
whole shell still usable underneath. `--strip` instead keeps the animation in a
strip at the bottom of the terminal, and `--full` plays it blocking and
full-screen. Stills always print one frame.

## Requirements

- `ffmpeg` and `ffprobe` (extraction)
- `ascii-image-converter` (rendering)
- `fastfetch` (system information)
- A truecolor terminal

Optional: install the patched `fastfetch-anim` for the native backend (see
[Backends](#backends)). `asciifetch` works without it. Install `chafa` only if
you want the `--symbols`/`--renderer chafa` path; it is never required for the
default converter or for `--pixels`.

## Install

```bash
# from this checkout
cargo install --path .

# Arch Linux
cd packaging && makepkg -si
```

The Arch package installs `asciifetch` and a patched fastfetch named
`fastfetch-anim`. It does **not** replace, provide, or conflict with the
`fastfetch` package.

## Usage

```
asciifetch <INPUT> [options]
asciifetch --stop

  -W, --width N           art width in character cells (default: auto)
  -H, --height N          art height in character cells (or a cap when pinned)
      --fps N             playback fps, 0.001-240 (default: source fps, capped at 30)
      --loop N            loops; 0 = infinite (default: infinite; images print once)
      --strip             keep the animation in a live strip below the prompt
      --strip-rows N      live strip height in rows (default: half the screen; needs --strip)
      --full              play full-screen (blocking) instead of a pinned fetch
      --stop              stop the live painter (strip or pinned) and restore the screen
  -C, --color             truecolor output (the default)
  -g, --grayscale
  -m, --map STR           custom character ramp (any Unicode glyphs)
      --chars SET         named glyph ramp: ascii, blocks, kana, kanji, emoji, or a config name
  -b, --braille           braille renderer
      --renderer <auto|converter|chafa>  frame renderer (default: auto)
      --symbols EXPR      chafa symbol expression; implies chafa (e.g. block, braille, wide, ascii)
      --pixels            show the media itself as real pixels (kitty graphics; stills, pinned, and --full)
      --mosaic <LEVEL>    solid-tile mosaic: 8, 16, 32, or 64
      --info-interval MS  system-info refresh period (default 1000)
      --fastfetch-args S  extra fastfetch arguments, appended last
      --backend <auto|native|compat>
      --no-key-exit       ignore keypresses (Ctrl-C still works)
      --no-cache          render to a temporary directory (refused with --strip or pinned)
      --clear-cache
      --cache-max-size SIZE   LRU cap, e.g. 2G (default 2G)
      --no-fetch          animation only (forces the compat backend)
  -h, --help
  -v, --version
```

Animated inputs **pin the fetch** by default: the block is drawn below the
command, your prompt comes back directly under it, and the animation loops above
everything you type until you run `asciifetch --stop` (or `--loop N` plays that
many passes and unpins, leaving the last frame). `--strip` instead hands the
animation to a background painter in a reserved bottom strip, and `--full` keeps
the blocking full-screen playback. `--full` and `--strip` loop forever unless
`--loop N` says otherwise. Stills always print one frame and exit 0.

```bash
asciifetch example.mp4                 # pin the fetch above a live shell
asciifetch example.mp4 --fps 60        # same, paced faster
asciifetch example.mp4 --loop 2        # two passes, then leave the last frame
asciifetch example.mp4 --strip         # live strip, prompt back at once
asciifetch example.mp4 --strip --strip-rows 16
asciifetch example.mp4 --strip --no-fetch  # live strip, art only (wider art)
asciifetch example.mp4 --full --width 40   # blocking, fastfetch beside the art
asciifetch loop.gif --full --fps 15 --loop 2
asciifetch photo.png -b                # braille
asciifetch clip.mp4 --chars kanji      # wide glyphs, same columns and aspect
asciifetch photo.png --chars emoji     # still, emoji ramp
asciifetch clip.mp4 -m " .:;+=xX$&"    # any literal Unicode ramp
asciifetch clip.mp4 --symbols block    # chafa, block glyphs (colour)
asciifetch clip.mp4 --renderer chafa --symbols wide --grayscale
asciifetch --stop                      # stop the pinned fetch or strip on this terminal
```

**The pinned fetch (default).** The block is painted at the cursor, the rows
below it become the shell's scroll region, and a detached painter repaints the
block while you keep working. The info column is captured once at launch and
takes its natural width while the art keeps at least 20 cells; every line is
clipped to the terminal so nothing wraps. The block may use at most
`rows - 6` rows so six remain for the shell; a taller fetch is capped with a
warning naming `--no-fetch`/`--fastfetch-args`. `--fastfetch-args` selects the
modules and `--no-fetch` leaves the art on its own. `--backend`,
`--no-key-exit`, and `--info-interval` have no effect here (the art is
composited beside the captured info by the compat path). If fastfetch is missing
or fails, the run refuses with a hint to use `--no-fetch`. If the terminal never
answers the cursor-position query, `asciifetch` falls back to playing the
animation once in place.

While pinned, output that scrolls out of the shell region does not enter the
terminal's scrollback — that is the cost of keeping the block fixed. `Ctrl-L`
can clear the block or reset the region; the painter re-asserts it every frame,
and `--stop` (or `reset`) recovers. Closing the tab or resizing the terminal
ends the painter.

**The live strip (`--strip`).** The bottom `N` rows of the terminal are reserved
with a scroll region; everything above stays a normal shell. The art sits on the
left and the system info captured at launch sits beside it; `--strip-rows` sets
the height (default `max(4, rows/2)`, clamped to `3..=rows-2`). The info is
capped at half the strip's width and clipped to fit, and a block taller than the
strip is clipped with a warning naming `--strip-rows`. The snapshot is taken
once, so `--info-interval` has no effect here; `--fastfetch-args` selects the
modules and `--no-fetch` keeps the strip art-only at full width. An explicit
`-W`/`-H` crops the art rather than stretching it. Resizing the terminal ends
the animation. `--backend` and `--no-key-exit` have no effect in strip mode, and
`--no-cache` is refused unless you add `--full`. If fastfetch is missing or
fails, the strip refuses to start and suggests `--no-fetch`.

The strip is screen furniture, not a separate window: `clear` and `Ctrl-L` keep
the shell usable but move new output to the top of the region, and closing the
tab or resizing ends it. Foreground commands and full-screen apps that use the
alternate screen (`vim`, `nano`, `less`, `watch`) get the screen back and the
strip resumes when they exit; the painter keeps the region reserved rather than
releasing it, so a command's output and your prompt stay above the art. A
program that draws full screen *without* the alternate screen and ignores the
region (for example `top`) can push the prompt into the strip area; press
`Ctrl-L` to redraw it, or `--stop`. If a painter is killed with `kill -9`, run
`asciifetch --stop` (or `reset`) to clear the leftover scroll region. A terminal
with `TOSTOP` set is unsupported.

**Rendering width.** In full-screen mode, without `--width`, the art is sized
from the terminal: `clamp(round_to_5(cols - 40), 20, 100)` cells, leaving room
for the info column. Pinned (and the play-once fallback), the art gets what
remains after the captured info's natural width, with at least 20 cells for the
art; the composed line is clipped to the terminal so it never wraps. In strip
mode it starts from the terminal width minus a 2-cell gutter each side, capped
at 160 cells, then gives the info column up to half of that; the art is fit to
the strip height while preserving the source aspect. The width is part of the
cache key; resizing the terminal mid-playback ends the strip or pinned block (or
is ignored until the next run).

## Symbol ramps

`--chars` selects a built-in ramp and `-m/--map` takes a literal one. Presets,
darkest first:

| Name | Ramp | Cells per glyph |
|------|------|-----------------|
| `ascii` | ` .:-=+*#%@` | 1 |
| `blocks` | ` ░▒▓█` | 1 |
| `kana` | ` ｦｱｲｳｴｵ` (halfwidth katakana) | 1 |
| `kanji` | `　丶小木森` | 2 |
| `emoji` | `🌑🌘🌗🌖🌕` | 2 |

A ramp is 2–70 glyphs and may be narrow (one cell) or wide (two cells). Glyphs
that are zero-width, wider than two cells, or control characters are rejected
with exit 2; a mixed ramp is rejected unless its narrow glyphs are ASCII spaces,
which become the ideographic space so the whole ramp is wide. Double-cell ramps
are rendered at half the rune count, so the art keeps the requested column count
and its aspect instead of doubling in width.

`--chars` conflicts with `-m/--map` (use one), with `--braille`, and with
`--symbols`. The legacy `-m` + `-b` pair is still accepted: braille wins, exactly
as before.

### Named ramps in the config file

Save ramps you reuse (for example glyphs only your installed font has) in
`$XDG_CONFIG_HOME/asciifetch/config.json`, else
`~/.config/asciifetch/config.json`:

```json
{
  "chars": {
    "mykanji": "　丶小木森",
    "dense":   " .:-=+*#%@"
  }
}
```

Then run `asciifetch clip.mp4 --chars mykanji`. Names are case-sensitive, may
not shadow a built-in preset, and every ramp in the file is validated when the
file is loaded — a typo is reported on the first run with the key and file path,
even if you never select that ramp. A missing file is not an error; an
unreadable or malformed one exits 2. Unknown top-level keys are ignored so the
file can grow without breaking older builds.

### Fonts

`asciifetch` writes codepoints; the terminal's font stack draws them. It never
selects, downloads, or bundles fonts. A ramp whose glyphs your font lacks shows
tofu or blank cells — that is font coverage, not a renderer failure.

| Preset | Font requirement |
|--------|------------------|
| `ascii`, `blocks` | any monospace font |
| `kana` | a CJK font with halfwidth katakana forms |
| `kanji` | a CJK font (`Noto Sans CJK`, `Source Han`, `IPAGothic`, …) |
| `emoji` | an emoji font (`Noto Color Emoji`, `Adwaita`, `Twemoji`, …); colour depends on the font and terminal |

Install a downloaded font for the current user and refresh the cache:

```bash
mkdir -p ~/.local/share/fonts
cp YourFont.ttf ~/.local/share/fonts/
fc-cache -f -v
```

Check coverage before choosing a ramp:

```bash
fc-match 'Noto Sans CJK JP'   # the file fontconfig would pick
fc-match -s monospace | head  # the fallback chain for a generic family
fc-list :lang=ja family | head
```

Put the CJK/emoji font in your terminal's stack. Key names vary by version:

```ini
# kitty (~/.config/kitty/kitty.conf)
font_family      JetBrains Mono
symbol_map       U+3000-U+9FFF Noto Sans CJK JP

# wezterm (~/.config/wezterm/wezterm.lua)
font = wezterm.font_with_fallback({ "JetBrains Mono", "Noto Sans CJK JP" })

# alacritty (~/.config/alacritty/alacritty.toml); fallback comes from fontconfig
[font.normal]
family = "JetBrains Mono"

# foot (~/.config/foot/foot.ini)
font=JetBrains Mono:size=12,Noto Sans CJK JP:size=12
```

GNOME Terminal has one profile font and relies on fontconfig fallback; ensure a
CJK/emoji font is installed and visible to fontconfig. Terminals differ in
emoji rendering: some draw them monochrome, some colour, and some make them
three cells wide and wrap. If a terminal wraps the `emoji` preset, use `kanji`
or `blocks` there.

## chafa renderer (optional)

`chafa` can replace `ascii-image-converter` for a run. It has richer geometric
symbol sets and per-glyph colour:

```bash
asciifetch clip.mp4 --symbols block     # chafa block glyphs (implies chafa)
asciifetch clip.mp4 --symbols wide      # chafa's wide symbol class
asciifetch clip.mp4 --renderer chafa --symbols braille --grayscale
asciifetch clip.mp4 --renderer chafa -g  # chafa's default symbols, monochrome
```

`--symbols EXPR` is passed to chafa verbatim (it is not parsed or validated) and
implies `--renderer chafa`. `--renderer auto` (the default) picks chafa exactly
when `--symbols` is present, and the converter otherwise. `--renderer converter`
forces the converter. Chafa replaces the converter for that run, including its
cache entry, so both can coexist in the cache.

Chafa is an **optional** prerequisite. It is never required for the default
path; when it is missing, a chafa request (`--symbols` or `--renderer chafa`)
exits 1 with an install hint before any frame is rendered, and nothing stale
is replayed. For AUR packaging, list `chafa` in
`optdepends`, not `depends`.

This needs chafa **1.16.0 or newer** (the release that added `--probe`) and was
tested with **1.18.3**; older releases will be rejected by chafa itself.
`--symbols` is incompatible with `--chars`, `-m/--map`, and `--braille`, because
those belong to the converter; so is `--renderer chafa` with `--chars` or
`-m/--map`, and `--renderer converter` with `--symbols`. The flags apply on
every frame path — still, pinned, `--strip`, and `--full`.

## Pixels mode (optional)

`--pixels` shows the media *as itself* — real pixels, the whole frame —
instead of glyph art, using the kitty graphics protocol (PNG frames are
transmitted directly; no chafa needed for this mode). This was developed
and tested in **Ghostty** and **kitty**; wezterm speaks the same protocol
and should work. Sixel-only terminals are not supported (Ghostty itself
ignores sixel; the kitty protocol is the path that renders there).

```bash
asciifetch photo.png --pixels           # the photo itself
asciifetch clip.mp4 --pixels            # pinned above your prompt, still usable
asciifetch clip.mp4 --pixels --full     # blocking full-screen
```

Scope notes:

- Stills, pinned (the default for animations), and `--full` are
  supported. `--strip` exits 2: its bottom-region painter is text-line
  based and has not been adapted for graphics frames yet.
- The fastfetch info prints *beside* the image when it fits (the usual
  auto-width case), otherwise below it. The native `fastfetch-anim`
  backend can't consume graphics frames, so `--pixels` always uses the
  compat backend.
- `--pixels` conflicts with `--chars`, `-m/--map`, `--symbols`, `-b`, and
  `--renderer converter`; `-g`/`-C` are accepted but have no effect.
- Frames are cached like symbol frames. Payloads are PNG data —
  noticeably larger than text frames, but far smaller than raw RGBA.
- Inside tmux, graphics may need passthrough enabled
  (`tmux set -g allow-passthrough on`); direct Ghostty works without it.

## Mosaic mode (optional)

`--mosaic 8|16|32|64` redraws the media as solid colour tiles — one
`█` block glyph per cell, painted in the foreground colour. Unlike
`--pixels`, frames are ordinary text, so it works in every mode: stills,
pinned, `--strip`, and `--full`.

```bash
asciifetch photo.png --mosaic 8       # 256 colours
asciifetch clip.mp4 --mosaic 16       # pinned, 65k colours
asciifetch clip.mp4 --mosaic 64 --full
```

Every level draws at the same size — the full terminal width (or
`-W/--width`), flush left, with rows following the source aspect at a 2:1
cell aspect. When the aspect rows would exceed the terminal height (or
`-H/--height`), the picture narrows to fit at its own aspect instead of
padding black bars inside the frame. The level picks the colour budget
only:

| level | colours |
|-------|---------|
| 8     | 8-bit (256 colours, fixed RGB332 cube — visibly posterized) |
| 16    | 16-bit (65,536, RGB565) |
| 32    | true colour |
| 64    | true colour |

32 and 64 therefore render identically; both are kept for symmetry with
the colour ladder. Tiles use the foreground colour only (no background
paint), so terminal settings that blend cell backgrounds — such as
Ghostty's `background-opacity-cells` — cannot stripe the picture.

Needs chafa (the same optional dependency as `--symbols`). Conflicts with
`--pixels`, `--symbols`, `--chars`, `-m/--map`, `-b/--braille`, `-g`, and
`--renderer converter`.

## Backends

`asciifetch` can play frames two ways:

- **native** — launch the patched `fastfetch-anim`, which owns a fastfetch
  `--dynamic-interval` loop and draws one pre-rendered `.ansi` file per tick. Best quality:
  real fastfetch layout and information.
- **compat** — composite art and stock fastfetch output side by side in Rust.
  Works with any fastfetch and is used automatically when the patched binary is
  not available.

Resolution order for `auto`:

1. `$ASCIIFETCH_FASTFETCH`, if it names an existing file
2. `fastfetch-anim` on `$PATH`
3. `fastfetch` on `$PATH`, but only if it advertises the `ascii-anim` feature
4. the compat compositor

`--backend native` uses the first three steps without the feature probe.
`--backend compat` skips the probes entirely.

## Cache

Rendered frames live in `$XDG_CACHE_HOME/asciifetch` (usually
`~/.cache/asciifetch`), keyed by the input's absolute path, size, mtime, render
options, and the `ascii-image-converter`/`ffmpeg` versions. Entries are swept
least-recently-used at startup (never the entry about to be used); the default
cap is 2 GiB. Only the `.ansi` frames and `manifest.json` are kept.

```bash
asciifetch --clear-cache example.mp4   # drop everything, then play
asciifetch --cache-max-size 512M example.mp4
asciifetch --no-cache --full example.mp4   # render to a temporary directory
```

`--clear-cache` first stops every registered painter, so frames are never
deleted out from under a running strip (on this terminal or another).

## Exit codes

| Code | Meaning |
|------|---------|
| 0    | finished, the play ended, the strip or pinned fetch started, or the user pressed a key / Ctrl-C |
| 1    | error (missing input, missing chafa for a chafa request, probe/render failure, fastfetch failure) |
| 2    | usage error (bad flags, unknown ramp name, invalid ramp or config, renderer/symbol conflict, `--no-cache` without `--full`) |
| 130  | terminated by a real `SIGINT` or `SIGTERM` |

A terminal `Ctrl-C` is a normal keypress in raw mode and exits 0; a signal sent
to the process exits 130. The terminal (cursor, raw mode) is restored on every
catchable exit path, including panics. In strip and pinned mode the command
exits 0 once the painter is running; the painter is a separate process, so its
later exit does not change your shell's status. `SIGKILL` (`kill -9`) of a
painter cannot be caught: run `asciifetch --stop` or `reset` to repair the
region.

## Design

The playback modes are specified and planned in the repository:

- [Pinned default](docs/superpowers/specs/2026-12-08-pinned-fetch-design.md)
  — why the fetch stays above a live shell, the cursor query, and the geometry.
- [In-place default](docs/superpowers/specs/2026-12-08-in-place-default-design.md)
  — the earlier play-once default, now the fallback when the terminal cannot
  report its cursor.
- [Design](docs/superpowers/specs/2026-12-06-asciifetch-strip-design.md) — the
  bottom strip, scroll region, painter/registry, and accepted limitations.
- [Info beside the art](docs/superpowers/specs/2026-12-07-strip-info-design.md)
  — the launch-time info snapshot, width budget, and composed paint.
- [Symbol sets](docs/superpowers/specs/2026-12-09-symbol-sets-design.md) — the
  preset table, Unicode proxy/substitution, wide-glyph geometry, config ramps,
  and the optional chafa renderer.
- [Plan](docs/superpowers/plans/2026-12-08-pinned-fetch.md) — the pinned
  implementation steps and the tests that pin them.

## License

Not chosen yet.
