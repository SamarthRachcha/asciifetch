# asciifetch — Live Strip Design

Date: 2026-12-06
Status: implemented
Supersedes: nothing; extends `2026-12-01-asciifetch-design.md`

> **Default changed 2026-12-08.** Animated inputs now pin the fetch above a
> live shell by default. This strip is opt-in with `--strip`; everything below
> still specifies strip mode, and the pinned default is specified in
> [2026-12-08-pinned-fetch-design.md](2026-12-08-pinned-fetch-design.md). The
> earlier play-once default is documented in
> [2026-12-08-in-place-default-design.md](2026-12-08-in-place-default-design.md)
> and survives as the fallback when the terminal cannot report its cursor.

## Intent

Make a **live animation that you can ignore** available when you ask for it:

```bash
asciifetch --strip clip.mp4
```

plays the animation in a reserved strip at the bottom of the terminal, returns
the prompt immediately, and keeps playing while the user runs normal commands in
the same terminal. No tmux, no second window, no split command to remember.

`asciifetch --full clip.mp4` keeps today's behaviour: the blocking
animation-plus-fastfetch screen that exits on a key or `Ctrl-C`. Without either
flag an animated input plays once in place (see the 2026-12-08 design).

## Why

The fetch layout is a one-shot banner. The user wants their media running while
they work, without giving up the shell. A terminal has one character grid and
one input stream, so the only way to share it without a multiplexer is the
terminal's own scroll region (DECSTBM): art in rows the shell never scrolls,
the shell confined to the rows above it.

## Goals

- `--strip` opts an animated input into a live strip; the prompt returns in well
  under a second after a cache hit.
- The shell, its line editor, output scrolling, and `Ctrl-C` keep working.
- Art is aspect-correct (no stretching) and centred in the strip.
- Full-screen programs (`vim`, `less`, `man`, `ssh`, `top`) get a clean terminal.
- `asciifetch --stop` clears the strip and restores a normal terminal, and
  repairs a layout left behind by a killed painter.
- One painter per terminal; several terminals can run independently.
- Single binary, no new runtime dependencies, no new crates.

## Non-goals

- Top-of-screen banner in strip mode. `--full` is the banner.
- Making the animation survive `kill -9` of the painter, terminal resize, or
  `reset(1)`.
- Mouse input, key handling, seeking, or pausing from the strip.
- Native fastfetch in strip mode (its loop owns the alternate screen).
- Sixel/kitty/iTerm image protocols, Windows, macOS.
- Sharing one strip between several `asciifetch` instances on one tty.

## User experience

```
$ asciifetch clip.mp4
<renders once, then the screen scrolls up a little>
$ █                      <- prompt, above the strip
  ... shell output scrolls here ...
  ┌──────────────────────┐
  │      animation       │  <- strip: rows N-k+1..N, never scrolled
  └──────────────────────┘
$ vim file               <- painter pauses, vim gets the full screen
$ asciifetch --stop      <- strip clears, terminal is normal again
```

- First run on a file: one render (same pipeline as today), then the strip.
- Later runs: cache hit, strip appears immediately.
- `--loop N` finishes after N loops and clears the strip.
- Stills (`photo.png`) are unchanged: one frame printed once with info, as today.
- `Ctrl-C` at the prompt cancels what you are typing, not the animation.

## Layout

Let `N` be the terminal's row count and `k` the strip height.

- Default `k = max(4, N/2)`; `--strip-rows k` overrides it. Clamp to
  `3 <= k <= N-2` so the shell always keeps at least two rows. If `N < 5`,
  strip mode refuses with a message that names `--full`.
- The scroll region is rows `1..N-k`; the strip is rows `N-k+1..N`.
- Art is laid out inside the strip in character cells: fit within `k` rows and
  the terminal width, preserving the source aspect (a character cell is about
  twice as tall as it is wide), then centre it horizontally and vertically.
- Width is the full terminal width minus a 2-cell gutter on each side, capped at
  160 cells; explicit `-W`/`-H` still win and are keyed verbatim.

