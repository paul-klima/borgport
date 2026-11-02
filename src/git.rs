//! Git awareness (read-only, no git binary needed for the core logic).
//!
//! `.git` directories are backed up and restored like any files, but for
//! *change detection* their internals are noise (index, logs, FETCH_HEAD,
//! object repacks change all the time). What matters is the refs: a new local
//! commit, branch, tag or stash means "changed here", so `get` won't
//! overwrite unsaved commits. Refs are compared semantically (loose refs and
//! packed-refs merged), so `git pack-refs` isn't a change either.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::scan::{Index, Kind, Refs, RelPath};

/// Path inside a `.git` dir, relative to it (`None` if not inside one).
fn inside_git(rel: &[u8]) -> Option<&[u8]> {
    let mut offset = 0;
    for part in rel.split(|&b| b == b'/') {
        let next = offset + part.len() + 1;
        if part == b".git" {
            return Some(if next <= rel.len() { &rel[next..] } else { b"" });
        }
        offset = next;
    }
    None
}

/// Files inside `.git` that don't count as a local change. Everything except
/// `config`, `hooks/`, `info/` and `description` (refs are compared
/// semantically instead of as files).
pub fn is_noise(rel: &[u8]) -> bool {
    match inside_git(rel) {
        None => false,
        Some(b"") => false, // the .git dir entry itself
        Some(inner) => {
            !(inner == b"config"
                || inner == b"description"
                || inner.starts_with(b"hooks/")
                || inner == b"hooks"
                || (inner.starts_with(b"info/") && !is_generated_info(inner))
                || inner == b"info")
        }
    }
}

/// `.git/info/refs` and `info/packs` are rewritten by `git gc` /
/// update-server-info; `info/exclude` etc. are the user's.
fn is_generated_info(inner: &[u8]) -> bool {
    inner == b"info/refs" || inner == b"info/packs"
}

/// Incoming changes worth a warning: hooks and config run code / redirect
/// remotes on this machine.
pub fn is_sensitive(rel: &[u8]) -> bool {
    matches!(inside_git(rel), Some(inner) if inner == b"config" || inner.starts_with(b"hooks/"))
}

/// Refs that represent local work (HEAD, branches, tags, stash). Remote
/// tracking refs change on every fetch and are not local work.
fn is_work_ref(name: &str) -> bool {
    name == "HEAD"
        || name.starts_with("refs/heads/")
        || name.starts_with("refs/tags/")
        || name == "refs/stash"
}

/// Read the refs of every `.git` directory listed in `index`.
pub fn collect_refs(root: &Path, index: &Index) -> BTreeMap<RelPath, Refs> {
    let mut out = BTreeMap::new();
    for (rel, e) in &index.entries {
        if e.kind != Kind::Dir || !rel.ends_with(b".git") {
            continue;
        }
        let name_is_git = rel == b".git" || rel.ends_with(b"/.git");
        if !name_is_git {
            continue;
        }
        let dir = root.join(std::ffi::OsStr::from_bytes(rel));
        out.insert(rel.clone(), read_refs(&dir));
    }
    out
}

fn read_refs(git_dir: &Path) -> Refs {
    let mut refs = Refs::new();
    if let Ok(packed) = fs::read_to_string(git_dir.join("packed-refs")) {
        for line in packed.lines() {
            if line.starts_with('#') || line.starts_with('^') {
                continue;
            }
            if let Some((sha, name)) = line.split_once(' ') {
                if is_work_ref(name) {
                    refs.insert(name.to_string(), sha.to_string());
                }
            }
        }
    }
    loose(git_dir, &git_dir.join("refs"), &mut refs);
    if let Ok(head) = fs::read_to_string(git_dir.join("HEAD")) {
        refs.insert("HEAD".into(), head.trim().to_string());
    }
    refs
}

fn loose(git_dir: &Path, dir: &Path, refs: &mut Refs) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            loose(git_dir, &p, refs);
        } else if let (Ok(rel), Ok(v)) = (p.strip_prefix(git_dir), fs::read_to_string(&p)) {
            let name = rel.to_string_lossy().into_owned();
            if is_work_ref(&name) {
                refs.insert(name, v.trim().to_string());
            }
        }
    }
}

