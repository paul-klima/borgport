//! Temporary space for plaintext data (extracted files, keyfiles).
//!
//! Plaintext never touches the host's disk: we use RAM (tmpfs) when it has
//! room for the job (with 20 % headroom), otherwise `state/tmp` on the
//! encrypted stick. Every directory is per-process, owner-only, removed on
//! drop and on Ctrl-C, and stale ones from crashed runs are swept at startup.

use anyhow::{bail, Context, Result};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::fsutil;

/// Owner-only runtime directory in tmpfs (`$XDG_RUNTIME_DIR/borgport`, or a
/// per-uid directory in `/dev/shm`). Ownership is verified so another user
/// can't pre-create it and have us write secrets into their directory.
pub fn runtime_dir() -> Result<PathBuf> {
    let uid = rustix::process::getuid().as_raw();
    let dir = match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        Some(p) if p.is_dir() => p.join("borgport"),
        _ => PathBuf::from(format!("/dev/shm/borgport-{uid}")),
    };
    fsutil::create_private_dir(&dir)?;
    let md = fs::symlink_metadata(&dir).with_context(|| format!("checking {}", dir.display()))?;
    if md.file_type().is_symlink() || md.uid() != uid {
        bail!(
            "{} is not owned by you (or is a symlink) — refusing to store secrets there",
            dir.display()
        );
    }
    Ok(dir)
}

/// tmpfs candidates in order of preference.
fn ram_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(d) = runtime_dir() {
        v.push(d.join("tmp"));
    }
    let uid = rustix::process::getuid().as_raw();
    v.push(PathBuf::from(format!("/dev/shm/borgport-{uid}/tmp")));
    v
}

/// A per-process temp directory, removed on drop.
pub struct TmpDir {
    path: PathBuf,
    pub in_ram: bool,
}

impl TmpDir {
    /// Create a temp dir able to hold `needed` bytes: RAM if possible, else
    /// `<stick>/state/tmp`.
    pub fn new(stick: &Path, needed: u64) -> Result<TmpDir> {
        let want = needed.saturating_add(needed / 5).max(1 << 20);
        for base in ram_candidates() {
            if fsutil::create_private_dir(&base).is_err() {
                continue;
            }
            if fsutil::free_bytes(&base).is_some_and(|f| f >= want) {
                return Self::create_in(&base, true);
            }
        }
        let base = stick.join("state/tmp");
        fsutil::create_private_dir(&base)?;
        match fsutil::free_bytes(&base) {
            Some(f) if f < want => bail!(
                "not enough temporary space: need {} but RAM and the stick only have {} free",
                crate::output::bytes(want),
                crate::output::bytes(f)
            ),
            _ => Self::create_in(&base, false),
        }
    }

    /// A small temp dir in RAM only (keyfiles, pattern files).
    pub fn secret() -> Result<TmpDir> {
        let base = runtime_dir()?.join("tmp");
        fsutil::create_private_dir(&base)?;
        Self::create_in(&base, true)
    }

    fn create_in(base: &Path, in_ram: bool) -> Result<TmpDir> {
        let path = base.join(format!("{}-{}", std::process::id(), random_suffix()));
        fsutil::create_private_dir(&path)?;
        crate::signals::register_cleanup(&path);
        Ok(TmpDir { path, in_ram })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = fsutil::remove_entry(&self.path);
        crate::signals::unregister_cleanup(&self.path);
    }
}

fn random_suffix() -> String {
    let mut b = [0u8; 6];
    let _ = crate::util::fill_random(&mut b);
    crate::util::hex(&b)
}

/// Remove temp dirs left behind by processes that no longer exist (crash,
/// SIGKILL, pulled stick). Called at startup; failures are ignored.
pub fn sweep(stick: Option<&Path>) {
    let mut bases = ram_candidates();
    if let Some(s) = stick {
        bases.push(s.join("state/tmp"));
    }
    for base in bases {
        let Ok(rd) = fs::read_dir(&base) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(pid) = name.split('-').next().and_then(|p| p.parse::<i32>().ok()) else {
                continue;
            };
            if !Path::new(&format!("/proc/{pid}")).exists() {
                let _ = fsutil::remove_entry(&entry.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmpdir_is_private_and_removed() {
        let t = tempfile::tempdir().unwrap();
        let p;
        {
            let d = TmpDir::new(t.path(), 10).unwrap();
            p = d.path().to_path_buf();
            let mode = fs::metadata(&p).unwrap().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        assert!(!p.exists());
    }

    #[test]
    fn sweep_removes_dead_pid_dirs() {
        let t = tempfile::tempdir().unwrap();
        let base = t.path().join("state/tmp");
        fs::create_dir_all(base.join("999999999-abc")).unwrap();
        fs::create_dir_all(base.join(format!("{}-live", std::process::id()))).unwrap();
        sweep(Some(t.path()));
        assert!(!base.join("999999999-abc").exists());
        assert!(base.join(format!("{}-live", std::process::id())).exists());
    }
}
