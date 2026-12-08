//! Registry of live strip painters, one JSON file per tty.
//!
//! The parent writes an entry when it spawns a painter; the painter removes it
//! on every clean exit. `--stop` and `--clear-cache` use the registry to find
//! and, if necessary, kill painters and repair the scroll region after a
//! `SIGKILL`.

use std::io::Write as _;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use super::escape;

/// How a painter owns the screen.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// The classic bottom strip: region above, block at the very bottom.
    #[default]
    Bottom,
    /// A block pinned above the shell's scroll region.
    Pin,
}

/// One live painter.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Entry {
    pub pid: u32,
    pub key: String,
    pub entry: PathBuf,
    pub tty: String,
    pub rows: u16,
    /// The block height in both modes.
    pub strip: u16,
    pub started_unix: u64,
    /// Entries written before pinned mode existed read as a bottom strip.
    #[serde(default)]
    pub mode: Mode,
    /// First row of a pinned block; zero for a bottom strip.
    #[serde(default)]
    pub top: u16,
}

/// `$XDG_RUNTIME_DIR/asciifetch`, falling back to `/tmp/asciifetch-<uid>`.
pub fn runtime_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir).join("asciifetch");
    }
    let uid = unsafe { libc::getuid() };
    std::env::temp_dir().join(format!("asciifetch-{uid}"))
}

/// The registry file for a terminal.
pub fn path(tty: &Path) -> PathBuf {
    path_in(&runtime_root().join("painters"), tty)
}

/// The registry file for `tty` inside `root` (public for tests).
pub fn path_in(root: &Path, tty: &Path) -> PathBuf {
    let mut name = String::with_capacity(tty.as_os_str().len());
    for &b in tty.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() {
            name.push(b as char);
        } else {
            name.push('-');
        }
    }
    let stem = name.trim_matches('-');
    let stem = if stem.is_empty() { "tty" } else { stem };
    root.join(format!("{stem}.json"))
}

/// The info column the painter for `tty` will draw.
pub fn info_path(tty: &Path) -> PathBuf {
    path(tty).with_extension("info")
}

/// Write the info column, creating the `0700` runtime directory.
pub fn write_info(tty: &Path, lines: &[String]) -> anyhow::Result<PathBuf> {
    let path = info_path(tty);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
        let mut perms = std::fs::metadata(parent)?.permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(parent, perms)?;
    }
    let mut text = lines.join("\n");
    text.push('\n');
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// Atomically write `entry`, creating `0700` parent directories.
pub fn write(entry: &Entry, path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
        let mut perms = std::fs::metadata(parent)?.permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(parent, perms)?;
    }
    let json = serde_json::to_vec(entry)?;
    let tmp = tmp_path(path);
    std::fs::write(&tmp, &json).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("renaming into {}", path.display()))?;
    Ok(())
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    path.with_file_name(name)
}

/// Read an entry; a missing file is `None`, a corrupt one is an error.
pub fn read(path: &Path) -> anyhow::Result<Option<Entry>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let entry = serde_json::from_slice(&bytes)
                .with_context(|| format!("corrupt painter registry {}", path.display()))?;
            Ok(Some(entry))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

