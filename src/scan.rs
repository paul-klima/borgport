//! Workspace scanning and file indexes.
//!
//! An [`Index`] describes a tree: every path (relative, `/`-separated bytes)
//! with its type, size, mode, mtime and BLAKE3 content hash, plus the git refs
//! of any repositories inside it. Indexes are stored per version and per
//! machine workspace, which is what lets borgport answer "which version is on
//! this disk?" and plan a `get` without extracting anything.
//!
//! Scans are incremental like git's index: a file whose (size, mtime, inode,
//! ctime) is unchanged since the cached scan keeps its hash; only changed
//! files are re-read. FIFOs, sockets and devices are recorded but never
//! opened. Excluded paths (globs) are skipped entirely — the same globs are
//! handed to borg, so the index and the archive always agree.

use anyhow::{bail, Context, Result};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Relative path as raw bytes (file names need not be UTF-8).
pub type RelPath = Vec<u8>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    File,
    Dir,
    Symlink(Vec<u8>),
    /// FIFO, socket or device — recorded, never read.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub kind: Kind,
    pub size: u64,
    /// Modification time, nanoseconds since the epoch.
    pub mtime: i64,
    pub mode: u32,
    /// BLAKE3 of the content (regular files), when known.
    pub hash: Option<[u8; 32]>,
    // stat cache (only meaningful for the machine that scanned it)
    pub ino: u64,
    pub ctime: i64,
}

impl Entry {
    /// Same content and metadata that matters (type, mode, bytes / link
    /// target). mtime only counts when a hash is missing.
    pub fn same(&self, other: &Entry) -> bool {
        if self.kind != other.kind || self.mode != other.mode {
            return false;
        }
        match self.kind {
            Kind::File => {
                self.size == other.size
                    && match (self.hash, other.hash) {
                        (Some(a), Some(b)) => a == b,
                        // mtime 0 = unknown (an index rebuilt by `validate
                        // --repair` from borg's list): size is all we have.
                        _ => self.mtime == other.mtime || self.mtime == 0 || other.mtime == 0,
                    }
            }
            _ => true,
        }
    }
}

/// git refs of one repository: ref name → target (sha or `ref: …`).
pub type Refs = BTreeMap<String, String>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    pub entries: BTreeMap<RelPath, Entry>,
    /// git dir (relative path of a `.git` directory) → its refs.
    pub git: BTreeMap<RelPath, Refs>,
}

impl Index {
    /// Drop entries that the current excludes match (themselves or via a
    /// parent folder) — for indexes of versions saved before a pattern was
    /// added, so newly excluded paths are neither "changes" nor touched.
    pub fn without_excluded(mut self, ex: &Excludes) -> Index {
        self.entries.retain(|p, _| {
            let mut end = 0;
            loop {
                let next = p[end..].iter().position(|&c| c == b'/').map(|i| end + i);
                let prefix = &p[..next.unwrap_or(p.len())];
                if ex.matches(prefix) {
                    return false;
                }
                match next {
                    Some(i) => end = i + 1,
                    None => return true,
                }
            }
        });
        self
    }

    pub fn files(&self) -> usize {
        self.entries
            .values()
            .filter(|e| e.kind != Kind::Dir)
            .count()
    }
    pub fn bytes(&self) -> u64 {
        self.entries
            .values()
            .filter(|e| e.kind == Kind::File)
            .map(|e| e.size)
            .sum()
    }
}

/// Result of a scan.
pub struct Scan {
    pub index: Index,
    /// Unreadable files/dirs (they'd be skipped by borg too).
    pub warnings: Vec<String>,
}

/// Compiled exclude globs.
pub struct Excludes {
    set: GlobSet,
}

fn glob(p: &str) -> Result<globset::Glob> {
    GlobBuilder::new(p)
        .literal_separator(true)
        .build()
        .with_context(|| format!("invalid exclude pattern `{p}`"))
}

