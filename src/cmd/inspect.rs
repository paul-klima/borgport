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
        println!("\nNo projects yet. Inside a project folder run:  borgport project add");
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
        if matches!(v.state, State::ChangedHere | State::Diverged) {
            state = format!("{state} ({})", v.changes.len() + usize::from(v.ref_change));
        }
        println!(
            "  {:<w$}  {:<16} {:<22} {}",
            v.name,
            state,
            format!("{here} → {latest}"),
            v.state.hint(&v.name)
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
        Some((idle, max)) => format!("unlocked ({}m idle left, {}m max)", idle / 60, max / 60),
        None => "locked".into(),
    };
    println!(
        "PC `{}` · stick {} · {} free ({used_pct}% used) · {session}",
        ctx.label(),
        root.display(),
        output::bytes(free)
    );
    if ctx.stick.info.role == crate::config::Role::Replica {
        println!("⚠ this is a read-only replica");
    }
    if used_pct >= 80 {
        println!("⚠ the stick is {used_pct}% full — `borgport space`, `borgport cleanup`");
    }
    let days = ctx.cfg.settings.clone_reminder_days;
    if days > 0 && ctx.stick.info.role == crate::config::Role::Primary {
        let last = ctx.stick.info.last_clone.unwrap_or(ctx.stick.info.created);
        if util::now() - last > days as i64 * 86_400 {
            let when = match ctx.stick.info.last_clone {
                Some(t) => format!("last copy {}", output::age(t)),
                None => "never copied".into(),
            };
            println!("⚠ this stick is your only copy ({when}) — `borgport stick clone <dir>`");
        }
    }
}

fn detail(ctx: &Ctx, v: &View, name: &str) -> Result<()> {
    println!("{name}: {}", v.state.label());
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
        println!("next: {hint}");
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
            tags.push("latest".to_string());
        }
        if let Some(who) = at.get(&v.seq) {
            tags.push(format!("← {}", who.join(", ")));
        }
        if let Some(p) = v.parent.filter(|p| Some(*p) != prev) {
            tags.push(format!("based on #{p}"));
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
    let name = ctx.resolve_project(project)?;
    let vault = ctx.vault()?;
    let meta = ctx.meta(&name, &vault)?;
    let vs = meta.versions()?;
    let side = |spec: Option<&str>, default_here: bool| -> Result<Side> {
        match spec {
            Some("here") | None if default_here => {
                let p = ctx.path_here(&name).with_context(|| format!("`{name}` has no folder on this PC — compare two versions: borgport diff {name} #A #B"))?;
                if !p.is_dir() {
                    bail!("folder {} is missing", p.display());
                }
                Ok(Side::Here(p))
            }
            other => Ok(Side::Version(resolve(&vs, &ctx.machines, other)?.clone())),
        }
    };
    let a = side(from.as_deref(), true)?;
    let b = side(to.as_deref(), false)?;
    let ex = super::excludes_for(&ctx, &name)?;
    let cache = meta.workspace_index(&ctx.machine)?;
    let load = |s: &Side| -> Result<Index> {
        match s {
            Side::Here(p) => Ok(scan::scan(p, &ex, cache.as_ref(), false)?.index),
            Side::Version(v) => meta.index(v.seq),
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
        println!(
            "  {mark} {}{}",
            scan::show(k),
            if is_dir { "/" } else { "" }
        );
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
    println!("{chg} changed · {add} added · {del} removed{hidden}");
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

pub fn browse(project: Option<String>, version: Option<String>) -> Result<()> {
    let ctx = Ctx::open()?;
    let name = ctx.resolve_project(project)?;
    let vault = ctx.vault()?;
    let meta = ctx.meta(&name, &vault)?;
    let vs = meta.versions()?;
    let v = resolve(&vs, &ctx.machines, version.as_deref())?.clone();
    let borg = open_borg(&ctx, &vault, &name)?;
    if Path::new("/dev/fuse").exists() {
        let mnt = crate::tmp::TmpDir::secret()?;
        let at = mnt.path().join(format!("{name}-{}", v.seq));
        std::fs::create_dir_all(&at)?;
        match borg.mount(&v.archive, &at) {
            Ok(()) => {
                println!(
                    "{} mounted read-only at:\n  {}",
                    describe(&v, &ctx.machines),
                    at.display()
                );
                let _ = util::prompt_line("press Enter to unmount … ");
                borg.umount(&at)?;
                return Ok(());
            }
            Err(e) => eprintln!("note: FUSE mount failed ({e:#}); making a temporary copy instead"),
        }
    }
    let tmp = crate::tmp::TmpDir::new(&ctx.stick.root, v.bytes)?;
    let at = tmp.path().join(format!("{name}-{}", v.seq));
    let log = super::log_path(&ctx, "browse", &name);
    borg.extract(&v.archive, &at, None, &log)?;
    println!(
        "{} copied to {} ({}):\n  {}",
        describe(&v, &ctx.machines),
        if tmp.in_ram { "RAM" } else { "the stick" },
        output::bytes(v.bytes),
        at.display()
    );
    println!("(this copy is deleted when you press Enter — changes there are not kept)");
    let _ = util::prompt_line("press Enter when done … ");
    Ok(())
}
