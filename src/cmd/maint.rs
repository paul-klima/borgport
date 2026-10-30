//! Maintenance: cleanup, drop, space, check, validate, doctor.

use anyhow::{bail, Result};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;

use super::{describe, open_borg, resolve};
use crate::meta::{Meta, Version, Versions};
use crate::output::{self, Exit};
use crate::stick::{self, confirm_destructive, Ctx};
use crate::util;
use crate::vault::Vault;

/// Versions that must survive: every machine's base and undo targets.
fn protected(meta: &Meta) -> Result<BTreeSet<u32>> {
    let mut p = BTreeSet::new();
    for m in meta.workspace_machines() {
        if let Some(ws) = meta.workspace(&m)? {
            p.extend(ws.base);
            if let Some(u) = ws.undo {
                p.extend(u.base_before);
                p.extend(u.safety);
            }
        }
        if let Some(j) = meta.journal(&m)? {
            p.insert(j.target);
            p.extend(j.base_before);
            p.extend(j.safety);
        }
    }
    Ok(p)
}

fn remove_versions(meta: &Meta, vs: &mut Versions, seqs: &[u32]) -> Result<()> {
    vs.list.retain(|v| !seqs.contains(&v.seq));
    meta.save_versions(vs)?;
    for s in seqs {
        meta.remove_index(*s);
    }
    Ok(())
}

pub fn cleanup(project: Option<String>, dry_run: bool) -> Result<()> {
    let ctx = Ctx::open()?;
    ctx.stick.require_primary()?;
    let names: Vec<String> = match &project {
        Some(p) => {
            ctx.projects.get(p)?;
            vec![p.clone()]
        }
        None => ctx.projects.projects.keys().cloned().collect(),
    };
    let vault = ctx.vault()?;
    let now = util::now();
    let mut plan: Vec<(String, Vec<Version>)> = Vec::new();
    for n in &names {
        let meta = ctx.meta(n, &vault)?;
        let vs = meta.versions()?;
        let keep = ctx.projects.get(n)?.keep(&ctx.cfg);
        let del = crate::retention::to_delete(&vs.list, keep, &protected(&meta)?, now);
        if !del.is_empty() {
            plan.push((
                n.clone(),
                vs.list
                    .iter()
                    .filter(|v| del.contains(&v.seq))
                    .cloned()
                    .collect(),
            ));
        }
    }
    if plan.is_empty() {
        println!("nothing to clean up — every version is within the retention policy");
        return Ok(());
    }
    let total: usize = plan.iter().map(|(_, v)| v.len()).sum();
    println!("cleanup would delete {total} version(s):");
    for (n, vs) in &plan {
        println!("  {n}:");
        for v in vs.iter().take(15) {
            println!("    {}", describe(v, &ctx.machines));
        }
        if vs.len() > 15 {
            println!("    … and {} more", vs.len() - 15);
        }
    }
    println!("(kept anyway: each PC's newest version, every PC's current version, recent safety versions)");
    if dry_run {
        println!("(dry run — nothing deleted)");
        return Ok(());
    }
    let token = project.clone().unwrap_or_else(|| "cleanup".into());
    let (vault, _) = confirm_destructive(&ctx, "Deleted versions cannot be brought back.", &token)?;
    let _lock = ctx.stick.lock()?;
    let before = crate::fsutil::free_bytes(&ctx.stick.root).unwrap_or(0);
    for (n, del) in &plan {
        let meta = ctx.meta(n, &vault)?;
        let mut vs = meta.versions()?;
        let borg = open_borg(&ctx, &vault, n)?;
        let names: Vec<String> = del.iter().map(|v| v.archive.clone()).collect();
        borg.delete(&names)?;
        remove_versions(
            &meta,
            &mut vs,
            &del.iter().map(|v| v.seq).collect::<Vec<_>>(),
        )?;
        eprintln!("compacting `{n}` …");
        borg.compact()?;
    }
    let after = crate::fsutil::free_bytes(&ctx.stick.root).unwrap_or(0);
    println!(
        "deleted {total} version(s), freed {}",
        output::bytes(after.saturating_sub(before))
    );
    Ok(())
}

