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
///
/// `Other` is the catch-all for every key that is neither a character, `Esc`
/// nor Ctrl-C (Enter, Tab, Backspace, arrows, function keys, ...), so "any key
/// quits" holds for the whole keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Esc,
    CtrlC,
    Other,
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
            Event::Key(key) if key.is_press() => map_key(key.code, key.modifiers),
            // Resize, mouse, focus, paste and key releases are ignored.
            _ => None,
        };

        Ok(key)
    }
}

/// Map a crossterm key press to the supervisor's view of the keyboard.
///
/// Raw mode turns Ctrl-C into a byte rather than a signal, so it is matched
/// before the generic character arm. Everything that is not a character or
/// `Esc` becomes `Key::Other`.
fn map_key(code: KeyCode, modifiers: KeyModifiers) -> Option<Key> {
    match (code, modifiers) {
        (KeyCode::Char('c'), mods) if mods.contains(KeyModifiers::CONTROL) => Some(Key::CtrlC),
        (KeyCode::Char(c), _) => Some(Key::Char(c)),
        (KeyCode::Esc, _) => Some(Key::Esc),
        _ => Some(Key::Other),
    }
}

/// Keep the tty's output post-processing on after raw mode.
///
/// `cfmakeraw` clears `OPOST`, so the kernel stops turning LF into CRLF. The
/// native backend hands the tty to fastfetch, which writes bare LF and relies
/// on that translation; without it every line starts where the previous one
/// ended. Input stays raw (no canonical mode, no echo, no ISIG), so key
/// polling and Ctrl-C-as-a-byte still work.
#[cfg(unix)]
fn keep_output_processing() {
    // SAFETY: `termios` is plain data; both calls take a valid fd and pointer.
    unsafe {
        let mut term: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(libc::STDIN_FILENO, &mut term) == 0 {
            term.c_oflag |= libc::OPOST;
            let _ = libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &term);
        }
    }
}

#[cfg(not(unix))]
fn keep_output_processing() {}

/// Owns the tty: raw mode, hidden cursor, and the shared signal flag.
pub struct Terminal {
    keys: Box<dyn KeySource>,
    interrupted: Arc<AtomicBool>,
    raw: bool,
    hidden: bool,
    entered: bool,
    /// Set when a child (the native backend) may have enabled the alternate
    /// screen. A SIGKILLed child cannot leave it, so `restore` must.
    alt_screen: bool,
}

impl Terminal {
    /// Enter the supervised terminal state: reject non-tty stdout, install
    /// SIGINT/SIGTERM handlers, enable raw mode, and hide the cursor.
    ///
    /// The signal handlers are intentionally never unregistered: the signal-hook
    /// registry cannot restore default dispositions, so `restore`/`Drop` leave
    /// them installed. The process should exit promptly after the guard drops.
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
        keep_output_processing();

        let mut term = Terminal {
            keys: Box::new(CrosstermKeys),
            interrupted,
            raw: true,
            hidden: true,
            entered: true,
            alt_screen: false,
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

    /// Like [`Terminal::should_quit`], but only Ctrl-C stops playback.
    ///
    /// `--no-key-exit` uses this: stray keypresses are ignored, while the
    /// Ctrl-C the documentation promises still works.
    pub fn should_quit_ctrl_c_only(&mut self) -> anyhow::Result<bool> {
        if self.interrupted.load(Ordering::SeqCst) {
            return Ok(true);
        }
        Ok(matches!(self.keys.poll(0)?, Some(Key::CtrlC)))
    }

    /// True only when a real SIGINT/SIGTERM arrived (used to choose exit code 130).
    ///
    /// Raw mode clears `ISIG`, so a terminal Ctrl-C arrives as `Key::CtrlC` and
    /// is an ordinary quit (exit 0), not an interrupt. A real `SIGINT` or
    /// `SIGTERM` sets this flag; both map to exit code 130 because the shared
    /// flag cannot tell the two signals apart.
    pub fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
    }

    /// Record that a child may be using the alternate screen.
    ///
    /// The native backend SIGKILLs fastfetch on a user quit, so fastfetch never
    /// runs its own `?1049l`. Restoration is the supervisor's job.
    pub fn note_alternate_screen(&mut self) {
        self.alt_screen = true;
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
        if self.alt_screen {
            self.alt_screen = false;
            // Leave the alternate buffer before clearing, so `\x1b[J` applies
            // to the restored normal screen.
            let _ = out.write_all(b"\x1b[?1049l");
        }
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
            alt_screen: false,
        }
    }
}

