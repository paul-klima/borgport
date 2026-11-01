//! `get` and `undo`: bring a version into a folder without ever losing
//! local work. See `plan.rs` for the rules; this file does the I/O.

use anyhow::{bail, Context, Result};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::{describe, open_borg, resolve, save_one, SaveOpts, Saved};
use crate::fsutil::{self, StickLock};
use crate::meta::{Journal, Undo, Version, VersionKind, Workspace};
use crate::output::{self, Exit};
use crate::plan::{self, Plan};
use crate::scan::{self, Entry, Excludes, Index, Kind, RelPath};
use crate::stick::Ctx;
use crate::util;
use crate::vault::Vault;

pub struct GetOpts {
    pub version: Option<String>,
    pub paths: Vec<String>,
    pub to: Option<String>,
    pub path: Option<String>,
    pub save_first: bool,
    pub overwrite: bool,
    pub delete_extra: bool,
    pub resume: bool,
    pub dry_run: bool,
    /// Make the folder exactly the target (undo): base-only files go too.
    pub exact: bool,
}

pub fn get(project: Option<String>, mut o: GetOpts) -> Result<()> {
    let ctx = Ctx::open()?;
    let name = ctx.resolve_project_versions(project, &mut [&mut o.version])?;
    if o.to.is_none() && !o.dry_run {
        ctx.stick.require_primary()?;
    }
    let vault = ctx.vault()?;
    let lock = ctx.stick.lock()?;
    let meta = ctx.meta(&name, &vault)?;
    let versions = meta.versions()?;
    let journal = meta.journal(&ctx.machine)?;

    if o.resume {
        let j = journal
            .context("nothing to resume — no interrupted get for this project on this PC")?;
        let target = versions
            .get(j.target)
            .cloned()
            .context("the interrupted target version no longer exists")?;
        return run(
            &ctx,
            &vault,
            &lock,
            &name,
            &target,
            Dest::Workspace(j.dest.clone()),
            &o,
            Some(j),
        );
    }
    if journal.is_some() && o.to.is_none() {
        bail!(
            "a previous get of `{name}` was interrupted — finish it first:\n  borgport get {name} --resume   (or: borgport undo {name})"
        );
    }
    let target = resolve(&versions, &ctx.machines, o.version.as_deref())?.clone();

    let dest = if let Some(t) = &o.to {
        let p = fsutil::to_absolute(t)?;
        fsutil::check_workspace_path(&p, &ctx.stick.root)?;
        if p.exists()
            && fs::read_dir(&p)
                .map(|mut r| r.next().is_some())
                .unwrap_or(true)
        {
            bail!(
                "--to needs an empty or new folder ({} is not empty)",
                p.display()
            );
        }
        Dest::Scratch(p)
    } else {
        let p = match (&o.path, ctx.path_here(&name)) {
            (Some(p), _) => fsutil::to_absolute(p)?,
            (None, Some(p)) => p,
            (None, None) => ask_folder(&ctx, &name)?,
        };
        fsutil::check_workspace_path(&p, &ctx.stick.root)?;
        Dest::Workspace(p)
    };
    run(&ctx, &vault, &lock, &name, &target, dest, &o, None)
}

enum Dest {
    /// The project's folder on this machine (tracked: base, undo, journal).
    Workspace(PathBuf),
    /// A one-off copy (`--to`), nothing recorded.
    Scratch(PathBuf),
}

impl Dest {
    fn path(&self) -> &Path {
        match self {
            Dest::Workspace(p) | Dest::Scratch(p) => p,
        }
    }
}

/// First get on this machine: ask where the folder should go.
fn ask_folder(ctx: &Ctx, name: &str) -> Result<PathBuf> {
    let suggestion = suggest_folder(ctx, name);
    if !util::stdin_is_tty() {
        bail!(
            "`{name}` has no folder on this PC yet. Choose one:\n  borgport get {name} --path {}",
            suggestion.display()
        );
    }
    let a = util::prompt_line(&format!(
        "`{name}` is new on this PC. Folder for it [{}]: ",
        suggestion.display()
    ))?
    .context("aborted")?;
    if a.is_empty() {
        Ok(suggestion)
    } else {
        fsutil::to_absolute(&a)
    }
}

