# Symbol sets: kanji, emoji, custom ramps, and the optional chafa renderer

Date: 2026-12-09
Status: implemented

## Intent

Today the art is drawn with the renderer's default ASCII ramp, its fixed
"complex" ramp, or braille. The user wants to draw with *other glyphs* —
Japanese kanji, emoji, and symbol ramps from other writing systems — in every
mode (still, in-place play-once, `--full`, pinned-by-default, `--strip`), and also wants
the option of a better symbol renderer (chafa) for its geometric sets and
colour.

Examples that must work:

```console
$ asciifetch clip.mp4 --chars kanji          # pinned/looping art in kanji
$ asciifetch photo.png --chars emoji         # emoji ramp, still
$ asciifetch clip.mp4 -m " .:;+=xX$&"        # any literal ramp
$ asciifetch clip.mp4 --chars mykanji        # ramp defined in the config file
$ asciifetch clip.mp4 --symbols block        # chafa, block glyphs
$ asciifetch clip.mp4 --renderer chafa --symbols wide --grayscale
```

`mykanji` comes from `~/.config/asciifetch/config.json`, where a user can save
a ramp made of glyphs their own downloaded font actually contains:

```json
{ "chars": { "mykanji": "　丶小木森" } }
```

## Goals

- A named `--chars` flag with a small, curated preset table, plus the existing
  `-m/--map` accepting **any** Unicode ramp (single- or double-cell).
- User-defined named ramps in a small JSON config, so glyphs from a font the
  user installed themselves can be saved and reused without retyping the ramp.
- Any ramp containing a non-ASCII glyph renders through a proxy ramp and is
  substituted back, because the renderer's bug breaks every multi-byte glyph;
  pure-ASCII ramps keep today's direct path byte-for-byte.
- Correct geometry for double-cell glyphs: the art fits the same terminal
  columns and keeps its aspect; no wrapping, no ragged lines.
- Presets/ramps work in the render cache and in every playback mode.
- An **optional** `chafa` renderer for its symbol classes (block, braille, wide,
  half, wedge, …) and colour, selected per run.
- Defaults unchanged: no flag, no behaviour change.
- No new Rust crates. A `cargo install` or release binary still works with the
  current prerequisites; chafa is opt-in and never required by the default path.

## Non-goals / anti-goals

- Not sixel/kitty/iterm pixel graphics: chafa runs in symbols mode only.
- Not a chafa animation loop: we still render one frame per PNG and reuse the
  existing painter/compositor.
- Not a font selector. asciifetch writes codepoints; the terminal's font stack
  draws them. There is no `--font`/`--font-file` and no glyph rasterisation —
  users who want a downloaded font configure their terminal and fontconfig,
  and the README shows how. The config file only stores glyph ramps, never
  font paths.
- Not colourised kanji: wide-ramp conversion stays monochrome. Emoji are drawn
  by the terminal's emoji font and may be colour or monochrome, depending on
  the font and terminal; we do not post-process them. Colour on wide ramps
  would need a second pipeline.
- Not right-to-left or combining-mark scripts (Arabic, Hebrew, Devanagari):
  cell widths and glyph joining make them unsuitable for a density ramp.
- Anti-goal: silently changing the art when a user picks a flag. Every
  renderer/symbol choice is explicit or an error.

## Constraints

- The installed frame renderer, `ascii-image-converter` 1.13.1, is the only
  way frames are produced today; it must keep working.
- `unicode-width` 0.2.3 already measures display cells for clipping
  (`ansi::visible_width`, `ansi::clip_visible`), so double-width glyphs are
  already understood downstream.
- The pinned/strip geometry derives block height from the rendered lines, so
  a renderer may emit fewer rows than the cap but never more.
- `cargo install`, the release binary, and a future AUR package must not gain a
  hard dependency.

## What I found (recon evidence)

### 1. The renderer cannot take multi-byte ramps