**Why the strip is at the bottom, not the top.** With a top strip, `Ctrl-L`
(`ESC[H ESC[2J`) moves the prompt into the art rows and the painter then paints
over the line the user is editing; the layout stays broken until the animation
ends. With a bottom strip, `clear` only moves the prompt to row 1, which is
inside the shell region, and the painter simply repaints the art below it. The
bottom strip therefore keeps `clear`, `Ctrl-L`, and `reset` usable — the only
thing "lost" is that new output starts at the top of the region after a clear.
That is worth more than a top banner, which `--full` already provides.

### Escape sequences

Setup (parent, once, before spawning the painter):

1. `ESC[r` — reset any stale scroll region first (a painter killed with
   `SIGKILL` leaves one behind, and `ESC[S` would then scroll only that
   region).
2. `ESC[{k}S` — scroll the whole screen up `k` rows, so the bottom `k` rows are
   blank and nothing visible is lost (it goes to scrollback).
3. `ESC[1;{N-k}r` — set the scroll region (homes the cursor).
4. `ESC[{N-k};1H` — move to the region's bottom row.
5. `\n` — at the bottom margin this scrolls the region one line, giving the
   prompt a fresh line without erasing the command the user just typed.

Paint (painter, every frame, one `write_all`):

```
ESC7                       save cursor (the prompt position)
ESC[1;{N-k}r               re-assert margins (survives apps that reset them)
for each strip row i:      ESC[{N-k+i};1H  ESC[2K  <pad>  <line, clipped>
ESC[K ESC[0m              clear the rest of the row, reset attributes
ESC[r? no                   keep margins
ESC8                       restore cursor
```

Re-asserting the region inside the save/restore makes the painter self-healing
after an app that reset margins; `ESC[r` homes the cursor, which is why the save
comes first.

Teardown (painter on `--stop`, signal, loop end, or tty loss):

```
ESC7, clear every strip row (ESC[row;1H ESC[2K), ESC[r, ESC8, remove registry
```

`ESC[r` restores full-screen scrolling; `ESC8` puts the cursor back on the
prompt row. `--stop` repeats the same sequence itself when it finds a dead
painter, which repairs a `SIGKILL`ed one.

## Process model

### Parent (`asciifetch clip.mp4`)

1. Require stdout to be a tty and the process to be the tty's foreground
   process group (refuse `asciifetch clip.mp4 &`). Probe the input, resolve the
   absolute path, compute strip geometry from the tty size, and get or build
   the frames (as today). Then, unless `--no-fetch`, resolve the fastfetch
   backend and capture its info column once (a failure refuses the run before
   any terminal bytes are written). No raw mode is entered at any point in
   strip mode.
2. Stop any painter already registered for this tty (same code path as
   `--stop`) so runs never stack.
3. Write the clipped info column beside the registry entry, write the setup
   sequence, and spawn the painter.
4. Sleep 30 ms and `try_wait()`: a painter that died immediately means exec or
   setup failed, so tear the region down, remove the info file, and exit 1.
   Otherwise write the registry entry and exit 0.

The parent does no painting and does not wait for the painter afterwards. The
30 ms check catches the failures that matter (bad exec, unreadable manifest)
without delaying the prompt noticeably.

### Painter (`asciifetch __painter …`, hidden)

A re-exec of the same binary, spawned with a `pre_exec` hook that calls
`setpgid(0, 0)` and redirects stdin to `/dev/null`. It keeps the tty on stdout
and **never reads input**, so it can never steal keystrokes, answer a cursor
position request, or swallow a `Ctrl-C`. It stays in the shell's session (only
its process group changes), so the tty association — and `tcgetpgrp` — remain
valid; keyboard signals go to the shell's foreground group, not the painter.

Hidden arguments: cache entry directory, info file path, art width, strip height,
terminal rows/cols, parent process group, shell process group, loops, registry
path. The parent reports the shell's group (`getpgid(getppid())` when it differs
from ours) so the painter never has to guess which group is the shell; `0` means
unknown (a forking wrapper put us in its own group) and the painter falls back
to adopting the first group that takes the tty back.