/// Same place relative to $HOME as on another machine, else ~/<name>.
fn suggest_folder(ctx: &Ctx, name: &str) -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/".into());
    if let Ok(p) = ctx.projects.get(name) {
        for other in p.paths.values() {
            let comps: Vec<_> = other.components().collect();
            // /home/<user>/rest  →  ~/rest
            if comps.len() > 3 && other.starts_with("/home") {
                let rest: PathBuf = comps[3..].iter().collect();
                return home.join(rest);
            }
        }
    }
    home.join(name)
}

fn norm_paths(paths: &[String]) -> Vec<RelPath> {
    paths
        .iter()
        .map(|p| {
            p.trim_start_matches("./")
                .trim_end_matches('/')
                .as_bytes()
                .to_vec()
        })
        .filter(|p| !p.is_empty())
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn run(
    ctx: &Ctx,
    vault: &Vault,
    lock: &StickLock,
    name: &str,
    target: &Version,
    dest: Dest,
    o: &GetOpts,
    resume: Option<Journal>,
) -> Result<()> {
    let meta = ctx.meta(name, vault)?;
    let versions = meta.versions()?;
    let dir = dest.path().to_path_buf();
    let tracked = matches!(dest, Dest::Workspace(_));
    println!(
        "get `{name}` {} → {}",
        describe(target, &ctx.machines),
        dir.display()
    );

    if dir.exists() && !dir.is_dir() {
        bail!("{} exists and is not a folder", dir.display());
    }
    let ex = super::excludes_for(ctx, name)?;
    let ws = if tracked {
        meta.workspace(&ctx.machine)?.unwrap_or_default()
    } else {
        Workspace::default()
    };
    let cache = if tracked {
        meta.workspace_index(&ctx.machine)?
    } else {
        None
    };
    let scan_disk = |cache: Option<&Index>| -> Result<Index> {
        if dir.is_dir() {
            Ok(scan::scan(&dir, &ex, cache, false)?.index)
        } else {
            Ok(Index::default())
        }
    };
    let mut disk = scan_disk(cache.as_ref())?;
    let base_seq = match &resume {
        Some(j) => j.base_before,
        None => ws.base,
    };
    let mut base_idx = match base_seq {
        Some(b) if tracked => Some(meta.index(b)?),
        _ => None,
    };
    let target_idx = meta.index(target.seq)?;
    let only = norm_paths(&o.paths);
    let ff =
        |base: Option<u32>| o.exact || base.is_some_and(|b| versions.descends_from(target.seq, b));
    let mut p = plan::plan(
        base_idx.as_ref(),
        &disk,
        &target_idx,
        &only,
        o.overwrite,
        ff(base_seq),
    );
    let mut new_base = base_seq;

    if p.has_conflicts() && !o.overwrite {
        if o.save_first && tracked && !o.dry_run {
            let msg = format!("your local changes, parked before get #{}", target.seq);
            let saved = save_one(
                ctx,
                vault,
                lock,
                name,
                &SaveOpts {
                    message: Some(&msg),
                    force: true,
                    dry_run: false,
                    verbose: false,
                    kind: VersionKind::Parked,
                    source: None,
                },
            )?;
            if let Saved::New { version, .. } = saved {
                println!("parked your local changes as #{0} — kept in `borgport log` (get them back: borgport get {name} #{0} --to <dir>)", version.seq);
                new_base = Some(version.seq);
                base_idx = Some(meta.index(version.seq)?);
                disk = scan_disk(meta.workspace_index(&ctx.machine)?.as_ref())?;
                p = plan::plan(
                    base_idx.as_ref(),
                    &disk,
                    &target_idx,
                    &only,
                    false,
                    ff(new_base),
                );
            }
        }
        if p.has_conflicts() {
            print_conflicts(&p, name, base_seq, &ctx.machines, &versions);
            bail!(Exit::declined("nothing changed"));
        }
    }

    for s in p.updates.iter().filter(|x| crate::git::is_sensitive(x)) {
        eprintln!(
            "note: this version changes {} — review it before running git commands",
            scan::show(s)
        );
    }

    // Local-only files (in no version): list, delete only on request.
    let mut extra_delete: Vec<RelPath> = Vec::new();
    if !p.offer_delete.is_empty() {
        println!(
            "{} local item(s) are not part of this version:",
            p.offer_delete.len()
        );
        list(&p.offer_delete, 15);
        let yes = if o.delete_extra {
            true
        } else if o.dry_run || !util::stdin_is_tty() {
            false
        } else {
            util::confirm("Delete them now? (a safety version keeps a copy)")?
        };
        if yes {
            extra_delete = p.offer_delete.clone();
        } else {
            println!("  kept (delete later with `borgport get {name} --delete-extra`)");
        }
    }

    if p.is_noop() && extra_delete.is_empty() {
        if tracked
            && only.is_empty()
            && !o.dry_run
            && (ws.base != Some(target.seq) || resume.is_some())
        {
            finish(ctx, &meta, name, &dir, &ex, target, None, &disk)?;
        }
        println!("already up to date with #{}", target.seq);
        return Ok(());
    }
    if o.dry_run {
        print_plan(&p, &extra_delete);
        println!("(dry run — nothing changed)");
        return Ok(());
    }

    // A safety version whenever content that's in no version would go.
    let lose_local = o.overwrite && !p.conflicts.is_empty();
    let mut safety = resume.as_ref().and_then(|j| j.safety);
    if tracked && safety.is_none() && (lose_local || !extra_delete.is_empty()) && dir.is_dir() {
        let msg = format!("auto: before get #{}", target.seq);
        if let Saved::New { version, .. } = save_one(
            ctx,
            vault,
            lock,
            name,
            &SaveOpts {
                message: Some(&msg),
                force: true,
                dry_run: false,
                verbose: false,
                kind: VersionKind::Safety,
                source: None,
            },
        )? {
            println!(
                "saved safety version #{} of your local state (`borgport undo {name}` restores it)",
                version.seq
            );
            safety = Some(version.seq);
        }
    }

    if tracked {
        meta.save_journal(
            &ctx.machine,
            &Journal {
                target: target.seq,
                base_before: base_seq,
                safety,
                dest: dir.clone(),
                started: util::now(),
            },
        )?;
    }

    apply(
        ctx,
        vault,
        name,
        target,
        &target_idx,
        &dir,
        &p,
        &extra_delete,
    )?;

    if tracked && only.is_empty() {
        let undo = Some(Undo {
            base_before: new_base,
            safety,
            target: target.seq,
        });
        finish(ctx, &meta, name, &dir, &ex, target, undo, &disk)?;
    } else if tracked {
        meta.clear_journal(&ctx.machine);
        println!(
            "note: only part of the project was fetched, so this folder now counts as changed"
        );
    }
    println!(
        "done: {} written, {} deleted{}",
        p.updates.len() + p.mkdirs.len(),
        p.auto_delete.len() + extra_delete.len(),
        if p.offer_delete.len() > extra_delete.len() {
            format!(
                ", {} local-only kept",
                p.offer_delete.len() - extra_delete.len()
            )
        } else {
            String::new()
        }
    );
    hints(
        &dir,
        &target_idx,
        &ctx.projects.get(name)?.excludes(&ctx.cfg),
    );
    Ok(())
}

/// Record the new base (and remember the folder) after a complete get.
#[allow(clippy::too_many_arguments)]
fn finish(
    ctx: &Ctx,
    meta: &crate::meta::Meta,
    name: &str,
    dir: &Path,
    ex: &Excludes,
    target: &Version,
    undo: Option<Undo>,
    prev: &Index,
) -> Result<()> {
    let index = scan::scan(dir, ex, Some(prev), false)?.index;
    let old = meta.workspace(&ctx.machine)?.unwrap_or_default();
    meta.save_workspace_index(&ctx.machine, &index)?;
    meta.save_workspace(
        &ctx.machine,
        &Workspace {
            base: Some(target.seq),
            updated: util::now(),
            undo: undo.or(old.undo),
        },
    )?;
    meta.clear_journal(&ctx.machine);
    if ctx.path_here(name).as_deref() != Some(dir) {
        let mut projects = crate::config::Projects::load(&ctx.stick.root)?;
        projects
            .get_mut(name)?
            .paths
            .insert(ctx.machine.clone(), dir.to_path_buf());
        projects.save(&ctx.stick.root)?;
        println!(
            "remembered {} as this PC's folder for `{name}`",
            dir.display()
        );
    }
    Ok(())
}

fn list(paths: &[RelPath], max: usize) {
    for p in paths.iter().take(max) {
        println!("    {}", scan::show(p));
    }
    if paths.len() > max {
        println!("    … and {} more", paths.len() - max);
    }
}

fn print_conflicts(
    p: &Plan,
    name: &str,
    base: Option<u32>,
    machines: &crate::config::Machines,
    vs: &crate::meta::Versions,
) {
    let since = match base.and_then(|b| vs.get(b)) {
        Some(b) => format!("since {}", describe(b, machines)),
        None => "and this folder was never saved or fetched".into(),
    };
    println!("✋ this folder has local changes {since} that the version would overwrite:");
    list(&p.conflicts, 15);
    if p.ref_conflict {
        println!("    git: local commits/branches differ from the saved state");
    }
    println!("Choose:");
    println!("  borgport get {name} --save-first   keep your changes as a version, then get");
    println!("  borgport get {name} --to <dir>     get it into another folder, compare yourself");
    println!("  borgport get {name} --overwrite    replace them (a safety version is saved first)");
    println!("  borgport diff {name}               look at the differences first");
}

fn print_plan(p: &Plan, extra: &[RelPath]) {
    println!("would write {} item(s):", p.updates.len() + p.mkdirs.len());
    list(&[p.mkdirs.clone(), p.updates.clone()].concat(), 20);
    let del = [p.auto_delete.clone(), extra.to_vec()].concat();
    if !del.is_empty() {
        println!("would delete {} item(s):", del.len());
        list(&del, 20);
    }
}

fn join(dir: &Path, rel: &[u8]) -> PathBuf {
    dir.join(OsStr::from_bytes(rel))
}

/// Apply a plan: extract only the files to write, then replace them one by
/// one (temp file + fsync + rename, so every file is either old or new —
/// an interruption is resumable), delete, and fix directory modes.
#[allow(clippy::too_many_arguments)]
fn apply(
    ctx: &Ctx,
    vault: &Vault,
    name: &str,
    target: &Version,
    tidx: &Index,
    dir: &Path,
    p: &Plan,
    extra: &[RelPath],
) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let needed: u64 = p
        .updates
        .iter()
        .filter_map(|x| tidx.entries.get(x))
        .map(|e| e.size)
        .sum();
    let staging = crate::tmp::TmpDir::new(&ctx.stick.root, needed)?;
    if !p.updates.is_empty() {
        let borg = open_borg(ctx, vault, name)?;
        let pat = staging.path().join(".patterns");
        let all_utf8 = p.updates.iter().all(|u| std::str::from_utf8(u).is_ok());
        let patterns = if all_utf8 {
            let mut s: String = p
                .updates
                .iter()
                .map(|u| format!("+ pp:{}\n", String::from_utf8_lossy(u)))
                .collect();
            s.push_str("- sh:**\n");
            fsutil::atomic_write(&pat, s.as_bytes(), 0o600)?;
            Some(pat.as_path())
        } else {
            None
        };
        let out = staging.path().join("x");
        eprintln!(
            "extracting {} file(s), {} {} …",
            p.updates.len(),
            output::bytes(needed),
            if staging.in_ram {
                "in RAM"
            } else {
                "on the stick"
            }
        );
        let log = super::log_path(ctx, "get", name);
        borg.extract(&target.archive, &out, patterns, &log)?;
    }
    let src = staging.path().join("x");
    let fail_after: Option<usize> = std::env::var("BORGPORT_TEST_FAIL_AFTER")
        .ok()
        .and_then(|v| v.parse().ok());

    for d in &p.mkdirs {
        let to = join(dir, d);
        if to.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
            fs::remove_file(&to).with_context(|| format!("replacing {}", to.display()))?;
        }
        fs::create_dir_all(&to).with_context(|| format!("creating {}", to.display()))?;
    }
    for (n, u) in p.updates.iter().enumerate() {
        crate::signals::check()?;
        if fail_after == Some(n) {
            std::process::exit(99);
        }
        let e = tidx.entries.get(u).context("plan/index mismatch")?;
        replace(&join(&src, u), &join(dir, u), e)?;
    }
    let mut dels: Vec<&RelPath> = p.auto_delete.iter().chain(extra.iter()).collect();
    dels.sort();
    dels.reverse(); // children before parents
    for d in dels {
        let path = join(dir, d);
        let Ok(md) = path.symlink_metadata() else {
            continue;
        };
        if md.is_dir() {
            if extra.contains(d) {
                fsutil::remove_entry(&path)?;
            } else if fs::remove_dir(&path).is_err() {
                println!(
                    "  kept folder {} (it contains files that aren't in the version)",
                    scan::show(d)
                );
            }
        } else {
            if let Some(parent) = path.parent() {
                let _ = fsutil::ensure_writable_dir(parent);
            }
            fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
        }
    }
    // Directory modes/mtimes last (deepest first), so read-only dirs could be filled.
    let mut dirs: Vec<(&RelPath, &Entry)> = tidx
        .entries
        .iter()
        .filter(|(_, e)| e.kind == Kind::Dir)
        .filter(|(k, _)| {
            p.mkdirs.contains(k)
                || p.chmods.contains(k)
                || p.updates.iter().any(|u| u.starts_with(k))
        })
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(a.0));
    for (rel, e) in dirs {
        let path = join(dir, rel);
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(e.mode));
        let _ = set_mtime(&path, e.mtime);
    }
    fsutil::sync_dir(dir);
    Ok(())
}

