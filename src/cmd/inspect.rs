//! Read-only views: dashboard/status, log, diff, browse.

use anyhow::{bail, Context, Result};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::{describe, evaluate, open_borg, resolve, State, View};
use crate::config::Status;
use crate::output;
use crate::scan::{self, Index, Kind, RelPath};
use crate::stick::Ctx;
use crate::util;

// --- dashboard / status ------------------------------------------------

pub fn status(project: Option<String>, verify: bool, json_out: bool) -> Result<()> {
    let ctx = Ctx::open()?;
    let vault = ctx.vault()?;
    let names: Vec<String> = match &project {
        Some(p) => {
            ctx.projects.get(p)?;
            vec![p.clone()]
        }
        None => ctx
            .projects
            .projects
            .iter()
            .filter(|(_, p)| p.status == Status::Active)
            .map(|(n, _)| n.clone())
            .collect(),
    };
    let mut views = Vec::new();
    for n in &names {
        let meta = ctx.meta(n, &vault)?;
        match evaluate(&ctx, &meta, n, verify) {
            Ok(v) => views.push(v),
            Err(e) => eprintln!("`{n}`: {e:#}"),
        }
    }
    if json_out {
        let list: Vec<_> = views.iter().map(|v| view_json(&ctx, v)).collect();
        output::json(&json!({
            "machine": ctx.label(),
            "stick": ctx.stick.root,
            "replica": ctx.stick.info.role == crate::config::Role::Replica,
            "projects": list,
        }));
        return Ok(());
    }
    if let Some(p) = project {
        return detail(&ctx, &views[0], &p);
    }
    header(&ctx);
    if views.is_empty() {
        if ctx.projects.projects.is_empty() {
            println!("\nNo projects yet. Inside a project folder run:  borgport project add");
        } else {
            println!(
                "\nAll {} project(s) are archived — `borgport project list`, `borgport project unarchive <name>`",
                ctx.projects.projects.len()
            );
        }
        return Ok(());
    }
    let w = views.iter().map(|v| v.name.len()).max().unwrap_or(7).max(7);
    println!();
    println!(
        "  {:<w$}  {:<16} {:<22} NEXT",
        "PROJECT", "STATE", "HERE → LATEST"
    );
    for v in &views {
        let here = v
            .base
            .as_ref()
            .map(|b| format!("#{}", b.seq))
            .unwrap_or_else(|| "–".into());
        let latest = v
            .latest
            .as_ref()
            .map(|l| {
                format!(
                    "#{} {} {}",
                    l.seq,
                    ctx.machines.label(&l.machine),
                    output::age(l.time)
                )
            })
            .unwrap_or_else(|| "–".into());
        let mut state = v.state.label().to_string();
        let n = v.changes.len() + usize::from(v.ref_change);
        if matches!(v.state, State::ChangedHere | State::Diverged) && n > 0 {
            state = format!("{state} ({n})");
        }
        println!(
            "  {}  {} {:<22} {}",
            crate::style::pad(&crate::style::bold(&v.name), w),
            crate::style::pad(&v.state.styled(&state), 16),
            format!("{here} → {latest}"),
            crate::style::cyan(&v.state.hint(&v.name))
        );
    }
    let archived = ctx
        .projects
        .projects
        .values()
        .filter(|p| p.status == Status::Archived)
        .count();
    if archived > 0 {
        println!("  (+{archived} archived — `borgport project list`)");
    }
    Ok(())
}

fn header(ctx: &Ctx) {
    let root = &ctx.stick.root;
    let free = crate::fsutil::free_bytes(root).unwrap_or(0);
    let total = crate::fsutil::total_bytes(root).unwrap_or(0);
    let used_pct = (free * 100)
        .checked_div(total)
        .map(|f| 100 - f)
        .unwrap_or(0);
    let session = match crate::agent::status(&ctx.stick.info.set_id) {
        Some((idle, max)) => crate::style::green(&format!(
            "unlocked ({}m idle left, {}m max)",
            idle / 60,
            max / 60
        )),
        None => crate::style::yellow("locked"),
    };
    println!(
        "PC `{}` · stick {} · {} free ({used_pct}% used) · {session}",
        ctx.label(),
        root.display(),
        output::bytes(free)
    );
    if ctx.stick.info.role == crate::config::Role::Replica {
        println!("{}", crate::style::yellow("⚠ this is a read-only replica"));
    }
    if ctx.stick.seen_generation > ctx.stick.info.generation {
        println!(
            "{}",
            crate::style::red("⚠ this stick was replaced by a promoted copy — it is read-only now; refresh it with `stick clone` from the new primary")
        );
    }
    if used_pct >= 80 {
        println!(
            "{}",
            crate::style::yellow(&format!(
                "⚠ the stick is {used_pct}% full — `borgport space`, `borgport cleanup`"
            ))
        );
    }
    let days = ctx.cfg.settings.clone_reminder_days;
    if days > 0 && ctx.stick.info.role == crate::config::Role::Primary {
        let last = ctx.stick.info.last_clone.unwrap_or(ctx.stick.info.created);
        if util::now() - last > days as i64 * 86_400 {
            let when = match ctx.stick.info.last_clone {
                Some(t) => format!("last copy {}", output::age(t)),
                None => "never copied".into(),
            };
            println!(
                "{}",
                crate::style::yellow(&format!(
                    "⚠ this stick is your only copy ({when}) — `borgport stick clone <dir>`"
                ))
            );
        }
    }
}