/// Shared view of the last timeout passed to `FakeKeys`, usable after boxing.
#[cfg(test)]
#[derive(Clone)]
pub struct TimeoutProbe(std::sync::Arc<std::sync::atomic::AtomicU64>);

#[cfg(test)]
impl TimeoutProbe {
    /// The last recorded `timeout_ms`, or `None` when never polled.
    pub fn last_timeout_ms(&self) -> Option<u64> {
        match self.0.load(std::sync::atomic::Ordering::SeqCst) {
            u64::MAX => None,
            ms => Some(ms),
        }
    }
}

/// Test key source: yields its entries in order, then `None` forever.
#[cfg(test)]
pub struct FakeKeys {
    keys: std::vec::IntoIter<Option<Key>>,
    last_timeout_ms: TimeoutProbe,
}

#[cfg(test)]
impl FakeKeys {
    pub fn new(keys: Vec<Option<Key>>) -> FakeKeys {
        FakeKeys {
            keys: keys.into_iter(),
            last_timeout_ms: TimeoutProbe(std::sync::Arc::new(std::sync::atomic::AtomicU64::new(
                u64::MAX,
            ))),
        }
    }

    /// Cloneable probe for the last `timeout_ms`, readable after the source is
    /// moved into a `Terminal`.
    pub fn timeout_probe(&self) -> TimeoutProbe {
        self.last_timeout_ms.clone()
    }
}

#[cfg(test)]
impl KeySource for FakeKeys {
    fn poll(&mut self, timeout_ms: u64) -> anyhow::Result<Option<Key>> {
        self.last_timeout_ms
            .0
            .store(timeout_ms, std::sync::atomic::Ordering::SeqCst);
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
        assert_eq!(auto_width(65535), 100); // saturates to the cap
    }

    #[test]
    fn should_quit_reads_the_injected_source() {
        let fake = FakeKeys::new(vec![None, Some(Key::Char('q'))]);
        let probe = fake.timeout_probe();
        let mut t = Terminal::with_source(Box::new(fake));
        assert!(!t.should_quit().unwrap());
        assert!(t.should_quit().unwrap());
        assert!(!t.interrupted());
        assert_eq!(probe.last_timeout_ms(), Some(0));
    }

    #[test]
    fn other_keys_quit() {
        let mut t = Terminal::with_source(Box::new(FakeKeys::new(vec![None, Some(Key::Other)])));
        assert!(!t.should_quit().unwrap());
        assert!(t.should_quit().unwrap());
        assert!(!t.interrupted());
    }

    #[test]
    fn ctrl_c_only_mode_ignores_other_keys() {
        let mut t = Terminal::with_source(Box::new(FakeKeys::new(vec![
            Some(Key::Char('q')),
            Some(Key::Other),
            None,
            Some(Key::CtrlC),
        ])));
        assert!(!t.should_quit_ctrl_c_only().unwrap());
        assert!(!t.should_quit_ctrl_c_only().unwrap());
        assert!(!t.should_quit_ctrl_c_only().unwrap());
        assert!(t.should_quit_ctrl_c_only().unwrap());
    }

    #[test]
    fn map_key_maps_the_whole_keyboard() {
        assert_eq!(
            map_key(KeyCode::Char('c'), KeyModifiers::CONTROL),
            Some(Key::CtrlC)
        );
        assert_eq!(
            map_key(KeyCode::Char('c'), KeyModifiers::NONE),
            Some(Key::Char('c'))
        );
        assert_eq!(
            map_key(KeyCode::Char('q'), KeyModifiers::NONE),
            Some(Key::Char('q'))
        );
        assert_eq!(map_key(KeyCode::Esc, KeyModifiers::NONE), Some(Key::Esc));

        let others = [
            KeyCode::Enter,
            KeyCode::Tab,
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::Insert,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::F(5),
            KeyCode::Null,
        ];
        for code in others {
            assert_eq!(
                map_key(code, KeyModifiers::NONE),
                Some(Key::Other),
                "{code:?}"
            );
        }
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