fn set_mtime(path: &Path, ns: i64) -> std::io::Result<()> {
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(ns.max(0) as u64);
    fs::File::open(path)?.set_modified(t)
}

/// Atomically put `src` (extracted) at `dst`.
fn replace(src: &Path, dst: &Path, e: &Entry) -> Result<()> {
    let parent = dst.parent().context("no parent")?;
    fs::create_dir_all(parent)?;
    fsutil::ensure_writable_dir(parent)?;
    if let Ok(md) = dst.symlink_metadata() {
        if md.is_dir() {
            fs::remove_dir(dst).map_err(|_| {
                anyhow::anyhow!(
                    "cannot replace folder {} with a file: it still contains files that aren't in the version",
                    dst.display()
                )
            })?;
        }
    }
    let tmp = parent.join(format!(
        ".{}.bp-{}",
        dst.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id()
    ));
    let _ = fs::remove_file(&tmp);
    match &e.kind {
        Kind::Symlink(target) => {
            std::os::unix::fs::symlink(OsStr::from_bytes(target), &tmp)
                .with_context(|| format!("creating symlink {}", dst.display()))?;
        }
        Kind::File => {
            if src.symlink_metadata().is_err() {
                bail!("{} was not extracted from the archive", src.display());
            }
            fs::copy(src, &tmp).with_context(|| format!("writing {}", dst.display()))?;
            let f = fs::OpenOptions::new().read(true).open(&tmp)?;
            f.sync_all()?;
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(e.mtime.max(0) as u64);
            let _ = f.set_modified(t);
            fs::set_permissions(&tmp, fs::Permissions::from_mode(e.mode))?;
        }
        _ => return Ok(()),
    }
    fs::rename(&tmp, dst).with_context(|| format!("replacing {}", dst.display()))?;
    Ok(())
}