Startup: load `manifest.json`, read and measure frame 1 (rows, visible width via
`ansi::visible_width` for centring), read the info column, paint frame 0, then
loop.

Loop (no important work per tick beyond a due-check):

- Read the tty size each tick; if it changed, tear down and exit 0.
- Read the tty's foreground pgrp and compare it with the reported shell group.
  When no group was reported (the parent was started by something other than a
  shell, or the lookup failed), fall back to adopting the first foreground
  group different from the parent's. Then:
  - `foreground == shell_pgrp` → active.
  - `foreground == the parent's group` → active too, so frame 0 paints before
    the parent has exited.
  - anything else (`vim`, `less`, `ssh`, a command) → paused.
  - Without job control the two are the same and the painter never pauses.
- On active→paused: stop painting and write nothing. **Do not release the
  scroll region.** Releasing it lets the shell's output and its next prompt
  land in the strip rows; the first resume frame would then erase the line the
  user is typing on (and leave the cursor below the region). Keeping the region
  confines the shell and its commands to the rows above the strip. Full-screen
  programs that use the alternate screen (`vim`, `nano`, `less`, `watch`) still
  get the whole screen; see the failure-mode note about programs that ignore
  the region.
- On paused→active: repaint immediately (this re-asserts margins and restores
  the strip after `clear`/`Ctrl-L`).
- While active, paint when `floor(active_ms * fps / 1000)` advances; drop
  frames if behind. Every frame is composed with the stored info column before
  it is written (see "Rendering and geometry"). Time spent paused is not
  accumulated, so running `vim` does not consume a finite `--loop` budget. Sleep
  until the next frame deadline, capped at 33 ms while active and 50 ms while
  paused.
- On a frame that cannot be read (cache evicted, tty gone) or a failed write,
  tear down best-effort and exit.
- Exit after `frame_count * loops` frames when `loops > 0`; otherwise run until
  stopped.

Signals: `SIGTERM`/`SIGINT`/`SIGHUP` set a flag checked each tick; teardown runs
before exit. `SIGKILL` cannot be handled (`--stop` repairs it).

### Registry and stop

`$XDG_RUNTIME_DIR/asciifetch/painters/<tty>.json`, falling back to
`/tmp/asciifetch-<uid>/painters/`, mode `0700`. One JSON per tty with `pid`,
`key`, `entry`, `tty`, `rows`, `strip`, `started_unix` (`strip` lets `--stop`
repair the region after `SIGKILL`). The parent writes it atomically
(`temp + rename`) after spawning; the painter and `--stop` remove it (only if
it still names that pid). The captured info column lives beside it as
`<tty>.info`; the painter removes it on exit, and `--stop`/`--clear-cache`
remove it when they clean up an entry whose painter is gone.

`asciifetch --stop`:

1. Read this tty's entry. None → reset the margins (`ESC7 ESC[r ESC8`) and
   exit 0, in case a crashed parent left a region set with no entry.
2. Verify the pid is alive and its `/proc/<pid>/cmdline` contains `__painter`
   and this registry path (guards against pid reuse).
3. `SIGTERM`, wait up to 2 s for the entry to disappear.
4. Still there → tear down from `--stop` (clear strip, `ESC[r`), remove the
   entry, `SIGKILL` the pid.

`--stop` always exits 0 if nothing was running. It does not need `INPUT`;
clap makes `INPUT` required unless `--stop` is given.

## Rendering and geometry

- Strip renders start from the terminal width minus the small gutter:
  `available = clamp(round5(cols - 4), 20, 160)`. The info column then takes a
  slice of `available` (see "Info beside the art"); without info the art gets
  all of it.
- Aspect-correct fit: compute the art's natural height at the art width from
  the probed source size, `natural_rows = floor(art * src_h / (2 * src_w))`.
  - `natural_rows <= k` → render with `-W art` (width binds; height is natural).
  - otherwise → render with `-H k` (height binds; width is narrower).
