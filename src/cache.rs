//! Content-addressed cache for rendered frames.
//!
//! An entry lives at `<root>/<key>/` and contains only `manifest.json` and
//! `frames/*.ansi`. The key covers the source bytes *and* the render options,
//! so a cache hit needs no probing or rendering.

use crate::manifest::Manifest;
use anyhow::{Context, Result};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
/// the caller's fingerprint (render options plus tool versions). Changes to the
/// file (even same-size rewrites) miss. The caller passes an absolute path so
/// the same file has one identity regardless of the working directory.
pub fn key(path: &Path, opts: &str) -> Result<String> {
    let meta = fs::metadata(path).with_context(|| format!("failed to stat {}", path.display()))?;

    let mut hasher = blake3::Hasher::new();
    // Hash the raw path bytes: `to_string_lossy` would fold distinct
    // non-UTF-8 paths onto the same replacement-character string.
    field(&mut hasher, path.as_os_str().as_bytes());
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

/// A key must be a plain single path component: never let a malformed key walk
/// out of the root (and possibly delete it).
fn valid_key(key: &str) -> bool {
    !key.is_empty() && !key.contains('/') && !key.contains('\\') && !key.contains("..")
}

fn lookup_at(root: &Path, key: &str) -> Result<Option<Manifest>> {
    if !valid_key(key) {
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
        // Written under an older layout: treat it as a miss and evict it so the
        // sweep does not keep paying for it.
        let _ = fs::remove_dir_all(&dir);
        return Ok(None);
    }

    let Ok(frames) = fs::read_dir(dir.join(FRAMES)) else {
        return Ok(None);
    };
    let has_frame = frames.flatten().any(|entry| {
        entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
            && entry.file_name().to_string_lossy().ends_with(".ansi")
    });
    if !has_frame {
        return Ok(None);
    }
    Ok(Some(manifest))
}

/// Publish a fully rendered staging directory as the entry for `key`.
///
/// `staging` is consumed. The entry is never observable as a partial one that
/// [`lookup`] would accept. An existing entry for the same key is removed
/// first, so a crash between that removal and the rename leaves no entry —
/// self-healing on the next run, but not preserving the old frames.
pub fn commit(key: &str, staging: &Path, manifest: &Manifest) -> Result<()> {
    commit_at(&root(), key, staging, manifest)
}

fn commit_at(root: &Path, key: &str, staging: &Path, manifest: &Manifest) -> Result<()> {
    if !valid_key(key) {
        anyhow::bail!("refusing to commit under invalid cache key {key:?}");
    }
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
    if !valid_key(key) {
        return Ok(());
    }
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
    match write_manifest_atomic(&path, &manifest) {
        Ok(()) => Ok(()),
        // The entry vanished underneath us: not an error for a best-effort
        // LRU refresh.
        Err(err) if is_not_found(&err) => Ok(()),
        Err(err) => Err(err),
    }
}

/// Replace a manifest atomically so a concurrent `lookup` never reads a
/// truncated file and evicts a live entry.
fn write_manifest_atomic(path: &Path, manifest: &Manifest) -> Result<()> {
    let tmp = path.with_file_name(format!("manifest.json.{}.tmp", std::process::id()));
    write_manifest(&tmp, manifest)?;
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(err).with_context(|| format!("failed to replace {}", path.display()))
        }
    }
}

/// Does this error chain end in `ErrorKind::NotFound`?
fn is_not_found(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|err| err.kind() == io::ErrorKind::NotFound)
    })
}

/// Delete least-recently-used entries until the cache fits in `max_bytes`.
/// Returns the number of bytes freed. `protect` names the entries in use (the
/// one about to be used plus any a live painter is playing); they must survive
/// even if they are not the newest.
pub fn sweep(max_bytes: u64, protect: &[&str]) -> Result<u64> {
    sweep_at(&root(), max_bytes, protect)
}

/// Partial entries are only transient during [`commit`]; anything this old was
/// abandoned by a crashed or interrupted commit.
const PARTIAL_MAX_AGE: Duration = Duration::from_secs(3600);