fn detail(ctx: &Ctx, v: &View, name: &str) -> Result<()> {
    println!(
        "{}: {}",
        crate::style::bold(name),
        v.state.styled(v.state.label())
    );
    match &v.path {
        Some(p) => println!("  folder here:  {}", p.display()),
        None => println!("  folder here:  (none yet)"),
    }
    match &v.base {
        Some(b) => println!("  this folder:  {}", describe(b, &ctx.machines)),
        None => println!("  this folder:  not saved or fetched yet"),
    }
    if let Some(l) = &v.latest {
        println!("  latest:       {}", describe(l, &ctx.machines));
        if let Some(b) = &v.base {
            if !v.versions.descends_from(l.seq, b.seq) && !v.versions.descends_from(b.seq, l.seq) {
                println!(
                    "  note:         #{} doesn't build on #{} — `get` will ask before switching (see `borgport log {name}`)",
                    l.seq, b.seq
                );
            }
        }
    }
    if !v.changes.is_empty() || v.ref_change {
        println!("  local changes ({}):", v.changes.len());
        for c in v.changes.iter().take(20) {
            println!("    {}", scan::show(c));
        }
        if v.changes.len() > 20 {
            println!("    … `borgport diff {name}` shows all");
        }
        if v.ref_change {
            println!("    git: new local commits/branches");
        }
    }
    if let (Some(p), Some(d)) = (&v.path, &v.disk) {
        for u in crate::git::unpushed(p, d) {
            println!("  git: {u}");
        }
    }
    for w in v.warnings.iter().take(5) {
        println!("  warning: {w}");
    }
    let hint = v.state.hint(name);
    if !hint.is_empty() {
        println!("next: {}", crate::style::cyan(&hint));
    }
    Ok(())
}

fn view_json(ctx: &Ctx, v: &View) -> serde_json::Value {
    json!({
        "name": v.name,
        "state": v.state.key(),
        "folder": v.path,
        "base": v.base.as_ref().map(|b| b.seq),
        "latest": v.latest.as_ref().map(|l| json!({
            "seq": l.seq, "machine": ctx.machines.label(&l.machine), "time": l.time
        })),
        "local_changes": v.changes.len(),
        "git_refs_changed": v.ref_change,
        "next": v.state.hint(&v.name),
    })
}

// --- log ---------------------------------------------------------------