`ascii-image-converter --map` turns the ramp into a Go `map[int]string` with
`for index, char := range customMap`, where `index` is a **byte offset**, but
looks characters up by `0..len(map)-1` (a rune count). With any multi-byte
glyph the keys are `0,3,6,…` while the lookups are `0,1,2,…`, so most buckets
return `""`.

Observed on `example.mp4` (2560×1080 frame):

| ramp | requested | rune counts per line |
|---|---|---|
| ASCII ` .:-=+*#%@` | `-W 40` | 40 everywhere |
| kanji `　丶小木森` | `-W 40` | 16 and 20 mixed, blank patches |

A white test image with a kanji ramp rendered empty lines. This is **not**
something a `--chars` flag can paper over by forwarding the ramp, and it is
not specific to *wide* glyphs: **any** multi-byte glyph triggers it. The
one-cell `blocks` (`░`) and `kana` (`ｦ`) ramps and Greek/Cyrillic literals are
just as broken as kanji, so the proxy path must trigger on "contains a
non-ASCII glyph", not on "is two cells wide".

### 2. Wide glyphs double the column width

Each kanji/emoji occupies two terminal cells. `-W 40` emits 40 runes = 80
columns and the same 8 rows as the 40-column ASCII render, so the art is twice
as wide as requested. To keep the aspect, the renderer must be asked for half
the runes and the **same row count**: `-d 20,8` for a 40-column, 8-row target.
`-d` fills exactly, so our row formula is what preserves the shape.

Wide ramps must therefore be uniformly wide (or all narrow). A mixed ramp is
ragged by construction.

### 3. chafa is a good optional backend

chafa 1.18.3 is installed here. Verified:

- `--symbols` classes (`block`, `braille`, `ascii`, `wide`, …) render correct
  display widths for wide glyphs (`wide` produced 20-cell lines).
- `-c none` gives plain text; `-c full --fg-only` gives foreground SGR only.
- `--polite on` removes the `ESC[?25l`/`ESC[?25h` cursor hide/show that would
  otherwise be replayed by the painter; `-O 0`, `--probe off` make output
  deterministic and avoid terminal queries.
- chafa's `--symbols` accepts classes, not an arbitrary ramp string, so it
  cannot replace the converter for `--chars kanji|emoji|<literal>`.

## Approaches

**A. Proxy + substitution through the converter (chosen).** Normalize the
requested ramp; for any ramp that contains a non-ASCII glyph — wide or not —
render with a same-length single-width ASCII proxy ramp, then replace each
proxy character with the target glyph before the frame is written. A one-cell
ramp keeps today's width/height arguments; a two-cell ramp asks for half the
runes and the same rows. This fixes the renderer's byte-index bug without
touching it, needs no dependency, and reuses the cache and all playback modes.
Pure-ASCII ramps keep today's direct path byte-for-byte.

**C. Optional chafa renderer (chosen).** A second frame renderer, invoked per
PNG exactly like the converter, exposing chafa's symbol classes and colour and
auto-detected only when asked for. Ships as an optional prerequisite; the
default path and the Unicode ramp path keep using the converter.

**B. Single-cell sets only (rejected).** Blocks/Greek/Runic ramps would be
cheap, but kanji and emoji are the explicit request.

**C alternatives.** Writing a native pixel-to-ramp renderer (decode via ffmpeg
rawvideo) would remove the converter dependency for Unicode ramps and give full
control, but it is a much larger, riskier build and duplicates chafa's tuning;
chafa is the cheaper, better-tested option and stays optional. Using another
CLI (img2txt, jp2a) was rejected: weaker symbol handling, another dependency,
no advantage.

## Design

### CLI surface

```
--chars <SET>        named glyph ramp: ascii | blocks | kana | kanji | emoji
-m, --map <STR>      literal glyph ramp (now Unicode-aware; conflicts --chars)
--renderer <R>       auto | converter | chafa        (default auto)
--symbols <EXPR>    chafa symbol expression; implies the chafa renderer
```

