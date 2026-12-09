#![allow(dead_code)] // TODO(Task 2): remove once the CLI resolves ramps.

//! Symbol ramps for the art, plus named user ramps from the config file.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use unicode_width::UnicodeWidthChar;

/// Built-in ramps, darkest glyph first. The order is stable: error messages
/// list the names in this order and config entries may not shadow them.
pub const PRESETS: &[(&str, &str)] = &[
    ("ascii", " .:-=+*#%@"),
    ("blocks", " ░▒▓█"),
    ("kana", " ｦｱｲｳｴｵ"),
    ("kanji", "　丶小木森"),
    ("emoji", "🌑🌘🌗🌖🌕"),
];

/// All printable ASCII except space, `!` through `~` (94 glyphs).
///
/// The buffer renderer indexes `--map` by byte offset but looks glyphs up by
/// rune count, so multi-byte ramps emerge corrupted. A ramp containing any
/// non-ASCII glyph is sent as the first `n` pool characters and substituted
/// back afterwards. Whitespace is excluded so padding the renderer emits can
/// never be mistaken for a ramp glyph.
const PROXY_POOL: &str = "!\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~";

/// A validated glyph ramp and the display width of each glyph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ramp {
    pub glyphs: String,
    pub cells: u8,
}

impl Ramp {
    /// Validate a literal or config ramp.
    ///
    /// Accepts 2..=70 glyphs that are uniformly one or two cells wide. A mixed
    /// ramp is only valid when every narrow glyph is an ASCII space, in which
    /// case those spaces become U+3000 and the ramp is treated as wide.
    pub fn parse(ramp: &str) -> Result<Ramp, String> {
        let runes: Vec<char> = ramp.chars().collect();
        if runes.len() < 2 {
            return Err(format!("ramp needs at least 2 glyphs, got {}", runes.len()));
        }
        if runes.len() > 70 {
            return Err(format!(
                "ramp has {} glyphs; at most 70 are allowed",
                runes.len()
            ));
        }

        let mut widths = Vec::with_capacity(runes.len());
        for &glyph in &runes {
            if glyph.is_control() {
                return Err(format!("ramp contains a control character: {glyph:?}"));
            }
            let width = UnicodeWidthChar::width(glyph).unwrap_or(0);
            if width == 0 {
                return Err(format!("ramp contains a zero-width glyph: {glyph:?}"));
            }
            if width > 2 {
                return Err(format!(
                    "ramp contains a glyph wider than two cells: {glyph:?}"
                ));
            }
            widths.push(width);
        }

        if widths.iter().all(|&width| width == 1) {
            return Ok(Ramp {
                glyphs: ramp.to_string(),
                cells: 1,
            });
        }
        if widths.iter().all(|&width| width == 2) {
            return Ok(Ramp {
                glyphs: ramp.to_string(),
                cells: 2,
            });
        }

        // Mixed widths: promote ASCII spaces to the ideographic space so the
        // ramp becomes uniformly wide; any other narrow glyph is ragged.
        let mut promoted = String::with_capacity(ramp.len());
        let mut promotable = true;
        for (&glyph, &width) in runes.iter().zip(&widths) {
            if width == 1 && glyph != ' ' {
                promotable = false;
                break;
            }
            if width == 1 {
                promoted.push('\u{3000}');
            } else {
                promoted.push(glyph);
            }
        }
        if promotable
            && promoted
                .chars()
                .all(|glyph| UnicodeWidthChar::width(glyph) == Some(2))
        {
            return Ok(Ramp {
                glyphs: promoted,
                cells: 2,
            });
        }
        Err(format!(
            "ramp mixes single- and double-width characters: {ramp:?}"
        ))
    }

    /// Whether every glyph is single-byte ASCII, which needs no proxy.
    pub fn is_ascii(&self) -> bool {
        self.glyphs.is_ascii()
    }

    /// The same-length ASCII stand-in the renderer can index correctly.
    pub fn proxy(&self) -> String {
        PROXY_POOL
            .chars()
            .take(self.glyphs.chars().count())
            .collect()
    }

    /// Replace proxy runes in the renderer's UTF-8 output with the real glyphs.
    ///
    /// The proxy is plain ASCII and the converter's `-m` output is plain UTF-8
    /// text, so every byte that is not a proxy rune is copied verbatim; no
    /// multi-byte sequence can contain a proxy byte by accident.
    pub fn substitute(&self, bytes: &[u8]) -> Vec<u8> {
        let mut table: [Option<char>; 256] = [None; 256];
        for (byte, glyph) in self.proxy().bytes().zip(self.glyphs.chars()) {
            table[byte as usize] = Some(glyph);
        }

        let mut out = Vec::with_capacity(bytes.len());
        for &byte in bytes {
            match table[byte as usize] {
                Some(glyph) => {
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(glyph.encode_utf8(&mut buf).as_bytes());
                }
                None => out.push(byte),
            }
        }
        out
    }
}