fn sweep_at(root: &Path, max_bytes: u64, protect: &[&str]) -> Result<u64> {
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

    let now = SystemTime::now();
    let mut items = Vec::new();
    for child in children {
        // One unreadable child must not abort the sweep.
        let Ok(child) = child else {
            continue;
        };
        let Ok(file_type) = child.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let dir = child.path();
        if child
            .file_name()
            .to_string_lossy()
            .ends_with(PARTIAL_SUFFIX)
        {
            // Not an entry, and never counted as freed space: it may belong to
            // a commit that is still running. Only old ones are abandoned.
            let stale = fs::metadata(&dir)
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > PARTIAL_MAX_AGE);
            if stale {
                let _ = fs::remove_dir_all(&dir);
            }
            continue;
        }
        let Some(size) = dir_size(&dir) else {
            continue;
        };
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
        // that would leave nothing to show. Likewise keep the entry this run
        // is about to use.
        if index == newest {
            break;
        }
        let is_protected = protect.iter().any(|key| {
            item.dir
                .file_name()
                .is_some_and(|name| name == std::ffi::OsStr::new(key))
        });
        if is_protected {
            continue;
        }
        match fs::remove_dir_all(&item.dir) {
            Ok(()) => {
                total = total.saturating_sub(item.size);
                freed += item.size;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // Vanished before we got to it: we freed nothing.
                total = total.saturating_sub(item.size);
            }
            // Best effort: an unremovable entry must not abort the sweep.
            Err(_) => {}
        }
    }
    Ok(freed)
}