/// "node_modules is not on the stick — run npm install" style hints.
fn hints(dir: &Path, idx: &Index, excludes: &[String]) {
    let rules = [
        (
            "**/node_modules",
            "package.json",
            "node_modules",
            "npm install",
        ),
        (
            "**/.venv",
            "requirements.txt",
            ".venv",
            "python3 -m venv .venv && .venv/bin/pip install -r requirements.txt",
        ),
        (
            "**/.venv",
            "pyproject.toml",
            ".venv",
            "python3 -m venv .venv && .venv/bin/pip install -e .",
        ),
        ("**/target", "Cargo.toml", "target", "cargo build"),
    ];
    let mut shown = std::collections::HashSet::new();
    for (pat, marker, dirname, cmd) in rules {
        if !excludes.iter().any(|e| e == pat) || shown.contains(dirname) {
            continue;
        }
        for rel in idx.entries.keys() {
            let r = String::from_utf8_lossy(rel);
            let (parent, file) = match r.rsplit_once('/') {
                Some((a, b)) => (a.to_string(), b.to_string()),
                None => (String::new(), r.to_string()),
            };
            if file == marker && !dir.join(&parent).join(dirname).exists() {
                let at = if parent.is_empty() {
                    String::new()
                } else {
                    format!(" (in {parent})")
                };
                println!("hint: {dirname} is never saved — run `{cmd}`{at}");
                shown.insert(dirname);
                break;
            }
        }
    }
}