pub fn log(
    project: Option<String>,
    machine: Option<String>,
    limit: usize,
    json_out: bool,
) -> Result<()> {
    let ctx = Ctx::open()?;
    let name = ctx.resolve_project(project)?;
    let vault = ctx.vault()?;
    let meta = ctx.meta(&name, &vault)?;
    let vs = meta.versions()?;
    let filter = match &machine {
        Some(l) => Some(
            ctx.machines
                .by_label(l)
                .with_context(|| format!("unknown PC `{l}` (see `borgport machine list`)"))?
                .to_string(),
        ),
        None => None,
    };
    // Where is each machine? (base markers)
    let mut at: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    for m in meta.workspace_machines() {
        if let Some(b) = meta.workspace(&m)?.and_then(|w| w.base) {
            let label = if m == ctx.machine {
                "this PC".to_string()
            } else {
                ctx.machines.label(&m)
            };
            at.entry(b).or_default().push(label);
        }
    }
    let latest = vs.latest().map(|l| l.seq);
    let mut list: Vec<_> = vs
        .list
        .iter()
        .filter(|v| filter.as_ref().is_none_or(|f| &v.machine == f))
        .collect();
    list.sort_by_key(|v| std::cmp::Reverse(v.seq));
    if limit > 0 {
        list.truncate(limit);
    }
    if json_out {
        let j: Vec<_> = list
            .iter()
            .map(|v| {
                json!({
                    "seq": v.seq, "machine": ctx.machines.label(&v.machine), "time": v.time,
                    "kind": match v.kind.tag() { "" => "save", t => t },
                    "parent": v.parent, "message": v.message, "files": v.files, "bytes": v.bytes,
                    "added": v.added, "changed": v.changed, "removed": v.removed,
                    "here": at.get(&v.seq).is_some_and(|l| l.iter().any(|x| x == "this PC")),
                    "latest": Some(v.seq) == latest,
                })
            })
            .collect();
        output::json(&json!(j));
        return Ok(());
    }
    if list.is_empty() {
        println!("{name}: no versions yet — `borgport save {name}`");
        return Ok(());
    }
    println!("{name} — newest first");
    let mw = list
        .iter()
        .map(|v| ctx.machines.label(&v.machine).len())
        .max()
        .unwrap_or(4)
        .max(4);
    // chain predecessor: the next older version listed for fork detection
    let all_seqs: BTreeSet<u32> = vs.list.iter().map(|v| v.seq).collect();
    for v in &list {
        let prev = all_seqs.range(..v.seq).next_back().copied();
        let mut tags = Vec::new();
        if Some(v.seq) == latest {
            tags.push(crate::style::bold("latest"));
        }
        if let Some(who) = at.get(&v.seq) {
            tags.push(crate::style::green(&format!("← {}", who.join(", "))));
        }
        if let Some(p) = v.parent.filter(|p| Some(*p) != prev) {
            if vs.get(p).is_some() {
                tags.push(format!("based on #{p}"));
            } else {
                tags.push(format!("based on #{p} (deleted)"));
            }
        }
        let kind = match v.kind.tag() {
            "" => String::new(),
            t => format!("({t}) "),
        };
        let msg = v.message.as_deref().unwrap_or("");
        println!(
            "  #{:<4} {:<11} {:<mw$}  {:<16} {kind}{msg}{}",
            v.seq,
            output::age(v.time),
            ctx.machines.label(&v.machine),
            format!("+{} ~{} -{}", v.added, v.changed, v.removed),
            if tags.is_empty() {
                String::new()
            } else {
                format!("   [{}]", tags.join(" · "))
            }
        );
    }
    if limit > 0 && vs.list.len() > limit && machine.is_none() {
        println!(
            "  … {} older (`borgport log {name} -n 0`)",
            vs.list.len() - limit
        );
    }
    Ok(())
}

// --- diff --------------------------------------------------------------

enum Side {
    Here(PathBuf),
    Version(crate::meta::Version),
}

