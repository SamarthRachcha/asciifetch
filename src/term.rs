//! Terminal supervision: raw mode, cursor hiding, key polling, and signal flags.
//!
//! `Terminal` owns the terminal while media plays. It must restore it on every
//! exit path, so the type is designed to be created *before* any rendering and
//! dropped at the end of the run. `Drop` is idempotent and best-effort: a
//! failing restore step never skips the remaining ones.

use std::io::{self, IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context;
use crossterm::event::{self, Event, KeyCode, KeyModifiers};
use crossterm::terminal;
use crossterm::{cursor, execute};

/// The minimal set of key events the supervisor cares about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Esc,
    CtrlC,
}

/// A non-blocking source of key events.
pub trait KeySource {
    /// Wait up to `timeout_ms` for a key, returning `None` on timeout.
    fn poll(&mut self, timeout_ms: u64) -> anyhow::Result<Option<Key>>;
}

/// Production key source backed by crossterm's global event reader.
struct CrosstermKeys;

impl KeySource for CrosstermKeys {
    fn poll(&mut self, timeout_ms: u64) -> anyhow::Result<Option<Key>> {
        if !event::poll(Duration::from_millis(timeout_ms))? {
            return Ok(None);
        }

        let key = match event::read()? {
            Event::Key(key) if key.is_press() => match (key.code, key.modifiers) {
                // Raw mode turns Ctrl-C into a byte rather than a signal, so map it
                // before the generic character arm.
                (KeyCode::Char('c'), modifiers) if modifiers.contains(KeyModifiers::CONTROL) => {
                    Some(Key::CtrlC)
                }
                (KeyCode::Char(c), _) => Some(Key::Char(c)),
                (KeyCode::Esc, _) => Some(Key::Esc),
                _ => None,
            },
            // Resize, mouse, focus, paste and key releases are ignored.
            _ => None,
        };

        Ok(key)
    }
}

/// Owns the tty: raw mode, hidden cursor, and the shared signal flag.
pub struct Terminal {
    keys: Box<dyn KeySource>,
    interrupted: Arc<AtomicBool>,
    raw: bool,
    hidden: bool,
    entered: bool,
}

impl Terminal {
    /// Enter the supervised terminal state: reject non-tty stdout, install
    /// SIGINT/SIGTERM handlers, enable raw mode, and hide the cursor.
    pub fn enter() -> anyhow::Result<Terminal> {
        if !io::stdout().is_terminal() {
            anyhow::bail!("asciifetch needs an interactive terminal (stdout is not a tty)");
        }

        let interrupted = Arc::new(AtomicBool::new(false));
        signal_hook::flag::register(signal_hook::consts::SIGINT, interrupted.clone())
            .context("failed to install SIGINT handler")?;
        signal_hook::flag::register(signal_hook::consts::SIGTERM, interrupted.clone())
            .context("failed to install SIGTERM handler")?;

        terminal::enable_raw_mode().context("failed to enable raw mode")?;

        let mut term = Terminal {
            keys: Box::new(CrosstermKeys),
            interrupted,
            raw: true,
            hidden: true,
            entered: true,
        };

        if let Err(err) = execute!(io::stdout(), cursor::Hide).and_then(|_| io::stdout().flush()) {
            term.restore();
            return Err(err).context("failed to hide the cursor");
        }

        Ok(term)
    }

    /// Current terminal size, falling back to 80x24 when it cannot be queried.
    pub fn size(&self) -> (u16, u16) {
        terminal::size().unwrap_or((80, 24))
    }

    /// True once a signal arrived or any key was pressed.
    pub fn should_quit(&mut self) -> anyhow::Result<bool> {
        if self.interrupted.load(Ordering::SeqCst) {
            return Ok(true);
        }
        Ok(self.keys.poll(0)?.is_some())
    }

    /// True only when SIGINT/SIGTERM arrived (used to choose exit code 130).
    pub fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
    }

    /// Move to the home position and clear from the cursor to the end.
    pub fn compose_ready(&mut self) -> anyhow::Result<()> {
        let mut out = io::stdout();
        out.write_all(b"\x1b[H\x1b[J")?;
        out.flush()?;
        Ok(())
    }

    /// Best-effort, idempotent restoration; safe after a partial `enter()`.
    fn restore(&mut self) {
        if !self.entered {
            return;
        }

        if self.hidden {
            self.hidden = false;
            let _ = execute!(io::stdout(), cursor::Show);
        }

        if self.raw {
            self.raw = false;
            let _ = terminal::disable_raw_mode();
        }

        let mut out = io::stdout();
        let _ = out.write_all(b"\x1b[J");
        let _ = out.flush();

        self.entered = false;
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(test)]
impl Terminal {
    pub fn with_source(source: Box<dyn KeySource>) -> Terminal {
        Terminal::with_source_and_flag(source, Arc::new(AtomicBool::new(false)))
    }

    pub fn with_source_and_flag(source: Box<dyn KeySource>, flag: Arc<AtomicBool>) -> Terminal {
        Terminal {
            keys: source,
            interrupted: flag,
            raw: false,
            hidden: false,
            entered: false,
        }
    }
}

/// Test key source: yields its entries in order, then `None` forever.
#[cfg(test)]
pub struct FakeKeys {
    keys: std::vec::IntoIter<Option<Key>>,
}

#[cfg(test)]
impl FakeKeys {
    pub fn new(keys: Vec<Option<Key>>) -> FakeKeys {
        FakeKeys {
            keys: keys.into_iter(),
        }
    }
}

#[cfg(test)]
impl KeySource for FakeKeys {
    fn poll(&mut self, _timeout_ms: u64) -> anyhow::Result<Option<Key>> {
        Ok(self.keys.next().flatten())
    }
}

/// Width for the art column given the terminal width: leave 40 cells for the
/// fastfetch info column, round the remainder to a multiple of 5, and clamp.
pub fn auto_width(cols: u16) -> u16 {
    let remaining = u32::from(cols.saturating_sub(40));
    let rounded = (remaining + 2) / 5 * 5;
    (rounded.clamp(20, 100)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_width_is_deterministic_and_clamped() {
        assert_eq!(auto_width(200), 100); // 160 rounded -> 100 cap
        assert_eq!(auto_width(141), 100); // 101 -> cap
        assert_eq!(auto_width(120), 80);
        assert_eq!(auto_width(80), 40);
        assert_eq!(auto_width(50), 20); // 10 -> floor
        assert_eq!(auto_width(45), 20);
    }

    #[test]
    fn should_quit_reads_the_injected_source() {
        let mut t =
            Terminal::with_source(Box::new(FakeKeys::new(vec![None, Some(Key::Char('q'))])));
        assert!(!t.should_quit().unwrap());
        assert!(t.should_quit().unwrap());
    }

    #[test]
    fn should_quit_honours_the_signal_flag() {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut t =
            Terminal::with_source_and_flag(Box::new(FakeKeys::new(vec![None])), flag.clone());
        assert!(!t.should_quit().unwrap());
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(t.should_quit().unwrap());
        assert!(t.interrupted());
    }
}