/// Total size of the regular files under `dir`, skipping anything unreadable.
/// `None` only when `dir` itself cannot be listed.
fn dir_size(dir: &Path) -> Option<u64> {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let entries = match fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(_) if path == dir => return None,
            Err(_) => continue,
        };
        for entry in entries {
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file()
                && let Ok(meta) = entry.metadata()
            {
                total += meta.len();
            }
        }
    }
    Some(total)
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
        assert_eq!(a.len(), 64, "key must be 64 hex chars: {a:?}");
        assert!(
            a.chars()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()),
            "key must be lowercase hex: {a:?}"
        );
    }

    #[test]
    fn key_hashes_raw_path_bytes() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let dir = tempfile::tempdir().unwrap();
        // Same length, same bytes once lossily converted, different raw bytes.
        let a = dir.path().join(OsStr::from_bytes(b"a\xff.bin"));
        let b = dir.path().join(OsStr::from_bytes(b"a\xfe.bin"));
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&b, b"x").unwrap();
        // Equal mtimes so only the path bytes can distinguish them.
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        set_mtime(&a, t);
        set_mtime(&b, t);

        assert_ne!(key(&a, "").unwrap(), key(&b, "").unwrap());
    }

    /// Set a path's mtime without the deprecated `filetime` convenience API.
    fn set_mtime(path: &std::path::Path, time: std::time::SystemTime) {
        // `File::open` works for directories too; `futimens` needs no write fd.
        let file = std::fs::File::open(path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(time))
            .unwrap();
    }

    /// Build a cache entry under `root` with one `frame_size`-byte frame.
    fn make_entry(root: &std::path::Path, name: &str, frame_size: usize) {
        let p = entry_dir_at(root, name);
        std::fs::create_dir_all(p.join("frames")).unwrap();
        std::fs::write(p.join("frames/000001.ansi"), vec![b'x'; frame_size]).unwrap();
        std::fs::write(p.join("manifest.json"), b"{}").unwrap();
    }

    fn age_path(path: &std::path::Path, secs: u64) {
        let t = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
        set_mtime(path, t);
    }

    #[test]
    fn sweep_never_deletes_a_single_oversized_entry() {
        let dir = tempfile::tempdir().unwrap();
        make_entry(dir.path(), "huge", 4096);

        let freed = sweep_at(dir.path(), 100, &[]).unwrap();

        assert_eq!(freed, 0, "the only entry must survive even over the cap");
        assert!(entry_dir_at(dir.path(), "huge").exists());
    }

    #[test]
    fn sweep_ignores_partial_children() {
        let dir = tempfile::tempdir().unwrap();
        make_entry(dir.path(), "live", 4096);
        let partial = dir.path().join(format!("dead{PARTIAL_SUFFIX}"));
        std::fs::create_dir_all(partial.join("frames")).unwrap();
        std::fs::write(partial.join("frames/000001.ansi"), vec![b'x'; 4096]).unwrap();

        // Exactly the live entry's size: a counted partial would force an eviction.
        let freed = sweep_at(dir.path(), 4098, &[]).unwrap();

        assert_eq!(freed, 0, "partial bytes must not count toward the total");
        assert!(entry_dir_at(dir.path(), "live").exists());
        assert!(
            partial.exists(),
            "a fresh partial may belong to a live commit"
        );
    }

    #[test]
    fn sweep_removes_stale_partials_without_counting_them() {
        let dir = tempfile::tempdir().unwrap();
        make_entry(dir.path(), "live", 4096);
        let stale = dir.path().join(format!("stale{PARTIAL_SUFFIX}"));
        std::fs::create_dir_all(stale.join("frames")).unwrap();
        std::fs::write(stale.join("frames/000001.ansi"), vec![b'x'; 4096]).unwrap();
        age_path(&stale, 7200);

        let freed = sweep_at(dir.path(), u64::MAX, &[]).unwrap();

        assert_eq!(freed, 0, "partial cleanup is not freed cache space");
        assert!(!stale.exists(), "abandoned partial must be removed");
        assert!(entry_dir_at(dir.path(), "live").exists());
    }

    #[test]
    fn sweep_evicts_missing_manifest_before_newer_valid_entry() {
        let dir = tempfile::tempdir().unwrap();
        make_entry(dir.path(), "valid", 4096);
        let orphan = entry_dir_at(dir.path(), "orphan");
        std::fs::create_dir_all(orphan.join("frames")).unwrap();
        std::fs::write(orphan.join("frames/000001.ansi"), vec![b'x'; 4096]).unwrap();
        // No manifest: sorts as oldest regardless of mtime.
        age_path(&orphan, 0);

        // One entry must go; `orphan` is the only candidate.
        let freed = sweep_at(dir.path(), 5000, &[]).unwrap();

        assert_eq!(freed, 4096);
        assert!(!orphan.exists(), "manifest-less dir goes first");
        assert!(entry_dir_at(dir.path(), "valid").exists());
    }

    #[test]
    fn sweep_ignores_plain_files_under_root() {
        let dir = tempfile::tempdir().unwrap();
        let stray = dir.path().join("stray.txt");
        std::fs::write(&stray, b"not an entry").unwrap();

        let freed = sweep_at(dir.path(), 0, &[]).unwrap();

        assert_eq!(freed, 0);
        assert!(stray.exists(), "non-directory children are not entries");
    }

    #[test]
    fn commit_moves_staging_on_the_same_filesystem() {
        let cache_root = tempfile::tempdir().unwrap();
        let staging_parent = tempfile::tempdir_in(cache_root.path()).unwrap();
        let staging = staging_parent.path().join("stage");
        std::fs::create_dir_all(staging.join("frames")).unwrap();
        std::fs::write(staging.join("frames/000001.ansi"), b"frame-one").unwrap();
        let manifest = fixture_manifest();

        commit_at(cache_root.path(), "samefs", &staging, &manifest).unwrap();

        assert!(!staging.exists(), "staging should be consumed");
        assert_eq!(
            std::fs::read(entry_dir_at(cache_root.path(), "samefs").join("frames/000001.ansi"))
                .unwrap(),
            b"frame-one"
        );
        assert!(
            !entry_dir_at(cache_root.path(), "samefs.partial").exists(),
            "the fast path must not leave a partial"
        );
        assert_eq!(
            lookup_at(cache_root.path(), "samefs").unwrap(),
            Some(manifest)
        );
    }

    #[test]
    fn commit_rejects_keys_that_escape_the_root() {
        let cache_root = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(staging.path().join("frames")).unwrap();
        std::fs::write(staging.path().join("frames/000001.ansi"), b"x").unwrap();
        let manifest = fixture_manifest();

        for key in ["", "..", "../escape", "a/b", "a\\b"] {
            assert!(
                commit_at(cache_root.path(), key, staging.path(), &manifest).is_err(),
                "key {key:?} must be rejected"
            );
        }
        assert!(
            std::fs::read_dir(cache_root.path())
                .unwrap()
                .next()
                .is_none(),
            "nothing may be created for a bad key"
        );
    }

    #[test]
    fn touch_is_best_effort_and_refreshes_last_used() {
        let dir = tempfile::tempdir().unwrap();

        // Missing entry and malformed key are both fine.
        assert!(touch_at(dir.path(), "missing").is_ok());
        assert!(touch_at(dir.path(), "..").is_ok());

        make_entry(dir.path(), "entry", 4);
        let manifest_path = entry_dir_at(dir.path(), "entry").join("manifest.json");
        let before = fixture_manifest();
        std::fs::write(&manifest_path, serde_json::to_vec(&before).unwrap()).unwrap();

        touch_at(dir.path(), "entry").unwrap();

        let after: Manifest =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        assert!(after.last_used_unix > before.last_used_unix);
    }

    #[test]
    fn stale_schema_is_evicted_on_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let dest = entry_dir_at(dir.path(), "oldschema");
        std::fs::create_dir_all(dest.join("frames")).unwrap();
        std::fs::write(dest.join("frames/000001.ansi"), b"x").unwrap();
        let mut manifest = fixture_manifest();
        manifest.schema = SCHEMA + 1;
        std::fs::write(
            dest.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        assert_eq!(lookup_at(dir.path(), "oldschema").unwrap(), None);
        assert!(!dest.exists(), "stale-schema entry must be evicted");
    }

    #[test]
    fn lookup_ignores_directories_named_like_frames() {
        let dir = tempfile::tempdir().unwrap();
        let dest = entry_dir_at(dir.path(), "dirframe");
        std::fs::create_dir_all(dest.join("frames/000001.ansi")).unwrap();
        std::fs::write(
            dest.join("manifest.json"),
            serde_json::to_vec(&fixture_manifest()).unwrap(),
        )
        .unwrap();

        assert_eq!(lookup_at(dir.path(), "dirframe").unwrap(), None);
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
        let removed = sweep_at(dir.path(), 7000, &[]).unwrap();
        assert_eq!(removed, 4098);
        assert!(!entry_dir_at(dir.path(), "old").exists());
        assert!(entry_dir_at(dir.path(), "new").exists());
    }

    #[allow(deprecated)]
    #[test]
    fn sweep_keeps_the_entry_about_to_be_used() {
        let dir = tempfile::tempdir().unwrap();
        for (name, size) in [("old", 4096u64), ("new", 4096u64)] {
            let p = entry_dir_at(dir.path(), name);
            std::fs::create_dir_all(p.join("frames")).unwrap();
            std::fs::write(p.join("frames/000001.ansi"), vec![b'x'; size as usize]).unwrap();
            std::fs::write(p.join("manifest.json"), b"{}").unwrap();
        }
        let old = entry_dir_at(dir.path(), "old").join("manifest.json");
        let t = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        filetime::set_file_mtime(&old, filetime::FileTime::from_system_time(t)).unwrap();

        // Over the cap, but `old` is the entry this run will use: keep it and
        // give up on freeing rather than delete it.
        let removed = sweep_at(dir.path(), 7000, &["old"]).unwrap();
        assert_eq!(removed, 0);
        assert!(entry_dir_at(dir.path(), "old").exists());
        assert!(entry_dir_at(dir.path(), "new").exists());
    }

    #[allow(deprecated)]
    #[test]
    fn sweep_keeps_every_protected_key() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["old", "mid", "new"] {
            let p = entry_dir_at(dir.path(), name);
            std::fs::create_dir_all(p.join("frames")).unwrap();
            std::fs::write(p.join("frames/000001.ansi"), vec![b'x'; 4096]).unwrap();
            std::fs::write(p.join("manifest.json"), b"{}").unwrap();
        }
        // old is oldest, mid next, new is newest
        for (name, age) in [("old", 7200u64), ("mid", 3600u64)] {
            let manifest = entry_dir_at(dir.path(), name).join("manifest.json");
            let t = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
            filetime::set_file_mtime(&manifest, filetime::FileTime::from_system_time(t)).unwrap();
        }

        // Three 4098-byte entries, cap below the total: both older entries would
        // normally be evicted, but every protected key survives.
        let removed = sweep_at(dir.path(), 8000, &["old", "mid"]).unwrap();
        assert_eq!(removed, 0);
        for name in ["old", "mid", "new"] {
            assert!(
                entry_dir_at(dir.path(), name).exists(),
                "{name} was evicted"
            );
        }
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