pub fn diff(
    project: Option<String>,
    from: Option<String>,
    to: Option<String>,
    paths: Vec<String>,
    content: bool,
    all: bool,
) -> Result<()> {
    let ctx = Ctx::open()?;
    let (mut from, mut to) = (from, to);
    let name = ctx.resolve_project_versions(project, &mut [&mut from, &mut to])?;
    let vault = ctx.vault()?;
    let meta = ctx.meta(&name, &vault)?;
    let vs = meta.versions()?;
    let side_here = || -> Result<Side> {
        let p = ctx.path_here(&name).with_context(|| format!("`{name}` has no folder on this PC — compare two versions: borgport diff {name} #A #B"))?;
        if !p.is_dir() {
            bail!("folder {} is missing", p.display());
        }
        Ok(Side::Here(p))
    };
    let side = |spec: Option<&str>, default_here: bool| -> Result<Side> {
        match spec {
            Some("here") => side_here(),
            None if default_here => side_here(),
            other => Ok(Side::Version(resolve(&vs, &ctx.machines, other)?.clone())),
        }
    };
    let a = side(from.as_deref(), false)?;
    let b = side(to.as_deref(), true)?;
    let ex = super::excludes_for(&ctx, &name)?;
    let cache = meta.workspace_index(&ctx.machine)?;
    let load = |s: &Side| -> Result<Index> {
        match s {
            Side::Here(p) => Ok(scan::scan(p, &ex, cache.as_ref(), false)?.index),
            Side::Version(v) => Ok(meta.index(v.seq)?.without_excluded(&ex)),
        }
    };
    let (ia, ib) = (load(&a)?, load(&b)?);
    let title = |s: &Side| match s {
        Side::Here(_) => {
            let base = meta
                .workspace(&ctx.machine)
                .ok()
                .flatten()
                .and_then(|w| w.base);
            match base {
                Some(b) => format!("this folder (based on #{b})"),
                None => "this folder".into(),
            }
        }
        Side::Version(v) => describe(v, &ctx.machines),
    };
    println!("{} → {}", title(&a), title(&b));
    let here_new = matches!(b, Side::Here(_));
    let paths = match ctx.path_here(&name) {
        Some(root) if !paths.is_empty() => super::project_paths(&root, &paths)?,
        _ => paths,
    };
    let only: Vec<RelPath> = paths
        .iter()
        .map(|p| p.trim_end_matches('/').as_bytes().to_vec())
        .collect();
    let in_scope = |p: &RelPath| {
        only.is_empty()
            || only
                .iter()
                .any(|o| p == o || (p.starts_with(o) && p.get(o.len()) == Some(&b'/')))
    };
    let keys: BTreeSet<&RelPath> = ia
        .entries
        .keys()
        .chain(ib.entries.keys())
        .filter(|p| in_scope(p))
        .collect();
    let (mut add, mut chg, mut del, mut noise) = (0, 0, 0, 0);
    let mut changed_files = Vec::new();
    for k in keys {
        let (x, y) = (ia.entries.get(k), ib.entries.get(k));
        let mark = match (x, y) {
            (None, Some(_)) => '+',
            (Some(_), None) => '-',
            (Some(p), Some(q)) if !p.same(q) => '~',
            _ => continue,
        };
        let is_dir = x.or(y).is_some_and(|e| e.kind == Kind::Dir);
        if crate::git::is_noise(k) {
            noise += 1;
            if !all {
                continue;
            }
        }
        if is_dir && mark == '~' {
            continue; // mode change of a dir: rarely interesting
        }
        match mark {
            '+' => add += 1,
            '-' => del += 1,
            _ => chg += 1,
        }
        let line = format!("{mark} {}{}", scan::show(k), if is_dir { "/" } else { "" });
        let line = match mark {
            '+' => crate::style::green(&line),
            '-' => crate::style::red(&line),
            _ => crate::style::yellow(&line),
        };
        println!("  {line}");
        if !is_dir {
            changed_files.push(k.clone());
        }
    }
    for line in crate::git::refs_diff(&ia.git, &ib.git) {
        println!("  git {line}");
    }
    let hidden = if noise > 0 && !all {
        format!("   ({noise} git-internal files hidden, --all shows them)")
    } else {
        String::new()
    };
    if add + chg + del == 0 && ia.git == ib.git {
        println!("  no differences{hidden}");
        return Ok(());
    }
    let summary = format!("{add} added · {chg} changed · {del} removed");
    let name_of = |s: &Side| match s {
        Side::Here(_) => "this folder".to_string(),
        Side::Version(v) => format!("#{}", v.seq),
    };
    println!("{summary} ({} → {}){hidden}", name_of(&a), name_of(&b));
    // Say where the differences come from when the folder itself is
    // unchanged since its version (they are then all on the stick side).
    let here_side = if here_new {
        Some(&a)
    } else if matches!(a, Side::Here(_)) {
        Some(&b)
    } else {
        None
    };
    if let Some(Side::Version(other)) = here_side {
        let base = meta
            .workspace(&ctx.machine)
            .ok()
            .flatten()
            .and_then(|w| w.base);
        if let Some(bs) = base.filter(|b| *b != other.seq) {
            let bidx = meta.index(bs)?.without_excluded(&ex);
            let here_idx = if here_new { &ib } else { &ia };
            let (local, refs) = crate::plan::local_changes(&bidx, here_idx);
            if local.is_empty() && !refs {
                println!(
                    "(this folder is unchanged since #{bs} — the differences are between #{bs} and #{})",
                    other.seq
                );
            }
        }
    }
    if content && !changed_files.is_empty() {
        show_content(&ctx, &vault, &name, &a, &b, &changed_files)?;
    }
    Ok(())
}

