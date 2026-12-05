# asciifetch

Play ASCII art — animated or still — from a video, GIF, or image beside your
system information, fastfetch-style.

```console
$ asciifetch example.mp4
```

`asciifetch` probes the input with `ffprobe`, renders frames with
[`ascii-image-converter`](https://github.com/TheZoraiz/ascii-image-converter),
caches the ANSI frames, then draws them beside the output of
[fastfetch](https://github.com/fastfetch-cli/fastfetch). A small Rust supervisor
owns the keyboard, signals, and terminal restoration; each frame is only a file
of ANSI art.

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

  -W, --width N           art width in character cells (default: auto)
  -H, --height N          art height in character cells
      --fps N             playback fps, 0.001-240 (default: source fps, capped at 30)
      --loop N            loops; 0 = infinite (default 0; images print once)
  -C, --color             truecolor output (the default)
  -g, --grayscale
  -m, --map STR           custom character ramp
  -b, --braille           braille renderer
      --info-interval MS  system-info refresh period (default 1000)
      --fastfetch-args S  extra fastfetch arguments, appended last
      --backend <auto|native|compat>
      --no-key-exit       ignore keypresses (Ctrl-C still works)
      --no-cache
      --clear-cache
      --cache-max-size SIZE   LRU cap, e.g. 2G (default 2G)
      --no-fetch          animation only (forces the compat backend)
  -h, --help
  -v, --version
```

Any key stops playback. Video and GIF loop forever by default (`--loop 0`);
`--loop 1` plays once and exits 0. Stills print one frame and exit 0.

```bash
asciifetch example.mp4 --width 40
asciifetch loop.gif --fps 15 --loop 2
asciifetch photo.png -b            # braille
asciifetch clip.mp4 --backend compat
```

**Rendering width.** Without `--width`, the art is sized from the terminal:
`clamp(round_to_5(cols - 40), 20, 100)` cells, leaving room for the info
column. The width is part of the cache key; resizing the terminal mid-playback
is ignored until the next run.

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
asciifetch --no-cache example.mp4      # render to a temporary directory
```

## Exit codes

| Code | Meaning |
|------|---------|
| 0    | finished, or the user pressed a key / Ctrl-C |
| 1    | error (missing input, probe/render failure, fastfetch failure) |
| 130  | terminated by a real `SIGINT` or `SIGTERM` |

A terminal `Ctrl-C` is a normal keypress in raw mode and exits 0; a signal sent
to the process exits 130. The terminal (cursor, raw mode) is restored on every
catchable exit path, including panics. `SIGKILL` (`kill -9`) cannot be caught:
if the terminal is left in raw mode, run `reset`.

## License

Not chosen yet.
