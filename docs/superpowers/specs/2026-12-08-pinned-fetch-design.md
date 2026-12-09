# Pinned fetch: the art stays above the prompt while the shell keeps working

Date: 2026-12-08
Status: implemented as the opt-in `--pin` mode (2026-12-09)
Supersedes: nothing. The default returned to play-once in place
([2026-12-08-in-place-default-design.md](2026-12-08-in-place-default-design.md));
this design now specifies `--pin`. The bottom strip in
[2026-12-06-asciifetch-strip-design.md](2026-12-06-asciifetch-strip-design.md)
is unchanged and stays behind `--strip`.

> **Opt-in, not default.** The sections below were written when this mode was
> the default. It is now `--pin`, because a tall block leaves the shell only
> the rows below it: output scrolls out of that area (and never enters
> scrollback), so ordinary commands lose their history. Read "by default" here
> as "when `--pin` is given".

## Intent

The common case is a fetch **and** a usable shell at the same time:

```
$ asciifetch example.mp4
╭───────────────────────────╮  ╭──────────────────────────────────────╮
│                           │  │  sam@archlinux                       │
│         ANIMATION         │  │  OS: Arch Linux x86_64               │
│      KEEPS ON GOING       │  │  Kernel: 7.3.7-arch1-1               │
│                           │  │  Shell: zsh                          │
╰───────────────────────────╯  ╰──────────────────────────────────────╯
$ _
```

The block is drawn where the command left the cursor and then **pinned**: the
prompt appears directly below it, and everything typed and printed scrolls in
the space underneath. The animation keeps looping in place the whole time, so
the fetch you see is genuinely live, not a snapshot with a movie beside it.
`asciifetch --stop` releases the pin; the last frame stays on screen and
becomes ordinary history.

Today's default plays once and blocks the terminal for the clip's duration
(2026-12-08 in-place design). The bottom strip (`--strip`) keeps the terminal
usable but puts the art *below* the prompt, which is the placement that was
wrong in the first place. This design puts the block where a fetch belongs and
still hands the terminal back.

## Why the terminal allows it

A terminal has one character grid. The only way for the block to stay put while
the shell scrolls is the terminal's own scroll region (DECSTBM): rows outside
the region are never touched by scrolling. Point the region at the rows *below*
the block, put the cursor on the region's first row, and the shell behaves
normally there while the block above stays fixed.

I verified the core on a real 80x20 tmux pane: a 12-row block pinned at rows
3-14, the prompt at row 15, and `seq 1 60` scrolling in rows 15-20 without
disturbing the block. The same trick backs the existing bottom strip, so the
painter/registry/signal machinery already has most of what this needs.

## Goals

- Animated inputs, by default, draw the fetch below the command and hand a
  usable shell back at once; the animation loops until stopped.
- The prompt is **below** the block, and all shell work happens below it.
- `--strip` (bottom strip), `--full` (blocking full-screen), and still images
  behave exactly as they do today.
- `asciifetch --stop`, `--clear-cache`, starting another run, and terminal
  resize all release the pin cleanly and leave the terminal usable.
- No new dependencies; stays a single small binary.

## Non-goals

- Keeping the block pinned after the animation ends. The pin is for the live
  animation; a finished block is ordinary output.
- Preserving scrollback for the rows below the block while pinned. Scrolling
  inside a DECSTBM region does not add to terminal scrollback; the live area is
  all the shell gets until the pin is released.
- Supporting terminals that cannot answer a cursor-position query. Those fall
  back to the current play-once behaviour (see below).
- Mouse, sixel, kitty graphics, or any non-ANSI art.

## Constraints

- The block and the shell area must both fit on screen. A block taller than
  `rows - MIN_SHELL` is clipped (trailing lines dropped, with a warning).
- The run must be the tty's foreground process group; a background run would
  block on the cursor query (`SIGTTIN`) and is refused up front.