/// Remove the entry only if it still describes `pid` (guards against a newer
/// painter that reused the slot).
pub fn remove_if_ours(path: &Path, pid: u32) -> anyhow::Result<()> {
    if let Some(entry) = read(path)?
        && entry.pid == pid
    {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

/// Whether `pid` names a running process.
pub fn alive(pid: u32) -> bool {
    // `kill(-1, 0)` addresses every process; never treat that as a pid.
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: signal 0 only performs the permission/existence check.
    let rc = unsafe { libc::kill(pid as i32, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Whether this NUL-separated command line is a painter for `registry_path`.
pub fn matches_cmdline(cmdline: &[u8], registry_path: &Path) -> bool {
    let marker = b"__painter";
    let wanted = registry_path.as_os_str().as_bytes();
    let mut has_marker = false;
    let mut has_registry = false;
    for arg in cmdline.split(|b| *b == 0) {
        if arg == marker {
            has_marker = true;
        } else if arg == wanted {
            has_registry = true;
        }
    }
    has_marker && has_registry
}

/// Whether the registry entry still refers to our painter process.
pub fn is_live_painter(entry: &Entry, path: &Path) -> bool {
    if !alive(entry.pid) {
        return false;
    }
    match std::fs::read(format!("/proc/{}/cmdline", entry.pid)) {
        Ok(cmdline) => matches_cmdline(&cmdline, path),
        Err(_) => false,
    }
}

/// Keys of the cached renders the live painters are using.
pub fn active_keys() -> anyhow::Result<Vec<String>> {
    let dir = runtime_root().join("painters");
    let mut keys = Vec::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(keys),
        Err(err) => return Err(err).with_context(|| format!("reading {}", dir.display())),
    };
    for item in entries.flatten() {
        let path = item.path();
        // A corrupt or unreadable file must not block playback.
        if let Ok(Some(entry)) = read(&path)
            && is_live_painter(&entry, &path)
        {
            keys.push(entry.key);
        }
    }
    Ok(keys)
}

/// Stop this tty's painter. Returns whether a live painter was signalled.
pub fn stop(path: &Path, tty: &Path) -> anyhow::Result<bool> {
    let Some(entry) = read(path)? else {
        // No painter is registered; a leftover info column would only confuse
        // the next run.
        remove_info(path);
        return Ok(false);
    };
    if !is_live_painter(&entry, path) {
        // A crashed painter left a region behind: clear it and drop the entry.
        write_teardown(tty, &entry);
        remove_if_ours(path, entry.pid)?;
        remove_info(path);
        return Ok(false);
    }
    // SAFETY: the pid was just validated as our painter.
    unsafe {
        libc::kill(entry.pid as i32, libc::SIGTERM);
    }
    for _ in 0..100 {
        match read(path)? {
            // The painter cleaned up after itself.
            None => return Ok(true),
            // A newer painter replaced the entry: it is not ours to stop.
            Some(current) if current.pid != entry.pid => return Ok(true),
            Some(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    // Re-read before forcing: a concurrent start may have taken the slot while
    // SIGTERM was pending, and that new painter must survive this `--stop`.
    let Some(current) = read(path)? else {
        return Ok(true);
    };
    if current.pid != entry.pid || !is_live_painter(&current, path) {
        return Ok(true);
    }
    write_teardown(tty, &current);
    // SAFETY: still our painter after SIGTERM failed to stop it.
    unsafe {
        libc::kill(current.pid as i32, libc::SIGKILL);
    }
    remove_if_ours(path, current.pid)?;
    remove_info(path);
    Ok(true)
}

/// Drop the info column that sat beside a stopped painter's entry.
fn remove_info(registry_path: &Path) {
    let _ = std::fs::remove_file(registry_path.with_extension("info"));
}

/// Ask every live painter to exit and drop entries whose processes are gone.
pub fn stop_all() -> anyhow::Result<()> {
    let dir = runtime_root().join("painters");
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err).with_context(|| format!("reading {}", dir.display())),
    };
    for item in entries.flatten() {
        let path = item.path();
        if let Ok(Some(entry)) = read(&path) {
            if is_live_painter(&entry, &path) {
                // SAFETY: validated as our painter.
                unsafe {
                    libc::kill(entry.pid as i32, libc::SIGTERM);
                }
            } else {
                let _ = std::fs::remove_file(&path);
                remove_info(&path);
            }
        }
    }
    Ok(())
}

fn write_teardown(tty: &Path, entry: &Entry) {
    let Ok(mut file) = std::fs::OpenOptions::new().read(true).write(true).open(tty) else {
        return;
    };
    // The terminal may have shrunk since the entry was written; never address
    // rows that no longer exist.
    let (rows, strip) = match crate::tty::size(file.as_raw_fd()) {
        Ok((_, rows)) => {
            let strip = entry.strip.min(rows.saturating_sub(1)).max(1);
            (rows, strip)
        }
        Err(_) => (entry.rows, entry.strip),
    };
    let bytes = teardown_bytes(entry, rows, strip);
    let _ = file.write_all(&bytes).and_then(|()| file.flush());
}

/// The bytes that tear down the region `entry` describes.
pub fn teardown_bytes(entry: &Entry, rows: u16, strip: u16) -> Vec<u8> {
    match entry.mode {
        // A pinned block is ordinary output now: only the margins are restored.
        Mode::Pin => escape::pin_teardown().to_vec(),
        Mode::Bottom => escape::teardown(rows, strip),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fixture(pid: u32) -> Entry {
        Entry {
            pid,
            key: "k".into(),
            entry: "/e".into(),
            tty: "/dev/pts/3".into(),
            rows: 24,
            strip: 12,
            started_unix: 0,
            mode: Mode::Bottom,
            top: 0,
        }
    }

    #[test]
    fn a_legacy_entry_without_a_mode_is_a_bottom_strip() {
        let json = br#"{"pid":1,"key":"k","entry":"/e","tty":"/dev/pts/3","rows":24,
                       "strip":12,"started_unix":0}"#;
        let entry: Entry = serde_json::from_slice(json).unwrap();
        assert_eq!(entry.mode, Mode::Bottom);
        assert_eq!(entry.top, 0);
    }

    #[test]
    fn a_pinned_entry_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.json");
        let entry = Entry {
            mode: Mode::Pin,
            top: 7,
            ..fixture(4242)
        };
        write(&entry, &path).unwrap();
        assert_eq!(read(&path).unwrap(), Some(entry));
    }

    #[test]
    fn teardown_branches_on_the_mode() {
        let bottom = Entry {
            mode: Mode::Bottom,
            ..fixture(1)
        };
        assert_eq!(teardown_bytes(&bottom, 24, 12), escape::teardown(24, 12));
        let pin = Entry {
            mode: Mode::Pin,
            top: 7,
            ..fixture(1)
        };
        assert_eq!(
            teardown_bytes(&pin, 24, 12),
            escape::pin_teardown().to_vec()
        );
    }

    #[test]
    fn the_info_file_sits_beside_the_registry_entry() {
        let tty = Path::new("/dev/pts/3");
        assert_eq!(info_path(tty), path(tty).with_extension("info"));
    }

    #[test]
    fn tty_paths_become_safe_file_names() {
        assert_eq!(
            path_in(Path::new("/run"), Path::new("/dev/pts/3")),
            Path::new("/run/dev-pts-3.json")
        );
    }

    #[test]
    fn an_entry_round_trips_and_removal_checks_the_pid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.json");
        let entry = fixture(4242);
        write(&entry, &path).unwrap();
        assert_eq!(read(&path).unwrap(), Some(entry));
        remove_if_ours(&path, 4243).unwrap();
        assert!(path.exists());
        remove_if_ours(&path, 4242).unwrap();
        assert!(!path.exists());
        assert_eq!(read(&path).unwrap(), None);
    }

    #[test]
    fn the_cmdline_guard_requires_the_marker_and_our_registry() {
        let reg = Path::new("/run/asciifetch/x.json");
        let cmd = b"asciifetch\0__painter\0/e/frames\0/run/asciifetch/x.json\0";
        assert!(matches_cmdline(cmd, reg));
        assert!(!matches_cmdline(cmd, Path::new("/run/asciifetch/y.json")));
        assert!(!matches_cmdline(b"asciifetch\0other\0", reg));
    }

    #[test]
    fn a_process_that_is_not_our_painter_is_not_live() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.json");
        let mut entry = fixture(std::process::id());
        write(&entry, &path).unwrap();
        assert!(!is_live_painter(&entry, &path));
        entry.pid = u32::MAX;
        assert!(!is_live_painter(&entry, &path));
    }

    #[test]
    fn stopping_a_missing_entry_is_a_no_op() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!stop(&dir.path().join("none.json"), Path::new("/dev/pts/1")).unwrap());
    }
}