pub fn drop(project: String, version: String) -> Result<()> {
    let ctx = Ctx::open()?;
    ctx.stick.require_primary()?;
    ctx.projects.get(&project)?;
    let vault = ctx.vault()?;
    let meta = ctx.meta(&project, &vault)?;
    let vs = meta.versions()?;
    let v = resolve(&vs, &ctx.machines, Some(&version))?.clone();
    if protected(&meta)?.contains(&v.seq) {
        bail!(
            "#{} is what a PC's folder is currently based on (or needed for undo) — get another version there first",
            v.seq
        );
    }
    let (vault, _) = confirm_destructive(
        &ctx,
        &format!(
            "Delete {} of `{project}` for good?",
            describe(&v, &ctx.machines)
        ),
        &project,
    )?;
    let _lock = ctx.stick.lock()?;
    let borg = open_borg(&ctx, &vault, &project)?;
    borg.delete(std::slice::from_ref(&v.archive))?;
    let mut vs = meta.versions()?;
    remove_versions(&meta, &mut vs, &[v.seq])?;
    borg.compact()?;
    println!("deleted #{} of `{project}`", v.seq);
    Ok(())
}

pub fn space(json_out: bool) -> Result<()> {
    let ctx = Ctx::open()?;
    let vault = ctx.vault()?;
    let root = &ctx.stick.root;
    let (free, total) = (
        crate::fsutil::free_bytes(root).unwrap_or(0),
        crate::fsutil::total_bytes(root).unwrap_or(0),
    );
    let mut rows = Vec::new();
    for n in ctx.projects.projects.keys() {
        let on_disk = crate::fsutil::dir_size(&ctx.stick.repo(n));
        let vs = ctx.meta(n, &vault)?.versions()?;
        let latest = vs.latest().map(|l| l.bytes).unwrap_or(0);
        rows.push((n.clone(), on_disk, vs.list.len(), latest));
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.1));
    if json_out {
        output::json(&json!({
            "free": free, "total": total,
            "projects": rows.iter().map(|(n, d, c, l)| json!({"name": n, "stick_bytes": d, "versions": c, "latest_bytes": l})).collect::<Vec<_>>(),
        }));
        return Ok(());
    }
    println!(
        "stick: {} free of {}",
        output::bytes(free),
        output::bytes(total)
    );
    println!(
        "  {:<20} {:>10} {:>9} {:>12}",
        "PROJECT", "ON STICK", "VERSIONS", "LATEST SIZE"
    );
    for (n, d, c, l) in &rows {
        println!(
            "  {n:<20} {:>10} {c:>9} {:>12}",
            output::bytes(*d),
            output::bytes(*l)
        );
    }
    println!("(versions share unchanged data, so ON STICK is usually far below versions × size)");
    if total > 0 && free * 5 < total {
        println!("⚠ less than 20% free — `borgport cleanup --dry-run` shows what could go");
    }
    Ok(())
}

pub fn check(project: Option<String>, full: bool) -> Result<()> {
    let ctx = Ctx::open()?;
    let vault = ctx.vault()?;
    let names: Vec<String> = match project {
        Some(p) => vec![ctx.resolve_project(Some(p))?],
        None => ctx.projects.projects.keys().cloned().collect(),
    };
    let mut problems = 0;
    for n in &names {
        eprintln!(
            "checking `{n}`{} …",
            if full { " (reading all data)" } else { "" }
        );
        let borg = open_borg(&ctx, &vault, n)?;
        match borg.check(full) {
            Ok(_) => {}
            Err(e) => {
                problems += 1;
                println!("  `{n}`: repository problem: {e:#}");
                continue;
            }
        }
        let meta = ctx.meta(n, &vault)?;
        let vs = meta.versions()?;
        let archives: BTreeSet<String> = borg
            .archives_with_comments()?
            .into_iter()
            .map(|(a, _)| a)
            .collect();
        for v in &vs.list {
            if !archives.contains(&v.archive) {
                problems += 1;
                println!(
                    "  `{n}`: version #{} has no archive in the repository",
                    v.seq
                );
            }
            if meta.index(v.seq).is_err() {
                problems += 1;
                println!("  `{n}`: version #{} has no file index", v.seq);
            }
        }
        println!("  `{n}`: {} version(s) ok", vs.list.len());
    }
    if problems > 0 {
        bail!("{problems} problem(s) found — `borgport validate --repair` can rebuild missing meta data");
    }
    println!("all good");
    Ok(())
}

