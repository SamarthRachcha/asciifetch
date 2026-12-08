# Fetch info beside the live strip

Status: implemented. Supersedes the strip's "art only" behaviour in
[2026-12-06-asciifetch-strip-design.md](2026-12-06-asciifetch-strip-design.md);
everything else in that design still holds. The in-place default added in
[2026-12-08-in-place-default-design.md](2026-12-08-in-place-default-design.md)
reuses the same capture-and-compose idea; "strip" below still means `--strip`.

## Intent

The live strip animates the art but shows none of what asciifetch is for: the
system information. In strip mode the painter draws only art, at nearly full
terminal width, so a run looks like a large animated block above the prompt.

The strip should show the art **and** the fetch information for as long as it
runs. The information is captured once at launch and does not refresh; the art
stays live. This is the shape of a normal `fastfetch` run: the info is a
snapshot of the machine at that moment, and system stats are not expected to
tick.

## What you see

```
$ asciifetch --strip clip.mp4
… shell and command output as usual, above the strip …

       ..-=-:..            sam@host
      .:+-..+=:.           OS: Arch Linux x86_64
     .:-*-.:+=:.           Kernel: 6.12.4
                           Uptime: 2h 03m
                           Shell: bash 5.2
                           CPU: AMD Ryzen 7 5800X
```

Art on the left, info on the right (the same side-by-side order `--full` uses).
The art no longer takes the whole width, so the animated block is smaller.

## Goals

- The info block sits beside the animation inside the strip and stays there
  until the strip stops.
- Info is captured once per launch with the same binary and flags the full
  playback path would use, so the text matches what asciifetch already shows.
- `--no-fetch` keeps its meaning: art only, full strip width — today's look.
- The animation keeps its aspect, stays centred, and never wraps or escapes
  the strip.

## Non-goals

- Live/refreshed info. `--info-interval` stays ignored in strip mode.
- Selecting or reordering fastfetch modules inside asciifetch; that is what
  `--fastfetch-args` already does.
- Changing `--full` playback or stills.

## Constraints

- No new crates. Reuse `backend::compat::compose`, `capture_info`, and
  `ansi::clip_visible`/`visible_width`/`pad_right`.
- No cache-format change: frames stay art-only and keyed on the art render
  options. The info block is not cached.
- The painter still never reads stdin and never touches rows above the strip.
- Strip mode keeps working when the info does not fit; it degrades, it does not
  corrupt the screen.

## Approaches

1. **Painter composites each frame (chosen).** The parent captures the info
   once, writes it beside the registry entry, renders the art narrower, and
   tells the painter the info path and width. On every paint the painter merges
   the art line with the same info block. The cache keeps storing art only, the
   paint path stays one write, and nothing about the layout jumps.
2. **Parent bakes composed frames into the cache.** Rejected: the render cache
   would then contain machine-specific text, the key would have to include it,
   every frame grows, and a hardware change would silently serve stale info.
3. **Painter runs fastfetch on `--info-interval`.** Rejected for now: extra
   processes for the life of the strip, and the info block's width changes
   between refreshes, shifting the art unless it is padded back to a fixed
   width. Possible follow-up if live stats are wanted.

## Design

### Parent (`strip::run`)

1. If `--no-fetch`, there is no info: art width is today's
   `geometry::strip_cols(cols)`, and the painter gets an empty info path.
2. Otherwise resolve the same fastfetch binary `--full` would use (add a
   `Backend::binary()` accessor; `$ASCIIFETCH_FASTFETCH`, `fastfetch-anim`,
   then `fastfetch`) and capture the info column with
   `capture_info(&binary, args.fastfetch_args)`. Failure is an error with a
   hint to use `--no-fetch`, matching the full path's behaviour today.
3. Split the available width with a new pure helper:

   ```rust
   // total = strip_cols(cols); gap = 2
   // info_w is capped at total / 2 so the art keeps at least half the strip.
   // If the remaining art width is still under 20, shrink info further, then
   // drop it (art-only) rather than drawing an unusable animation.
   geometry::split_width(total, natural_info_width) -> (art_w, info_w)
   ```

   An explicit `--width` keeps meaning *art* width; the info gets whatever
   remains after it, clipped to that.

4. Render the art at `art_w` with the existing `geometry::fit` height decision,
   so the cache key changes with the info width.
5. Clip each info line to `info_w` with `ansi::clip_visible`, drop trailing
   blank lines, and write them to
   `<runtime>/painters/<tty-file-stem>.info.ansi` (one painter per tty, so no
   sharing; overwritten by the next run). Warn once on stderr if the block is
   taller than the strip, since the excess is clipped.
6. Pass the info path, gap, and info width to the painter as new positional
   arguments. The painter argv goes from 8 to 11 values.
7. On teardown/`--stop`/takeover, remove the info file with the registry entry.

### Painter

- Load the info file at startup (`Vec<String>`, empty when the path is empty,
  missing, or blank). Store `info_width` from the parent.
- Layout once, in `geometry`: art width from frame 1, `rows = max(art_rows,
  info_rows)`, `cols = art_width + gap + info_width`; centre that block in the
  strip with the existing `Layout`.
- On each paint: read the frame lines, `compat::compose(&art, &info, gap)`,
  clip each line to `cols - left`, then the existing `escape::frame`.
  `compose` pads art lines to one width, so the info column never shifts
  between frames.
- Empty info means `compose` is skipped and the art keeps today's centred,
  full-width layout (backwards compatible).

### Docs and CLI

- README strip section: info beside the art, the snapshot guarantee, the
  half-width cap and clipping, `--no-fetch` as the art-only switch, and that
  `--info-interval` remains ignored.
- Amend the 2026-12-06 strip spec's "no info in strip mode" statements.
- Version stays 0.2.0 (not yet tagged).

## Testing

Unit:

- `split_width`: info capped at half; art floor of 20; info dropped when no
  room; explicit-width path.
- Painter: composed lines stay within the strip width and start at one column;
  the info block survives frame changes; pausing still writes nothing; empty
  info reproduces the art-only layout.
- Layout: block centring with art shorter/taller than info.

PTY (`tests/pty.rs`, fake `fastfetch` script via `$ASCIIFETCH_FASTFETCH`):

- Start a strip: the fake info text appears in the strip and stays across
  frames.
- `--no-fetch`: the info text never appears and the art is wider.
- Missing/failing fastfetch: exit 1 with a `--no-fetch` hint and no strip
  bytes.

Existing suites must stay green: `cargo fmt --check`, full `cargo test`, and
`cargo clippy --all-targets -- -D warnings`.

## Left to the builder

Exact gap size, the half-width cap rounding, the info file's precise name, and
whether the empty-info path keeps the cache key identical to today's runs (it
should).