/// Check one exclude pattern (relative glob, no newline).
pub fn validate_glob(p: &str) -> Result<()> {
    if p.is_empty() || p.starts_with('/') || p.contains('\n') {
        bail!("invalid exclude pattern `{p}` (must be a relative glob like `**/build`)");
    }
    glob(p).map(|_| ())
}

impl Excludes {
    pub fn new(patterns: &[String]) -> Result<Excludes> {
        let mut b = GlobSetBuilder::new();
        for p in patterns {
            validate_glob(p)?;
            b.add(glob(p)?);
        }
        Ok(Excludes {
            set: b.build().context("building exclude set")?,
        })
    }

    pub fn matches(&self, rel: &[u8]) -> bool {
        self.set
            .is_match(Path::new(std::ffi::OsStr::from_bytes(rel)))
    }

    /// borg `--patterns-from` lines equivalent to these globs. `!` = exclude
    /// and don't descend; borg's `sh:` style has the same `*`/`**` semantics.
    pub fn borg_patterns(patterns: &[String]) -> String {
        patterns.iter().map(|p| format!("! sh:{p}\n")).collect()
    }
}

/// Scan `root`. `cache` (the previous scan of the same folder on this
/// machine) lets unchanged files keep their hash; `verify` ignores it.
pub fn scan(root: &Path, excludes: &Excludes, cache: Option<&Index>, verify: bool) -> Result<Scan> {
    let mut s = Scan {
        index: Index::default(),
        warnings: Vec::new(),
    };
    let md = fs::metadata(root).with_context(|| format!("reading {}", root.display()))?;
    if !md.is_dir() {
        bail!("{} is not a directory", root.display());
    }
    let cache = if verify { None } else { cache };
    let mut progress = crate::style::Progress::new("reading the folder");
    walk(root, Vec::new(), excludes, cache, &mut s, &mut progress)?;
    progress.done();
    s.index.git = crate::git::collect_refs(root, &s.index);
    Ok(s)
}

fn walk(
    root: &Path,
    rel: RelPath,
    ex: &Excludes,
    cache: Option<&Index>,
    s: &mut Scan,
    progress: &mut crate::style::Progress,
) -> Result<()> {
    crate::signals::check()?;
    let dir = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(std::ffi::OsStr::from_bytes(&rel))
    };
    let rd = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) => {
            s.warnings
                .push(format!("{}: cannot read directory ({e})", dir.display()));
            return Ok(());
        }
    };
    let mut children: Vec<_> = rd.flatten().collect();
    children.sort_by_key(|e| e.file_name());
    for entry in children {
        let mut child = rel.clone();
        if !child.is_empty() {
            child.push(b'/');
        }
        child.extend_from_slice(entry.file_name().as_bytes());
        if ex.matches(&child) {
            continue;
        }
        let path = entry.path();
        let md = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                s.warnings.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        let ft = md.file_type();
        let kind = if ft.is_dir() {
            Kind::Dir
        } else if ft.is_symlink() {
            Kind::Symlink(
                fs::read_link(&path)
                    .map(|t| t.as_os_str().as_bytes().to_vec())
                    .unwrap_or_default(),
            )
        } else if ft.is_file() {
            Kind::File
        } else {
            // FIFOs, sockets, devices: never transferred by `get`, so they
            // aren't tracked either (else they'd look deleted on other PCs).
            continue;
        };
        let mut e = Entry {
            size: if kind == Kind::File { md.len() } else { 0 },
            mtime: md.mtime() * 1_000_000_000 + md.mtime_nsec(),
            mode: md.mode() & 0o7777,
            hash: None,
            ino: md.ino(),
            ctime: md.ctime() * 1_000_000_000 + md.ctime_nsec(),
            kind,
        };
        if e.kind == Kind::File {
            let cached = cache.and_then(|c| c.entries.get(&child)).filter(|c| {
                c.kind == Kind::File
                    && c.size == e.size
                    && c.mtime == e.mtime
                    && c.ino == e.ino
                    && c.ctime == e.ctime
            });
            e.hash = match cached.and_then(|c| c.hash) {
                Some(h) => Some(h),
                None => match hash_file(&path) {
                    Ok(h) => Some(h),
                    Err(err) => {
                        s.warnings
                            .push(format!("{}: cannot read ({err})", path.display()));
                        None
                    }
                },
            };
        }
        let is_dir = e.kind == Kind::Dir;
        s.index.entries.insert(child.clone(), e);
        progress.tick(s.index.entries.len() as u64, "files");
        if is_dir {
            walk(root, child, ex, cache, s, progress)?;
        }
    }
    Ok(())
}

