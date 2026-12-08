# In-place default: play once, leave the fetch above the prompt

Date: 2026-12-08
Status: implemented, then superseded as the default by
[2026-12-08-pinned-fetch-design.md](2026-12-08-pinned-fetch-design.md); the
playback section below now describes only the fallback used when the terminal
does not answer the cursor-position query.
Supersedes: the "animated inputs default to a live strip" part of
[2026-12-06-asciifetch-strip-design.md](2026-12-06-asciifetch-strip-design.md);
strip mode itself is unchanged and now requires `--strip`.

## Intent

Animated inputs should behave like any other command:

```bash
$ asciifetch clip.mp4
<the animation plays once where the cursor is>
$ _
```

The final frame stays on screen with the captured system info beside it, above
the new prompt, and scrolls into history like `neofetch`/`fastfetch` output.
`--strip` keeps the live strip for people who want an animation running while
they work; `--full` keeps blocking full-screen playback.

## Why

The live strip pins the art below the prompt by construction: it reserves the
bottom rows with a scroll region. That is the right tool for an ambient
animation, but it is surprising as a default — the fetch never appears in the
place a fetch normally does, and typing happens *above* the art rather than
below it. Most runs want a fetch, not screen furniture.

## Behaviour

- Default (`animated`, no flag): play the cached frames once in place, then
  return. Default `--loop` is **1**; `--loop N` plays N passes and `--loop 0`
  stays infinite until a key or `Ctrl-C`. `--fps` paces it as usual.
- Still images are unchanged: one frame + info, printed once.
- `--strip`: today's live strip, unchanged.
- `--full`: today's blocking full-screen playback, unchanged; default `--loop`
  stays infinite.
- `--backend` has no effect on the in-place path. It uses the compat
  compositor (cached art + captured fastfetch info), so the info snapshot is
  taken once at launch and `--info-interval` has no effect. The info takes its
  natural width, the art keeps at least 20 cells, every line is clipped to the
  terminal so it cannot wrap, and a column narrower than 8 cells is dropped.
- `--no-fetch` draws the art alone.
- A missing or failing fastfetch refuses the run with exit 1 and a `--no-fetch`
  hint, before any frame is painted.

## Painting

The renderer never homes or clears the screen. It tracks `drawn`, the number of
lines in the previous frame, and:

1. If `drawn > 0`, move up `drawn - 1` rows (`ESC[<n>A`), carriage-return, and
   clear from the cursor to the end of the screen (`ESC[J`). The last line is
   written **without** a trailing newline, so the cursor rests on the frame's
   last row; this keeps the move-up arithmetic valid even when writing the
   frame scrolled the terminal.
2. Write the composed art+info lines, separating them with `\r\n`.
3. When playback ends (single pass, finite loops, key, or `Ctrl-C`), write one
   `\r\n` so the prompt starts on a fresh row below the block.

The block can be taller than the screen; like any command's output, the excess
scrolls away. Keys are read in raw mode and stop playback, matching `--full`;
`--no-key-exit` leaves only `Ctrl-C`.

## Testing

- `tests/pty.rs` drives the binary on a real pty and asserts:
  - the default sets no scroll region, emits cursor-up repaints, and shows info;
  - the fetch bytes appear before the next command's output;
  - `--strip` still reserves the region;
  - a broken fastfetch refuses with the hint.
- Existing strip tests invoke `--strip` explicitly; strip behaviour is pinned
  unchanged.

## Alternatives considered

1. **Keep the strip as the default and add an info line above the prompt.**
   Rejected: the user's complaint is the strip below the prompt, not the info
   placement, and the strip would still own the bottom rows.
2. **Default to `--full` with `--loop 1`.** Rejected: it clears the screen,
   takes the alternate buffer, and blocks the terminal while drawing.
3. **Print only the final frame (no animation).** Rejected: the point of
   `asciifetch` is to play the media; playing once in place is still a command.
