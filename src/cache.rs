//! Content-addressed cache for rendered frames.
//!
//! An entry lives at `<root>/<key>/` and contains only `manifest.json` and
//! `frames/*.ansi`. The key covers the source bytes *and* the render options,
//! so a cache hit needs no probing or rendering.

use crate::manifest::Manifest;
use anyhow::{Context, Result};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Version of the on-disk entry layout; see [`Manifest::schema`].
pub const SCHEMA: u32 = 1;

const MANIFEST: &str = "manifest.json";
const FRAMES: &str = "frames";
const PARTIAL_SUFFIX: &str = ".partial";

/// Cache location: `$XDG_CACHE_HOME/asciifetch`, else `~/.cache/asciifetch`.
/// Never creates anything; callers create the directory when they commit.
pub fn root() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("asciifetch");
    }
    // On Linux `dirs::cache_dir()` is exactly `$HOME/.cache`.
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("asciifetch")
}

/// Cache key: 64 lowercase hex chars over the path, its length, its mtime and
/// the render options. Changes to the file (even same-size rewrites) miss.
pub fn key(path: &Path, opts: &str) -> Result<String> {
    let meta = fs::metadata(path).with_context(|| format!("failed to stat {}", path.display()))?;

    let mut hasher = blake3::Hasher::new();
    field(&mut hasher, path.to_string_lossy().as_bytes());
    field(&mut hasher, &meta.len().to_le_bytes());
    match mtime_nanos(&meta) {
        Some(nanos) => {
            field(&mut hasher, &[1]);
            field(&mut hasher, &nanos.to_le_bytes());
        }
        None => field(&mut hasher, &[0]),
    }
    field(&mut hasher, opts.as_bytes());

    Ok(hasher.finalize().to_hex().to_string())
}

/// Feed one length-prefixed field so adjacent fields can never collide
/// (`"ab"+"c"` must differ from `"a"+"bc"`).
fn field(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// Whole nanoseconds since the Unix epoch, negative before 1970.
fn mtime_nanos(meta: &fs::Metadata) -> Option<i128> {
    let modified = meta.modified().ok()?;
    Some(match modified.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    })
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn entry_dir(key: &str) -> PathBuf {
    entry_dir_at(&root(), key)
}

pub fn entry_dir_at(root: &Path, key: &str) -> PathBuf {
    root.join(key)
}

/// A valid entry, or `None` on a miss. Corrupt manifests are evicted rather
/// than propagated: a bad cache entry must never wedge the tool.
pub fn lookup(key: &str) -> Result<Option<Manifest>> {
    lookup_at(&root(), key)
}

fn lookup_at(root: &Path, key: &str) -> Result<Option<Manifest>> {
    // Never let a malformed key walk out of the root (and possibly delete it).
    if key.is_empty() || key.contains('/') || key.contains('\\') || key.contains("..") {
        return Ok(None);
    }
    let dir = entry_dir_at(root, key);
    let path = dir.join(MANIFEST);
    let raw = match fs::read(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("failed to read {}", path.display()));
        }
    };

    let manifest: Manifest = match serde_json::from_slice(&raw) {
        Ok(manifest) => manifest,
        Err(_) => {
            let _ = fs::remove_dir_all(&dir);
            return Ok(None);
        }
    };
    if manifest.schema != SCHEMA {
        return Ok(None);
    }

    let Ok(frames) = fs::read_dir(dir.join(FRAMES)) else {
        return Ok(None);
    };
    if !frames
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().ends_with(".ansi"))
    {
        return Ok(None);
    }
    Ok(Some(manifest))
}

/// Publish a fully rendered staging directory as the entry for `key`.
///
/// `staging` is consumed. The entry appears atomically: it is either absent,
/// the previous complete entry, or the new complete entry — never a partial
/// one that [`lookup`] would accept.
pub fn commit(key: &str, staging: &Path, manifest: &Manifest) -> Result<()> {
    commit_at(&root(), key, staging, manifest)
}

fn commit_at(root: &Path, key: &str, staging: &Path, manifest: &Manifest) -> Result<()> {
    write_manifest(&staging.join(MANIFEST), manifest)?;
    fs::create_dir_all(root)
        .with_context(|| format!("failed to create cache dir {}", root.display()))?;

    let dest = entry_dir_at(root, key);
    remove_dir_if_exists(&dest)?;

    // Fast path: same filesystem.
    if fs::rename(staging, &dest).is_ok() {
        return Ok(());
    }

    // Staging is usually a `TempDir` in /tmp while the cache may be on another
    // filesystem, where `rename(2)` fails with EXDEV. Copy into a sibling
    // `.partial` name, then rename that into place; the partial is never
    // visible as an entry.
    let partial = root.join(format!("{key}{PARTIAL_SUFFIX}"));
    remove_dir_if_exists(&partial)?;
    let copied = (|| -> Result<()> {
        copy_tree(staging, &partial)?;
        fs::rename(&partial, &dest)
            .with_context(|| format!("failed to move partial entry into {}", dest.display()))?;
        Ok(())
    })();

    if let Err(err) = copied {
        let _ = fs::remove_dir_all(&partial);
        return Err(err)
            .with_context(|| format!("failed to commit cache entry {key} to {}", dest.display()));
    }

    // The entry is in place; a leftover /tmp dir is not worth failing over.
    let _ = fs::remove_dir_all(staging);
    Ok(())
}