Rules:

- `auto`: chafa when `--symbols` is present, otherwise the converter.
- `--chars` resolves in order: a built-in preset, then a `chars` entry from the
  config file. An unknown name is exit 2, with a message listing the built-in
  presets, the config-defined names, and the config path.
- A config entry may **not** redefine a built-in preset name (exit 2); built-ins
  are stable, and a silent redefinition would surprise scripts and cached
  output.
- `--symbols` is passed to chafa **verbatim**: single classes (`block`), and
  its composite/subset expressions (`all-wide`, `block+space`, `-braille`)
  work. We do not keep a version-coupled class list; an expression chafa
  rejects is exit 1 with chafa's own message.
- `--symbols` conflicts with `--chars`/`-m` and with `--renderer converter`
  (exit 2 with a hint).
- `--renderer chafa` conflicts with `--chars`/`-m`: chafa has no custom ramp.
  Error message points at `--symbols`, and at dropping `--renderer chafa` for
  kanji/emoji/literal ramps.
- `--braille` with chafa selects `--symbols braille` (and conflicts with an
  explicit `--symbols`); it keeps today's meaning with the converter.
- `--grayscale` with chafa means `-c none` (monochrome symbols).
- Colour is the default for chafa (`-c full --fg-only`); `--color` is
  redundant but accepted.
- `--chars` conflicts with `--braille`: the ramp already chooses the glyphs.
  The legacy `-m/--map` + `--braille` pair keeps today's precedence (braille
  wins, map ignored); changing it would break existing invocations.

### Presets

| name | ramp (dark → light) | cells |
|---|---|---|
| `ascii` | ` .:-=+*#%@` | 1 |
| `blocks` | ` ░▒▓█` | 1 |
| `kana` | ` ｦｱｲｳｴｵ` (halfwidth katakana) | 1 |
| `kanji` | `　丶小木森` | 2 |
| `emoji` | `🌑🌘🌗🌖🌕` | 2 |

Literal ramps cover every other script; the README shows examples (Greek,
Cyrillic, Runic, custom punctuation). The first glyph is the darkest (used for
dark pixels), the last the lightest — the same order the renderer documents.

### User-defined ramps (config file)

Path: `$XDG_CONFIG_HOME/asciifetch/config.json`, else
`$HOME/.config/asciifetch/config.json`. Missing file: no user ramps, no error.
Only named ramps live here; nothing else is configurable (flags stay flags).

```json
{
  "chars": {
    "mykanji": "　丶小木森",
    "dense":   " .:-=+*#%@"
  }
}
```

- Schema: an object with an optional `chars` object mapping *name* to *ramp
  string*. Unknown top-level keys are ignored for forward compatibility; a
  `chars` value that is not a string, or a name that is empty, is exit 2.
- Every ramp in the file is validated when the file is loaded, not only the one
  selected, so a typo is reported the first time asciifetch runs. The error
  names the offending key and the file path.
- `serde_json` is already a dependency (the cache manifest uses it), so no new
  crate.
- The selected ramp string flows into the existing `map` fingerprint, so
  config ramps cache exactly like literals and switching ramps re-renders.
- Reading happens once, early in `run`, before the terminal is entered, so a
  bad config exits 2 cleanly (no half-drawn screen).

### Ramp normalization and validation (before the terminal is entered)

- 2..=70 glyphs; each glyph must measure 1 or 2 cells (`unicode-width`).
- All 1 cell → **narrow**.
- All 2 cells → **wide**.
- Mixed: if every 1-cell glyph is an ASCII space, replace it with U+3000
  (ideographic space) and treat the ramp as wide; otherwise reject with
  "mixes single- and double-width characters".
- Zero-width or >2-cell glyphs, fewer than 2 glyphs, more than 70 glyphs →
  exit 2 with a specific message (and, for a config ramp, the key and file).