/// Materialise just the changed files of both sides in temp space and open
/// the configured viewer on the two trees.
fn show_content(
    ctx: &Ctx,
    vault: &crate::vault::Vault,
    name: &str,
    a: &Side,
    b: &Side,
    files: &[RelPath],
) -> Result<()> {
    const MAX: usize = 500;
    let files = &files[..files.len().min(MAX)];
    let tmp = crate::tmp::TmpDir::new(&ctx.stick.root, 256 << 20)?;
    let borg = open_borg(ctx, vault, name)?;
    let fill = |s: &Side, dir: &Path| -> Result<()> {
        std::fs::create_dir_all(dir)?;
        match s {
            Side::Here(root) => {
                for f in files {
                    let src = root.join(OsStr::from_bytes(f));
                    if src.is_file() {
                        let dst = dir.join(OsStr::from_bytes(f));
                        if let Some(p) = dst.parent() {
                            std::fs::create_dir_all(p)?;
                        }
                        std::fs::copy(&src, &dst)?;
                    }
                }
            }
            Side::Version(v) => {
                let pat = tmp.path().join(format!(".pat{}", v.seq));
                let mut s: String = files
                    .iter()
                    .map(|f| format!("+ pp:{}\n", String::from_utf8_lossy(f)))
                    .collect();
                s.push_str("- sh:**\n");
                crate::fsutil::atomic_write(&pat, s.as_bytes(), 0o600)?;
                let log = super::log_path(ctx, "diff", name);
                borg.extract(&v.archive, dir, Some(&pat), &log)?;
            }
        }
        Ok(())
    };
    let (da, db) = (tmp.path().join("from"), tmp.path().join("to"));
    fill(a, &da)?;
    fill(b, &db)?;
    crate::diff::view(ctx.cfg.settings.diff_tool, &da, &db)
}

// --- browse ------------------------------------------------------------

pub fn browse(project: Option<String>, version: Option<String>, all: bool) -> Result<()> {
    let ctx = Ctx::open()?;
    let mut version = version;
    let name = ctx.resolve_project_versions(project, &mut [&mut version])?;
    let vault = ctx.vault()?;
    let meta = ctx.meta(&name, &vault)?;
    let vs = meta.versions()?;
    let chosen: Vec<crate::meta::Version> = if all {
        if vs.list.is_empty() {
            bail!("no versions yet — run `borgport save` first");
        }
        vs.list.clone()
    } else {
        vec![resolve(&vs, &ctx.machines, version.as_deref())?.clone()]
    };
    let folder = |v: &crate::meta::Version| {
        let tag = match v.kind.tag() {
            "" => String::new(),
            t => format!("-{t}"),
        };
        format!("{}-{}{tag}", v.seq, ctx.machines.label(&v.machine))
    };
    let borg = open_borg(&ctx, &vault, &name)?;
    let here = ctx.path_here(&name).filter(|p| p.is_dir());
    let what = if all {
        format!("all {} versions of `{name}`", chosen.len())
    } else {
        describe(&chosen[0], &ctx.machines)
    };
    if crate::borg::fuse_supported() {
        let mnt = crate::tmp::TmpDir::secret()?;
        let raw = mnt.path().join("mnt");
        std::fs::create_dir_all(&raw)?;
        let shown = if all {
            borg.mount_all(&raw)?;
            crate::signals::register_mount(&raw);
            // Friendly names next to borg's archive names: 3-laptop → mnt/v3-laptop-1a2b
            let view = mnt.path().join(&name);
            std::fs::create_dir_all(&view)?;
            for v in &chosen {
                let _ = std::os::unix::fs::symlink(raw.join(&v.archive), view.join(folder(v)));
            }
            if let Some(h) = &here {
                let _ = std::os::unix::fs::symlink(h, view.join("here"));
            }
            view
        } else {
            borg.mount(&chosen[0].archive, &raw)?;
            crate::signals::register_mount(&raw);
            raw.clone()
        };
        println!("{what} mounted read-only at:\n  {}", shown.display());
        if all && here.is_some() {
            println!(
                "  (`here` = this PC's folder, for comparing — e.g. meld {0}/{1} {0}/here)",
                shown.display(),
                folder(chosen.last().unwrap())
            );
        }
        let _ = util::prompt_line("press Enter to unmount … ");
        borg.umount(&raw)?;
        crate::signals::unregister_mount(&raw);
        return Ok(());
    }
    eprintln!("note: this borg can't mount (no FUSE support — see `borgport doctor`); making a temporary copy instead");
    let needed: u64 = chosen.iter().map(|v| v.bytes).sum();
    let tmp = crate::tmp::TmpDir::new(&ctx.stick.root, needed)?;
    let base = tmp.path().join(&name);
    let log = super::log_path(&ctx, "browse", &name);
    for v in &chosen {
        let at = if all {
            base.join(folder(v))
        } else {
            base.clone()
        };
        if all {
            eprintln!("copying #{} …", v.seq);
        }
        borg.extract(&v.archive, &at, None, &log)?;
    }
    if all {
        if let Some(h) = &here {
            let _ = std::os::unix::fs::symlink(h, base.join("here"));
        }
    }
    println!(
        "{what} copied to {} ({}):\n  {}",
        if tmp.in_ram { "RAM" } else { "the stick" },
        output::bytes(needed),
        base.display()
    );
    println!("(this copy is deleted when you press Enter — changes there are not kept)");
    let _ = util::prompt_line("press Enter when done … ");
    Ok(())
}