/// Streaming BLAKE3 of a regular file (constant memory).
pub fn hash_file(path: &Path) -> Result<[u8; 32]> {
    let mut f = fs::File::open(path)?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        crate::signals::check()?;
    }
    Ok(*h.finalize().as_bytes())
}

/// Display a relative path (lossy for non-UTF-8 names).
pub fn show(rel: &[u8]) -> String {
    String::from_utf8_lossy(rel).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn ex(p: &[&str]) -> Excludes {
        Excludes::new(&p.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn excludes_match_at_any_depth() {
        let e = ex(&["**/node_modules", "**/*.log"]);
        assert!(e.matches(b"node_modules"));
        assert!(e.matches(b"a/b/node_modules"));
        assert!(e.matches(b"x.log"));
        assert!(e.matches(b"d/x.log"));
        assert!(!e.matches(b"node_modules_x"));
        assert!(!e.matches(b"src/main.rs"));
        assert!(validate_glob("/abs").is_err());
        assert!(validate_glob("a[").is_err());
    }

    #[test]
    fn scan_skips_excluded_and_never_opens_fifos() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        fs::create_dir_all(r.join("sub/node_modules")).unwrap();
        fs::write(r.join("sub/node_modules/x"), "x").unwrap();
        fs::write(r.join("a.txt"), "hello").unwrap();
        symlink("a.txt", r.join("ln")).unwrap();
        symlink("missing", r.join("dangling")).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            r.join("fifo"),
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o644),
            0,
        )
        .unwrap();
        let s = scan(r, &ex(&["**/node_modules"]), None, false).unwrap();
        let keys: Vec<String> = s.index.entries.keys().map(|k| show(k)).collect();
        assert_eq!(keys, ["a.txt", "dangling", "ln", "sub"]);
        assert_eq!(
            s.index.entries[&b"a.txt".to_vec()].hash,
            Some(*blake3::hash(b"hello").as_bytes())
        );
    }

    #[test]
    fn incremental_scan_reuses_hashes_only_when_stat_matches() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        fs::write(r.join("f"), "one").unwrap();
        let first = scan(r, &ex(&[]), None, false).unwrap().index;
        // Poison the cached hash: an unchanged file keeps it (proves reuse) …
        let mut poisoned = first.clone();
        poisoned.entries.get_mut(b"f".as_slice()).unwrap().hash = Some([7; 32]);
        let again = scan(r, &ex(&[]), Some(&poisoned), false).unwrap().index;
        assert_eq!(again.entries[&b"f".to_vec()].hash, Some([7; 32]));
        // … while --verify re-hashes.
        let verified = scan(r, &ex(&[]), Some(&poisoned), true).unwrap().index;
        assert_eq!(verified, first);
    }

    #[test]
    fn same_ignores_mtime_when_hashes_known() {
        let a = Entry {
            kind: Kind::File,
            size: 1,
            mtime: 1,
            mode: 0o644,
            hash: Some([1; 32]),
            ino: 1,
            ctime: 1,
        };
        let mut b = a.clone();
        b.mtime = 99;
        b.ino = 5;
        assert!(a.same(&b));
        b.mode = 0o755;
        assert!(!a.same(&b));
    }
}