/// `borgport undo`: back to the state before the last get/undo.
pub fn undo(project: Option<String>) -> Result<()> {
    let ctx = Ctx::open()?;
    ctx.stick.require_primary()?;
    let name = ctx.resolve_project(project)?;
    let vault = ctx.vault()?;
    let lock = ctx.stick.lock()?;
    let meta = ctx.meta(&name, &vault)?;
    if meta.journal(&ctx.machine)?.is_some() {
        // An interrupted get: go back to where we were before it.
        let j = meta.journal(&ctx.machine)?.unwrap();
        let back = j.safety.or(j.base_before).context("the interrupted get started from an empty folder — nothing to go back to; use `borgport get --resume`")?;
        meta.clear_journal(&ctx.machine);
        return undo_to(&ctx, &vault, &lock, &name, back, j.target, j.base_before);
    }
    let ws = meta.workspace(&ctx.machine)?.unwrap_or_default();
    let u = ws.undo.context(
        "nothing to undo — `undo` takes back a `get`, and there was none for this project on this PC yet.\n\
         to throw away local changes since the last save: borgport get --overwrite (that can be undone)",
    )?;
    let back = u
        .safety
        .or(u.base_before)
        .context("before the last get this folder was empty — nothing to go back to")?;
    undo_to(&ctx, &vault, &lock, &name, back, u.target, u.base_before)
}

