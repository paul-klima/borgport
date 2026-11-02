//! Filesystem primitives shared by every command: crash-safe writes, the
//! stick-wide lock, tree removal through read-only directories, path
//! normalisation and the restore-target denylist.

use anyhow::{bail, Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// Write `data` to `path` atomically and durably: a fresh temp file next to
/// it (created exclusively, never through a symlink, with `mode`), fsync,
/// rename over the target, then fsync the directory so the rename itself
/// survives a pulled stick.
pub fn atomic_write(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let dir = path
        .parent()
        .with_context(|| format!("{} has no parent directory", path.display()))?;
    let name = path
        .file_name()
        .with_context(|| format!("{} has no file name", path.display()))?
        .to_string_lossy();
    let tmp = dir.join(format!(".{name}.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        f.write_all(data)
            .with_context(|| format!("writing {}", tmp.display()))?;
        f.sync_all()
            .with_context(|| format!("syncing {}", tmp.display()))?;
    }
    fs::rename(&tmp, path).with_context(|| format!("renaming into {}", path.display()))?;
    sync_dir(dir);
    Ok(())
}

/// Best-effort fsync of a directory (makes renames/creates durable).
pub fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Create `dir` (and parents) owner-only.
pub fn create_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("chmod {}", dir.display()))?;
    Ok(())
}

/// Exclusive lock on the whole stick, held for the lifetime of the guard.
///
/// Every command that changes the vault, config, meta data or a repo takes it,
/// so two terminals can never interleave read-modify-write cycles.
pub struct StickLock {
    _file: File,
}

impl StickLock {
    pub fn acquire(lock_path: &Path) -> Result<StickLock> {
        if let Some(dir) = lock_path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(lock_path)
            .with_context(|| format!("opening lock {}", lock_path.display()))?;
        let started = Instant::now();
        let mut told = false;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(StickLock { _file: file }),
                Err(fs::TryLockError::WouldBlock) => {
                    if !told {
                        eprintln!("waiting for another borgport command on this stick to finish …");
                        told = true;
                    }
                    if started.elapsed() > Duration::from_secs(120) {
                        bail!("another borgport command is still running on this stick (gave up after 2 min)");
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(fs::TryLockError::Error(e)) => {
                    return Err(e).with_context(|| format!("locking {}", lock_path.display()))
                }
            }
        }
    }
}

/// Unlink whatever is at `path` — file, symlink or whole tree — even through
/// read-only directories (which `fs::remove_dir_all` cannot). Missing is ok.
pub fn remove_entry(path: &Path) -> Result<()> {
    let md = match fs::symlink_metadata(path) {
        Ok(md) => md,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("reading metadata of {}", path.display())),
    };
    if !md.is_dir() {
        return fs::remove_file(path).with_context(|| format!("removing {}", path.display()));
    }
    ensure_writable_dir(path)?;
    for entry in fs::read_dir(path).with_context(|| format!("reading {}", path.display()))? {
        remove_entry(&entry?.path())?;
    }
    fs::remove_dir(path).with_context(|| format!("removing {}", path.display()))
}

/// Give the owner write+exec on `dir` so entries inside can be replaced.
pub fn ensure_writable_dir(dir: &Path) -> Result<()> {
    let mode = fs::metadata(dir)
        .with_context(|| format!("reading metadata of {}", dir.display()))?
        .permissions()
        .mode()
        & 0o7777;
    if mode & 0o300 != 0o300 {
        fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o300))
            .with_context(|| format!("making {} writable", dir.display()))?;
    }
    Ok(())
}

/// Expand a leading `~` (or `~/…`) against `$HOME`.
pub fn expand_tilde(p: &str) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match (p, home) {
        ("~", Some(h)) => h,
        (_, Some(h)) if p.starts_with("~/") => h.join(&p[2..]),
        _ => PathBuf::from(p),
    }
}

/// Absolute, lexically normalised form of a user-supplied path (`~`, relative
/// and `..` resolved; the path need not exist). Config always stores these,
/// so a later `cd` never changes what a project points at.
pub fn to_absolute(input: &str) -> Result<PathBuf> {
    let expanded = expand_tilde(input.trim());
    let abs = std::path::absolute(&expanded)
        .with_context(|| format!("resolving `{input}` to an absolute path"))?;
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    Ok(out)
}

/// `p` with symlinks resolved in its longest existing prefix (the rest may
/// not exist yet), so "inside the project?" checks can't be fooled.
pub fn resolve_existing(p: &Path) -> PathBuf {
    let mut head = p.to_path_buf();
    let mut tail = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(&head) {
            return tail.iter().rev().fold(real, |acc: PathBuf, c| acc.join(c));
        }
        match (head.file_name().map(|n| n.to_owned()), head.parent()) {
            (Some(n), Some(parent)) => {
                tail.push(n);
                head = parent.to_path_buf();
            }
            _ => return p.to_path_buf(),
        }
    }
}

