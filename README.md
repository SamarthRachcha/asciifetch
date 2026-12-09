# asciifetch

Play ASCII art — animated or still — from a video, GIF, or image beside your
system information, fastfetch-style.

```console
$ asciifetch example.mp4
```

`asciifetch` probes the input with `ffprobe`, renders frames with
[`ascii-image-converter`](https://github.com/TheZoraiz/ascii-image-converter),
caches the ANSI frames, then plays them. Animated inputs play once in place,
leaving the art beside the output of
[fastfetch](https://github.com/fastfetch-cli/fastfetch) above your next prompt,
like any other command. `--pin` keeps the fetch pinned above a live shell while
you work, `--strip` keeps the animation in a strip at the bottom of the
terminal, and `--full` plays it blocking and full-screen. Stills always print
one frame.

## Requirements

- `ffmpeg` and `ffprobe` (extraction)
- `ascii-image-converter` (rendering)
- `fastfetch` (system information)
- A truecolor terminal

Optional: install the patched `fastfetch-anim` for the native backend (see
[Backends](#backends)). `asciifetch` works without it.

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
      --loop N            loops; 0 = infinite (default: 1 in place, infinite with --full/--strip/--pin)
      --pin               keep the fetch pinned above a live shell until --stop
      --strip             keep the animation in a live strip below the prompt
      --strip-rows N      live strip height in rows (default: half the screen; needs --strip)
      --full              play full-screen (blocking) instead of in place
      --stop              stop the live painter (strip or pinned) and restore the screen
  -C, --color             truecolor output (the default)
  -g, --grayscale
  -m, --map STR           custom character ramp
  -b, --braille           braille renderer
      --info-interval MS  system-info refresh period (default 1000)
      --fastfetch-args S  extra fastfetch arguments, appended last
      --backend <auto|native|compat>
      --no-key-exit       ignore keypresses (Ctrl-C still works)
      --no-cache          render to a temporary directory (refused with --pin or --strip)
      --clear-cache
      --cache-max-size SIZE   LRU cap, e.g. 2G (default 2G)
      --no-fetch          animation only (forces the compat backend)
  -h, --help
  -v, --version
```

Animated inputs **play once in place** by default: the animation runs where
your cursor is and the final art + info stay above the new prompt, the way
`neofetch`/`fastfetch` behave. Any key or `Ctrl-C` stops it early. `--pin`
instead pins the fetch above a live shell (`asciifetch --stop` releases it),
`--strip` hands the animation to a background painter in a reserved bottom
strip, and `--full` keeps the blocking full-screen playback. `--pin`, `--full`,
and `--strip` loop forever unless `--loop N` says otherwise. Stills always print
one frame and exit 0.

```bash
asciifetch example.mp4                 # plays once, fetch stays above the prompt
asciifetch example.mp4 --fps 60        # same, paced faster
asciifetch example.mp4 --pin           # pinned above a live shell until --stop
asciifetch example.mp4 --pin --loop 2  # two passes, then leave the last frame
asciifetch example.mp4 --strip         # live strip, prompt back at once
asciifetch example.mp4 --strip --strip-rows 16
asciifetch example.mp4 --strip --no-fetch  # live strip, art only (wider art)
asciifetch example.mp4 --full --width 40   # blocking, fastfetch beside the art
asciifetch loop.gif --full --fps 15 --loop 2
asciifetch photo.png -b                # braille
asciifetch --stop                      # stop the pinned fetch or strip on this terminal
```

**In-place playback (default).** The animation is redrawn in place at the
cursor and the last frame is left on screen, so the fetch scrolls away with your
history. The info column is captured once at launch and takes its natural width
while the art keeps at least 20 cells; every line is clipped to the terminal so
nothing wraps. `--fastfetch-args` selects the modules and `--no-fetch` leaves
the art on its own. `--backend` has no effect here (the art is composited beside
the captured info by the compat path). If fastfetch is missing or fails, the run
refuses with a hint to use `--no-fetch`.

**The pinned fetch (`--pin`).** The block is painted at the cursor, the rows
below it become the shell's scroll region, and a detached painter repaints the
block while you keep working. The info column is captured once at launch and
takes its natural width while the art keeps at least 20 cells; every line is
clipped to the terminal so nothing wraps. The block may use at most `rows - 6`
rows so at least six remain for the shell; a taller fetch is capped with a
warning naming `--no-fetch`/`--fastfetch-args`. `--fastfetch-args` selects the
modules and `--no-fetch` leaves the art on its own. `--backend`,
`--no-key-exit`, and `--info-interval` have no effect here (the art is
composited beside the captured info by the compat path). If fastfetch is missing
or fails, the run refuses with a hint to use `--no-fetch`. If the terminal never
answers the cursor-position query, `asciifetch` falls back to playing the
animation once in place.

The shell gets only the rows below the block, so a tall fetch leaves few of
them: output older than that area scrolls out of view (it does **not** enter the
terminal's scrollback) and the command line you typed can disappear under the
block. Use `--no-fetch`, a smaller `-H`, or `--strip` when you need more shell
history. `Ctrl-L` can clear the block or reset the region; the painter
re-asserts it every frame, and `--stop` (or `reset`) recovers. Closing the tab
or resizing the terminal ends the painter.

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
for the info column. In place and pinned, the art gets what remains after the
captured info's natural width, with at least 20 cells for the art; the composed
line is clipped to the terminal so it never wraps. In strip mode it starts from the terminal width minus a 2-cell gutter each side, capped
at 160 cells, then gives the info column up to half of that; the art is fit to
the strip height while preserving the source aspect. The width is part of the
cache key; resizing the terminal mid-playback ends the strip or pinned block (or
is ignored until the next run).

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
| 1    | error (missing input, probe/render failure, fastfetch failure) |
| 2    | usage error (currently `--no-cache` with `--pin` or `--strip`) |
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

- [Pinned fetch](docs/superpowers/specs/2026-12-08-pinned-fetch-design.md)
  — the opt-in `--pin` mode: cursor query, pinned geometry, and painter.
- [In-place default](docs/superpowers/specs/2026-12-08-in-place-default-design.md)
  — why the default plays once above the prompt, and how it repaints.
- [Design](docs/superpowers/specs/2026-12-06-asciifetch-strip-design.md) — the
  bottom strip, scroll region, painter/registry, and accepted limitations.
- [Info beside the art](docs/superpowers/specs/2026-12-07-strip-info-design.md)
  — the launch-time info snapshot, width budget, and composed paint.
- [Plan](docs/superpowers/plans/2026-12-08-pinned-fetch.md) — the pinned
  implementation steps and the tests that pin them.

## License

Not chosen yet.
