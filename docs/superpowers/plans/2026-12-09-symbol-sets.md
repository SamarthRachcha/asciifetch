# Symbol Sets Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Draw the fetch with kanji, emoji, other Unicode ramps, or chafa's symbol classes, in every playback mode, without changing any default behaviour.

**Architecture:** A new `chars` module owns ramp parsing, a curated preset table, user config, and a proxy/substitution scheme that works around `ascii-image-converter`'s byte-indexed `--map` bug. Unicode ramps render through a same-length ASCII proxy and are substituted back; wide ramps ask the converter for half the runes so the art keeps its columns and aspect. An optional `chafa` renderer is selected by `--renderer`/`--symbols` and never required by the default path.

**Tech Stack:** Rust 2024, clap 4, serde/serde_json (already present), unicode-width (already present), ffmpeg + ascii-image-converter, optional chafa.

**Spec:** `docs/superpowers/specs/2026-12-09-symbol-sets-design.md`

## Global Constraints

- No new Rust crates. `serde`, `serde_json`, `tempfile`, and `unicode-width` are already dependencies.
- Every task ends green: `cargo fmt --check`, full `cargo test`, and `cargo clippy --all-targets -- -D warnings`.
- No flags → byte-identical frames and unchanged playback behaviour.
- Pure-ASCII ramps keep today's converter arguments and output byte-for-byte.
- Exit 2: usage, ramp/config, and flag-conflict errors. Exit 1: tool and render failures.
- chafa is opt-in; a default run must work with chafa absent.
- asciifetch never selects, downloads, or embeds fonts; the config stores glyphs only.
- Existing `-m/--map` + `--braille` precedence (braille wins) is preserved for compatibility.
- Unix-only build, matching the existing code.
- All validation and config reading happens in `main::run` before `probe`/`Terminal::enter`, so a bad flag or config never paints half a screen.

## Review Focus

1. **Control characters in a ramp** (e.g. `-m $'a\nb'`) — a clean rejection, never a raw newline or escape written into a frame. Test: `ramp_rejects_control_characters` (Task 1).
2. **Mixed-width ramps with an ASCII space** (`" 漢"`) — should become uniformly wide via U+3000; `" @漢"` (non-space narrow glyph) must be rejected with a clear message. Tests: `mixed_ramp_promotes_spaces_to_the_wide_blank`, `mixed_ramp_with_narrow_non_space_is_rejected` (Task 1).
3. **Legacy `-m` + `-b`** — existing invocations must keep braille precedence and must not substitute a proxy. Test: `braille_still_wins_over_a_map` (Task 2).
4. **Unreadable config / no HOME** — missing config is normal; an unreadable or malformed one exits 2 naming the path; neither may panic. Tests: `config_missing_file_is_empty` (Task 1) and `an_invalid_config_is_a_usage_error` (Task 2).
5. **chafa requested but absent** — exit 1 with an install hint *before any frame is read or painted*, even when a chafa cache entry exists; never replay stale frames. Test: `a_chafa_request_without_chafa_exits_one_with_a_hint` (Task 3).

---

### Task 1: Ramp and config model

**Files:**
- Create: `src/chars.rs`
- Modify: `src/main.rs` (add `mod chars;`)

