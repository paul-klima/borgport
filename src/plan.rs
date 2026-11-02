//! The `get` planner — pure functions over three indexes, no I/O.
//!
//! * `base`   (B): the version this workspace was last saved as / got from
//! * `disk`   (D): a fresh scan of the workspace
//! * `target` (T): the version being fetched
//!
//! Rules (the safety contract of `get`):
//! * A path is a **local change** when D differs from B *and* from T
//!   (if D already equals T there is nothing to lose). git internals are
//!   noise; git refs are compared semantically instead.
//! * Paths where D ≠ T are **updated** from T.
//! * A path absent from T is **deleted automatically** only if it was in B
//!   and is unchanged (it was deleted on the other machine) — or it is git
//!   noise. Anything else absent from T but present locally (never backed
//!   up) is only **offered** for deletion.
//! * Excluded paths never appear in any index, so they are never touched.

use std::collections::BTreeSet;

use crate::git;
use crate::scan::{Entry, Index, Kind, RelPath};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Local changes that the target would overwrite (files).
    pub conflicts: Vec<RelPath>,
    /// Local git commits/branches differ from both base and target.
    pub ref_conflict: bool,
    /// Directories to create (shallow first).
    pub mkdirs: Vec<RelPath>,
    /// Files/symlinks to write from the target.
    pub updates: Vec<RelPath>,
    /// Paths to delete without asking (deleted upstream / git noise).
    pub auto_delete: Vec<RelPath>,
    /// Local-only paths not in any version: listed, deleted only on request.
    pub offer_delete: Vec<RelPath>,
    /// Paths whose mode differs (dirs; files get their mode on update).
    pub chmods: Vec<RelPath>,
}

impl Plan {
    pub fn is_noop(&self) -> bool {
        self.mkdirs.is_empty()
            && self.updates.is_empty()
            && self.auto_delete.is_empty()
            && self.chmods.is_empty()
    }
    pub fn has_conflicts(&self) -> bool {
        !self.conflicts.is_empty() || self.ref_conflict
    }
}

fn same(a: Option<&Entry>, b: Option<&Entry>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x.same(y),
        _ => false,
    }
}

fn in_scope(p: &[u8], only: &[RelPath]) -> bool {
    only.is_empty()
        || only.iter().any(|o| {
            p == o.as_slice() || (p.starts_with(o) && p.get(o.len()) == Some(&b'/'))
                // parents of a selected path are needed to create it
                || (o.starts_with(p) && o.get(p.len()) == Some(&b'/'))
        })
}

/// Build the plan. `only` restricts to these paths (and below); empty = all.
/// With `overwrite`, conflicting local changes are replaced too (the caller
/// takes a safety version first). `fast_forward` says the target descends
/// from the base: only then does "in base, missing in target" mean the file
/// was deleted on the other PC (on a fork it just never existed there).
pub fn plan(
    base: Option<&Index>,
    disk: &Index,
    target: &Index,
    only: &[RelPath],
    overwrite: bool,
    fast_forward: bool,
) -> Plan {
    let empty = Index::default();
    let b_idx = base.unwrap_or(&empty);
    let mut p = Plan::default();
    let all: BTreeSet<&RelPath> = b_idx
        .entries
        .keys()
        .chain(disk.entries.keys())
        .chain(target.entries.keys())
        .collect();

    for path in all {
        if !in_scope(path, only) {
            continue;
        }
        let b = b_idx.entries.get(path);
        let d = disk.entries.get(path);
        let t = target.entries.get(path);
        let noise = git::is_noise(path);

        if !noise && d.is_some() && !same(d, b) && !same(d, t) {
            let local_only_untracked = b.is_none() && t.is_none();
            if !local_only_untracked {
                p.conflicts.push(path.clone());
                if !overwrite {
                    continue;
                }
            }
        }

        match (d, t) {
            (_, Some(te)) if !same(d, t) => match (&te.kind, d.map(|e| &e.kind)) {
                (Kind::Dir, Some(Kind::Dir)) => p.chmods.push(path.clone()),
                (Kind::Dir, _) => p.mkdirs.push(path.clone()),
                (Kind::Other, _) => {} // FIFOs etc. are never transferred
                _ => p.updates.push(path.clone()),
            },
            (Some(de), None) => {
                let deleted_upstream = fast_forward && b.is_some() && same(d, b);
                if noise || deleted_upstream || (overwrite && b.is_some()) {
                    p.auto_delete.push(path.clone());
                } else if de.kind != Kind::Dir {
                    p.offer_delete.push(path.clone());
                } else {
                    // a local-only directory: offered as a whole, not its parts
                    p.offer_delete.push(path.clone());
                }
            }
            _ => {}
        }
    }

    // Children of an offered directory are implied by it.
    let dirs: Vec<RelPath> = p
        .offer_delete
        .iter()
        .filter(|x| disk.entries.get(*x).is_some_and(|e| e.kind == Kind::Dir))
        .cloned()
        .collect();
    p.offer_delete.retain(|x| {
        !dirs
            .iter()
            .any(|d| x.starts_with(d) && x.get(d.len()) == Some(&b'/'))
    });

    p.ref_conflict = only.is_empty()
        && disk.git != b_idx.git
        && disk.git != target.git
        && !(base.is_none() && disk.git.is_empty());
    p
}