- `--chars` names (built-in or config) and `-m` literals are resolved to one
  ramp string here, so the rest of the code sees only one `map` value.
- This resolution runs once in `run`, before `probe`/`Terminal::enter`, and the
  resolved ramp is threaded into the render options; every playback mode
  (stills, in-place, `--full`, pinned-by-default, `--strip`) sees the same value.

### Converter path

**Pure-ASCII ramps** (every glyph is one byte): exactly today's `-W`/`-H`/`-d`
args and `-m`; no post-processing — byte-identical.

**Any ramp with a non-ASCII glyph** — one-cell (`░`, `ｦ`, `α`) or two-cell
(kanji, emoji) — goes through the proxy, because the renderer's byte/rune bug
breaks every multi-byte glyph:

- `n = number of glyphs`; proxy = the first `n` characters of a fixed pool of
  distinct printable ASCII characters (the pool is only an identity carrier;
  its visual density is irrelevant because it is replaced). The pool must
  exclude space, tab and newline so that any padding the renderer emits is
  never mistaken for a ramp glyph; substitution maps only runes found in the
  proxy, and a proxy rune that is present in the art is always a ramp glyph.
- One-cell ramp: keep today's geometry (`-W cols`, `-H cap`, or `-d cols,rows`)
  and pass `-m <proxy>`. Substitution restores one-cell glyphs at the same rune
  count, so the display width is still `cols`.
- Two-cell ramp: the same substitution, but the geometry asks for half the
  runes and the rows that preserve the aspect. With `src_w × src_h` the probed
  media size:
  - explicit rows `r`: `-d {max(1, cols/2)},{r}`;
  - height cap `cap` (height binds): `-d {max(1, cap*src_w/src_h)},{cap}`;
  - width mode: `-d {max(1, cols/2)},{max(1, cols*src_h/(2*src_w))}`.
  Display width is `2 * (cols/2) ≤ cols`; the odd-column case is one cell
  narrower and is padded by the compositor. The row formula is the same natural
  height already used by `geometry::fit`, so the art keeps the ASCII art's
  proportions (one row of difference at most, clipped by the block cap).
- Pass `-m <proxy>` (still no `-C`/`-g`/`-b`: the map wins, as today).
- After the converter succeeds, substitute each proxy glyph with the glyph at
  the same index in the target ramp; copy every other byte (newlines, any
  padding) unchanged. The ramp path emits plain text, so a byte-wise map is
  exact and cheap.

### chafa path

One chafa process per PNG, in the same `par_iter` as the converter:

```
chafa <png> -f symbols -O 0 --probe off --animate off --relative off
      --polite on --margin-bottom 0 --margin-right 0
      --size {w}x{h} --view-size {w}x{h}
      [--stretch]              # only when an exact row count is requested
      [--symbols {class}]      # omitted = chafa default (all)
      [-c full --fg-only | -c none]
```