**Interfaces:**
- Consumes: `unicode_width::UnicodeWidthChar`, `serde::Deserialize`, `serde_json` (all already dependencies).
- Produces:
  - `pub const PRESETS: &[(&str, &str)]`
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct Ramp { pub glyphs: String, pub cells: u8 }`
  - `Ramp::parse(&str) -> Result<Ramp, String>`
  - `Ramp::is_ascii(&self) -> bool`, `Ramp::proxy(&self) -> String`, `Ramp::substitute(&self, &[u8]) -> Vec<u8>`
  - `pub struct Config { chars: BTreeMap<String, String>, path: Option<PathBuf> }`
  - `Config::path() -> Option<PathBuf>`, `Config::path_from(xdg: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf>`
  - `Config::load() -> Result<Config, String>`, `Config::load_from(&Path) -> Result<Config, String>`
  - `Config::names(&self) -> Vec<&str>`
  - `pub fn resolve(map: Option<&str>, chars: Option<&str>, config: &Config) -> Result<Option<Ramp>, String>`

- [ ] **Step 1: Write the failing unit tests in `src/chars.rs`**

Add a `#[cfg(test)] mod tests` with these tests. Use `tempfile::tempdir()` (already a dependency). The file does not compile yet; that is the red state.

```rust
#[test]
fn presets_are_valid_and_distinct() {
    // every PRESETS ramp parses; names are unique; `ascii` is narrow.
}

#[test]
fn blocks_kana_are_narrow_multibyte_and_kanji_emoji_are_wide() {
    // blocks/kana: cells == 1, !is_ascii();
    // kanji/emoji: cells == 2, !is_ascii();
    // ascii: cells == 1, is_ascii().
}

#[test]
fn mixed_ramp_promotes_spaces_to_the_wide_blank() {
    let r = Ramp::parse(" 漢").unwrap();
    assert_eq!(r.glyphs, "　漢");
    assert_eq!(r.cells, 2);
}

#[test]
fn mixed_ramp_with_narrow_non_space_is_rejected() {
    // Ramp::parse(" @漢") is Err and the message says "single- and double-width".
}

#[test]
fn ramp_rejects_bad_lengths_and_widths() {
    // "" and "a" -> too few; 71 glyphs -> too many;
    // "\u{200b}a" -> zero-width; a three-cell glyph -> rejected.
}

#[test]
fn ramp_rejects_control_characters() {
    // "a\nb", "a\tb", and "a\u{1b}b" are Err and name "control".
}

#[test]
fn proxy_is_ascii_distinct_whitespace_free_and_ramp_length() {
    // for each preset and a 70-glyph literal: proxy().chars().count() == glyphs.chars().count();
    // all chars are ASCII, unique, and none is whitespace.
}

#[test]
fn substitute_replaces_only_proxy_runes_and_keeps_newlines() {
    let r = Ramp::parse("漢木").unwrap();
    let p: Vec<char> = r.proxy().chars().collect();
    let input = format!("{}x{}\n", p[0], p[1]);
    assert_eq!(
        String::from_utf8(r.substitute(input.as_bytes())).unwrap(),
        "漢x木\n"
    );
}

#[test]
fn config_missing_file_is_empty() {
    // load_from(tempdir/nope.json) is Ok, names() is empty, path() is Some(nope.json).
}

#[test]
fn config_loads_and_lists_named_ramps() {
    // {"chars":{"mykanji":"　丶小木森","dense":" .:-=+*#%@"}} -> names() == ["dense","mykanji"].
}

#[test]
fn config_rejects_builtin_names_empty_names_and_invalid_ramps() {
    // "kanji" as a user name, "" as a name, and a 1-glyph ramp each Err;
    // the message contains the key (e.g. "chars.mykanji") and the file path.
    // A bad entry that is never selected must still fail at load.
}

#[test]
fn config_rejects_malformed_json_and_non_string_values() {
    // b"{ not json" and {"chars":{"x": 3}} are Err naming the path.
}

#[test]
fn config_ignores_unknown_top_level_keys() {
    // {"version":1,"chars":{"x":" .#"}} loads with names() == ["x"].
}

#[test]
fn config_path_prefers_xdg_and_falls_back_to_home() {
    // path_from(Some("/xdg"), Some("/home")) == /xdg/asciifetch/config.json;
    // path_from(None, Some("/home")) == /home/.config/asciifetch/config.json;
    // path_from(None, None) == None; empty XDG is ignored.
}

#[test]
fn resolve_prefers_literal_then_builtin_then_config() {
    // map " .#" wins over chars; chars "kanji" resolves the preset;
    // chars "mykanji" resolves the config entry (cache the Config in a temp file).
}

#[test]
fn resolve_unknown_name_lists_builtins_and_config_names() {
    // Err message contains each preset name in PRESETS order, "mykanji",
    // and the config path.
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test --lib chars 2>&1 | head -40`
Expected: compile errors for the missing `Ramp`/`Config`/`resolve` items (red).

- [ ] **Step 3: Implement the preset table and `Ramp`**

In `src/chars.rs`, in this order:

1. `PRESETS` exactly:

```rust
pub const PRESETS: &[(&str, &str)] = &[
    ("ascii", " .:-=+*#%@"),
    ("blocks", " ░▒▓█"),
    ("kana", " ｦｱｲｳｴｵ"),
    ("kanji", "　丶小木森"),
    ("emoji", "🌑🌘🌗🌖🌕"),
];
```

2. `const PROXY_POOL: &str` = all printable ASCII except space, i.e. `U+0021..=U+007E` in order (94 characters: `!` … `~`, including `"`, `'`, `\` and backtick; Rust-escape only `"` and `\`).

3. `Ramp { glyphs, cells }` with `parse`:
   - reject fewer than 2 or more than 70 runes;
   - reject `char::is_control()` glyphs (message contains "control character");
   - measure each glyph with `UnicodeWidthChar::width(c).unwrap_or(0)`;
   - reject width 0 ("zero-width") or > 2 ("wider than two cells");
   - if all widths are 1 → `cells = 1`;
   - if all widths are 2 → `cells = 2`;
   - if mixed and every width-1 glyph is `' '` → replace each `' '` with `'\u{3000}'`, re-check, return `cells = 2`;
   - otherwise `Err("ramp mixes single- and double-width characters: …")`.

4. `is_ascii()` = `glyphs.is_ascii()`. `proxy()` = `PROXY_POOL.chars().take(glyphs.chars().count()).collect()`.

5. `substitute(bytes)`:
   - build `let mut table: [Option<char>; 256] = [None; 256];` from `proxy().bytes().zip(glyphs.chars())`, storing `Some(glyph)` at `table[byte as usize]`;
   - allocate `Vec::with_capacity(bytes.len())` and iterate input bytes: when `table[byte as usize]` is `Some(glyph)`, encode it into a `[u8; 4]` with `glyph.encode_utf8` and extend the output; otherwise push the byte unchanged;
   - return the `Vec<u8>`.
   - Comment that this is exact because proxy characters are ASCII and the converter's `-m` output is plain UTF-8 text, so every non-proxy byte is copied verbatim.

- [ ] **Step 4: Implement `Config` and `resolve`**

- `Config` holds `chars: BTreeMap<String, String>` and `path: Option<PathBuf>`.
- `path_from(xdg, home)` ignores empty values; XDG wins; otherwise `$HOME/.config/asciifetch/config.json`; `None` when neither yields a path.
- `load()` = `match path_from(env XDG, env HOME) { None => Ok(empty with path: None), Some(p) => load_from(&p) }`.
- `load_from(path)`:
  - set `path: Some(path.to_path_buf())` **always**, so error text and unknown-name text can name it even when the file is missing;
  - `NotFound` → `Ok` with empty `chars` (no error);
  - other read errors → `Err(format!("failed to read {}: {err}", path.display()))`;
  - serde parse errors → `Err(format!("invalid config {}: {err}", path.display()))`;
  - for each entry in the `chars` map: reject an empty name; reject a name that matches a built-in preset; parse the ramp and map the error to `format!("{}: chars.{name}: {err}", path.display())`.
  - Derive `Deserialize` on a private `File { #[serde(default)] chars: BTreeMap<String, String> }`; unknown top-level keys are ignored by default.
- `resolve(map, chars, config)`:
  - `map` present → `Ramp::parse(map)`;
  - `chars` present → `PRESETS` lookup first, then `config.chars`, else `Err` listing every built-in name **in PRESETS order**, the config names, and `config.path` when known, e.g. `unknown --chars "nope": built-ins are ascii, blocks, kana, kanji, emoji; config has mykanji (/path/config.json)`;
  - otherwise `Ok(None)`.

- [ ] **Step 5: Keep the module compiling while it is unwired**

Add `#![allow(dead_code)]` at the top of `src/chars.rs` with `// TODO(Task 2): remove once the CLI resolves ramps.` Add `mod chars;` to `src/main.rs` (keep the list alphabetical: after `cache`).

- [ ] **Step 6: Run the tests to verify they pass**

Run: `cargo test --lib chars`
Expected: all `chars::tests` pass.

- [ ] **Step 7: Run the gates and commit**

Run: `cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add src/chars.rs src/main.rs
git commit -m "feat: add Unicode ramp and config model"
```

---

### Task 2: Unicode ramps through the converter, in every mode

**Files:**
- Modify: `src/chars.rs` (remove the `allow(dead_code)`)
- Modify: `src/cli.rs`
- Modify: `src/main.rs`
- Modify: `src/frames.rs`
- Modify: `src/render.rs`
- Modify: `src/strip/mod.rs`
- Modify: `src/strip/pin.rs`
- Modify: `tests/cli.rs`
- Modify: `tests/pty.rs`
- Modify: `README.md`

**Interfaces:**
- Consumes: `chars::{Config, Ramp, resolve}` from Task 1.
- Produces:
  - `cli::Args.chars: Option<String>` (conflicts with `map` and `braille`; Task 3 adds `symbols`)
  - `frames::RenderRequest<'a> { media: &'a MediaInfo, cols: u16, rows: Option<u16>, height_cap: Option<u16>, fps: f32, ramp: Option<&'a Ramp> }`
  - `frames::render_options(args: &cli::Args, req: RenderRequest<'_>) -> RenderOptions`
  - `RenderOptions.map: Option<Ramp>`, `RenderOptions.src_w: u32`, `RenderOptions.src_h: u32`
  - `render::converter_args` handles narrow/wide non-ASCII ramps
  - `RenderOptions::fingerprint()` returns an `asciifetch-render-v2;…` string
  - `strip::run(args, input, media, ramp: Option<&Ramp>)`, `strip::pin::run(args, input, media, ramp: Option<&Ramp>)`, `run_playback(args, media, term, ramp: Option<&Ramp>)`

- [ ] **Step 1: Write the failing tests**

Add or update these tests; run them and confirm they fail for the right reason.

`src/render.rs`:

```rust
#[test]
fn a_narrow_multibyte_ramp_uses_the_proxy_and_keeps_geometry() {
    // opts(40) with map = Ramp::parse(" ░▒▓█"):
    // -W 40 present; -m equals ramp.proxy(); no -C/-g/-b.
}

#[test]
fn a_wide_ramp_halves_the_runes_and_preserves_aspect() {
    // src 2560x1080, cols 40: -d 20,8;
    // cols 41: -d 20,8; height_cap 6: -d 14,6; rows 10: -d 20,10;
    // no -W/-H in every wide case.
}

#[test]
fn a_pure_ascii_ramp_is_byte_identical_to_today() {
    // map Ramp::parse(" .#@"), cols 40: -W 40 and -m " .#@"; no -d.
}

#[test]
fn braille_still_wins_over_a_map() {
    // braille = true + a wide map: -b present; no -m and no -d.
}

#[test]
fn kanji_frames_fit_the_requested_width_and_contain_no_proxy() {
    // ffmpeg-generate a 64x48 PNG; render_into with kanji, cols 20, src 64x48;
    // every line's ansi::visible_width == 20; every non-space char is in the ramp;
    // no char from ramp.proxy() appears in the text.
}

#[test]
fn blocks_frames_keep_one_cell_per_glyph() {
    // same fixture, " ░▒▓█", cols 20: 20 runes per line, visible width 20.
}

#[test]
fn the_fingerprint_is_v2_and_distinguishes_ramp_width_class() {
    // starts with "asciifetch-render-v2;";
    // Ramp::parse(" .#@") and Ramp::parse("　丶小木森") differ.
}
```

Update the existing render tests for the new field types:
- `opts(cols)` gains `src_w: 2560, src_h: 1080`.
- `o.map = Some(" .:-=#@".into())` becomes `o.map = Some(Ramp::parse(" .:-=#@").unwrap())`.
- The golden test's explicit `RenderOptions` gains `src_w: 2560, src_h: 1080`.
- Existing `tool_versions()` tests are **not** changed in this task (Task 3 adds the parameter).

`src/frames.rs`:

```rust
#[test]
fn render_options_carries_the_resolved_ramp_and_source_dims() {
    // args_with(&[]) + RenderRequest { media 64x48, ramp: Some(&kanji), cols 40, … };
    // opts.map == Some(kanji); opts.src_w == 64; opts.src_h == 48;
    // opts.color == false.
}
```

Update `render_options_is_the_single_place_for_mode_precedence` for the new signature; the `-m` case now compares `map.as_ref().map(|r| r.glyphs.as_str()) == Some(" .#")`.

`src/cli.rs`:

```rust
#[test]
fn chars_conflicts_with_map_and_braille() {
    // --chars kanji -m x and --chars kanji -b are Err.
}

#[test]
fn the_legacy_map_flag_still_parses_with_braille() {
    // -m " .#" -b parses; this pair is intentionally not a conflict.
}
```

`tests/cli.rs`:

```rust
#[test]
fn an_unknown_chars_name_is_a_usage_error() {
    // XDG_CONFIG_HOME=temp-empty; run example.mp4 --chars nope;
    // exit 2; stderr contains every preset name.
}

#[test]
fn config_defined_ramps_are_listed_in_the_unknown_name_error() {
    // temp config {"chars":{"mykanji":"　丶小木森"}}; --chars nope;
    // exit 2; stderr contains "mykanji".
}

#[test]
fn an_invalid_config_is_a_usage_error() {
    // temp config b"{ nope"; --chars kanji example.mp4; exit 2; stderr has the path.
}
```

Also make the CLI tests hermetic: `fn bin()` sets `XDG_CONFIG_HOME` to `std::env::temp_dir().join("asciifetch-cli-tests-no-config")` (a path that does not exist, so config loading is silently empty). Config tests override it with their own tempdir via `.env("XDG_CONFIG_HOME", dir)`.

`tests/pty.rs`:

```rust
#[test]
fn a_wide_ramp_starts_a_live_strip() {
    // h.start(&["--fps", "2", "--chars", "kanji"]);
    // the captured bytes contain at least one of "　丶小木森".
}

#[test]
fn a_wide_ramp_pins_and_stop_releases_it() {
    // let run = h.start_pin(&["--fps", "2", "--chars", "kanji"]);
    // assert the run bytes contain at least one kanji glyph;
    // let stop = h.stop();
    // assert contains(&stop, b"\x1b[r") and !h.registry().exists(),
    // matching `stopping_a_pinned_fetch_restores_the_region`.
}
```

In `Harness::with_dsr`, create `let config = root.path().join("config"); std::fs::create_dir_all(&config).unwrap();` and add `.env("XDG_CONFIG_HOME", &config)` beside the existing cache/runtime envs.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test --lib render && cargo test --lib frames && cargo test --lib cli`
Expected: compile errors for `RenderRequest`, `ramp`, and the new flag (red).

- [ ] **Step 3: Add the `--chars` flag**

In `src/cli.rs`:

```rust
/// Named glyph ramp: ascii, blocks, kana, kanji, emoji, or a config name
#[arg(long, value_name = "SET", conflicts_with_all = ["map", "braille"])]
pub chars: Option<String>,
```

Do **not** name `symbols` here until Task 3 adds that argument (clap panics on an unknown conflict id). Do not add a conflict between `map` and `braille`: `-m` + `-b` is legacy-allowed and braille wins. Add `--chars <` to the help test's flag list.

- [ ] **Step 4: Resolve the ramp once in `main::run`**

After `args.input = Some(input.clone());` and before `probe::probe`:

```rust
let config = match chars::Config::load() {
    Ok(config) => config,
    Err(message) => {
        eprintln!("asciifetch: {message}");
        return Ok(2);
    }
};
let ramp = match chars::resolve(args.map.as_deref(), args.chars.as_deref(), &config) {
    Ok(ramp) => ramp,
    Err(message) => {
        eprintln!("asciifetch: {message}");
        return Ok(2);
    }
};
```

Thread `ramp.as_ref()` into `strip::pin::run`, `strip::run`, and `run_playback`. `--stop` already returns before this block.

- [ ] **Step 5: Thread the ramp through the render options**

In `src/frames.rs`:

```rust
pub struct RenderRequest<'a> {
    pub media: &'a MediaInfo,
    pub cols: u16,
    pub rows: Option<u16>,
    pub height_cap: Option<u16>,
    pub fps: f32,
    pub ramp: Option<&'a Ramp>,
}

pub fn render_options(args: &cli::Args, req: RenderRequest<'_>) -> RenderOptions {
    RenderOptions {
        cols: req.cols,
        rows: req.rows,
        height_cap: req.height_cap,
        fps: req.fps,
        color: args.color || (req.ramp.is_none() && !args.grayscale && !args.braille),
        grayscale: args.grayscale,
        braille: args.braille,
        map: req.ramp.cloned(),
        src_w: req.media.width,
        src_h: req.media.height,
    }
}
```

Update the three call sites:
- `src/main.rs` `run_playback`: `RenderRequest { media, cols, rows: args.height, height_cap: None, fps, ramp }`; add the `ramp` parameter to `run_playback` and pass it from `run`.
- `src/strip/mod.rs`: `RenderRequest { media, cols: width, rows: None, height_cap: cap, fps, ramp }`; add the parameter to `run`.
- `src/strip/pin.rs`: `RenderRequest { media, cols: art_width, rows: None, height_cap: cap, fps, ramp }`; add the parameter to `run`.

- [ ] **Step 6: Render non-ASCII ramps through a proxy**

In `src/render.rs`:

1. Change `RenderOptions.map` to `Option<Ramp>` and add `src_w`/`src_h`.
2. Add `fn active_ramp(opts: &RenderOptions) -> Option<&Ramp>` returning `opts.map.as_ref().filter(|_| !opts.braille)`.
3. `converter_args`:
   - if `active_ramp` has `cells == 2`: emit `-d {max(1, cols/2)},{rows}` using the spec's formulas:
     - explicit `rows` → `(max(1, cols/2), rows)`;
     - `height_cap` → `(max(1, cap as u32 * src_w / src_h), cap)`;
     - neither → `(max(1, cols/2), max(1, cols as u32 * src_h / (2 * src_w)))`;
     use `u32`/`u64` arithmetic and clamp to `u16`; **do not** clamp the width to `cols/2` in the cap case (the cap already comes from `geometry::fit`, which guarantees it fits);
   - else use today's `-H`/`-d`/`-W` choice unchanged;
   - then precedence braille > active ramp > grayscale > colour; for an active ramp emit `-m` with `glyphs` when `is_ascii()`, else with `proxy()`.
4. `render_into`: in the existing per-frame closure, after a successful `ascii-image-converter` run, if `active_ramp(opts)` is non-ASCII, `fs::write(&out, ramp.substitute(&output.stdout))`, else keep writing `&output.stdout`.
5. Update the test helper `opts(cols)` and the golden test for the new fields.

- [ ] **Step 7: Update the fingerprint**

Make `fingerprint()` return

```
asciifetch-render-v2;cols=…;rows=…;cap=…;fps=…;color=…;grayscale=…;braille=…;map=<len>:<cells>:<glyphs>
```

with `map=-` when none, and `<len>` = `glyphs.len()` (bytes). Length-prefix the glyph string so separators cannot alias. Keep the existing rule that `color` is forced to 0 when grayscale/braille/map override it.

- [ ] **Step 8: Run the tests to verify they pass**

Run: `cargo test`
Expected: the new unit, CLI, and pty tests pass; the existing golden frame test still matches.

- [ ] **Step 9: Document the feature**

In `README.md`:

- add `--chars` to the flags table with the five preset names;
- add a preset table (name, ramp, cells);
- state that `-m` now accepts any Unicode ramp (2–70 glyphs), that mixed-width ramps are rejected unless the narrow glyphs are spaces, and that control characters are rejected;
- add a **Fonts** section: asciifetch writes codepoints, the terminal draws them; install a downloaded font into `~/.local/share/fonts` and run `fc-cache -f -v`; show font-stack examples for kitty, wezterm, alacritty, foot, and GNOME Terminal; per-preset requirements and `fc-match` check commands; note that emoji colour depends on the chosen font/terminal;
- add a **Custom symbol ramps** section with the `config.json` schema, the `mykanji` example, the built-in-name rule, and the config path;
- add the new spec to the README's design-docs list (`docs/superpowers/specs/2026-12-09-symbol-sets-design.md`).

- [ ] **Step 10: Remove the temporary allow, run the gates, and commit**

Remove `#![allow(dead_code)]` from `src/chars.rs`.

Run: `cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add src README.md tests
git commit -m "feat: render Unicode ramps correctly in every mode"
```

---

### Task 3: Optional chafa renderer

**Files:**
- Modify: `src/cli.rs`
- Modify: `src/render.rs`
- Modify: `src/frames.rs`
- Modify: `src/main.rs`
- Modify: `src/strip/mod.rs`
- Modify: `src/strip/pin.rs`
- Modify: `tests/cli.rs`
- Modify: `tests/pty.rs`
- Modify: `README.md`

**Interfaces:**
- Consumes: `Ramp`/`resolve` and `RenderRequest` from Task 2.
- Produces:
  - `render::RendererChoice` (`ValueEnum`: `Auto`, `Converter`, `Chafa`)
  - `#[derive(Debug, Clone, PartialEq, Eq)] render::Renderer { Converter, Chafa { symbols: Option<String>, color: bool } }`
  - `render::resolve_renderer(choice, symbols: Option<&str>, has_ramp: bool, braille: bool, grayscale: bool) -> Result<Renderer, String>`
  - `Renderer::program(&self) -> &'static str`, `Renderer::version_args(&self) -> &'static [&'static str]`
  - `render::chafa_args(&Path, &RenderOptions) -> Vec<String>`
  - `render::chafa_size(&RenderOptions) -> (u16, u16, bool)` (`w`, `h`, `stretch`)
  - `render::tool_versions(&Renderer) -> Result<(String, String)>`
  - `RenderOptions.renderer: Renderer`, `RenderOptions.max_rows: u16`

- [ ] **Step 1: Write the failing tests**

`src/render.rs`:

```rust
#[test]
fn renderer_resolution_follows_the_flags() {
    // Auto/no symbols -> Converter;
    // Auto/"block" -> Chafa { symbols: Some("block"), color: true };
    // Chafa + no symbols/braille -> Chafa { symbols: None, color: true };
    // Chafa + braille -> Chafa { symbols: Some("braille"), color: false };
    // Chafa + grayscale -> color: false.
}

#[test]
fn renderer_resolution_rejects_ramp_and_converter_conflicts() {
    // has_ramp + Chafa -> Err mentioning --chars and --symbols;
    // Converter + symbols -> Err mentioning --renderer;
    // Auto + symbols + has_ramp -> the same ramp error (defensive; clap
    // already prevents this combination).
}

#[test]
fn chafa_args_pin_size_symbols_and_politeness() {
    // opts(40), max_rows 24, no rows/cap, symbols block, color true:
    //   frame path first; then -f symbols -O 0 --probe off --animate off
    //   --relative off --polite on --margin-bottom 0 --margin-right 0
    //   --size 40x24 --view-size 40x24; no --stretch; --symbols block;
    //   -c full --fg-only.
    // rows 6: --size 40x6 and --stretch.
    // height_cap 6: --size 40x6 and no --stretch.
    // color false: -c none and no --fg-only.
}

#[test]
fn chafa_size_is_part_of_the_fingerprint() {
    // same options with max_rows 24 vs 12 produce different fingerprints;
    // converter vs chafa differ; different symbols differ; colour differs.
}

#[test]
fn chafa_renders_frames_within_the_requested_width() {
    // Skip unless chafa is on PATH (use crate::backend::which("chafa")).
    // Render a 64x48 PNG with Renderer::Chafa { symbols: Some("block"), color: false },
    // cols 20, max_rows 10; every frame line is non-empty and <= 20 cells.
}

#[test]
fn tool_versions_report_the_active_renderer() {
    // Converter: non-empty converter + ffmpeg.
    // Chafa (skip when absent): non-empty chafa + ffmpeg.
}
```

Update the existing `tool_versions_are_non_empty` and `golden_first_frame_matches_the_committed_snapshot` to call `tool_versions(&Renderer::Converter)`.

`tests/cli.rs`:

```rust
#[test]
fn chafa_flags_conflict_as_documented() {
    // --renderer converter --symbols block -> 2
    // --renderer chafa --chars kanji       -> 2
    // --symbols block -m " .#"             -> 2
    // --symbols block -b                   -> 2
}
```

`tests/pty.rs`:

```rust
#[test]
fn a_chafa_request_without_chafa_exits_one_with_a_hint() {
    // Build a bin dir with symlinks to the host ffmpeg and ffprobe only.
    // Run `PATH=<bin> <asciifetch> <fixture> --symbols block` via h.run_line.
    // Expect exit 1; stderr mentions chafa and how to fix it.
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test --lib render`
Expected: compile errors for `Renderer`, `chafa_args`, and `tool_versions(&Renderer)` (red).

- [ ] **Step 3: Add the CLI surface**

In `src/cli.rs`:

```rust
/// Frame renderer
#[arg(long, value_enum, default_value = "auto")]
pub renderer: crate::render::RendererChoice,

/// chafa symbol expression; implies the chafa renderer
#[arg(
    long,
    value_name = "EXPR",
    allow_hyphen_values = true,
    conflicts_with_all = ["map", "chars", "braille"]
)]
pub symbols: Option<String>,
```

Also extend `--chars` to `conflicts_with_all = ["map", "braille", "symbols"]` now that `symbols` exists. Add `--renderer <` and `--symbols <` to the help test and a parse test in `src/cli.rs` for each value of `--renderer`; include `--symbols -braille` in that test (the subset expression starts with a hyphen). `--symbols` is passed to chafa verbatim; do not validate the expression.

- [ ] **Step 4: Implement `Renderer` and resolution**

In `src/render.rs`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum RendererChoice { Auto, Converter, Chafa }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Renderer {
    Converter,
    Chafa { symbols: Option<String>, color: bool },
}
```

`resolve_renderer(choice, symbols, has_ramp, braille, grayscale)`:

- a ramp plus any chafa selection (`Chafa`, or `Auto` with `--symbols`) → `Err("--renderer chafa cannot be combined with --chars/--map; use --symbols, or drop --renderer chafa")`;
- `Auto` + symbols → `Chafa { symbols: Some(symbols), color: !grayscale }`;
- `Auto` otherwise → `Converter`;
- `Converter` + symbols → `Err("--symbols needs the chafa renderer; drop --renderer converter or use --renderer chafa")`;
- `Chafa` → `Chafa { symbols: Some("braille") when braille else symbols.map(str::to_owned), color: !grayscale && !braille }`;
- `Converter` → `Converter`.

This keeps every renderer conflict in one unit-testable function; `main::run` only prints the returned message and exits 2.

- [ ] **Step 5: Build chafa arguments and size**

Add `RenderOptions.renderer` and `RenderOptions.max_rows`. Extend `frames::render_options` to copy `req.renderer.clone()` and `req.max_rows` into the options. In `chafa_args` (frame path first, matching the verified invocation `chafa <png> …`):

```
<frame>
-f symbols -O 0 --probe off --animate off --relative off --polite on
--margin-bottom 0 --margin-right 0
--size WxH --view-size WxH
[--stretch] [--symbols EXPR] [-c full --fg-only | -c none]
```

`chafa_size`:
- `rows` present → `(cols, rows, true)`;
- `height_cap` → `(cols, cap, false)`;
- otherwise → `(cols, max_rows.max(1), false)`.

Use it in both `chafa_args` and `fingerprint`.

- [ ] **Step 6: Dispatch and tool discovery**

- `render_into`: choose `Renderer::program()` and its args per frame; only the converter path substitutes a ramp; write the active renderer's version into `manifest.converter` via `tool_version(renderer.program(), renderer.version_args())`.
- `tool_versions(&Renderer)` returns the renderer's version and ffmpeg's; for chafa, wrap the failure with `"chafa is required for --symbols/--renderer chafa (install chafa, or drop the flag)"`.
- `frames::prepare` calls `render::tool_versions(&opts.renderer)`.
- Extend the **fingerprint**: after the v2 base, append `renderer=converter`, or `renderer=chafa;symbols=<len>:<expr or ->;colour=full|none;size=WxH` using `chafa_size`. The base `color`/`grayscale`/`braille` stay; the chafa `colour` field is authoritative for chafa.

- [ ] **Step 7: Resolve the renderer once in `main::run`**

After the ramp resolution:

```rust
let renderer = match render::resolve_renderer(
    args.renderer,
    args.symbols.as_deref(),
    ramp.is_some(),
    args.braille,
    args.grayscale,
) {
    Ok(renderer) => renderer,
    Err(message) => {
        eprintln!("asciifetch: {message}");
        return Ok(2);
    }
};
if matches!(renderer, render::Renderer::Chafa { .. }) && backend::which("chafa").is_none() {
    // Fail before probe, cache lookup, or painting: never replay stale frames.
    eprintln!("asciifetch: chafa is required for --symbols/--renderer chafa (install chafa, or drop the flag)");
    return Ok(1);
}
```

Pass `&renderer` alongside `ramp.as_ref()` into `strip::pin::run`, `strip::run`, and `run_playback` (add a `renderer: &Renderer` parameter to each), and extend every `RenderRequest` with `renderer: &renderer` and `max_rows`:

- playback: `max_rows = term.size().1`;
- strip: `max_rows = strip`;
- pin: `max_rows = max_block`.

- [ ] **Step 8: Run the tests to verify they pass**

Run: `cargo test`
Expected: all new tests pass; chafa-gated tests skip cleanly when chafa is absent.

- [ ] **Step 9: Document chafa**

In `README.md`: add `--renderer` and `--symbols`, the symbol-class examples (`block`, `braille`, `wide`, `ascii`), the note that chafa replaces the converter for that run and is an optional prerequisite (`optdepends` for AUR, never a hard dependency), the chafa version this was tested with (1.18.3) and that older releases may lack `--polite`/`--probe`, and the conflict rules.

- [ ] **Step 10: Run the gates and commit**

Run: `cargo fmt --check && cargo test && cargo clippy --all-targets -- -D warnings`
Expected: clean.

```bash
git add src README.md tests
git commit -m "feat: add optional chafa symbol renderer"
```

---

### Task 4: Real-terminal verification and spec status

**Files:**
- Modify: `docs/superpowers/specs/2026-12-09-symbol-sets-design.md` (status)
- Modify: `README.md` only if the manual checks reveal a wrong instruction.

- [ ] **Step 1: Build the release binary**

Run: `cargo build --release`
Expected: success.

- [ ] **Step 2: Verify the pinned default with kanji in tmux**

```bash
tmux new-session -d -s sym -c "$PWD"
sleep 0.3
tmux send-keys -t sym 'target/release/asciifetch example.mp4 --chars kanji' Enter
sleep 1.5
tmux capture-pane -p -t sym | head -20
```

Expected: the block shows kanji glyphs (or tofu if the host font lacks them), the art fits the pane width without wrapping, and the shell prompt is below the block. Then stop it **inside the same pane** (`--stop` only targets the current tty):

```bash
tmux send-keys -t sym 'target/release/asciifetch --stop' Enter
sleep 0.5
tmux capture-pane -p -t sym | tail -5
tmux kill-session -t sym
```

Expected: `--stop` exits 0, the region is restored, and the prompt sits on a normal line.

- [ ] **Step 3: Verify strip and `--full`**

```bash
tmux new-session -d -s sym2 -c "$PWD"
sleep 0.3
tmux send-keys -t sym2 'target/release/asciifetch example.mp4 --strip --chars blocks' Enter
sleep 1.5
tmux capture-pane -p -t sym2 | tail -12
tmux send-keys -t sym2 'target/release/asciifetch --stop' Enter
sleep 0.5
tmux capture-pane -p -t sym2 | tail -5
tmux kill-session -t sym2
```

```bash
tmux new-session -d -s sym3 -c "$PWD" 'target/release/asciifetch example.mp4 --full --chars emoji --loop 1; sleep 30'
sleep 2
tmux capture-pane -p -t sym3 | head -20
tmux kill-session -t sym3
```

Expected: no wrapped art; emoji may be monochrome or colour depending on the host font (documented, not a failure).

- [ ] **Step 4: Verify chafa (skip if absent)**

```bash
target/release/asciifetch example.mp4 --symbols block --full --loop 1
```

Expected: block art for a few frames, then exit. If chafa is absent, expect exit 1 with the install hint, printed before any frame.

- [ ] **Step 5: Verify the default path is unchanged**

Run the full suite and a release run without new flags:

```bash
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
target/release/asciifetch example.mp4 --full --loop 1 > /dev/null
```

Expected: all green; the no-flag run behaves exactly as before.

- [ ] **Step 6: Mark the spec implemented and commit**

Change `Status: proposed` to `Status: implemented` in the spec. If a manual check found a wrong instruction, fix the README in the same commit.

```bash
git add docs/superpowers/specs/2026-12-09-symbol-sets-design.md README.md
git commit -m "docs: mark the symbol-sets spec implemented"
```

---

## Self-Review Notes

- **Spec coverage:** presets, literal ramps, config, width classification, proxy substitution, converter geometry, chafa, cache fingerprint, exit codes, every playback mode, fonts docs, and packaging notes each map to a task above. The design's "Left to the builder" items are resolved: module layout (Task 1), exact proxy pool (Task 1 Step 3), fixtures (Task 2 Step 1), and the five-preset initial set.
- **Clap ordering:** `--chars` cannot mention `symbols` until Task 3 creates it, or clap panics. Task 2 uses `["map", "braille"]`; Task 3 widens it.
- **Legacy compatibility:** `-m` + `-b` is intentionally not a clap conflict and `converter_args` keeps braille first; test `braille_still_wins_over_a_map`.
- **Config path semantics:** `load_from` always records the probed path (even for a missing file) so unknown-name and invalid-entry messages can name it; a missing file is still silent. `load()` with no XDG and no HOME is an empty config with `path: None`.
- **No `-C`/`-g`/`-b` with a ramp:** `render_options` keeps today's `color` formula and `converter_args` keeps map above grayscale/colour, so the emitted argv matches today's map precedence.
- **Wide geometry:** the height-cap width is exactly `cap*src_w/src_h`, with no extra `cols/2` clamp; `geometry::fit` already guarantees a cap that fits, and clamping would break the aspect.
- **chafa absence:** checked in `run` before probe/cache/paint, so a stale chafa cache entry is never replayed; `tool_versions` repeats the hint for mid-run disappearance.
- **Renderer conflicts:** all of them (symbols + converter, ramp + chafa) live in `resolve_renderer`, so no code path can reach a contradictory renderer.
- **Test hermeticity:** both `tests/cli.rs` and the pty harness pin `XDG_CONFIG_HOME`, so a developer's real config cannot change exit codes.
- **Type consistency:** `RenderOptions.map` is `Option<Ramp>`; every test that compared it to `&str` is updated in the same task.