- This adds one render option, an aspect-preserving **height cap**, emitted as
  `-H k`. It must not reuse the existing `rows` field, which emits
  `-d cols,rows` and stretches to exact dimensions (used by `--full -H`).
  The fingerprint includes it, so a height-capped strip render never aliases a
  stretched (`-d`) full render; identical width-bound renders may of course
  share bytes.
- Explicit `-W`/`-H` still win: `-H h` becomes the height cap (clamped to the
  strip), and `-W w` is used verbatim (aspect-preserving, so the art may be
  taller than the strip and is cropped). Without them, the fit above decides.
  If both are given, `-H` wins (the cap is the only aspect-preserving height
  control the renderer has).
- Art is centred with padding computed by the painter from frame 1's
  `ansi::visible_width`; frames are clipped to the strip's remaining columns
  (ANSI-aware, preserving SGR) and each row is cleared first.

### Info beside the art

The info column is a **snapshot taken at launch**, not a live feed.

- Width split: `available = clamp(round5(cols - 4), 20, 160)`. The info's
  natural width is the widest captured line. The info is capped at half
  `available`; the art keeps at least 20 cells; a leftover info column narrower
  than 8 cells is dropped and the art takes the whole width. An explicit `-W`
  wins for the art and the info takes what is left (or is dropped).
- The parent clips every info line to that budget with `ansi::clip_visible`
  (wide glyphs are never split, SGR survives) and trims trailing blank lines.
  A block taller than the strip is kept but clipped at paint time; the parent
  prints one warning naming `--strip-rows`.
- The art is rendered at the reduced width, so the cache stays **art-only** and
  cache keys are unaffected by the info.
- The painter pads every art line to the render width, then merges the info
  beside it with `backend::compat::compose` (art left, info right, two-cell
  gap). Padding to a fixed width keeps the info column from moving as frames
  change. The composed line is clipped to the strip's remaining columns before
  painting.
- `--no-fetch` skips capture entirely: no info file, art at full width.
  A fastfetch that is missing or fails refuses the run with exit 1 and a
  `--no-fetch` hint before any terminal bytes are written.
- `--fastfetch-args` selects the modules (as with `--full`); `--info-interval`
  still has no effect because the snapshot never refreshes.

Art modes, colour precedence, ffmpeg extraction, cache layout, and the manifest
are unchanged. The manifest's `rows` records the height cap (or 0).

## CLI surface

| Flag | Meaning |
|---|---|
| (default, animated) | pinned fetch above a live shell (see the pinned design) |
| (default, still) | unchanged: print one frame with info and exit |
| `--strip` | live strip; returns the prompt at once |
| `--full` | today's blocking full-screen backend (`compat`/`native`) |
| `--strip-rows N` | strip height override, clamped to `3..=rows-2`; requires `--strip` |
| `--stop` | stop this terminal's painter; `INPUT` optional |

- `--no-cache` + strip mode is a usage error: the frames must outlive the parent
  process. The message suggests `--full --no-cache`.
- `--backend` and `--no-key-exit` are accepted but have no effect in strip
  mode (documented); they still apply with `--full`. `--fastfetch-args` and
  `--no-fetch` do affect the strip's info column; `--info-interval` does not.
- `--loop N` in strip mode clears up after N loops.
- `--clear-cache` stops every registered painter first, then clears; `sweep`
  skips keys named by live registry entries and the key about to be used.
- `--version` bumps to 0.2.0 because the default for animated inputs changes.

## Failure modes