- The terminal must answer the cursor-position query; otherwise the run falls
  back to the play-once painter. Bytes already queued on the tty are consumed
  by that read (as type-ahead stops the current in-place animation today).
- `--no-cache` cannot work: the painter reads the cached frames after the
  parent exits. Refused in pinned mode, exactly as in strip mode.
- `--backend`, `--no-key-exit`, and `--info-interval` have no effect: the
  pinned path is the compat compositor with a launch-time info snapshot.
- The painter must never write outside the block rows, and each composed line
  must be clipped to the terminal width so it cannot wrap.

## Approaches considered

1. **Pinned fetch (chosen).** Draw the block in place, read the cursor row,
   scroll up only if needed to leave a minimum shell area, then set the scroll
   region below the block and exit. A detached painter repaints the block by
   absolute position. Reuses the strip's painter, registry, pause-on-foreground,
   and signal handling.
2. **Non-blocking play-once, but keep today's relative repaint.** Play the
   frames over the block already written, then return. The terminal is busy for
   the clip's length and there is no pin; this is exactly today's default and
   does not solve the request.
3. **Bottom strip (today's `--strip`).** Usable terminal and live animation,
   but the art sits below the prompt. It is the accepted, unchanged opt-in
   mode, not the default.
4. **Static fetch plus a small animation elsewhere.** Print the info once and
   animate in a corner. Rejected: the animation *is* the fetch art; splitting
   them loses the point.

## How it works

### Parent (setup, then exit)

The order matters: a previous painter must be gone before anything is read or
painted, or its mid-paint cursor, teardown, or info-file cleanup can corrupt
the new geometry.

1. **Preconditions.** Refuse unless this is the tty's foreground process group
   (the cursor query below reads the tty, so a background run would stop on
   `SIGTTIN` just as the strip refuses `&`). Refuse screens shorter than
   `MIN_SHELL + 3` with a hint to use `--full`.
2. **Stop the previous painter.** Stop this tty's painter and wait for its
   process to actually exit (the registry entry disappearing is not enough: the
   painter removes the entry before it finishes its teardown). If it survives
   the kill escalation within the bounded wait, bail instead of painting over
   it. The painter also removes its info file *before* its registry entry, so
   the deterministic `<tty>.info` path cannot be deleted out from under the
   new run once the wait returns.
3. **Resolve and capture.** Resolve the backend, capture the info column once,
   and choose widths with the in-place rule: the info takes its natural width,
   the art keeps at least 20 cells, a leftover info column narrower than 8
   cells is dropped, and every composed line is clipped to the terminal.
4. **Render.** Prepare/reuse the cached frames. `-H` is an aspect-preserving
   height cap (strip semantics, not the in-place stretch), and without it the
   art is fit to `rows - MIN_SHELL` so it is not rendered only to be cropped.
   The info column is capped at `rows - MIN_SHELL` rows; trailing info rows are
   dropped with a warning.
5. **Read the cursor row.** Open `/dev/tty` (not stdin, so `</dev/null` still
   works), save its termios, switch only that fd to raw mode, write `ESC[6n`,
   read until `ESC[<row>;<col>R` or a short timeout, then restore the termios.
   No tty, a failed raw mode, or no reply falls back to the play-once painter
   and skips the pin. Bytes already queued on the tty are consumed by the read;
   that matches today's in-place path, where any type-ahead also stops the
   animation.
6. **Compute the layout.** Compose frame 0; `height = clamped.len()`.
   - `end = cursor_row + height - 1`;
   - `deficit = max(0, end - (rows - MIN_SHELL))`;
   - `top = max(1, cursor_row - deficit)`.
   If `deficit > 0`, reset margins and scroll the screen up by `deficit`
   (`ESC[<n>S`) before painting, so the block lands higher and the shell keeps
   its minimum.
7. **Paint and pin.** Paint the block once with absolute addressing (clear each
   row, draw the clipped line), set the scroll region to
   `[top + height; rows]` (`ESC[<top+height>;<rows>r`), move the cursor to
   `ESC[<top+height>;1H`, and drop the terminal guard (raw mode off, cursor
   shown). On any error from here on, reset the margins before returning.
8. **Hand over.** Write the unique info file, spawn the detached painter with
   the block geometry, register it, and exit. The shell prints its prompt on
   the region's first row — directly under the block.

`MIN_SHELL` is 6 rows.

### Painter

The existing painter gains a mode:

- **bottom** (today): rows `rows - strip + 1 ..= rows`, region `1..rows-strip`.
- **pinned**: rows `top ..= top + height - 1`, region `top + height ..= rows`.

Both save/restore the cursor around each paint, re-assert the region every
frame (so a program that resets margins is corrected on the next frame), and
never address a row outside their block. The pinned painter composes art +
info per frame with the same width rule as the parent, left-aligned.

Teardown differs: the bottom mode clears its strip and restores full margins;
the pinned mode only restores full margins and leaves the final frame. Nothing
is cleared, so the frame stays as history and the normal screen scrolls
resume.

The painter keeps today's pause-when-another-process-group-is-foreground
behaviour, so `vim`, `less`, and friends get a stable screen; it re-asserts the
region when it resumes.

### Loop default

`--loop` defaults to `0` (infinite) in pinned mode, matching the bottom strip
and `--full`. `--loop N` runs N passes and unpins, leaving the final frame.
Stills are unchanged: one frame, printed once.

### Stopping

- `asciifetch --stop` SIGTERMs the painter, which restores margins and leaves
  the frame.
- Starting a new run stops this tty's previous painter first and waits for it
  to exit before reading the cursor or painting (step 2 above).
- `--clear-cache` stops painters before deleting frames, as today.
- Terminal resize ends the animation and restores margins.
- A painter killed with `SIGKILL` leaves the region set; `--stop` (or `reset`)
  repairs it, as with the strip.

## Accepted limitations

- **No scrollback below the block while pinned.** Output that scrolls out of
  the shell region is gone; the block owns those rows until `--stop`.
- **`Ctrl-L` clears the block.** The painter repaints the art on its next
  frame, but the shell's clear may also reset the region; the prompt can jump
  to the top until the next frame or `--stop`.
- **Full-screen programs.** Programs that draw full-screen without the
  alternate screen and reset the margins can collide for a frame; the painter
  re-asserts. The bottom strip documents the same.
- **Tall fetches leave a small shell.** The shell gets
  `rows - block height` rows, at least 6. `--fastfetch-args` and `--no-fetch`
  are the ways to give the shell more room.

## Testing

- Pure geometry: `rows`, cursor row, and block height produce the expected
  `top`, `deficit`, `shell_top`, clipping, and short-screen refusal.
- DSR parsing accepts `ESC[12;1R`, rejects garbage, and the no-answer timeout
  selects the play-once fallback. The reader is unit-tested against a pipe so
  its timeout and restore path are exercised without a real terminal.
- Exact escape bytes for pinned setup, frame, and teardown.
- Registry: a pinned entry round-trips; a legacy entry without a mode reads as
  bottom; teardown of a dead painter branches by mode; the previous-painter
  wait gives up cleanly when a process will not die.
- CLI: `--no-cache` with the pinned default exits 2 with the `--full` hint.
- Pty: the harness answers `ESC[6n` with a canned row (it does not model the
  cursor), so the default path reaches the pin rather than the fallback. The
  tests assert that the region starts below the observed block height plus the
  canned row (not the bottom strip's `ESC[1;...r`), that the prompt comes after
  the block, and that `--strip` still sets the bottom region. `--stop` emits
  `ESC[r`.
- The existing strip tests stay green unchanged.

## What is left to the builder

- Module layout: whether the pinned parent lives beside `strip::run` or the
  module is renamed to reflect two live modes.
- The exact painter argv shape (a mode token plus the block geometry).
- The DSR timeout and read loop details, and whether the query is wrapped in
  its own helper in `term.rs`.
- How the parent tears down the region on every early-error path.