- `w = cols`; `h = rows` when explicit (with `--stretch`, matching the
  converter's `-d`), else `height_cap.unwrap_or(max_rows)`.
- `max_rows` is the row budget the caller knows: terminal rows for stills and
  `--full`, the block height for pinned/`--strip`.
- `-c none` for `--grayscale` or `--braille`; otherwise `-c full --fg-only`.
  Colour SGR is already handled by clipping/compositing.
- Missing chafa in a chafa-requested run: exit 1, message names the fix
  (install chafa, or drop `--symbols`/`--renderer chafa`).
- chafa may emit fewer rows than requested (aspect); the pinned block already
  uses `max(art rows, info rows)`, and the compositor pads, so nothing breaks.

### Renderer selection and plumbing

- A `chars` module owns the preset table, config loading, name resolution and
  ramp validation. `run` calls it once, before the terminal is entered, and
  threads the resolved `Option<Ramp>` to the render call sites.
- `RenderOptions` gains the probed source size `(src_w, src_h)`, the row budget
  `max_rows`, and a `Renderer` value (`Converter` / `Chafa { symbols, colour }`).
- `frames::render_options` takes the resolved ramp, decides narrow/wide, and
  fills the new fields. Callers pass `media` and the row budget (they all have
  both).
- `render_into` calls the selected renderer's argv builder and, for non-ASCII
  ramps, applies the substitution before `fs::write`.
- The pure-ASCII and no-map paths stay byte-identical to today.
- Config loading uses `serde_json` (already a dependency) and `XDG_CONFIG_HOME`
  / `$HOME` resolution; no new crate.

### Cache, manifest, tool discovery

- Fingerprint bumps to `asciifetch-render-v2` (v1 could contain broken
  multi-byte frames; pure-ASCII frames are unchanged but may re-render once).
- The fingerprint gains `renderer=chafa;symbols=…;colour=full|none;size={w}x{h}`
  when chafa is used. The resolved size must be in the key: chafa's output
  depends on the height budget (`max_rows` / block height / terminal rows)
  whenever height binds, so a shorter terminal must not replay taller frames.
  The existing `map=…` already distinguishes ramps.
- `frames::prepare` becomes renderer-aware: the cache key includes the active
  renderer's version (converter **or** chafa) plus ffmpeg's. A chafa-only run
  no longer executes `ascii-image-converter`, so it does not need it installed.
- The manifest keeps its layout; its `converter` field stores the active
  renderer's version line. No schema bump (the fingerprint bump handles old
  entries).

### Errors and exit codes

| situation | exit |
|---|---|
| unknown `--chars` name, invalid/mixed ramp, flag conflicts | 2 |
| malformed/unreadable config, invalid ramp in config, config redefines a built-in | 2 (message names key and path) |
| `--symbols`/`--renderer chafa` but chafa missing | 1 (install hint) |
| chafa rejects a `--symbols` expression | 1 with chafa's message |
| renderer process fails (existing behaviour) | 1 with its stderr |
| everything else | unchanged |

### Modes and existing flags

- One renderer per run: stills, in-place, `--full`, pinned, `--strip` all use
  the same frames; `--no-cache` keeps its current restrictions.
- `--no-fetch`, `--fastfetch-args`, `--backend`, `--info-interval` are
  untouched; `--backend` remains playback-only and is independent of
  `--renderer`.
- Wide glyphs are measured with `unicode-width`, so info composition, clipping
  and the pinned block already account for them.

## Testing

Unit:

- preset table and `--chars` resolution (built-in, config name, unknown);
  ramp validation (too few, too many, zero-width, >2-cell, mixed with/without
  an ASCII space).
- config: `XDG_CONFIG_HOME` override; missing file = empty; malformed JSON;
  non-string ramp value; empty name; redefining a built-in; validation of an
  unselected entry; unknown top-level key ignored; error messages name the key
  and path.
- width classification, proxy generation (distinct, same length), substitution
  (every glyph, newlines and padding preserved, no proxy glyph left).
- converter args: pure-ASCII ramps unchanged; one-cell non-ASCII ramps keep the
  same `-W`/`-H`/`-d` geometry with the proxy; two-cell ramps use the halved
  `-d` math for width/cap/explicit rows.
- chafa args: explicit size, `--stretch` only for exact rows, symbol
  expression, colour vs `-c none`, `--probe off`/`-O 0`/`--polite on`.
- fingerprints differ across renderer, ramp, symbol expression, colour mode,
  and chafa size.

Integration (pty, and a real tmux check):

- `--chars kanji` / `--chars emoji` still/in-place: every frame line's visible
  width fits the target, glyphs come from the ramp, no proxy glyph remains, no
  wrap.
- Pinned mode and `--strip` start with a wide ramp and `asciifetch --stop` releases
  them; `--full` renders wide art beside info.