pub fn validate(repair: bool) -> Result<()> {
    // Loading the context already parses every config file strictly.
    let ctx = Ctx::open()?;
    println!("config files: ok");
    let vault = ctx.vault()?;
    let mut problems = 0;
    let mut note = |msg: String| {
        problems += 1;
        println!("  problem: {msg}");
    };
    for (n, p) in &ctx.projects.projects {
        if !vault.projects.contains_key(n) {
            note(format!("project `{n}` has no key in the vault"));
            continue;
        }
        if !ctx.stick.repo(n).is_dir() {
            note(format!("project `{n}` has no repository"));
            continue;
        }
        for id in p.paths.keys() {
            if !ctx.machines.machines.contains_key(id) {
                note(format!(
                    "project `{n}` has a folder for an unknown PC id {id}"
                ));
            }
        }
        if repair {
            repair_meta(&ctx, &vault, n)?;
        }
    }
    for n in ctx.projects.projects.keys() {
        if !ctx.stick.repo(n).is_dir() || !vault.projects.contains_key(n) {
            continue;
        }
        let known: BTreeSet<String> = ctx
            .meta(n, &vault)?
            .versions()?
            .list
            .into_iter()
            .map(|v| v.archive)
            .collect();
        let orphans: Vec<String> = open_borg(&ctx, &vault, n)?
            .archives_with_comments()?
            .into_iter()
            .map(|(a, _)| a)
            .filter(|a| !known.contains(a))
            .collect();
        if !orphans.is_empty() {
            note(format!(
                "`{n}`: {} archive(s) not in the version list (left by an interrupted save?): {} — `--repair` imports them",
                orphans.len(),
                orphans.join(", ")
            ));
        }
    }
    for k in vault.projects.keys() {
        if !ctx.projects.projects.contains_key(k) {
            note(format!(
                "the vault has a key for `{k}`, which is not a project"
            ));
        }
    }
    if let Ok(rd) = std::fs::read_dir(ctx.stick.root.join("repos")) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if !ctx.projects.projects.contains_key(&n) {
                note(format!("repos/{n} doesn't belong to any project"));
            }
        }
    }
    if problems > 0 {
        bail!(Exit::warnings(format!("{problems} problem(s)")));
    }
    println!("everything consistent");
    Ok(())
}

/// Rebuild the version log / indexes of `name` from the archive comments.
fn repair_meta(ctx: &Ctx, vault: &Vault, name: &str) -> Result<()> {
    let _lock = ctx.stick.lock()?;
    let meta = ctx.meta(name, vault)?;
    let mut vs = meta.versions().unwrap_or_default();
    let borg = open_borg(ctx, vault, name)?;
    let mut fixed = 0;
    for (archive, comment) in borg.archives_with_comments()? {
        if vs.list.iter().any(|v| v.archive == archive) {
            continue;
        }
        match serde_json::from_str::<Version>(&comment) {
            Ok(mut v) => {
                v.archive = archive.clone();
                if vs.get(v.seq).is_some() {
                    v.seq = vs.next_seq(); // its number was reused meanwhile
                }
                println!("  `{name}`: imported {archive} as #{}", v.seq);
                vs.list.push(v);
                fixed += 1;
            }
            Err(_) => println!("  `{name}`: archive {archive} has no borgport data — left alone"),
        }
    }
    vs.list.sort_by_key(|v| v.seq);
    if fixed > 0 {
        meta.save_versions(&vs)?;
    }
    for v in &vs.list {
        if meta.index(v.seq).is_err() {
            let mut idx = crate::scan::Index::default();
            for it in borg.items(&v.archive)? {
                let kind = match it.kind {
                    'd' => crate::scan::Kind::Dir,
                    'l' => crate::scan::Kind::Symlink(Vec::new()),
                    '-' => crate::scan::Kind::File,
                    _ => crate::scan::Kind::Other,
                };
                idx.entries.insert(
                    it.path.into_bytes(),
                    crate::scan::Entry {
                        kind,
                        size: it.size,
                        mtime: 0,
                        mode: 0o644,
                        hash: None,
                        ino: 0,
                        ctime: 0,
                    },
                );
            }
            meta.save_index(v.seq, &idx)?;
            fixed += 1;
        }
    }
    if fixed > 0 {
        println!("  `{name}`: repaired {fixed} item(s) (rebuilt indexes have no content hashes — the next save/get refreshes them)");
    }
    Ok(())
}

