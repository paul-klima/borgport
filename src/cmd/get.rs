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
    /// Run by `undo` (different advice when it has to refuse).
    pub undoing: bool,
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
        let p = fsutil::resolve_existing(&fsutil::to_absolute(t)?);
        fsutil::check_workspace_path(&p, &ctx.stick.root)?;
        if let Some((other, _)) = ctx
            .projects
            .projects
            .iter()
            .find(|(_, pr)| pr.paths.get(&ctx.machine).is_some_and(|f| p.starts_with(f)))
        {
            bail!(
                "--to {} is inside the folder of project `{other}` — the copy would be saved with it; choose a folder outside",
                p.display()
            );
        }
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
        if !o.paths.is_empty() {
            o.paths = super::project_paths(&p, &o.paths)?;
        }
        // Switching this PC to another folder: don't silently leave unsaved
        // work behind in the old one (it would no longer be tracked).
        if let Some(old) = ctx.path_here(&name).filter(|old| *old != p && old.is_dir()) {
            let base = meta.workspace(&ctx.machine)?.and_then(|w| w.base);
            let ex = super::excludes_for(&ctx, &name)?;
            let bidx = match base {
                Some(b) => meta.index(b)?.without_excluded(&ex),
                None => Index::default(),
            };
            let disk = scan::scan(
                &old,
                &ex,
                meta.workspace_index(&ctx.machine)?.as_ref(),
                false,
            )?
            .index;
            let (changes, refs) = plan::local_changes(&bidx, &disk);
            if !changes.is_empty() || refs {
                bail!(Exit::declined(format!(
                    "✋ this PC's folder for `{name}` is {} and it has {} unsaved change(s).\n\
                     Switching to {} would leave them untracked. First:\n  \
                     borgport save {name}                 (then get --path again), or\n  \
                     borgport project move {name} <dir>   (if the folder just moved)",
                    old.display(),
                    changes.len() + usize::from(refs),
                    p.display()
                )));
            }
        }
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
    // Pre-filled and editable; ~ keeps it short. TAB completes folders.
    let home = std::env::var("HOME").unwrap_or_default();
    let shown = match suggestion.strip_prefix(&home) {
        Ok(rest) if !home.is_empty() => format!("~/{}", rest.display()),
        _ => suggestion.display().to_string(),
    };
    println!(
        "`{name}` is new on this PC. Where should its folder be? (TAB completes, Enter accepts)"
    );
    let a = crate::lineedit::read_path("Folder: ", &shown)?.context("aborted")?;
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
    let base_idx = match base_seq {
        Some(b) if tracked => Some(meta.index(b)?.without_excluded(&ex)),
        _ => None,
    };
    let target_idx = meta.index(target.seq)?.without_excluded(&ex);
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
    let mut safety = resume.as_ref().and_then(|j| j.safety);
    let mut overwrite_used = o.overwrite;
    let hint = Hint {
        name,
        path: match (&o.path, &dest) {
            (Some(_), Dest::Workspace(d)) => Some(d.clone()),
            _ => None,
        },
        resume: resume.is_some(),
        undoing: o.undoing,
        back: target.seq,
    };

    // The target doesn't build on this folder's version (a parallel line,
    // or this folder sits on a safety/parked version): getting it would
    // quietly undo saved work of that version. Only an explicitly named
    // version, --overwrite or undo may do that.
    if tracked
        && !o.overwrite
        && !o.exact
        && o.version.is_none()
        && only.is_empty()
        && base_seq.is_some_and(|b| b != target.seq)
        && !ff(base_seq)
    {
        let b = base_seq.unwrap_or(0);
        let anc_idx = match versions.common_ancestor(b, target.seq) {
            Some(a) => Some(meta.index(a)?.without_excluded(&ex)),
            None => None,
        };
        let undone = plan::reverted(
            base_idx.as_ref().unwrap(),
            anc_idx.as_ref(),
            &target_idx,
            &only,
        );
        if !undone.is_empty() {
            let b = base_seq.and_then(|b| versions.get(b));
            println!(
                "✋ {} doesn't build on this folder's {} — it was saved from an older version.\n   \
                 Getting it would undo {} change(s) of {}:",
                describe(target, &ctx.machines),
                b.map(|b| format!("#{}", b.seq)).unwrap_or_default(),
                undone.len(),
                b.map(|b| describe(b, &ctx.machines)).unwrap_or_default(),
            );
            list(&undone, 15);
            let bn = base_seq.unwrap_or(0);
            println!("Nothing is lost either way (#{bn} stays on the stick). Choose:");
            println!(
                "  borgport diff {name} #{bn} #{}      see what differs",
                target.seq
            );
            println!("  borgport get {name} --to <dir>     look at #{} side by side, combine by hand, then save", target.seq);
            println!("  borgport get {name} --overwrite    switch to #{} anyway (`borgport undo {name}` goes back)", target.seq);
            if p.has_conflicts() {
                println!("  (this folder also has unsaved changes — --overwrite keeps them in a safety version)");
            }
            bail!(Exit::declined("nothing changed"));
        }
    }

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
                    source: Some(&dir),
                },
            )?;
            if let Saved::New { version, .. } = saved {
                println!("parked your local changes as #{0} — kept in `borgport log` (get them back: borgport get {name} #{0} --to <dir>)", version.seq);
                new_base = Some(version.seq);
                safety = Some(version.seq);
                overwrite_used = true;
                // The local changes are safe in the parked version now, so
                // they may be replaced; deletions are still judged against
                // the original base (what the other PC deleted).
                disk = scan_disk(cache.as_ref())?;
                p = plan::plan(
                    base_idx.as_ref(),
                    &disk,
                    &target_idx,
                    &only,
                    true,
                    ff(base_seq),
                );
                if !p.conflicts.is_empty() {
                    println!(
                        "  now replaced or deleted (your versions are in #{}):",
                        version.seq
                    );
                    list(&p.conflicts, 15);
                }
            }
        }
        if p.has_conflicts() && !o.save_first || o.save_first && safety.is_none() {
            print_conflicts(&p, &hint, base_seq, &ctx.machines, &versions);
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
    // (Not for undo/redo: they only run from a state that is in a version.)
    let lose_local = o.overwrite && !p.conflicts.is_empty() && !o.undoing;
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
                source: Some(&dir),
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
            redo: false,
            partial: false,
            paths: Vec::new(),
            redo_base: base_seq,
            redo_overwrite: overwrite_used,
        });
        finish(ctx, &meta, name, &dir, &ex, target, undo, &disk)?;
    } else if tracked {
        meta.clear_journal(&ctx.machine);
        // Undo of a partial get: put those paths back from the safety
        // version (if nothing was overwritten there's nothing to undo).
        let mut ws = meta.workspace(&ctx.machine)?.unwrap_or_default();
        ws.undo = safety.map(|s| Undo {
            base_before: base_seq,
            safety: Some(s),
            target: target.seq,
            redo: false,
            partial: true,
            paths: o.paths.clone(),
            redo_base: None,
            redo_overwrite: false,
        });
        meta.save_workspace(&ctx.machine, &ws)?;
        if !o.undoing {
            println!(
                "note: only part of the project was fetched, so this folder now counts as changed"
            );
        }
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

/// How to phrase the "choose" advice when `get` has to refuse.
struct Hint<'a> {
    name: &'a str,
    /// `--path` was given (a new folder): the advice must repeat it.
    path: Option<PathBuf>,
    resume: bool,
    undoing: bool,
    /// For undo: the version it goes back to.
    back: u32,
}