- chafa end-to-end gated on `which chafa` (skip otherwise); a PATH without
  chafa exercises the exit-1 hint.
- conflicts (`--chars` + `--symbols`, `--chars` + `-m`, `--renderer converter`
  + `--symbols`) exit 2.
- a config-defined ramp renders end-to-end; an unknown `--chars` name lists it;
  a config that redefines `kanji` exits 2 before drawing.
- Existing suite (unit, CLI, pty) and `cargo fmt`/`clippy` stay green.

## Docs and packaging

- README: the new flags, preset table, literal-ramp examples, chafa as an
  optional renderer with install hints and the fact that it replaces the
  converter for its runs; limitations (monochrome wide ramps, emoji assumed
  two cells, terminal font must contain the glyphs).
- README "Fonts" section: asciifetch writes codepoints, the terminal draws
  them. How to install a downloaded font (`~/.local/share/fonts`,
  `fc-cache -f -v`) and how to put it in each common terminal's font stack
  (kitty `font_family` + fallback, wezterm `font = { family = [...] }`,
  alacritty `family`, foot `font=`, GNOME Terminal profile font), with the note
  that terminals differ in fallback and emoji colour. A per-preset font
  requirement table (`ascii`/`blocks`: any monospace; `kana`: CJK/halfwidth
  forms; `kanji`: CJK font; `emoji`: emoji font, colour not guaranteed) with
  distro install hints.
- README "Custom symbol ramps" section: the `config.json` schema, a worked
  `mykanji` example, the built-in-name rule, and that a ramp's glyphs must
  exist in the terminal's font (link back to Fonts).
- Copy-ready `fc-match` commands so a user can check coverage themselves
  (documented commands, not a runtime check).
- New spec linked from the existing docs.
- AUR PKGBUILD (author task): chafa in `optdepends`, not `depends`.

## Risks

- **Emoji width varies by terminal** (some render at three cells or with ZWJ
  sequences). Presets use single-codepoint, Emoji_Presentation glyphs measured
  at two cells; the README warns and points at kanji/blocks if a terminal
  wraps them.
- **Fonts are the terminal's job**: asciifetch bundles and downloads nothing; it
  writes codepoints and the terminal draws them from its font stack. `ascii`
  and `blocks` are in virtually every monospace font; `kana` and `kanji` need a
  CJK font (`Noto Sans CJK`, `Source Han`, `IPAGothic`, …); `emoji` needs an
  emoji font (`Noto Color Emoji`, `Adwaita`, `Twemoji`, …) and may render
  colour or monochrome depending on which one fontconfig/terminal picks.
  Without coverage the glyphs are tofu or blank — the terminal's font, not the
  renderer. The README names the requirement per preset and gives install
  hints; there is no reliable cross-platform way to detect missing glyphs from
  the CLI, so this is documented, not enforced.
- **Fallback family**: a missing CJK font may resolve to a proportional or
  serif family. Ideographs still occupy two cells, but the art looks unlike the
  terminal font; the README recommends a CJK-capable monospace font.
- **chafa version drift**: classes/flags are stable, but `--polite on`/`--probe
  off` need a reasonably recent chafa. The README names a minimum and the
  error surfaces chafa's own message.
- **`-d` rounding** can be one row off versus the converter's own aspect
  rounding; the block cap and clipping absorb it.
- **Cache size** for colour chafa frames is larger; the existing LRU cap
  applies.

## Left to the builder

- Module layout and function names for the ramp/substitution and config code.
- Exact proxy pool contents (any 70 distinct printable ASCII characters,
  excluding whitespace).
- Test fixture images/ramps and whether the chafa integration test skips or
  fails when chafa is absent.
- Whether the preset table should grow (Greek/Cyrillic/Runic) once literal
  ramps are documented; the five above are the initial set.
- Whether a config `chars` key may be an empty object and whether the README
  should ship a commented example file to copy.