fn undo_to(
    ctx: &Ctx,
    vault: &Vault,
    lock: &StickLock,
    name: &str,
    back: u32,
    from: u32,
    base_before: Option<u32>,
) -> Result<()> {
    let meta = ctx.meta(name, vault)?;
    let versions = meta.versions()?;
    let target = versions
        .get(back)
        .cloned()
        .context("the version to go back to no longer exists")?;
    let dir = ctx
        .path_here(name)
        .context("no folder for this project on this PC")?;
    // Pretend the folder is at `from` (what the last get produced).
    let mut ws = meta.workspace(&ctx.machine)?.unwrap_or_default();
    ws.base = Some(from);
    meta.save_workspace(&ctx.machine, &ws)?;
    let o = GetOpts {
        version: None,
        paths: Vec::new(),
        to: None,
        path: None,
        save_first: false,
        overwrite: false,
        delete_extra: false,
        resume: false,
        dry_run: false,
        exact: true,
    };
    run(
        ctx,
        vault,
        lock,
        name,
        &target,
        Dest::Workspace(dir),
        &o,
        None,
    )?;
    // Undoing again goes forward again.
    let mut ws = meta.workspace(&ctx.machine)?.unwrap_or_default();
    ws.undo = Some(Undo {
        base_before: Some(from),
        safety: None,
        target: back,
    });
    let _ = base_before;
    meta.save_workspace(&ctx.machine, &ws)?;
    println!(
        "undone — `{name}` is back to #{back}{}. Run `borgport undo` again to redo (back to #{from}).",
        if target.kind == crate::meta::VersionKind::Safety {
            " (your state before the get)"
        } else {
            ""
        }
    );
    Ok(())
}