/// Refuse paths that must never be a project folder or a restore target:
/// `/`, the home directory itself, system directories, and the stick (or
/// anything containing it). This is the guard that stops a restore from
/// ever wiping the stick or the system.
pub fn check_workspace_path(path: &Path, stick: &Path) -> Result<()> {
    const SYSTEM: &[&str] = &[
        "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/proc", "/run", "/sbin",
        "/sys", "/usr", "/var",
    ];
    if !path.is_absolute() {
        bail!("{} is not an absolute path", path.display());
    }
    if path == Path::new("/") {
        bail!("refusing to use `/` as a project folder");
    }
    if let Some(home) = std::env::var_os("HOME") {
        if path == Path::new(&home) {
            bail!("refusing to use your whole home directory ({}) as a project folder — pick a sub-folder", path.display());
        }
    }
    for s in SYSTEM {
        let s = Path::new(s);
        if path == s || path.starts_with(s) {
            bail!(
                "refusing to use system directory {} as a project folder",
                path.display()
            );
        }
    }
    let stick_real = fs::canonicalize(stick).unwrap_or_else(|_| stick.to_path_buf());
    let path_real = canonicalize_existing_prefix(path);
    if path_real.starts_with(&stick_real) || stick_real.starts_with(&path_real) {
        bail!(
            "refusing to use {} as a project folder: it overlaps the stick ({})",
            path.display(),
            stick.display()
        );
    }
    Ok(())
}

/// Canonicalize the longest existing prefix of `path` (symlinks resolved),
/// appending the not-yet-existing remainder lexically.
fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    while !existing.exists() {
        match existing.file_name() {
            Some(n) => rest.push(n.to_os_string()),
            None => break,
        }
        if !existing.pop() {
            break;
        }
    }
    let mut out = fs::canonicalize(&existing).unwrap_or(existing);
    for n in rest.into_iter().rev() {
        out.push(n);
    }
    out
}

/// Free bytes available to unprivileged users on the filesystem of `path`.
pub fn free_bytes(path: &Path) -> Option<u64> {
    let st = rustix::fs::statvfs(path).ok()?;
    Some(st.f_bavail.saturating_mul(st.f_frsize))
}

/// Total size of the filesystem holding `path`.
pub fn total_bytes(path: &Path) -> Option<u64> {
    let st = rustix::fs::statvfs(path).ok()?;
    Some(st.f_blocks.saturating_mul(st.f_frsize))
}

/// Apparent size of everything below `dir` (files only; symlinks not followed).
pub fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    let Ok(rd) = fs::read_dir(dir) else { return 0 };
    for entry in rd.flatten() {
        let Ok(md) = entry.metadata() else { continue };
        if md.is_dir() {
            total += dir_size(&entry.path());
        } else if md.is_file() {
            total += md.len();
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_and_sets_mode() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("f");
        atomic_write(&p, b"one", 0o600).unwrap();
        atomic_write(&p, b"two", 0o600).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // no temp files left behind
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 1);
    }

    #[test]
    fn to_absolute_normalises() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(to_absolute("a/../b").unwrap(), cwd.join("b"));
        assert_eq!(to_absolute("/x/./y/").unwrap(), PathBuf::from("/x/y"));
        if let Some(h) = std::env::var_os("HOME") {
            assert_eq!(to_absolute("~/p").unwrap(), PathBuf::from(h).join("p"));
        }
    }

    #[test]
    fn denylist_blocks_dangerous_targets() {
        let t = tempfile::tempdir().unwrap();
        let stick = t.path().join("stick/borgport");
        fs::create_dir_all(&stick).unwrap();
        assert!(check_workspace_path(Path::new("/"), &stick).is_err());
        assert!(check_workspace_path(Path::new("/etc/x"), &stick).is_err());
        assert!(check_workspace_path(&stick, &stick).is_err());
        assert!(check_workspace_path(&stick.join("repos"), &stick).is_err());
        assert!(
            check_workspace_path(t.path(), &stick).is_err(),
            "ancestor of stick"
        );
        assert!(check_workspace_path(&t.path().join("proj"), &stick).is_ok());
    }

    #[test]
    fn remove_entry_handles_read_only_dirs() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("a/b");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("f"), "x").unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o555)).unwrap();
        remove_entry(&t.path().join("a")).unwrap();
        assert!(!t.path().join("a").exists());
        remove_entry(&t.path().join("a")).unwrap();
    }

    #[test]
    fn lock_is_exclusive_within_process() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("lock");
        let _a = StickLock::acquire(&p).unwrap();
        let f = OpenOptions::new().write(true).open(&p).unwrap();
        assert!(matches!(f.try_lock(), Err(fs::TryLockError::WouldBlock)));
    }
}