/// Changes of the folder's line that `target` doesn't have: paths where
/// `base` differs from the last version both lines share (`ancestor`; all
/// of base when there is none) and `target` differs from `base`. Getting
/// the target would undo exactly these. Local edits don't matter here —
/// those are handled as conflicts.
pub fn reverted(
    base: &Index,
    ancestor: Option<&Index>,
    target: &Index,
    only: &[RelPath],
) -> Vec<RelPath> {
    let empty = Index::default();
    let a_idx = ancestor.unwrap_or(&empty);
    let keys: BTreeSet<&RelPath> = base.entries.keys().chain(a_idx.entries.keys()).collect();
    keys.into_iter()
        .filter(|p| in_scope(p, only) && !git::is_noise(p))
        .filter(|p| {
            let (b, t) = (base.entries.get(*p), target.entries.get(*p));
            let is_dir = b.or(t).is_some_and(|e| e.kind == Kind::Dir);
            !is_dir && !same(b, t) && (ancestor.is_none() || !same(b, a_idx.entries.get(*p)))
        })
        .cloned()
        .collect()
}

/// Local changes of `disk` relative to `base` (for status / save): paths
/// whose content differs, excluding git noise, plus a ref-change flag.
pub fn local_changes(base: &Index, disk: &Index) -> (Vec<RelPath>, bool) {
    let all: BTreeSet<&RelPath> = base.entries.keys().chain(disk.entries.keys()).collect();
    let changed = all
        .into_iter()
        .filter(|p| !git::is_noise(p))
        .filter(|p| !same(base.entries.get(*p), disk.entries.get(*p)))
        .cloned()
        .collect();
    (changed, base.git != disk.git)
}