pub fn doctor() -> Result<()> {
    println!("borgport {}", env!("CARGO_PKG_VERSION"));
    println!("hostname: {}", util::hostname());
    let tool = |t: &str, why: &str| match util::tool_version(t) {
        Some(v) => println!("  ✓ {t}: {v}"),
        None => println!("  · {t}: not found — {why}"),
    };
    println!("tools:");
    tool("borg", "REQUIRED (put it in the stick's bin/)");
    tool("git", "used for unpushed-commit warnings and content diffs");
    tool("delta", "nicer content diffs");
    tool(
        "udisksctl",
        "needed for `eject` to unmount and close the stick",
    );
    if Path::new("/dev/fuse").exists() {
        println!("  ✓ FUSE: available (`browse` mounts versions)");
    } else {
        println!("  · FUSE: missing (`browse` makes a temporary copy instead)");
    }
    println!("temporary space (plaintext only ever goes to RAM or the stick):");
    match crate::tmp::runtime_dir() {
        Ok(d) => println!(
            "  ✓ RAM: {} free in {}",
            output::bytes(crate::fsutil::free_bytes(&d).unwrap_or(0)),
            d.display()
        ),
        Err(e) => println!("  ⚠ RAM runtime dir unusable: {e:#}"),
    }
    if let Ok(swaps) = std::fs::read_to_string("/proc/swaps") {
        for line in swaps.lines().skip(1) {
            let dev = line.split_whitespace().next().unwrap_or("");
            let safe = dev.starts_with("/dev/dm-")
                || dev.starts_with("/dev/mapper/")
                || dev.contains("zram");
            if safe {
                println!("  ✓ swap {dev}: encrypted/compressed");
            } else {
                println!("  ⚠ swap {dev} looks unencrypted — RAM contents (incl. temp files) could land on disk");
            }
        }
    }
    match stick::Ctx::open() {
        Ok(ctx) => {
            println!(
                "stick: {} ({:?}, PC `{}`)",
                ctx.stick.root.display(),
                ctx.stick.info.role,
                ctx.label()
            );
            let opts = std::process::Command::new("findmnt")
                .args(["-no", "OPTIONS,FSTYPE", "--target"])
                .arg(&ctx.stick.root)
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default();
            if opts.contains("noexec") {
                println!("  ⚠ mounted noexec — run borgport via: bash -c 'cp {}/borgport /tmp/ && /tmp/borgport'", ctx.stick.root.display());
            }
            if let Ok(vault) = ctx.vault() {
                let mut newest = 0;
                for n in ctx.projects.projects.keys() {
                    if let Ok(vs) = ctx.meta(n, &vault).and_then(|m| m.versions()) {
                        newest = newest.max(vs.list.iter().map(|v| v.time).max().unwrap_or(0));
                    }
                }
                if newest > util::now() + 300 {
                    println!(
                        "  ⚠ this PC's clock is behind: a version is dated {}",
                        output::datetime(newest)
                    );
                }
            }
        }
        Err(e) => println!("stick: {e:#}"),
    }
    Ok(())
}