/// Human summary of ref differences `from` → `to` (one line per changed ref).
pub fn refs_diff(from: &BTreeMap<RelPath, Refs>, to: &BTreeMap<RelPath, Refs>) -> Vec<String> {
    let mut out = Vec::new();
    let empty = Refs::new();
    let dirs: std::collections::BTreeSet<&RelPath> = from.keys().chain(to.keys()).collect();
    for d in dirs {
        let a = from.get(d).unwrap_or(&empty);
        let b = to.get(d).unwrap_or(&empty);
        let repo = match d.strip_suffix(b"/.git") {
            Some(p) => format!("{}: ", String::from_utf8_lossy(p)),
            None => String::new(),
        };
        let names: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
        for n in names {
            let short = |v: Option<&String>| match v {
                None => "∅".to_string(),
                Some(s) if s.starts_with("ref: ") => s[5..].to_string(),
                Some(s) => s.chars().take(8).collect(),
            };
            let (x, y) = (a.get(n), b.get(n));
            if x != y {
                let label = n.strip_prefix("refs/heads/").unwrap_or(n);
                out.push(format!("{repo}{label}: {} → {}", short(x), short(y)));
            }
        }
    }
    out
}

/// Unpushed commit counts per repository (needs the git binary; best effort).
pub fn unpushed(root: &Path, index: &Index) -> Vec<String> {
    let mut out = Vec::new();
    if !crate::util::which("git") {
        return out;
    }
    for rel in index.git.keys() {
        let work = match rel.strip_suffix(b"/.git") {
            Some(p) => root.join(std::ffi::OsStr::from_bytes(p)),
            None => root.to_path_buf(),
        };
        let res = Command::new("git")
            .args(["rev-list", "--count", "@{upstream}..HEAD"])
            .current_dir(&work)
            .stderr(Stdio::null())
            .output();
        if let Ok(o) = res {
            let n: u64 = String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse()
                .unwrap_or(0);
            if o.status.success() && n > 0 {
                let name = match rel.strip_suffix(b"/.git") {
                    Some(p) => String::from_utf8_lossy(p).into_owned(),
                    None => "repo".into(),
                };
                out.push(format!(
                    "{name}: {n} commit(s) not pushed to the git remote"
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_classification() {
        assert!(is_noise(b".git/index"));
        assert!(is_noise(b".git/objects/ab/cdef"));
        assert!(is_noise(b".git/logs/HEAD"));
        assert!(is_noise(b"sub/.git/FETCH_HEAD"));
        assert!(
            is_noise(b".git/refs/heads/main"),
            "refs compared semantically"
        );
        assert!(!is_noise(b".git/config"));
        assert!(!is_noise(b".git/hooks/pre-commit"));
        assert!(!is_noise(b".git"));
        assert!(!is_noise(b"src/main.rs"));
        assert!(!is_noise(b".gitignore"));
        assert!(is_sensitive(b".git/hooks/pre-commit"));
        assert!(is_sensitive(b".git/config"));
        assert!(!is_sensitive(b".git/index"));
    }

    #[test]
    fn refs_semantic_and_diff() {
        let t = tempfile::tempdir().unwrap();
        let g = t.path().join(".git");
        fs::create_dir_all(g.join("refs/heads")).unwrap();
        fs::create_dir_all(g.join("refs/remotes/origin")).unwrap();
        fs::write(g.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(g.join("refs/heads/main"), "aaaa1111\n").unwrap();
        fs::write(g.join("refs/remotes/origin/main"), "bbbb\n").unwrap();
        fs::write(g.join("packed-refs"), "# pack\ncccc2222 refs/tags/v1\n").unwrap();
        let r = read_refs(&g);
        assert_eq!(r.get("refs/heads/main").unwrap(), "aaaa1111");
        assert_eq!(r.get("refs/tags/v1").unwrap(), "cccc2222");
        assert!(!r.contains_key("refs/remotes/origin/main"));
        let mut a = BTreeMap::new();
        a.insert(b".git".to_vec(), r.clone());
        let mut r2 = r.clone();
        r2.insert("refs/heads/main".into(), "dddd3333".into());
        let mut b = BTreeMap::new();
        b.insert(b".git".to_vec(), r2);
        assert_eq!(refs_diff(&a, &b), vec!["main: aaaa1111 → dddd3333"]);
    }
}