fn write_manifest(path: &Path, manifest: &Manifest) -> Result<()> {
    let mut json =
        serde_json::to_vec_pretty(manifest).context("failed to serialize cache manifest")?;
    json.push(b'\n');
    fs::write(path, json).with_context(|| format!("failed to write {}", path.display()))
}

fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst).with_context(|| format!("failed to create {}", dst.display()))?;
    for entry in fs::read_dir(src).with_context(|| format!("failed to read {}", src.display()))? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_tree(&entry.path(), &to)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), &to).with_context(|| {
                format!(
                    "failed to copy {} to {}",
                    entry.path().display(),
                    to.display()
                )
            })?;
        }
        // Entries contain only `manifest.json` and `frames/`; symlinks and
        // special files are deliberately not copied.
    }
    Ok(())
}

fn remove_dir_if_exists(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("failed to remove {}", path.display())),
    }
}

/// Refresh an entry's LRU position. Best effort: a missing entry is not an
/// error, and a corrupt one is left for [`lookup`] to evict.
pub fn touch(key: &str) -> Result<()> {
    touch_at(&root(), key)
}

fn touch_at(root: &Path, key: &str) -> Result<()> {
    let path = entry_dir_at(root, key).join(MANIFEST);
    let raw = match fs::read(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(err).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    let Ok(mut manifest) = serde_json::from_slice::<Manifest>(&raw) else {
        return Ok(());
    };

    manifest.last_used_unix = now_unix();
    write_manifest(&path, &manifest)?;
    fs::File::options()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_modified(SystemTime::now()))
        .with_context(|| format!("failed to refresh mtime of {}", path.display()))?;
    Ok(())
}

/// Delete least-recently-used entries until the cache fits in `max_bytes`.
/// Returns the number of bytes freed.
pub fn sweep(max_bytes: u64) -> Result<u64> {
    sweep_at(&root(), max_bytes)
}

fn sweep_at(root: &Path, max_bytes: u64) -> Result<u64> {
    struct Item {
        dir: PathBuf,
        size: u64,
        used: Option<SystemTime>,
    }

    let children = match fs::read_dir(root) {
        Ok(children) => children,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => {
            return Err(err).with_context(|| format!("failed to read {}", root.display()));
        }
    };

    let mut items = Vec::new();
    for child in children {
        let child = child?;
        if !child.file_type()?.is_dir() {
            continue;
        }
        if child
            .file_name()
            .to_string_lossy()
            .ends_with(PARTIAL_SUFFIX)
        {
            continue;
        }
        let dir = child.path();
        let size = dir_size(&dir)?;
        // A missing manifest sorts as oldest so abandoned dirs go first.
        let used = fs::metadata(dir.join(MANIFEST))
            .and_then(|meta| meta.modified())
            .ok();
        items.push(Item { dir, size, used });
    }

    // `None` sorts before `Some`, i.e. missing manifests are evicted first.
    items.sort_by_key(|item| item.used);

    let mut total: u64 = items.iter().map(|item| item.size).sum();
    let mut freed = 0u64;
    let newest = items.len().saturating_sub(1);
    for (index, item) in items.iter().enumerate() {
        if total <= max_bytes {
            break;
        }
        // Never delete the newest entry, even when it alone exceeds the cap:
        // that would leave nothing to show.
        if index == newest {
            break;
        }
        match fs::remove_dir_all(&item.dir) {
            Ok(()) => {
                total = total.saturating_sub(item.size);
                freed += item.size;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                total = total.saturating_sub(item.size);
                freed += item.size;
            }
            // Best effort: an unremovable entry must not abort the sweep.
            Err(_) => {}
        }
    }
    Ok(freed)
}

fn dir_size(dir: &Path) -> Result<u64> {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        for entry in
            fs::read_dir(&path).with_context(|| format!("failed to read {}", path.display()))?
        {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file() {
                total += entry.metadata()?.len();
            }
        }
    }
    Ok(total)
}