/// Added / changed / removed counts from `a` to `b` (git noise excluded).
pub fn counts(a: &Index, b: &Index) -> (u32, u32, u32) {
    let (mut add, mut chg, mut del) = (0, 0, 0);
    for (p, e) in &b.entries {
        if git::is_noise(p) || e.kind == Kind::Dir {
            continue;
        }
        match a.entries.get(p) {
            None => add += 1,
            Some(x) if !x.same(e) => chg += 1,
            _ => {}
        }
    }
    for (p, e) in &a.entries {
        if !git::is_noise(p) && e.kind != Kind::Dir && !b.entries.contains_key(p) {
            del += 1;
        }
    }
    (add, chg, del)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(h: u8) -> Entry {
        Entry {
            kind: Kind::File,
            size: 1,
            mtime: h as i64,
            mode: 0o644,
            hash: Some([h; 32]),
            ino: 0,
            ctime: 0,
        }
    }
    fn dir() -> Entry {
        Entry {
            kind: Kind::Dir,
            size: 0,
            mtime: 0,
            mode: 0o755,
            hash: None,
            ino: 0,
            ctime: 0,
        }
    }
    fn idx(items: &[(&str, Entry)]) -> Index {
        Index {
            entries: items
                .iter()
                .map(|(p, e)| (p.as_bytes().to_vec(), e.clone()))
                .collect(),
            git: Default::default(),
        }
    }
    fn s(v: &[RelPath]) -> Vec<String> {
        v.iter()
            .map(|x| String::from_utf8_lossy(x).into_owned())
            .collect()
    }

    #[test]
    fn fast_forward_updates_and_deletes_upstream_deletions() {
        let b = idx(&[("a", file(1)), ("gone", file(2)), ("d", dir())]);
        let d = b.clone();
        let t = idx(&[
            ("a", file(9)),
            ("new", file(3)),
            ("d", dir()),
            ("d/x", file(4)),
        ]);
        let p = plan(Some(&b), &d, &t, &[], false, true);
        assert!(!p.has_conflicts());
        assert_eq!(s(&p.updates), ["a", "d/x", "new"]);
        assert_eq!(s(&p.auto_delete), ["gone"]);
        assert!(p.offer_delete.is_empty());
    }

    #[test]
    fn on_a_fork_base_only_files_are_offered_not_deleted() {
        // base = parked local changes (has `scratch`), target = other PC's
        // branch that never had it: not an upstream deletion.
        let b = idx(&[("a", file(1)), ("scratch", file(2))]);
        let t = idx(&[("a", file(9))]);
        let p = plan(Some(&b), &b, &t, &[], false, false);
        assert!(p.auto_delete.is_empty());
        assert_eq!(s(&p.offer_delete), ["scratch"]);
    }

    #[test]
    fn local_edit_is_a_conflict_and_is_kept() {
        let b = idx(&[("a", file(1))]);
        let d = idx(&[("a", file(5))]);
        let t = idx(&[("a", file(9))]);
        let p = plan(Some(&b), &d, &t, &[], false, true);
        assert_eq!(s(&p.conflicts), ["a"]);
        assert!(p.updates.is_empty(), "conflicting path is not overwritten");
        let p = plan(Some(&b), &d, &t, &[], true, true);
        assert_eq!(s(&p.updates), ["a"], "overwrite replaces it");
    }

    #[test]
    fn same_change_on_both_sides_is_no_conflict() {
        let b = idx(&[("a", file(1))]);
        let d = idx(&[("a", file(9))]);
        let t = idx(&[("a", file(9))]);
        let p = plan(Some(&b), &d, &t, &[], false, true);
        assert!(!p.has_conflicts());
        assert!(p.is_noop());
    }

    #[test]
    fn untracked_local_files_are_only_offered() {
        let b = idx(&[("a", file(1))]);
        let d = idx(&[
            ("a", file(1)),
            ("notes.txt", file(7)),
            ("tmp", dir()),
            ("tmp/x", file(8)),
        ]);
        let t = idx(&[("a", file(1))]);
        let p = plan(Some(&b), &d, &t, &[], false, true);
        assert!(!p.has_conflicts());
        assert_eq!(s(&p.offer_delete), ["notes.txt", "tmp"]);
        assert!(p.auto_delete.is_empty());
    }

    #[test]
    fn locally_modified_but_deleted_upstream_is_a_conflict() {
        let b = idx(&[("a", file(1))]);
        let d = idx(&[("a", file(2))]);
        let t = idx(&[]);
        let p = plan(Some(&b), &d, &t, &[], false, true);
        assert_eq!(s(&p.conflicts), ["a"]);
        assert!(p.auto_delete.is_empty());
    }

    #[test]
    fn git_noise_never_conflicts_and_is_replaced() {
        let b = idx(&[(".git", dir()), (".git/index", file(1)), ("src", file(1))]);
        let d = idx(&[
            (".git", dir()),
            (".git/index", file(2)),
            (".git/objects/pack-x", file(3)),
            ("src", file(1)),
        ]);
        let t = idx(&[(".git", dir()), (".git/index", file(4)), ("src", file(5))]);
        let p = plan(Some(&b), &d, &t, &[], false, true);
        assert!(!p.has_conflicts());
        assert_eq!(s(&p.updates), [".git/index", "src"]);
        assert_eq!(s(&p.auto_delete), [".git/objects/pack-x"]);
    }

    #[test]
    fn new_local_commit_is_a_ref_conflict() {
        let mut b = idx(&[(".git", dir())]);
        b.git.insert(
            b".git".to_vec(),
            [("refs/heads/main".to_string(), "aaa".to_string())].into(),
        );
        let mut d = b.clone();
        d.git.insert(
            b".git".to_vec(),
            [("refs/heads/main".to_string(), "bbb".to_string())].into(),
        );
        let mut t = b.clone();
        t.git.insert(
            b".git".to_vec(),
            [("refs/heads/main".to_string(), "ccc".to_string())].into(),
        );
        assert!(plan(Some(&b), &d, &t, &[], false, true).ref_conflict);
        // fast-forward when local refs still equal the base
        assert!(!plan(Some(&b), &b, &t, &[], false, true).ref_conflict);
    }

    #[test]
    fn no_base_with_files_conflicts_unless_identical() {
        let d = idx(&[("a", file(1)), ("b", file(2))]);
        let t = idx(&[("a", file(1)), ("b", file(3))]);
        let p = plan(None, &d, &t, &[], false, true);
        assert_eq!(s(&p.conflicts), ["b"]);
        // empty folder: clean first get
        let p = plan(None, &Index::default(), &t, &[], false, true);
        assert!(!p.has_conflicts());
        assert_eq!(s(&p.updates), ["a", "b"]);
    }

    #[test]
    fn only_restricts_scope_but_keeps_parents() {
        let b = idx(&[]);
        let t = idx(&[("d", dir()), ("d/x", file(1)), ("y", file(2))]);
        let p = plan(Some(&b), &b, &t, &[b"d/x".to_vec()], false, true);
        assert_eq!(s(&p.mkdirs), ["d"]);
        assert_eq!(s(&p.updates), ["d/x"]);
    }

    #[test]
    fn fifo_in_target_is_skipped() {
        let mut f = file(1);
        f.kind = Kind::Other;
        let t = idx(&[("fifo", f)]);
        let p = plan(None, &Index::default(), &t, &[], false, true);
        assert!(p.is_noop());
    }

    #[test]
    fn counts_ignore_dirs_and_noise() {
        let a = idx(&[("x", file(1)), ("y", file(1)), (".git/index", file(1))]);
        let b = idx(&[
            ("x", file(2)),
            ("z", file(1)),
            ("d", dir()),
            (".git/index", file(2)),
        ]);
        assert_eq!(counts(&a, &b), (1, 1, 1));
    }
}