/// The config file's named ramps and the path they came from.
pub struct Config {
    chars: BTreeMap<String, String>,
    path: Option<PathBuf>,
}

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    chars: BTreeMap<String, String>,
}

impl Config {
    /// The config path this value was read from, if one could be determined.
    pub fn path(&self) -> Option<PathBuf> {
        self.path.clone()
    }

    /// Resolve the config path from explicit environment values.
    ///
    /// `$XDG_CONFIG_HOME` wins when set and non-empty; otherwise
    /// `$HOME/.config` is used. Empty values count as unset.
    pub fn path_from(xdg: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
        if let Some(xdg) = xdg.filter(|value| !value.is_empty()) {
            return Some(Path::new(xdg).join("asciifetch").join("config.json"));
        }
        let home = home.filter(|value| !value.is_empty())?;
        Some(
            Path::new(home)
                .join(".config")
                .join("asciifetch")
                .join("config.json"),
        )
    }

    /// Load the user config, if one is configured.
    pub fn load() -> Result<Config, String> {
        let xdg = std::env::var_os("XDG_CONFIG_HOME");
        let home = std::env::var_os("HOME");
        match Self::path_from(xdg.as_deref(), home.as_deref()) {
            None => Ok(Config {
                chars: BTreeMap::new(),
                path: None,
            }),
            Some(path) => Self::load_from(&path),
        }
    }

    /// Load named ramps from `path`. A missing file is an empty config; every
    /// ramp present is validated so a typo fails before the terminal is used.
    pub fn load_from(path: &Path) -> Result<Config, String> {
        let path_buf = path.to_path_buf();
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(Config {
                    chars: BTreeMap::new(),
                    path: Some(path_buf),
                });
            }
            Err(err) => return Err(format!("failed to read {}: {err}", path.display())),
        };

        let file: File = serde_json::from_str(&text)
            .map_err(|err| format!("invalid config {}: {err}", path.display()))?;

        let mut chars = BTreeMap::new();
        for (name, ramp) in file.chars {
            if name.is_empty() {
                return Err(format!(
                    "{}: chars: ramp name must not be empty",
                    path.display()
                ));
            }
            if PRESETS.iter().any(|(preset, _)| *preset == name) {
                return Err(format!(
                    "{}: chars.{name}: {name} is a built-in ramp name",
                    path.display()
                ));
            }
            let parsed = Ramp::parse(&ramp)
                .map_err(|err| format!("{}: chars.{name}: {err}", path.display()))?;
            // Store the normalized glyphs so resolution cannot re-fail.
            chars.insert(name, parsed.glyphs);
        }

        Ok(Config {
            chars,
            path: Some(path_buf),
        })
    }

    /// The config-defined ramp names, sorted.
    pub fn names(&self) -> Vec<&str> {
        self.chars.keys().map(String::as_str).collect()
    }
}

/// Resolve the ramps requested on the command line.
///
/// A literal `--map` wins over `--chars`; a `--chars` name resolves to a
/// built-in preset first and then to a config entry. `None` means no custom
/// ramp, so the renderer's default applies.
pub fn resolve(
    map: Option<&str>,
    chars: Option<&str>,
    config: &Config,
) -> Result<Option<Ramp>, String> {
    if let Some(map) = map {
        return Ramp::parse(map).map(Some);
    }
    let Some(name) = chars else {
        return Ok(None);
    };
    if let Some((_, ramp)) = PRESETS.iter().find(|(preset, _)| *preset == name) {
        return Ramp::parse(ramp).map(Some);
    }
    if let Some(ramp) = config.chars.get(name) {
        return Ramp::parse(ramp).map(Some);
    }
    Err(unknown_name(name, config))
}