| Situation | Result |
|---|---|
| Painter exits within 30 ms of spawn | parent resets region, clears strip, removes the info file, exits 1 |
| `fastfetch` missing or failing (no `--no-fetch`) | strip refuses before drawing; exit 1 with a `--no-fetch` hint |
| Parent is not the foreground process group | strip mode refuses; `--full` still works |
| Painter `SIGKILL`ed | region stays set; `asciifetch --stop`, `reset`, or closing the tab repairs it |
| Terminal resized | painter tears down and exits 0 |
| Cache entry evicted mid-run | painter tears down and exits 0 |
| tty closed | write fails; painter exits, registry entry removed best-effort |
| `TERM=dumb` or stdout not a tty | strip mode refuses; `--full` still works |
| Prompt line editing during a paint | a frame may briefly garble the line; ≤30 fps makes it rare; `--stop` recovers |
| Background job writing to the tty | interleaves with the strip; same class as above |
| Program draws full screen without the alternate screen and ignores the region (e.g. `top`) | its output can push the prompt below the region, where the next frame clears it; press `Ctrl-L` to redraw at row 1, or `--stop`. `vim`, `nano`, `less`, and `watch` use the alternate screen and are unaffected |
| tty has `TOSTOP` set | background writes raise `SIGTTOU`; unsupported (it is off by default) |

## Testing

Unit:

- `strip_rows(rows, override)` clamps to `3..=rows-2` and refuses tiny screens.
- strip width formula and `round5` behaviour.
- fit decision (`natural_rows <= k`) and the two converter argv forms (`-W`
  vs `-H`), plus fingerprint sensitivity.
- frame index/drop/loop arithmetic, including `fps` fractional values.
- escape builders: exact setup, paint (absolute addressing), teardown bytes.
- registry path derivation, JSON round-trip, stale-pid predicate, pid-reuse
  guard (cmdline + registry-path match).
- centring: padding from a frame with SGR escapes and a wide glyph.
- ANSI-aware clipping: SGR sequences survive, a wide glyph that would straddle
  the edge is dropped, and the result never exceeds the requested cells.

PTY integration (`tests/pty.rs`, `libc::openpty`, no new crates):

- The harness keeps a long-lived `bash` session leader with `set -m`, so every
  command gets its own process group and the tty foreground exactly as in an
  interactive shell. Pause/resume therefore has real integration coverage.
- `asciifetch clip.gif` in a pty: parent exits 0 quickly, setup bytes contain
  `ESC[1;{N-k}r`, the strip is painted, the prompt row is not painted.
- Simulated `Ctrl-L` bytes: prompt row 1 untouched, strip repainted.
- `--stop` on the same pty: `ESC[r`, strip rows blanked, registry gone.
- Second run on the same pty stops the first painter.
- A foreground command (its own pgrp) pauses the painter without releasing the
  region, and the painter repaints when the shell returns.
- `--no-cache` in strip mode exits 2 with a usage message; `TERM=dumb`, a
  terminal shorter than five rows, and a background (`&`) invocation are
  refused; `--stop --clear-cache` still clears.
- Killed painter + `--stop` repairs the region.

Existing suites (all 75 unit + 6 integration tests) must stay green, and
`cargo fmt --check` / `cargo clippy --all-targets -D warnings` clean.

## Alternatives considered

- **Top strip** — prettier banner, but `Ctrl-L` puts the prompt inside the art
  and the painter hides the line being edited. Rejected.
- **Prompt hook** (`PROMPT_COMMAND` advances one frame) — no daemon and no
  layout hacks, but the animation only moves when Enter is pressed. Rejected
  against the requirement.
- **tmux/zellij pane** — works today, but requires a multiplexer and a split
  command. Kept as an option, not the default.
- **Terminal-native split escapes** (kitty, WezTerm) — creates a real pane but
  is emulator-specific and changes layout anyway. Not v1.
- **Native fastfetch in a region** — its dynamic loop owns the alternate screen
  and its layout code assumes the full height. Strip mode always uses the Rust
  compositor's frames; `--full` keeps native.

## Accepted limitations

- `clear`/`Ctrl-L` moves new output to the top of the shell region.
- Resize ends the animation.
- `kill -9` of the painter needs `--stop`/`reset`.
- One strip per tty.
- Cursor position requests (`ESC[6n`) issued by a shell while a frame is being
  written can see the cursor mid-paint; rare, self-correcting.
- Painter pauses for any foreground-group change, including a command the user
  starts and immediately stops.