/// Remove the whole cache. Succeeds when it does not exist.
pub fn clear() -> Result<()> {
    remove_dir_if_exists(&root())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_manifest() -> crate::manifest::Manifest {
        crate::manifest::Manifest {
            schema: SCHEMA,
            frame_count: 1,
            fps: 10.0,
            cols: 80,
            rows: 24,
            source: "example.mp4".to_string(),
            converter: "chafa".to_string(),
            ffmpeg: "ffmpeg 7".to_string(),
            last_used_unix: 0,
        }
    }

    /// A staging dir on a different filesystem than `other`, if one exists.
    /// Uses the same trick the cross-device commit fallback relies on: `dev()`.
    fn staging_on_other_device(other: &std::path::Path) -> Option<tempfile::TempDir> {
        use std::os::unix::fs::MetadataExt;

        let want = std::fs::metadata(other).ok()?.dev();
        for base in ["/dev/shm", "/tmp", "/var/tmp"] {
            if let Ok(dir) = tempfile::tempdir_in(base) {
                let dev = std::fs::metadata(dir.path()).ok()?.dev();
                if dev != want {
                    return Some(dir);
                }
            }
        }
        None
    }

    #[test]
    fn key_is_stable_and_changes_with_options() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.mp4");
        std::fs::write(&f, b"x").unwrap();
        let a = key(&f, "w=40").unwrap();
        let b = key(&f, "w=40").unwrap();
        let c = key(&f, "w=60").unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    // The brief pins `filetime` for setting mtimes in tests; its convenience
    // wrapper is deprecated in favour of `std::fs::FileTimes` in newer releases.
    #[allow(deprecated)]
    #[test]
    fn sweep_removes_least_recently_used() {
        let dir = tempfile::tempdir().unwrap();
        for (name, size) in [("old", 4096u64), ("new", 4096u64)] {
            let p = entry_dir_at(dir.path(), name);
            std::fs::create_dir_all(p.join("frames")).unwrap();
            std::fs::write(p.join("frames/000001.ansi"), vec![b'x'; size as usize]).unwrap();
            std::fs::write(p.join("manifest.json"), b"{}").unwrap();
        }
        // make `old` older
        let old = entry_dir_at(dir.path(), "old").join("manifest.json");
        let t = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        filetime::set_file_mtime(&old, filetime::FileTime::from_system_time(t)).unwrap();

        // 4096-byte frame + 2-byte manifest per entry; only the oldest goes.
        let removed = sweep_at(dir.path(), 7000).unwrap();
        assert_eq!(removed, 4098);
        assert!(!entry_dir_at(dir.path(), "old").exists());
        assert!(entry_dir_at(dir.path(), "new").exists());
    }

    #[test]
    fn commit_survives_cross_filesystem_staging() {
        let cache_root = tempfile::tempdir().unwrap();
        let Some(staging) = staging_on_other_device(cache_root.path()) else {
            eprintln!("skipping cross-device commit test: only one filesystem available");
            return;
        };

        // A stale entry that commit must replace wholesale.
        let dest = entry_dir_at(cache_root.path(), "crossdev");
        std::fs::create_dir_all(dest.join("frames")).unwrap();
        std::fs::write(dest.join("stale.txt"), b"old").unwrap();

        std::fs::create_dir_all(staging.path().join("frames")).unwrap();
        std::fs::write(staging.path().join("frames/000001.ansi"), b"frame-one").unwrap();
        let manifest = fixture_manifest();

        commit_at(cache_root.path(), "crossdev", staging.path(), &manifest).unwrap();

        assert!(!staging.path().exists(), "staging should be consumed");
        assert_eq!(
            std::fs::read(dest.join("frames/000001.ansi")).unwrap(),
            b"frame-one"
        );
        assert!(
            !dest.join("stale.txt").exists(),
            "old entry must be replaced"
        );
        assert!(
            !entry_dir_at(cache_root.path(), "crossdev.partial").exists(),
            "no partial dir may survive"
        );
        assert_eq!(
            lookup_at(cache_root.path(), "crossdev").unwrap(),
            Some(manifest)
        );
    }

    #[test]
    fn corrupt_manifest_makes_lookup_return_none_and_removes_entry() {
        let cache_root = tempfile::tempdir().unwrap();
        let dest = entry_dir_at(cache_root.path(), "corrupt");
        std::fs::create_dir_all(dest.join("frames")).unwrap();
        std::fs::write(dest.join("frames/000001.ansi"), b"x").unwrap();
        std::fs::write(dest.join("manifest.json"), b"{ not json").unwrap();

        assert_eq!(lookup_at(cache_root.path(), "corrupt").unwrap(), None);
        assert!(!dest.exists(), "corrupt entry must be evicted");
    }
}