fn unknown_name(name: &str, config: &Config) -> String {
    let builtins = PRESETS
        .iter()
        .map(|(preset, _)| *preset)
        .collect::<Vec<_>>()
        .join(", ");
    let mut message = format!("unknown --chars \"{name}\": built-ins are {builtins}");
    let names = config.names();
    if names.is_empty() {
        message.push_str("; config defines no ramps");
    } else {
        message.push_str(&format!("; config has {}", names.join(", ")));
    }
    if let Some(path) = config.path() {
        message.push_str(&format!(" ({})", path.display()));
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn preset(name: &str) -> Ramp {
        let (_, ramp) = PRESETS
            .iter()
            .find(|(preset, _)| *preset == name)
            .unwrap_or_else(|| panic!("missing preset {name}"));
        Ramp::parse(ramp).unwrap_or_else(|err| panic!("preset {name}: {err}"))
    }

    fn config_err(path: &Path) -> String {
        match Config::load_from(path) {
            Ok(_) => panic!("expected a config error for {}", path.display()),
            Err(err) => err,
        }
    }

    fn write_config(path: &Path, json: &str) {
        std::fs::write(path, json).unwrap();
    }

    #[test]
    fn presets_are_valid_and_distinct() {
        let mut names = BTreeSet::new();
        for (name, ramp) in PRESETS {
            let parsed = Ramp::parse(ramp).unwrap_or_else(|err| panic!("preset {name}: {err}"));
            assert_eq!(parsed.glyphs.chars().count(), ramp.chars().count());
            assert!(names.insert(*name), "duplicate preset name {name}");
        }
        assert_eq!(names.len(), PRESETS.len());
        assert_eq!(preset("ascii").cells, 1);
    }

    #[test]
    fn blocks_kana_are_narrow_multibyte_and_kanji_emoji_are_wide() {
        for name in ["blocks", "kana"] {
            let ramp = preset(name);
            assert_eq!(ramp.cells, 1, "{name}");
            assert!(!ramp.is_ascii(), "{name}");
        }
        for name in ["kanji", "emoji"] {
            let ramp = preset(name);
            assert_eq!(ramp.cells, 2, "{name}");
            assert!(!ramp.is_ascii(), "{name}");
        }
        let ascii = preset("ascii");
        assert_eq!(ascii.cells, 1);
        assert!(ascii.is_ascii());
    }

    #[test]
    fn mixed_ramp_promotes_spaces_to_the_wide_blank() {
        let ramp = Ramp::parse(" 漢").unwrap();
        assert_eq!(ramp.glyphs, "　漢");
        assert_eq!(ramp.cells, 2);
    }

    #[test]
    fn mixed_ramp_with_narrow_non_space_is_rejected() {
        let err = Ramp::parse(" @漢").unwrap_err();
        assert!(err.contains("single- and double-width"), "{err}");
    }

    #[test]
    fn ramp_rejects_bad_lengths_and_widths() {
        for too_few in ["", "a"] {
            assert!(Ramp::parse(too_few).is_err(), "{too_few:?}");
        }
        let too_many: String = std::iter::repeat_n('a', 71).collect();
        assert!(Ramp::parse(&too_many).is_err());

        let zero = Ramp::parse("\u{200b}a").unwrap_err();
        assert!(zero.contains("zero-width"), "{zero}");

        let triple = Ramp::parse("\u{17d8}a").unwrap_err();
        assert!(triple.contains("wider than two cells"), "{triple}");
    }

    #[test]
    fn ramp_rejects_control_characters() {
        for bad in ["a\nb", "a\tb", "a\u{1b}b"] {
            let err = Ramp::parse(bad).unwrap_err();
            assert!(err.contains("control"), "{err}");
        }
    }

    #[test]
    fn proxy_pool_is_exactly_printable_ascii_without_space() {
        let mut seen = BTreeSet::new();
        for c in PROXY_POOL.chars() {
            assert!(('!'..='~').contains(&c), "{c:?}");
            assert!(seen.insert(c), "duplicate pool glyph {c:?}");
        }
        assert_eq!(seen.len(), 94);
    }

    #[test]
    fn proxy_is_ascii_distinct_whitespace_free_and_ramp_length() {
        let literal: String = (0..70).map(|offset| char::from(b'!' + offset)).collect();
        let mut ramps: Vec<Ramp> = PRESETS
            .iter()
            .map(|(_, ramp)| Ramp::parse(ramp).unwrap())
            .collect();
        ramps.push(Ramp::parse(&literal).unwrap());

        for ramp in ramps {
            let proxy = ramp.proxy();
            assert_eq!(proxy.chars().count(), ramp.glyphs.chars().count());
            let mut seen = BTreeSet::new();
            for c in proxy.chars() {
                assert!(c.is_ascii(), "{c:?}");
                assert!(!c.is_whitespace(), "{c:?}");
                assert!(seen.insert(c), "duplicate proxy glyph {c:?}");
            }
        }
    }

    #[test]
    fn substitute_replaces_only_proxy_runes_and_keeps_newlines() {
        let ramp = Ramp::parse("漢木").unwrap();
        let proxy: Vec<char> = ramp.proxy().chars().collect();
        let input = format!("{}x{}\n", proxy[0], proxy[1]);
        assert_eq!(
            String::from_utf8(ramp.substitute(input.as_bytes())).unwrap(),
            "漢x木\n"
        );
    }

    #[test]
    fn config_missing_file_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nope.json");
        let config = Config::load_from(&path).unwrap();
        assert!(config.names().is_empty());
        assert_eq!(config.path(), Some(path));
    }

    #[test]
    fn config_loads_and_lists_named_ramps() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        write_config(
            &path,
            r#"{"chars":{"mykanji":"　丶小木森","dense":" .:-=+*#%@"}}"#,
        );

        let config = Config::load_from(&path).unwrap();
        assert_eq!(config.names(), vec!["dense", "mykanji"]);
    }

    #[test]
    fn config_rejects_builtin_names_empty_names_and_invalid_ramps() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        let path_text = path.display().to_string();

        for (json, key) in [
            (r#"{"chars":{"kanji":"　丶小木森"}}"#, "chars.kanji"),
            (r#"{"chars":{"":" .#"}}"#, "chars"),
            (r#"{"chars":{"mykanji":"漢"}}"#, "chars.mykanji"),
            // Invalid entries are rejected at load, even when never selected.
            (
                r#"{"chars":{"mykanji":"漢","dense":" .#"}}"#,
                "chars.mykanji",
            ),
        ] {
            write_config(&path, json);
            let err = config_err(&path);
            assert!(err.contains(key), "{err}");
            assert!(err.contains(&path_text), "{err}");
        }
    }

    #[test]
    fn config_rejects_malformed_json_and_non_string_values() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        let path_text = path.display().to_string();

        for json in [r#"{ not json"#, r#"{"chars":{"x": 3}}"#] {
            write_config(&path, json);
            let err = config_err(&path);
            assert!(err.contains(&path_text), "{err}");
        }
    }

    #[test]
    fn config_ignores_unknown_top_level_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        write_config(&path, r#"{"version":1,"chars":{"x":" .#"}}"#);

        let config = Config::load_from(&path).unwrap();
        assert_eq!(config.names(), vec!["x"]);
    }

    #[test]
    fn config_path_prefers_xdg_and_falls_back_to_home() {
        let xdg = OsStr::new("/xdg");
        let home = OsStr::new("/home");
        assert_eq!(
            Config::path_from(Some(xdg), Some(home)),
            Some(PathBuf::from("/xdg/asciifetch/config.json"))
        );
        assert_eq!(
            Config::path_from(None, Some(home)),
            Some(PathBuf::from("/home/.config/asciifetch/config.json"))
        );
        assert_eq!(Config::path_from(None, None), None);
        assert_eq!(
            Config::path_from(Some(OsStr::new("")), Some(home)),
            Some(PathBuf::from("/home/.config/asciifetch/config.json"))
        );
    }

    #[test]
    fn resolve_prefers_literal_then_builtin_then_config() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        write_config(&path, r#"{"chars":{"mykanji":"　丶小木森"}}"#);
        let config = Config::load_from(&path).unwrap();

        let literal = resolve(Some(" .#"), Some("kanji"), &config)
            .unwrap()
            .unwrap();
        assert_eq!(literal.glyphs, " .#");

        let builtin = resolve(None, Some("kanji"), &config).unwrap().unwrap();
        assert_eq!(builtin.glyphs, "　丶小木森");
        assert_eq!(builtin.cells, 2);

        let custom = resolve(None, Some("mykanji"), &config).unwrap().unwrap();
        assert_eq!(custom.glyphs, "　丶小木森");

        assert!(resolve(None, None, &config).unwrap().is_none());
    }

    #[test]
    fn resolve_unknown_name_lists_builtins_and_config_names() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        write_config(&path, r#"{"chars":{"mykanji":"　丶小木森"}}"#);
        let config = Config::load_from(&path).unwrap();

        let err = resolve(None, Some("nope"), &config).unwrap_err();
        let mut last = 0;
        for (name, _) in PRESETS {
            let position = err
                .find(name)
                .unwrap_or_else(|| panic!("{name} missing: {err}"));
            assert!(position >= last, "presets out of order in {err}");
            last = position;
        }
        assert!(err.contains("mykanji"), "{err}");
        assert!(err.contains(&path.display().to_string()), "{err}");
    }
}