fn print_conflicts(
    p: &Plan,
    h: &Hint,
    base: Option<u32>,
    machines: &crate::config::Machines,
    vs: &crate::meta::Versions,
) {
    let name = h.name;
    if h.undoing {
        println!("✋ you changed these files since then — undo would overwrite them:");
        list(&p.conflicts, 15);
        println!("Go back anyway, keeping these edits in a safety version:");
        println!("  borgport get {name} #{} --overwrite", h.back);
        println!("(look at them first: borgport diff {name})");
        return;
    }
    match base.and_then(|b| vs.get(b)) {
        Some(b) => println!(
            "✋ this folder has local changes since {} that the version would overwrite or delete:",
            describe(b, machines)
        ),
        None => println!(
            "✋ this folder was never saved or fetched, and the version would overwrite or delete these files in it:"
        ),
    }
    list(&p.conflicts, 15);
    if p.ref_conflict {
        println!("    git: local commits/branches differ from the saved state");
    }
    let mut cmd = format!("borgport get {name}");
    if h.resume {
        cmd.push_str(" --resume");
    }
    if let Some(d) = &h.path {
        cmd.push_str(&format!(" --path {}", d.display()));
    }
    println!("Choose:");
    println!("  {cmd} --save-first   keep your changes as a version, then get");
    if !h.resume {
        println!(
            "  borgport get {name} --to <dir>     get it into another folder, compare yourself"
        );
    }
    println!("  {cmd} --overwrite    replace them (a safety version is saved first)");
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
    // borg's pattern file is line-based: names with a newline/CR (or that
    // aren't UTF-8) can't be listed, so then the whole version is extracted.
    let listable = p
        .updates
        .iter()
        .all(|u| std::str::from_utf8(u).is_ok() && !u.contains(&b'\n') && !u.contains(&b'\r'));
    let needed: u64 = if listable {
        p.updates
            .iter()
            .filter_map(|x| tidx.entries.get(x))
            .map(|e| e.size)
            .sum()
    } else {
        tidx.bytes()
    };
    let staging = crate::tmp::TmpDir::new(&ctx.stick.root, needed)?;
    if !p.updates.is_empty() {
        let borg = open_borg(ctx, vault, name)?;
        let pat = staging.path().join(".patterns");
        let patterns = if listable {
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

    // Deletions first: a folder that became a file upstream must be empty
    // before the file can take its place.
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
    if let Some(j) = meta.journal(&ctx.machine)? {
        // An interrupted get: go back to where we were before it. The
        // journal stays until that succeeded (`finish` clears it).
        let back = j.safety.or(j.base_before).context("the interrupted get started from an empty folder — nothing to go back to; use `borgport get --resume`")?;
        let u = Undo {
            base_before: j.base_before,
            safety: j.safety,
            target: j.target,
            redo: false,
            partial: false,
            paths: Vec::new(),
            redo_base: j.base_before,
            redo_overwrite: j.safety.is_some(),
        };
        return undo_to(&ctx, &vault, &lock, &name, back, &u);
    }
    let ws = meta.workspace(&ctx.machine)?.unwrap_or_default();
    let u = ws.undo.context(
        "nothing to undo — `undo` takes back the most recent `get` on this PC, and there is none to take back\n\
         (no get yet, a save came after it, or a partial get was already undone).\n\
         to throw away local changes since the last save: borgport get --overwrite (that can be undone)",
    )?;
    let back = u
        .safety
        .or(u.base_before)
        .context("before the last get this folder was empty — nothing to go back to")?;
    undo_to(&ctx, &vault, &lock, &name, back, &u)
}

/// Put the folder back to version `back`. Going back (undo) makes it
/// exactly that version; going forward again (redo) behaves like the
/// original get (local-only files are kept).
fn undo_to(
    ctx: &Ctx,
    vault: &Vault,
    lock: &StickLock,
    name: &str,
    back: u32,
    u: &Undo,
) -> Result<()> {
    let from = u.target;
    let meta = ctx.meta(name, vault)?;
    let versions = meta.versions()?;
    let target = versions
        .get(back)
        .cloned()
        .context("the version to go back to no longer exists")?;
    let dir = ctx
        .path_here(name)
        .context("no folder for this project on this PC")?;
    let mut ws = meta.workspace(&ctx.machine)?.unwrap_or_default();
    let real = ws.clone();
    if u.redo {
        // Redo repeats the original get from where it started — but only if
        // the folder is still exactly what undo left (else edits would go).
        let ex = super::excludes_for(ctx, name)?;
        let from_idx = meta.index(from)?.without_excluded(&ex);
        let cache = meta.workspace_index(&ctx.machine)?;
        let disk = scan::scan(&dir, &ex, cache.as_ref(), false)?.index;
        let (changed, refs) = plan::local_changes(&from_idx, &disk);
        if !changed.is_empty() || refs {
            println!("✋ you changed these files since the undo — redo would overwrite them:");
            list(&changed, 15);
            println!("Get #{back} anyway, keeping these edits in a safety version:");
            println!("  borgport get {name} #{back} --overwrite");
            bail!(Exit::declined("nothing changed"));
        }
        ws.base = u.redo_base;
    } else {
        // Pretend the folder is at `from` (what the last get produced), so
        // edits made after it count as local changes and are protected.
        ws.base = Some(from);
    }
    meta.save_workspace(&ctx.machine, &ws)?;
    let o = GetOpts {
        version: Some(format!("#{back}")),
        paths: if u.partial {
            u.paths.clone()
        } else {
            Vec::new()
        },
        to: None,
        path: None,
        save_first: false,
        overwrite: u.redo && u.redo_overwrite,
        delete_extra: false,
        resume: false,
        dry_run: false,
        exact: !u.redo,
        undoing: true,
    };
    let journal = meta.journal(&ctx.machine)?;
    if let Err(e) = run(
        ctx,
        vault,
        lock,
        name,
        &target,
        Dest::Workspace(dir),
        &o,
        None,
    ) {
        // Refused or failed: leave everything as it was.
        meta.save_workspace(&ctx.machine, &real)?;
        if let Some(j) = journal {
            meta.save_journal(&ctx.machine, &j)?;
        }
        return Err(e);
    }
    let mut ws = meta.workspace(&ctx.machine)?.unwrap_or_default();
    meta.clear_journal(&ctx.machine);
    if u.partial {
        ws.base = u.base_before;
        ws.undo = None;
        meta.save_workspace(&ctx.machine, &ws)?;
        println!(
            "undone — restored from before the get (#{back}): {}",
            u.paths.join(", ")
        );
        return Ok(());
    }
    ws.undo = Some(Undo {
        base_before: Some(from),
        safety: None,
        target: back,
        redo: !u.redo,
        partial: false,
        paths: Vec::new(),
        redo_base: u.redo_base,
        redo_overwrite: u.redo_overwrite,
    });
    meta.save_workspace(&ctx.machine, &ws)?;
    if u.redo {
        println!("redone — `{name}` is at #{back} again. `borgport undo` goes back (to #{from}).");
    } else {
        println!(
            "undone — `{name}` is back to #{back}{}. Run `borgport undo` again to redo (back to #{from}).",
            if target.kind == VersionKind::Safety {
                " (your state before the get)"
            } else {
                ""
            }
        );
    }
    Ok(())
}
